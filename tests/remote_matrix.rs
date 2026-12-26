//! The remote feature matrix (plan M7.5): the same editing scenarios on the local machine, an
//! SSH host, and a container, each a `MemoryEnv` that the registry hands out, the remote ones
//! slowed down as over a network. The editor core runs with the real file and picker services;
//! the remote service's part (connecting) is played by the harness, which answers
//! `RemoteCommand::Connect` with what the environment's `connect` reports.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use guru::app::registry::EnvRegistry;
use guru::core::clock::ManualClock;
use guru::core::editor::{Arrangement, Editor, EditorConfig, Startup, StartupFile};
use guru::core::event::{Effect, Event, ServiceMessage, TerminalEvent};
use guru::core::keymap::{NotationContext, parse_keys};
use guru::core::location::{EnvId, EnvPath, Location, RemoteName};
use guru::core::remote::{EnvInfo, EnvState, RemoteCommand, RemoteEvent};
use guru::env::{EnvHandle, EnvResolver, Environment};
use guru::files::{FileRequest, ServiceConfig, check_file, run_service};
use guru::picker::{PickerOptions, PickerRequest};
use guru::testing::{MemoryEnv, ScriptedProcess};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// What each operation of a remote environment waits.
const LATENCY: Duration = Duration::from_millis(15);

/// One column of the matrix: where the files are.
#[derive(Debug, Clone, Copy)]
enum Place {
    Local,
    Ssh,
    Container,
}

const PLACES: [Place; 3] = [Place::Local, Place::Ssh, Place::Container];

impl Place {
    fn id(self) -> TestResult<EnvId> {
        Ok(match self {
            Place::Local => EnvId::Local,
            Place::Ssh => "ssh://alice@build-01".parse()?,
            Place::Container => "container://dev".parse()?,
        })
    }

    /// The project directory in this place.
    fn root(self) -> &'static str {
        match self {
            Place::Local => "/project",
            Place::Ssh => "/home/alice/project",
            Place::Container => "/workspaces/app",
        }
    }

    /// The name a user types for `path` in this place.
    fn name(self, path: &str) -> TestResult<String> {
        Ok(match self {
            Place::Local => path.to_owned(),
            remote => format!("{}{path}", remote.id()?),
        })
    }

    fn file(self, relative: &str) -> String {
        format!("{}/{relative}", self.root())
    }
}

struct Harness {
    editor: Editor,
    registry: Arc<EnvRegistry>,
    /// The environments of the places, in the order of [`PLACES`].
    mems: Vec<MemoryEnv>,
    requests: mpsc::Sender<FileRequest>,
    results: mpsc::Receiver<ServiceMessage>,
    cancel: CancellationToken,
    picker: std::sync::mpsc::SyncSender<PickerRequest>,
    picker_results: mpsc::Receiver<ServiceMessage>,
    /// How many times the core asked to connect.
    connects: usize,
}

impl Harness {
    /// The three places, each with a project holding `notes.txt` and `src/main.rs`.
    async fn start() -> TestResult<Self> {
        let mut mems = Vec::new();
        for place in PLACES {
            let mem = MemoryEnv::with_id(place.id()?);
            mem.add_file(&EnvPath::new(place.file("notes.txt"))?, "notes\n");
            mem.add_file(&EnvPath::new(place.file("src/main.rs"))?, "fn main() {}\n");
            match place {
                Place::Local => {}
                Place::Ssh => {
                    mem.add_file(&EnvPath::new("/home/alice/todo.txt")?, "todo\n");
                    mem.set_info(EnvInfo {
                        home: Some(EnvPath::new("/home/alice")?),
                        workdir: Some(EnvPath::new("/home/alice")?),
                    });
                    mem.set_latency(LATENCY);
                }
                Place::Container => {
                    mem.set_info(EnvInfo {
                        home: Some(EnvPath::new("/root")?),
                        workdir: Some(EnvPath::new("/workspaces/app")?),
                    });
                    // Files outside a container's bind mounts have no modification times.
                    mem.set_timeless(true);
                    mem.set_latency(LATENCY);
                }
            }
            mems.push(mem);
        }
        let local = EnvHandle::new(Arc::new(mems[0].clone()));
        let remotes = mems[1..].to_vec();
        let registry = Arc::new(EnvRegistry::new(local).with_factory(Arc::new(
            move |id: &EnvId| -> Option<Arc<dyn Environment>> {
                remotes
                    .iter()
                    .find(|mem| mem.id() == *id)
                    .map(|mem| Arc::new(mem.clone()) as Arc<dyn Environment>)
            },
        )));
        let (requests, request_rx) = mpsc::channel(16);
        let (result_tx, results) = mpsc::channel(16);
        let cancel = CancellationToken::new();
        tokio::spawn(run_service(
            request_rx,
            result_tx,
            Arc::clone(&registry) as Arc<dyn EnvResolver>,
            ServiceConfig::default(),
            cancel.clone(),
        ));
        let (picker_tx, picker_results) = mpsc::channel(64);
        let (picker, _thread) = guru::picker::spawn(
            Arc::clone(&registry) as Arc<dyn EnvResolver>,
            tokio::runtime::Handle::current(),
            picker_tx,
            PickerOptions {
                walk_local: false,
                threads: 1,
            },
        )?;
        let config = EditorConfig {
            cwd: Some(EnvPath::new("/")?),
            ..EditorConfig::default()
        };
        Ok(Self {
            editor: Editor::new(config, Arc::new(ManualClock::default())),
            registry,
            mems,
            requests,
            results,
            cancel,
            picker,
            picker_results,
            connects: 0,
        })
    }

    fn mem(&self, place: Place) -> &MemoryEnv {
        &self.mems[place as usize]
    }

    fn env(&self, id: &EnvId) -> TestResult<EnvHandle> {
        Ok(self
            .registry
            .resolve(id.clone())
            .ok_or_else(|| format!("no environment {id}"))?)
    }

    /// Carries out effects, and those that follow the answers, until none is left.
    async fn settle(&mut self, effects: Vec<Effect>) -> TestResult {
        let mut queue = effects;
        while !queue.is_empty() {
            let mut waiting = 0;
            let mut classifying = 0;
            for effect in std::mem::take(&mut queue) {
                let request = match effect {
                    Effect::LoadFile {
                        buffer,
                        location,
                        binary,
                        encoding,
                    } => FileRequest::Load {
                        buffer,
                        location,
                        binary,
                        encoding,
                    },
                    Effect::WriteFile(request) => FileRequest::Write(request),
                    Effect::ListDirectory { id, location } => {
                        FileRequest::ListDirectory { id, location }
                    }
                    Effect::ListTree { location } => FileRequest::ListTree { location },
                    Effect::CheckDirectory { location } => FileRequest::CheckDirectory { location },
                    Effect::ClassifyFile { buffer, location } => {
                        self.requests
                            .send(FileRequest::Classify { buffer, location })
                            .await?;
                        classifying += 1;
                        continue;
                    }
                    Effect::PickerOpen { id, feed } => {
                        self.picker.try_send(PickerRequest::Open { id, feed })?;
                        continue;
                    }
                    Effect::PickerQuery { id, query } => {
                        self.picker.try_send(PickerRequest::Query { id, query })?;
                        continue;
                    }
                    Effect::PickerClose { id } => {
                        self.picker.try_send(PickerRequest::Close { id })?;
                        continue;
                    }
                    Effect::PickerPreview(request) => {
                        self.picker.try_send(PickerRequest::Preview(request))?;
                        continue;
                    }
                    Effect::CheckFile {
                        buffer,
                        location,
                        expected,
                    } => {
                        let env = self.env(&location.env)?;
                        if let Some(change) =
                            check_file(&env, &location.path, &expected, 1 << 20).await
                        {
                            let message = ServiceMessage::FileChanged { buffer, change };
                            queue.extend(self.editor.handle(Event::Service(message)));
                        }
                        continue;
                    }
                    Effect::Remote(command) => {
                        if let RemoteCommand::Connect(id) = *command {
                            self.connects += 1;
                            let state = match self.env(&id)?.connect().await {
                                Ok(info) => EnvState::Connected(info),
                                Err(e) => EnvState::Failed {
                                    message: e.to_string(),
                                },
                            };
                            let event = RemoteEvent::Status { env: id, state };
                            let message = ServiceMessage::Remote(Box::new(event));
                            queue.extend(self.editor.handle(Event::Service(message)));
                        }
                        continue;
                    }
                    _ => continue,
                };
                self.requests.send(request).await?;
                waiting += 1;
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
                        | ServiceMessage::TreeListed { .. }
                        | ServiceMessage::DirectoryChecked { .. }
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

    async fn keys(&mut self, notation: &str) -> TestResult {
        for key in parse_keys(notation, NotationContext::default())? {
            let effects = self.editor.handle(Event::Terminal(TerminalEvent::Key(key)));
            self.settle(effects).await?;
        }
        Ok(())
    }

    /// Runs an ex command line.
    async fn ex(&mut self, line: &str) -> TestResult {
        // `<` would start a key name.
        self.keys(&format!(":{}<CR>", line.replace('<', "<lt>")))
            .await
    }

    /// Gives the editor what the picker service publishes until `done` holds.
    async fn picker_until(&mut self, done: impl Fn(&Editor) -> bool) -> TestResult {
        while !done(&self.editor) {
            let message = tokio::time::timeout(ANSWER_TIMEOUT, self.picker_results.recv())
                .await?
                .ok_or("the picker service stopped")?;
            let effects = self.editor.handle(Event::Service(message));
            self.settle(effects).await?;
        }
        Ok(())
    }

    fn text(&self) -> String {
        self.editor
            .current_buffer()
            .map(|b| b.text().contents())
            .unwrap_or_default()
    }

    fn location(&self) -> Option<Location> {
        self.editor
            .current_buffer()
            .and_then(|b| b.location().cloned())
    }

    fn message(&self) -> String {
        self.editor
            .message()
            .map(|m| m.text().to_string())
            .unwrap_or_default()
    }

    async fn read(&self, place: Place, path: &str) -> TestResult<String> {
        let env = self.env(&place.id()?)?;
        let bytes = env.read_to_end(&EnvPath::new(path)?, 1 << 20).await?;
        Ok(String::from_utf8(bytes.to_vec())?)
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Runs `scenario` in every place, each in a harness of its own.
async fn in_every_place<F>(scenario: F) -> TestResult
where
    F: AsyncFn(&mut Harness, Place) -> TestResult,
{
    for place in PLACES {
        let mut h = Harness::start().await?;
        scenario(&mut h, place)
            .await
            .map_err(|e| format!("{place:?}: {e}"))?;
    }
    Ok(())
}

#[tokio::test]
async fn a_file_opens_and_saves_in_its_own_environment() -> TestResult {
    in_every_place(async |h, place| {
        h.ex(&format!("e {}", place.name(&place.file("notes.txt"))?))
            .await?;
        assert_eq!(h.text(), "notes", "{}", h.message());
        let location = h.location().ok_or("no file")?;
        assert_eq!(location.env, place.id()?);
        h.keys("ccsaved<Esc>").await?;
        h.ex("w").await?;
        assert_eq!(h.read(place, &place.file("notes.txt")).await?, "saved\n");
        // The other places' files are untouched.
        for other in PLACES {
            if other as usize != place as usize {
                assert_eq!(h.read(other, &other.file("notes.txt")).await?, "notes\n");
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_change_made_by_others_is_read_again() -> TestResult {
    in_every_place(async |h, place| {
        h.ex(&format!("e {}", place.name(&place.file("notes.txt"))?))
            .await?;
        // Same size, so that only the time (or, without times, the contents) tells.
        h.mem(place)
            .add_file(&EnvPath::new(place.file("notes.txt"))?, "other\n");
        h.ex("checktime").await?;
        assert_eq!(h.text(), "other", "{}", h.message());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn relative_names_follow_the_working_directory() -> TestResult {
    in_every_place(async |h, place| {
        h.ex(&format!("cd {}", place.name(place.root())?)).await?;
        h.ex("e src/main.rs").await?;
        assert_eq!(h.text(), "fn main() {}", "{}", h.message());
        let location = h.location().ok_or("no file")?;
        assert_eq!(location.env, place.id()?);
        assert_eq!(location.path, EnvPath::new(place.file("src/main.rs"))?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_file_tree_lists_the_working_directory() -> TestResult {
    in_every_place(async |h, place| {
        h.ex(&format!("cd {}", place.name(place.root())?)).await?;
        h.ex("Tree").await?;
        let tree = h.text();
        assert!(tree.contains("notes.txt"), "{tree}");
        assert!(tree.contains("src"), "{tree}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_files_picker_lists_the_working_directory() -> TestResult {
    in_every_place(async |h, place| {
        h.mem(place).script_process(ScriptedProcess {
            program: "rg".to_owned(),
            args: ["--no-config", "--files", "--null"]
                .map(String::from)
                .to_vec(),
            stdout: "notes.txt\0src/main.rs\0".into(),
            stderr: Default::default(),
            code: 0,
            delay: Duration::ZERO,
        });
        h.ex(&format!("cd {}", place.name(place.root())?)).await?;
        h.keys("\\f").await?;
        h.picker_until(|e| {
            e.picker()
                .is_some_and(|p| !p.results().running && p.results().total == 2)
        })
        .await?;
        h.keys("main").await?;
        h.picker_until(|e| {
            e.picker()
                .is_some_and(|p| p.query() == "main" && p.results().matched == 1)
        })
        .await?;
        h.keys("<CR>").await?;
        assert_eq!(h.text(), "fn main() {}", "{}", h.message());
        assert_eq!(h.location().map(|l| l.env), Some(place.id()?));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_home_name_connects_first_and_then_opens() -> TestResult {
    let mut h = Harness::start().await?;
    h.ex("e ssh://alice@build-01/~/todo.txt").await?;
    assert_eq!(h.connects, 1);
    assert_eq!(h.text(), "todo", "{}", h.message());
    assert_eq!(
        h.location(),
        Some(Location::new(
            Place::Ssh.id()?,
            EnvPath::new("/home/alice/todo.txt")?
        ))
    );
    // Once connected, the home is known: no second connection is asked for.
    h.ex("e ssh://alice@build-01/~/project/notes.txt").await?;
    assert_eq!(h.connects, 1);
    assert_eq!(h.text(), "notes");
    Ok(())
}

#[tokio::test]
async fn command_line_names_in_remote_homes_keep_their_places() -> TestResult {
    // Review M7 H-3: `guru -d -O a b +2` with remote names in the home or default directory
    // diffed an empty buffer, and ran `+2` before the files were read.
    let mut h = Harness::start().await?;
    h.mem(Place::Container)
        .add_file(&EnvPath::new("/root/todo.txt")?, "todo here\n");
    let remote = |name: &str| -> TestResult<StartupFile> {
        Ok(StartupFile::Remote(
            RemoteName::parse(name)?.ok_or("a remote name")?,
        ))
    };
    let startup = Startup {
        files: vec![
            remote("ssh://alice@build-01/~/project/notes.txt")?,
            remote("container://dev/~/todo.txt")?,
            StartupFile::Located(Location::local(EnvPath::new("/project/notes.txt")?)),
        ],
        arrangement: Some((Arrangement::TabPages, None)),
        diff: false,
        commands: vec!["s/notes/seen/".to_owned()],
    };
    let effects = h.editor.start(startup);
    h.settle(effects).await?;
    assert_eq!(h.connects, 2);
    assert_eq!(h.text(), "seen", "{}", h.message());
    assert_eq!(
        h.location(),
        Some(Location::new(
            Place::Ssh.id()?,
            EnvPath::new("/home/alice/project/notes.txt")?
        ))
    );
    h.keys("gt").await?;
    assert_eq!(h.text(), "todo here", "{}", h.message());
    assert_eq!(
        h.location(),
        Some(Location::new(
            Place::Container.id()?,
            EnvPath::new("/root/todo.txt")?
        ))
    );
    h.keys("gt").await?;
    assert_eq!(
        h.location(),
        Some(Location::local(EnvPath::new("/project/notes.txt")?))
    );
    assert_eq!(h.text(), "notes");
    Ok(())
}
