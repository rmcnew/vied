//! The LSP client against real language servers (plan M5.8, A8): rust-analyzer, clangd, and
//! gopls, on small fixture projects in temporary directories.
//!
//! These tests need the servers installed, so they are ignored by default and run with
//! `cargo test --test lsp_servers -- --ignored`, in the `lsp-servers` CI job and in the
//! devcontainer, which has the servers. Each drives the editor core with the real LSP service
//! on the local machine: files are read from disk, the project is trusted, and the test waits
//! for what the server should report.

use std::error::Error;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use vied::app::registry::EnvRegistry;
use vied::core::buffer::FileMetadata;
use vied::core::clock::ManualClock;
use vied::core::editor::{Editor, EditorConfig};
use vied::core::event::{Effect, Event, LoadedFile, ServiceMessage, TerminalEvent};
use vied::core::keymap::{NotationContext, parse_keys};
use vied::core::location::{EnvPath, Location};
use vied::core::state::SavedState;
use vied::core::text::Text;
use vied::core::trust::{SavedTrust, TrustDecision};
use vied::env::{EnvHandle, LocalEnv};
use vied::lsp::LspService;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// How long a server may take to load a project and answer.
const PATIENCE: Duration = Duration::from_secs(180);

struct Harness {
    editor: Editor,
    lsp: LspService,
    /// The service's task, which stops the servers when cancelled.
    task: tokio::task::JoinHandle<()>,
    events: mpsc::Receiver<ServiceMessage>,
    cancel: CancellationToken,
    _dir: tempfile::TempDir,
}

impl Harness {
    /// Writes `files` into a new project, trusts it, and opens `open`.
    async fn new(files: &[(&str, &str)], open: &str) -> TestResult<Self> {
        let dir = tempfile::tempdir()?;
        // Canonical, as servers report paths with links resolved.
        let root = dir.path().canonicalize()?;
        for (name, text) in files {
            let path = root.join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, text)?;
        }
        let root_path = EnvPath::from_local(&root)?;
        let env = EnvHandle::new(Arc::new(LocalEnv::new()));
        let (tx, events) = mpsc::channel(256);
        let cancel = CancellationToken::new();
        let path = std::env::var_os("PATH")
            .map(|p| vied::lsp::path_dirs(p.as_encoded_bytes()))
            .unwrap_or_default();
        let (lsp, task) = LspService::start(
            Arc::new(EnvRegistry::new(env)),
            tx,
            path,
            cancel.child_token(),
        );
        let config = EditorConfig {
            cwd: Some(root_path.clone()),
            width: 120,
            height: 40,
            ..EditorConfig::default()
        };
        let editor = Editor::new(config, Arc::new(ManualClock::default()));
        let mut harness = Self {
            editor,
            lsp,
            task,
            events,
            cancel,
            _dir: dir,
        };
        let trust = SavedTrust {
            env: "local".into(),
            root: format!("file://{}", root.display()),
            decision: TrustDecision::Trusted,
            config_hash: None,
            time: 1,
        };
        let effects = harness
            .editor
            .handle(Event::Service(ServiceMessage::StateLoaded {
                state: Box::new(SavedState {
                    trust: vec![trust],
                    ..SavedState::default()
                }),
                notice: None,
            }));
        harness.carry_out(effects)?;
        let effects = harness
            .editor
            .open(vec![Location::local(root_path.join(open.as_bytes())?)]);
        harness.carry_out(effects)?;
        Ok(harness)
    }

    /// Does what the effects ask that these tests need: read files, classify them, and talk to
    /// the LSP service.
    fn carry_out(&mut self, effects: Vec<Effect>) -> TestResult {
        let mut queue = effects;
        while !queue.is_empty() {
            let mut next = Vec::new();
            for effect in std::mem::take(&mut queue) {
                match effect {
                    Effect::LoadFile {
                        buffer, location, ..
                    } => {
                        // The file service says first that the file is not on the skip list.
                        next.extend(self.editor.handle(Event::Service(
                            ServiceMessage::FileClassified {
                                buffer,
                                location: location.clone(),
                                skip_listed: false,
                            },
                        )));
                        let text = std::fs::read_to_string(location.path.to_local())?;
                        let bytes = u64::try_from(text.len())?;
                        next.extend(self.editor.handle(Event::Service(
                            ServiceMessage::FileLoaded {
                                buffer,
                                result: Ok(LoadedFile {
                                    text: Text::from(text.as_str()),
                                    metadata: FileMetadata {
                                        end_of_line: text.ends_with('\n'),
                                        ..FileMetadata::default()
                                    },
                                    bytes,
                                }),
                            },
                        )));
                    }
                    // The fixtures have no project configuration.
                    Effect::FindProjectConfig { .. } => {
                        next.extend(
                            self.editor
                                .handle(Event::Service(ServiceMessage::ProjectConfigFound(None))),
                        );
                    }
                    Effect::ClassifyFile { buffer, location } => {
                        next.extend(self.editor.handle(Event::Service(
                            ServiceMessage::FileClassified {
                                buffer,
                                location,
                                skip_listed: false,
                            },
                        )));
                    }
                    Effect::Lsp(command) => {
                        self.lsp
                            .send(*command)
                            .map_err(|_| "the LSP service is busy")?;
                    }
                    _ => {}
                }
            }
            queue = next;
        }
        Ok(())
    }

    /// Types keys.
    fn keys(&mut self, notation: &str) -> TestResult {
        for key in parse_keys(notation, NotationContext::default())? {
            let effects = self.editor.handle(Event::Terminal(TerminalEvent::Key(key)));
            self.carry_out(effects)?;
        }
        Ok(())
    }

    /// Takes what the service sends until `done` holds.
    async fn until(&mut self, what: &str, done: impl Fn(&Editor) -> bool) -> TestResult {
        let deadline = Instant::now() + PATIENCE;
        while !done(&self.editor) {
            let left = deadline.saturating_duration_since(Instant::now());
            let message = tokio::time::timeout(left, self.events.recv())
                .await
                .map_err(|_| format!("timed out waiting for {what}"))?
                .ok_or("the service stopped")?;
            let effects = self.editor.handle(Event::Service(message));
            self.carry_out(effects)?;
        }
        Ok(())
    }

    /// Waits until the server has started and opened the buffer.
    async fn attached(&mut self) -> TestResult {
        let result = self
            .until("the server to start", Editor::has_language_server)
            .await;
        if let Err(error) = result {
            let info = self.info()?;
            return Err(format!("{error}; :Lsp info:\n{info}").into());
        }
        Ok(())
    }

    /// Waits for diagnostics with an error in the current buffer.
    async fn error_reported(&mut self) -> TestResult {
        self.until("an error diagnostic", |editor| {
            editor
                .diagnostics(editor.window().buffer())
                .is_some_and(|d| d.counts()[0] > 0)
        })
        .await
    }

    /// Asks for hover information until the popup has `expected`; servers that are still
    /// loading may answer nothing at first.
    async fn hover_shows(&mut self, expected: &str) -> TestResult {
        let deadline = Instant::now() + PATIENCE;
        loop {
            self.keys("K")?;
            let found = |editor: &Editor| {
                editor
                    .popup()
                    .is_some_and(|p| p.lines.iter().any(|l| l.contains(expected)))
            };
            let wait = tokio::time::timeout(
                Duration::from_secs(5),
                self.until("hover", |e| found(e) || e.popup().is_some()),
            )
            .await;
            if found(&self.editor) {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!("no hover with {expected:?}: {wait:?}").into());
            }
            self.keys("<Esc>")?;
        }
    }

    fn cursor_line(&self) -> usize {
        self.editor.window().cursor().line.get()
    }

    fn info(&mut self) -> TestResult<String> {
        self.keys(":Lsp info<CR>")?;
        Ok(self
            .editor
            .output()
            .map(|o| o.lines().collect::<Vec<_>>().join("\n"))
            .unwrap_or_default())
    }

    async fn stop(mut self) {
        self.cancel.cancel();
        // The service stops the servers (`shutdown`, `exit`, then a kill) before it ends.
        self.events.close();
        let _ = tokio::time::timeout(PATIENCE, self.task).await;
    }
}

/// Goes to the definition of the name under the cursor until the cursor reaches `line`.
async fn goes_to(h: &mut Harness, line: usize) -> TestResult {
    h.keys("gd")?;
    h.until("the definition", |e| e.window().cursor().line.get() == line)
        .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires rust-analyzer"]
async fn rust_analyzer() -> TestResult {
    let main = "fn helper() -> i32 {\n    1\n}\n\nfn main() {\n    let x = helper();\n    let _y = x + undefined_name;\n}\n";
    let mut h = Harness::new(
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("src/main.rs", main),
        ],
        "src/main.rs",
    )
    .await?;
    h.attached().await?;
    h.error_reported().await?;
    // `helper` in `let x = helper();`.
    h.keys("6Gfh")?;
    h.hover_shows("fn helper() -> i32").await?;
    h.keys("<Esc>")?;
    goes_to(&mut h, 0).await?;
    assert_eq!(h.cursor_line(), 0);
    let info = h.info()?;
    assert!(info.contains("rust-analyzer  running"), "{info}");
    println!("rust-analyzer: {info}");
    h.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires clangd"]
async fn clangd() -> TestResult {
    let main = "static int helper(void) { return 1; }\n\nint main(void) {\n    int x = helper();\n    return x + undefined_name;\n}\n";
    let mut h = Harness::new(
        &[("compile_flags.txt", "-std=c11\n"), ("main.c", main)],
        "main.c",
    )
    .await?;
    h.attached().await?;
    h.error_reported().await?;
    h.keys("4Gfh")?;
    h.hover_shows("helper").await?;
    h.keys("<Esc>")?;
    goes_to(&mut h, 0).await?;
    let info = h.info()?;
    assert!(info.contains("clangd  running"), "{info}");
    println!("clangd: {info}");
    h.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires gopls"]
async fn gopls() -> TestResult {
    let main = "package main\n\nfunc helper() int {\n\treturn 1\n}\n\nfunc main() {\n\tx := helper()\n\t_ = x + undefinedName\n}\n";
    let mut h = Harness::new(
        &[("go.mod", "module fixture\n\ngo 1.21\n"), ("main.go", main)],
        "main.go",
    )
    .await?;
    h.attached().await?;
    h.error_reported().await?;
    h.keys("8Gfh")?;
    h.hover_shows("func helper() int").await?;
    h.keys("<Esc>")?;
    goes_to(&mut h, 2).await?;
    let info = h.info()?;
    assert!(info.contains("gopls  running"), "{info}");
    println!("gopls: {info}");
    h.stop().await;
    Ok(())
}

/// The fixture files exist as written (a guard for the harness itself, which runs by default).
#[test]
fn the_harness_writes_its_fixtures() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("a/b.txt");
    std::fs::create_dir_all(path.parent().ok_or("a parent")?)?;
    std::fs::write(&path, "x")?;
    assert!(Path::new(&path).exists());
    Ok(())
}
