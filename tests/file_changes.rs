//! External-change scenarios (plan M1.11, `:help timestamp`): the editor core and the file
//! service working together on a `MemoryEnv`.
//!
//! Reads and writes go through the file service, as in the editor. Checks call the service's
//! `check_file` directly, because a check that finds nothing sends no message and the test
//! could not tell when it is done.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use vied::app::registry::EnvRegistry;
use vied::core::buffer::Buffer;
use vied::core::clock::ManualClock;
use vied::core::editor::{Editor, EditorConfig};
use vied::core::event::{Effect, Event, ServiceMessage, TerminalEvent};
use vied::core::keymap::{NotationContext, parse_keys};
use vied::core::location::{EnvPath, Location};
use vied::core::options::{OptionId, OptionStore, OptionValue};
use vied::env::{EnvHandle, RemoveKind};
use vied::files::{FileRequest, ServiceConfig, check_file, run_service};
use vied::persist::SkipList;
use vied::testing::MemoryEnv;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const PATH: &str = "/project/notes.txt";
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

struct Harness {
    editor: Editor,
    mem: MemoryEnv,
    env: EnvHandle,
    requests: mpsc::Sender<FileRequest>,
    results: mpsc::Receiver<ServiceMessage>,
    cancel: CancellationToken,
}

impl Harness {
    async fn open(mem: MemoryEnv, options: OptionStore) -> TestResult<Self> {
        Self::open_with(mem, options, ServiceConfig::default()).await
    }

    async fn open_with(
        mem: MemoryEnv,
        options: OptionStore,
        service: ServiceConfig,
    ) -> TestResult<Self> {
        let env = EnvHandle::new(Arc::new(mem.clone()));
        let (requests, request_rx) = mpsc::channel(16);
        let (result_tx, results) = mpsc::channel(16);
        let cancel = CancellationToken::new();
        tokio::spawn(run_service(
            request_rx,
            result_tx,
            Arc::new(EnvRegistry::new(env.clone())),
            service,
            cancel.clone(),
        ));
        let config = EditorConfig {
            options,
            cwd: Some(EnvPath::new("/project")?),
            ..EditorConfig::default()
        };
        let mut harness = Self {
            editor: Editor::new(config, Arc::new(ManualClock::default())),
            mem,
            env,
            requests,
            results,
            cancel,
        };
        let effects = harness.editor.open(vec![location(PATH)?]);
        harness.settle(effects).await?;
        Ok(harness)
    }

    /// Carries out effects, and those that follow the answers, until none is left.
    async fn settle(&mut self, effects: Vec<Effect>) -> TestResult {
        let mut queue = effects;
        while !queue.is_empty() {
            let mut waiting = 0;
            let mut classifying = 0;
            for effect in std::mem::take(&mut queue) {
                match effect {
                    Effect::LoadFile {
                        buffer,
                        location,
                        binary,
                        encoding,
                    } => {
                        self.requests
                            .send(FileRequest::Load {
                                buffer,
                                location,
                                binary,
                                encoding,
                            })
                            .await?;
                        waiting += 1;
                    }
                    Effect::WriteFile(request) => {
                        self.requests.send(FileRequest::Write(request)).await?;
                        waiting += 1;
                    }
                    Effect::ListDirectory { id, location } => {
                        self.requests
                            .send(FileRequest::ListDirectory { id, location })
                            .await?;
                        waiting += 1;
                    }
                    Effect::ClassifyFile { buffer, location } => {
                        self.requests
                            .send(FileRequest::Classify { buffer, location })
                            .await?;
                        classifying += 1;
                    }
                    Effect::CheckFile {
                        buffer,
                        location,
                        expected,
                    } => {
                        let found = check_file(&self.env, &location.path, &expected, 1 << 20).await;
                        if let Some(change) = found {
                            let message = ServiceMessage::FileChanged { buffer, change };
                            queue.extend(self.editor.handle(Event::Service(message)));
                        }
                    }
                    _ => {}
                }
            }
            while waiting > 0 || classifying > 0 {
                let message = tokio::time::timeout(ANSWER_TIMEOUT, self.results.recv())
                    .await?
                    .ok_or("the file service stopped")?;
                if matches!(
                    message,
                    ServiceMessage::FileLoaded { .. }
                        | ServiceMessage::FileWritten { .. }
                        | ServiceMessage::DirectoryListed { .. }
                ) {
                    waiting -= 1;
                }
                if classifying > 0 && matches!(message, ServiceMessage::FileClassified { .. }) {
                    classifying -= 1;
                }
                queue.extend(self.editor.handle(Event::Service(message)));
            }
        }
        Ok(())
    }

    async fn keys(&mut self, notation: &str) -> TestResult<Vec<Effect>> {
        let mut all = Vec::new();
        for key in parse_keys(notation, NotationContext::default())? {
            let effects = self.editor.handle(Event::Terminal(TerminalEvent::Key(key)));
            all.extend(effects.iter().cloned());
            self.settle(effects).await?;
        }
        Ok(all)
    }

    /// Presses keys without carrying out their effects.
    fn press(&mut self, notation: &str) -> TestResult<Vec<Effect>> {
        let mut all = Vec::new();
        for key in parse_keys(notation, NotationContext::default())? {
            all.extend(self.editor.handle(Event::Terminal(TerminalEvent::Key(key))));
        }
        Ok(all)
    }

    fn menu(&self) -> Option<Vec<String>> {
        self.editor.command_line_menu().map(|m| m.items.to_vec())
    }

    async fn focus(&mut self) -> TestResult {
        let effects = self
            .editor
            .handle(Event::Terminal(TerminalEvent::FocusGained));
        self.settle(effects).await
    }

    async fn file(&self) -> TestResult<String> {
        let bytes = self.env.read_to_end(&EnvPath::new(PATH)?, 1 << 20).await?;
        Ok(String::from_utf8(bytes.to_vec())?)
    }

    fn change_file(&self, contents: &str) -> TestResult {
        self.mem
            .add_file(&EnvPath::new(PATH)?, contents.to_string());
        Ok(())
    }

    fn text(&self) -> String {
        self.editor
            .current_buffer()
            .map(|b| b.text().contents())
            .unwrap_or_default()
    }

    fn message(&self) -> String {
        self.editor
            .message()
            .map(|m| m.text().to_string())
            .unwrap_or_default()
    }

    fn modified(&self) -> bool {
        self.editor
            .current_buffer()
            .is_some_and(Buffer::is_modified)
    }

    fn prompt_message(&self) -> Option<&str> {
        self.editor.prompt().map(|p| p.message.as_str())
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn location(path: &str) -> TestResult<Location> {
    Ok(Location::local(EnvPath::new(path)?))
}

fn with_file(contents: &str) -> TestResult<MemoryEnv> {
    let mem = MemoryEnv::new();
    mem.add_file(&EnvPath::new(PATH)?, contents.to_string());
    Ok(mem)
}

fn without_autoread() -> TestResult<OptionStore> {
    let mut options = OptionStore::default();
    let _ = options.set_global(OptionId::AutoRead, OptionValue::Bool(false))?;
    Ok(options)
}

#[tokio::test]
async fn a_write_saves_the_text_and_later_checks_find_nothing() -> TestResult {
    let mut h = Harness::open(with_file("one\ntwo\n")?, OptionStore::default()).await?;
    assert_eq!(h.text(), "one\ntwo");
    h.keys("x:w<CR>").await?;
    assert_eq!(h.file().await?, "ne\ntwo\n");
    assert_eq!(h.message(), format!("\"{PATH}\" 2L, 7B written"));
    assert!(!h.modified());
    h.focus().await?;
    assert!(h.editor.prompt().is_none());
    assert_eq!(h.message(), format!("\"{PATH}\" 2L, 7B written"));
    Ok(())
}

#[tokio::test]
async fn an_unmodified_buffer_follows_the_file_with_autoread() -> TestResult {
    let mut h = Harness::open(with_file("one\n")?, OptionStore::default()).await?;
    h.change_file("changed elsewhere\n")?;
    h.focus().await?;
    assert_eq!(h.text(), "changed elsewhere");
    assert!(!h.modified());
    // The reload is one undo step.
    h.keys("u").await?;
    assert_eq!(h.text(), "one");
    Ok(())
}

#[tokio::test]
async fn without_autoread_the_user_chooses_to_keep_or_load() -> TestResult {
    let mut h = Harness::open(with_file("one\n")?, without_autoread()?).await?;
    h.change_file("two\n")?;
    h.focus().await?;
    assert!(h.prompt_message().is_some_and(|m| m.starts_with("W11:")));
    h.keys("o").await?;
    assert_eq!(h.text(), "one");
    // The change was seen: no second question.
    h.focus().await?;
    assert!(h.editor.prompt().is_none());
    h.change_file("three\n")?;
    h.focus().await?;
    assert!(h.editor.prompt().is_some());
    h.keys("l").await?;
    assert_eq!(h.text(), "three");
    Ok(())
}

#[tokio::test]
async fn a_modified_buffer_is_not_written_over_a_changed_file_without_bang() -> TestResult {
    let mut h = Harness::open(with_file("one\n")?, OptionStore::default()).await?;
    h.keys("x").await?;
    h.change_file("theirs\n")?;
    h.keys(":w<CR>").await?;
    assert_eq!(
        h.message(),
        "WARNING: The file has been changed since reading it!!! (add ! to override)"
    );
    assert_eq!(h.file().await?, "theirs\n");
    assert!(h.modified());
    h.keys(":w!<CR>").await?;
    assert_eq!(h.file().await?, "ne\n");
    assert!(!h.modified());
    Ok(())
}

#[tokio::test]
async fn a_modified_buffer_asks_w12_and_ok_keeps_the_changes() -> TestResult {
    let mut h = Harness::open(with_file("one\n")?, OptionStore::default()).await?;
    h.keys("x").await?;
    h.change_file("theirs\n")?;
    h.focus().await?;
    assert!(h.prompt_message().is_some_and(|m| m.starts_with("W12:")));
    h.keys("<CR>").await?;
    assert_eq!(h.text(), "ne");
    // "OK" accepted the change, so the write goes ahead, as in Vim.
    h.keys(":w<CR>").await?;
    assert_eq!(h.file().await?, "ne\n");
    Ok(())
}

#[tokio::test]
async fn only_a_new_time_changes_nothing() -> TestResult {
    let mut h = Harness::open(with_file("same\n")?, without_autoread()?).await?;
    h.change_file("same\n")?;
    h.focus().await?;
    assert!(h.editor.prompt().is_none());
    h.keys("x:w<CR>").await?;
    assert_eq!(h.file().await?, "ame\n");
    Ok(())
}

#[tokio::test]
async fn a_deleted_file_is_reported_and_written_again() -> TestResult {
    let mut h = Harness::open(with_file("one\n")?, OptionStore::default()).await?;
    h.env.remove(&EnvPath::new(PATH)?, RemoveKind::File).await?;
    h.focus().await?;
    assert_eq!(
        h.message(),
        format!("E211: File \"{PATH}\" no longer available")
    );
    assert_eq!(h.text(), "one");
    h.keys(":w<CR>").await?;
    assert_eq!(h.file().await?, "one\n");
    assert!(h.message().contains("[New]"));
    Ok(())
}

#[tokio::test]
async fn a_file_created_after_editing_started_warns_w13() -> TestResult {
    let mut h = Harness::open(MemoryEnv::new(), OptionStore::default()).await?;
    assert_eq!(h.message(), format!("\"{PATH}\" [New]"));
    h.keys("ihello<Esc>").await?;
    h.change_file("someone else's\n")?;
    h.keys(":w<CR>").await?;
    assert!(h.message().starts_with("W13: Warning: File"));
    assert_eq!(h.file().await?, "someone else's\n");
    h.keys(":w!<CR>").await?;
    assert_eq!(h.file().await?, "hello\n");
    Ok(())
}

#[tokio::test]
async fn wq_writes_then_quits() -> TestResult {
    let mut h = Harness::open(with_file("one\n")?, OptionStore::default()).await?;
    let effects = h.keys("x:wq<CR>").await?;
    assert!(effects.iter().any(|e| matches!(e, Effect::WriteFile(_))));
    assert!(h.editor.exit_status().is_some());
    assert_eq!(h.file().await?, "ne\n");
    Ok(())
}

#[tokio::test]
async fn e_bang_reads_the_file_again() -> TestResult {
    let mut h = Harness::open(with_file("one\n")?, without_autoread()?).await?;
    h.keys("x").await?;
    h.change_file("two\n")?;
    h.keys(":e!<CR>").await?;
    assert_eq!(h.text(), "two");
    assert!(!h.modified());
    Ok(())
}

#[tokio::test]
async fn a_file_reached_through_a_link_into_a_skip_listed_directory_is_classified() -> TestResult {
    // G26: the path as given does not match, its canonical form does.
    let mem = MemoryEnv::new();
    mem.add_file(&EnvPath::new("/private/notes.txt")?, "abc\n");
    mem.add_symlink(&EnvPath::new(PATH)?, b"/private/notes.txt");
    let service = ServiceConfig {
        skip: SkipList::new(&["/private/*"], &[]),
        ..ServiceConfig::default()
    };
    let mut h = Harness::open_with(mem, OptionStore::default(), service).await?;
    let effects = h.keys("x").await?;
    let journaled: Vec<bool> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Journal(batch) => Some(batch.skip_listed),
            _ => None,
        })
        .collect();
    assert_eq!(journaled, [true]);
    Ok(())
}

#[tokio::test]
async fn a_file_read_again_keeps_the_cursors_of_other_windows_inside_it() -> TestResult {
    // Regression (review H-1): a file too long to read again as one undo step replaced the
    // text without moving the cursors of the other windows that show it.
    let long: String = (0..20_000).map(|i| format!("{i}\n")).collect();
    let mut h = Harness::open(with_file(&long)?, OptionStore::default()).await?;
    h.keys(":sp<CR>G<C-w>j").await?;
    let shorter: String = (0..10_001).map(|i| format!("{i}\n")).collect();
    h.change_file(&shorter)?;
    h.focus().await?;
    assert_eq!(
        h.editor.current_buffer().map(|b| b.text().len_lines()),
        Some(10_001)
    );
    let other = h
        .editor
        .screen_windows()
        .iter()
        .find(|w| !w.current)
        .map(|w| (w.window.cursor().line.get(), w.window.top_line().get()))
        .ok_or("the other window")?;
    assert!(other.0 <= 10_000, "cursor line {}", other.0);
    assert!(other.1 <= 10_000, "top line {}", other.1);
    Ok(())
}

#[tokio::test]
async fn a_buffer_renamed_with_file_is_classified_and_journaled() -> TestResult {
    // Regression (review C-3): `:file {name}` left the buffer unclassified, so its edits were
    // never journaled, and it counted as on the skip list.
    let service = ServiceConfig {
        skip: SkipList::new(&["/secret/*"], &[]),
        ..ServiceConfig::default()
    };
    let mut h = Harness::open_with(with_file("abc\n")?, OptionStore::default(), service).await?;
    let journaled = |effects: &[Effect]| -> Vec<(String, bool)> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Journal(batch) => Some((batch.location.to_string(), batch.skip_listed)),
                _ => None,
            })
            .collect()
    };
    h.keys(":file /project/renamed.txt<CR>").await?;
    let effects = h.keys("x").await?;
    assert_eq!(
        journaled(&effects),
        [("/project/renamed.txt".to_string(), false)]
    );
    h.keys(":file /secret/renamed.txt<CR>").await?;
    let effects = h.keys("x").await?;
    assert_eq!(
        journaled(&effects),
        [("/secret/renamed.txt".to_string(), true)]
    );
    Ok(())
}

/// An environment registry that has lost every environment, as when a remote one went away.
#[derive(Debug)]
struct NoEnvironments;

impl vied::env::EnvResolver for NoEnvironments {
    fn resolve(&self, _id: vied::core::location::EnvId) -> Option<EnvHandle> {
        None
    }
}

#[tokio::test]
async fn a_file_in_an_unavailable_environment_is_classified_as_skip_listed() -> TestResult {
    // Regression (G26): the editor journals a buffer only once its file is classified; a file
    // that cannot be checked counts as on the skip list, before the failure is reported.
    let (requests, request_rx) = mpsc::channel(4);
    let (result_tx, mut results) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let service = tokio::spawn(run_service(
        request_rx,
        result_tx,
        Arc::new(NoEnvironments),
        ServiceConfig::default(),
        cancel.clone(),
    ));
    let editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
    let buffer = editor.window().buffer();
    let location = location(PATH)?;
    requests
        .send(FileRequest::Load {
            buffer,
            location: location.clone(),
            binary: false,
            encoding: None,
        })
        .await?;
    let first = tokio::time::timeout(ANSWER_TIMEOUT, results.recv()).await?;
    assert_eq!(
        first,
        Some(ServiceMessage::FileClassified {
            buffer,
            location,
            skip_listed: true,
        })
    );
    let second = tokio::time::timeout(ANSWER_TIMEOUT, results.recv()).await?;
    assert!(matches!(
        second,
        Some(ServiceMessage::FileLoaded { result: Err(_), .. })
    ));
    cancel.cancel();
    service.await?;
    Ok(())
}

#[tokio::test]
async fn tab_completes_file_names_listed_by_the_file_service() -> TestResult {
    let mem = with_file("notes\n")?;
    for name in ["src/main.rs", "src/lib.rs", "src/sub/mod.rs", "src/.hidden"] {
        mem.add_file(&EnvPath::new(format!("/project/{name}"))?, "");
    }
    mem.add_symlink(&EnvPath::new("/project/src/link")?, b"/project/src/sub");
    let mut h = Harness::open(mem, OptionStore::default()).await?;
    h.keys(":e src/<Tab>").await?;
    assert_eq!(h.editor.command_line(), "e src/lib.rs");
    let names = ["lib.rs", "link/", "main.rs", "sub/"]
        .map(String::from)
        .to_vec();
    assert_eq!(h.menu(), Some(names));
    // `:cd` lists directories only, and a symbolic link to one counts.
    h.keys("<C-u>cd src/l<Tab>").await?;
    assert_eq!(h.editor.command_line(), "cd src/link/");
    // A listing that arrives after the command line changed is dropped.
    h.keys("<C-u>e src/m").await?;
    let tab = h.press("<Tab>")?;
    let typed = h.press("x")?;
    h.settle(tab).await?;
    h.settle(typed).await?;
    assert_eq!((h.editor.command_line(), h.menu()), ("e src/mx", None));
    // A directory that cannot be read completes nothing.
    h.keys("<C-u>e nowhere/<Tab>").await?;
    assert_eq!(h.editor.command_line(), "e nowhere/");
    Ok(())
}
