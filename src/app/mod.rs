//! The application: startup, the event loop, effect dispatch, and shutdown (design §4.3, §4.6).

pub mod args;
pub mod askpass;
pub mod clock;
pub mod crash;
pub mod diff;
pub mod dispatch;
pub mod event_loop;
pub mod jobs;
pub mod logging;
pub mod paths;
pub mod registry;
pub mod remote;
pub mod search;
pub mod syntax;

use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub use args::{Args, ArgsError};

use self::dispatch::Dispatcher;
use self::event_loop::LoopChannels;
use self::logging::LevelSource;
use self::paths::{EnvLookup, PathsError, ProcessEnv};
use self::registry::EnvRegistry;
use crate::clipboard::{self, SystemClipboard};
use crate::config::{self, Config};
use crate::core::editor::{ClipboardAccess, Editor, EditorConfig};
use crate::core::event::{ExitStatus, ServiceMessage, ShutdownReason};
use crate::core::location::{EnvPath, Location, PathError, RemoteName, RemotePath};
use crate::env::{EnvHandle, LocalEnv};
use crate::files::{self, FileRequest};
use crate::persist::{self, PersistConfig, RecoveryRegistry, SkipList, StateStore};
use crate::picker;
use crate::ui;

/// Capacity of the queue of file requests.
const FILE_QUEUE: usize = 64;
/// Capacity of the channel that services report on.
const SERVICE_QUEUE: usize = 256;
/// Capacity of the terminal input channel.
const INPUT_QUEUE: usize = 1024;
/// How long shutdown waits for a background task.
const TASK_SHUTDOWN: Duration = Duration::from_secs(1);

/// How long the LSP service may take to stop its servers as vied exits: their `shutdown`
/// timeout and the kill after it.
const LSP_SHUTDOWN: Duration = Duration::from_secs(5);
/// How long shutdown waits for the journal writer to flush or remove recovery data.
const PERSIST_SHUTDOWN: Duration = Duration::from_secs(3);
/// How long shutdown waits for the state file to be written: a little longer than the
/// bounded wait for another instance's lock.
const STATE_SHUTDOWN: Duration = Duration::from_secs(3);

/// An error that stops vied from starting.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// The directories could not be found or created.
    #[error(transparent)]
    Paths(#[from] PathsError),
    /// Logging could not be set up.
    #[error(transparent)]
    Logging(#[from] logging::LoggingError),
    /// The terminal could not be set up.
    #[error("could not set up the terminal: {0}")]
    Terminal(#[source] io::Error),
    /// The current directory is unknown, so relative file names cannot be resolved.
    #[error("could not find the current directory: {0}")]
    CurrentDir(#[source] io::Error),
    /// A file name given on the command line is not a valid path.
    #[error(transparent)]
    Path(#[from] PathError),
    /// The command-line arguments are not usable.
    #[error(transparent)]
    Args(#[from] args::ArgsError),
    /// A remote file name on the command line is not valid.
    #[error("{name}: {source}")]
    RemoteName {
        /// The name, with control characters shown visibly.
        name: String,
        /// What is wrong with it.
        #[source]
        source: crate::core::location::NameError,
    },
}

/// Simplifies an absolute file name as Vim does (`:help simplify()`): removes `.` components,
/// and removes `dir/..` only where `dir` is a directory that is not a symbolic link. Across a
/// symbolic link, `..` leads to the parent of the link's target rather than of the link, so
/// the pair is kept for the system to resolve; removing it would name another file.
async fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                // The parent of the root is the root.
                Some(Component::RootDir | Component::Prefix(_)) => {}
                Some(Component::Normal(_)) if is_real_directory(&out).await => {
                    out.pop();
                }
                _ => out.push(".."),
            },
            other => out.push(other),
        }
    }
    out
}

/// Returns `true` if `path` is a directory and not a symbolic link.
async fn is_real_directory(path: &Path) -> bool {
    tokio::fs::symlink_metadata(path)
        .await
        .is_ok_and(|metadata| metadata.is_dir())
}

async fn file_locations(files: &[&Path]) -> Result<CommandLineFiles, AppError> {
    let mut found = CommandLineFiles::default();
    if files.is_empty() {
        return Ok(found);
    }
    let cwd = std::env::current_dir().map_err(AppError::CurrentDir)?;
    for file in files {
        // `ssh://` and `container://` names (design §10.1).
        let remote = match file.to_str().map(RemoteName::parse) {
            Some(Ok(name)) => name,
            Some(Err(source)) => {
                return Err(AppError::RemoteName {
                    name: crate::core::text::make_visible(&file.to_string_lossy()).into_owned(),
                    source,
                });
            }
            None => None,
        };
        match remote {
            Some(RemoteName {
                env,
                path: RemotePath::Absolute(path),
            }) => found.locations.push(Location::new(env, path)),
            // The home or default directory is known once the environment has connected.
            Some(name) => found.deferred.push(name.to_string()),
            None => {
                let absolute = normalize(&cwd.join(file)).await;
                found
                    .locations
                    .push(Location::local(EnvPath::from_local(&absolute)?));
            }
        }
    }
    Ok(found)
}

/// The files named on the command line.
#[derive(Debug, Default)]
struct CommandLineFiles {
    /// Those whose locations are known.
    locations: Vec<Location>,
    /// Remote names that need their environment's home or default directory, opened with ex
    /// commands that wait for it to connect.
    deferred: Vec<String>,
}

impl CommandLineFiles {
    /// The ex commands that open the deferred names: the first is edited if no other file
    /// is, the rest are added to the buffer list, as Vim does with the files of its command
    /// line.
    fn deferred_commands(&self) -> Vec<String> {
        self.deferred
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let command = if i == 0 && self.locations.is_empty() {
                    "edit"
                } else {
                    "badd"
                };
                format!("{command} {}", crate::core::editor::fnameescape(name))
            })
            .collect()
    }
}

/// Handles the signals that stop vied, and SIGINT. While a program has the terminal
/// (`handed_over`), SIGQUIT is ignored: `CTRL-\\` typed for that program reaches vied too, as
/// Vim ignores it then. Otherwise it stops vied like SIGTERM.
fn spawn_signals(
    tx: mpsc::Sender<ShutdownReason>,
    interrupt: Arc<AtomicBool>,
    handed_over: Arc<AtomicBool>,
    registry: RecoveryRegistry,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    use tokio::signal::unix::{SignalKind, signal};
    tokio::spawn(async move {
        let (Ok(mut term), Ok(mut hup), Ok(mut int), Ok(mut quit)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
            signal(SignalKind::interrupt()),
            signal(SignalKind::quit()),
        ) else {
            tracing::warn!("could not install signal handlers");
            return;
        };
        loop {
            let reason = tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                Some(()) = term.recv() => ShutdownReason::Terminate,
                Some(()) = hup.recv() => ShutdownReason::Hangup,
                Some(()) = int.recv() => {
                    // In raw mode CTRL-C is a key; an external SIGINT interrupts like it.
                    interrupt.store(true, Ordering::SeqCst);
                    continue;
                }
                Some(()) = quit.recv() => {
                    if handed_over.load(Ordering::SeqCst) {
                        continue;
                    }
                    ShutdownReason::Terminate
                }
            };
            // Final snapshots first, independently of the event loop, which may be busy; the
            // terminal may already be gone (SIGHUP), which does not matter here.
            let registry = registry.clone();
            match tokio::task::spawn_blocking(move || registry.write_final_snapshots()).await {
                Ok(outcome) => tracing::info!(?reason, ?outcome, "wrote final recovery snapshots"),
                Err(error) => tracing::warn!(%error, "could not write final recovery snapshots"),
            }
            if tx.send(reason).await.is_err() {
                break;
            }
        }
    })
}

async fn stop_task(name: &str, handle: JoinHandle<()>) {
    match tokio::time::timeout(TASK_SHUTDOWN, handle).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(task = name, %error, "task ended abnormally"),
        Err(_) => tracing::warn!(task = name, "task did not stop in time"),
    }
}

/// Runs vied: the binary's whole job after parsing arguments.
///
/// The terminal is restored on every path out of this function, and by the panic hooks if it
/// panics.
///
/// # Errors
///
/// Returns an error if vied cannot start: its directories, logging, or the terminal cannot be
/// set up, a file name is invalid, or the `+{command}` arguments are more than ten or not
/// valid UTF-8.
pub async fn run(args: Args) -> Result<ExitCode, crate::Error> {
    let commands = args.commands().map_err(AppError::from)?;
    args.check_diff().map_err(AppError::from)?;
    let arrangement = args.arrangement();
    let env = ProcessEnv;
    let dirs = paths::resolve(&env).map_err(AppError::from)?;
    // The state directory holds logs and crash reports, which can quote file names and text.
    paths::ensure_private_dir(&dirs.state)
        .await
        .map_err(AppError::from)?;
    paths::ensure_private_dir(&dirs.log_dir())
        .await
        .map_err(AppError::from)?;
    let (level, source, level_warning) =
        logging::initial_level(args.log_level, env.var_os("VIED_LOG").as_deref());
    let logging = logging::init(&dirs.log_dir(), level)
        .await
        .map_err(AppError::from)?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "vied starting");
    let recovery = RecoveryRegistry::new();
    crash::install(dirs.crash_dir(), logging.recent(), recovery.clone());
    if args.recover && args.paths().next().is_none() {
        print_recovery_list(&dirs).await;
        return Ok(ExitCode::SUCCESS);
    }

    let registry = EnvRegistry::new(EnvHandle::new(Arc::new(LocalEnv::new())));
    let (config, config_errors) = if args.clean {
        (Config::default(), Vec::new())
    } else {
        match EnvPath::from_local(&dirs.config_file()) {
            Ok(path) => config::load(registry.local(), &path).await,
            Err(error) => (
                Config::default(),
                vec![config::ConfigError::Read {
                    file: dirs.config_file().display().to_string(),
                    message: error.to_string(),
                }],
            ),
        }
    };
    if source == LevelSource::Default
        && let Some(level) = config.log_level
    {
        logging.set_level(level);
    }
    let mut config = config;
    set_shell_default(&mut config, &env);
    let mut startup_errors: Vec<String> = Vec::new();
    for error in &config_errors {
        tracing::warn!(%error, "configuration error");
        startup_errors.push(error.to_string());
    }
    if let Some(warning) = level_warning {
        tracing::warn!("{warning}");
        startup_errors.push(warning);
    }
    let paths: Vec<&Path> = args.paths().collect();
    let files = file_locations(&paths).await?;
    let mut commands = commands;
    // The remote names that wait for a connection come before the `+{command}` arguments.
    commands.splice(0..0, files.deferred_commands());
    let locations = files.locations;
    let remote = remote_setup(&dirs, &env, &config.remote).await;
    let test_hooks = cfg!(feature = "test-util")
        && env
            .var_os("VIED_TEST_HOOKS")
            .is_some_and(|value| value == "1");

    let mut terminal = match ui::terminal::enter() {
        Ok(terminal) => terminal,
        Err(error) => {
            let _ = ui::terminal::leave();
            return Err(AppError::Terminal(error).into());
        }
    };
    let size = terminal
        .size()
        .unwrap_or(ratatui::layout::Size::new(80, 24));
    let editor_config = EditorConfig {
        options: config.options,
        leader: config.leader,
        test_hooks,
        width: size.width,
        height: size.height,
        clipboard: clipboard_access(&env),
        interrupt: None,
        cwd: std::env::current_dir()
            .ok()
            .and_then(|dir| EnvPath::from_local(&dir).ok()),
        home: env
            .var_os("HOME")
            .and_then(|home| EnvPath::new(home.into_encoded_bytes()).ok()),
        read_only: args.read_only,
        binary: args.binary,
        recover: args.recover,
        config_file: EnvPath::from_local(&dirs.config_file()).ok(),
        search_cache_limit: usize::try_from(config.search_cache_limit).unwrap_or(usize::MAX),
        search_lookahead: usize::try_from(config.search_lookahead).unwrap_or(usize::MAX),
        start_time: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        mappings: config.mappings,
        shell_output_limit: usize::try_from(config.shell_output_limit).unwrap_or(usize::MAX),
        presentation: config.presentation,
        quickfix: config.quickfix,
        lsp: config.lsp,
        git: crate::core::git::GitSettings {
            index_limit: config.max_file_size,
            ..config.git
        },
        color_depth: color_depth(&env),
        remote_poll: config.remote.poll_interval,
    };
    let skip = skip_list(config.skip.as_deref(), &env).await;
    let service_config = files::ServiceConfig {
        max_file_size: config.max_file_size,
        write: files::WriteConfig {
            hash_limit: config.hash_limit,
            backup_dir: private_dir(&dirs.backup_dir()).await,
            runtime_backup_dir: match dirs.runtime_backup_dir() {
                Some(dir) => private_dir(&dir).await,
                None => None,
            },
        },
        skip,
        // Where the state file keeps approved project configurations; none with `--clean`.
        trust_dir: (!args.clean)
            .then(|| EnvPath::from_local(&dirs.state.join("trust")).ok())
            .flatten(),
    };
    let persist_config = PersistConfig {
        recovery_dir: private_path(&dirs.recovery_dir()).await,
        runtime_recovery_dir: match dirs.runtime_recovery_dir() {
            Some(dir) => private_path(&dir).await,
            None => None,
        },
        sync_after: Duration::from_millis(config.journal_sync_ms),
        max_read: config.max_file_size.saturating_mul(4),
        ..PersistConfig::default()
    };
    // `--clean` neither reads nor writes the state of other sessions, as Vim's `-i NONE`.
    let state = (!args.clean).then(|| StateStore::new(&dirs.state));
    let services = Services {
        envs: registry,
        remote,
        files: service_config,
        persist: persist_config,
        recovery,
        state,
        path: env
            .var_os("PATH")
            .map(|p| crate::lsp::path_dirs(p.as_encoded_bytes()))
            .unwrap_or_default(),
    };
    let startup = Startup {
        locations,
        commands,
        arrangement,
        diff: args.diff,
    };
    let status = run_editor(
        &mut terminal,
        editor_config,
        startup,
        &startup_errors,
        services,
    )
    .await;
    if let Err(error) = ui::terminal::leave() {
        // After SIGHUP the terminal is gone (EIO, ENOTTY); shutting down continues regardless.
        tracing::debug!(%error, "could not restore the terminal");
    }
    tracing::info!(status = status.0, "vied exiting");
    drop(logging);
    Ok(ExitCode::from(status.0))
}

/// 'shell' starts as `$SHELL`, unless the configuration sets it (design §7.6); without
/// `$SHELL` it stays `/bin/sh`.
fn set_shell_default(config: &mut Config, env: &impl EnvLookup) {
    use crate::core::options::{OptionId, OptionValue};
    if config
        .editor_options
        .iter()
        .any(|(id, _)| *id == OptionId::Shell)
    {
        return;
    }
    if let Some(shell) = env
        .var_os("SHELL")
        .and_then(|shell| shell.into_string().ok())
        .filter(|shell| !shell.is_empty())
    {
        let _ = config
            .options
            .set_global(OptionId::Shell, OptionValue::String(shell));
    }
}

/// Creates a private directory for the file service, or logs why it cannot.
async fn private_dir(dir: &Path) -> Option<EnvPath> {
    EnvPath::from_local(&private_path(dir).await?).ok()
}

/// Creates a private directory, or logs why it cannot.
async fn private_path(dir: &Path) -> Option<PathBuf> {
    match paths::ensure_private_dir(dir).await {
        Ok(()) => Some(dir.to_path_buf()),
        Err(error) => {
            tracing::warn!(dir = %dir.display(), %error, "could not create a directory");
            None
        }
    }
}

/// The persistence skip list: the configured patterns or the default list, with `$TMPDIR`
/// standing for the temporary directory as given and in its canonical form (G26).
async fn skip_list(patterns: Option<&[String]>, env: &impl EnvLookup) -> SkipList {
    let tmpdir = env.var_os("TMPDIR").filter(|dir| !dir.is_empty());
    let canonical = match &tmpdir {
        Some(dir) => tokio::fs::canonicalize(dir).await.ok(),
        None => None,
    };
    let tmpdirs: Vec<&[u8]> = tmpdir
        .iter()
        .map(|dir| dir.as_encoded_bytes())
        .chain(
            canonical
                .iter()
                .map(|dir| dir.as_os_str().as_encoded_bytes()),
        )
        .collect();
    match patterns {
        Some(patterns) => SkipList::new(patterns, &tmpdirs),
        None => SkipList::defaults(&tmpdirs),
    }
}

/// Prints the recovery data found, for `vied -r` (`:help -r`).
async fn print_recovery_list(dirs: &paths::Dirs) {
    use std::io::Write as _;
    let roots: Vec<PathBuf> = std::iter::once(dirs.recovery_dir())
        .chain(dirs.runtime_recovery_dir())
        .collect();
    let listed = tokio::task::spawn_blocking(move || {
        roots
            .into_iter()
            .map(|root| {
                let found = persist::store::list(&root).map_err(|e| e.to_string());
                (root, found)
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    let report = recovery_report(&listed, std::time::SystemTime::now());
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(report.as_bytes());
    let _ = stdout.flush();
}

/// The list `vied -r` prints. Paths and host names come from files and are shown with control
/// characters made visible.
fn recovery_report(
    listed: &[(
        PathBuf,
        Result<Vec<persist::store::RecoveryListing>, String>,
    )],
    now: std::time::SystemTime,
) -> String {
    use crate::core::text::make_visible;
    use std::fmt::Write as _;
    let mut out = String::new();
    let mut any = false;
    for (root, found) in listed {
        let root_name = make_visible(&root.to_string_lossy()).into_owned();
        let found = match found {
            Ok(found) => found,
            Err(error) => {
                let _ = writeln!(out, "Could not read {root_name}: {}", make_visible(error));
                continue;
            }
        };
        for listing in found {
            if !any {
                out.push_str("Recovery data found:\n");
                any = true;
            }
            let age = listing
                .modified
                .and_then(|at| now.duration_since(at).ok())
                .map_or_else(|| "at an unknown time".to_string(), describe_age);
            match &listing.header {
                Ok(header) => {
                    let name = header.location().map_or_else(
                        || "(an unknown file)".to_string(),
                        |location| {
                            make_visible(&String::from_utf8_lossy(location.path.as_bytes()))
                                .into_owned()
                        },
                    );
                    let _ = writeln!(out, "  {name}");
                    let _ = writeln!(
                        out,
                        "      made by process {} on host {}, {age}{}",
                        header.pid,
                        make_visible(&header.host),
                        if listing.in_use { ", in use" } else { "" }
                    );
                }
                Err(error) => {
                    let dir = make_visible(&listing.dir.to_string_lossy()).into_owned();
                    let _ = writeln!(out, "  {dir}");
                    let _ = writeln!(out, "      damaged ({}), {age}", make_visible(error));
                }
            }
        }
    }
    if !any {
        out.push_str("No recovery data found.\n");
    } else {
        out.push_str("Run `vied -r FILE` to recover a file.\n");
    }
    out
}

fn describe_age(age: Duration) -> String {
    let secs = age.as_secs();
    match secs {
        0..60 => "less than a minute ago".to_string(),
        60..3600 => format!("{} minutes ago", secs / 60),
        3600..86_400 => format!("{} hours ago", secs / 3600),
        _ => format!("{} days ago", secs / 86_400),
    }
}

/// How the clipboard is reached: inside an SSH session the system clipboard belongs to the
/// remote machine, so text goes through the terminal with OSC 52 (design §6.5).
fn clipboard_access(env: &impl EnvLookup) -> ClipboardAccess {
    if env.var_os("SSH_TTY").is_some_and(|v| !v.is_empty()) {
        ClipboardAccess::WriteOnly
    } else {
        ClipboardAccess::ReadWrite
    }
}

/// The terminal's color depth (design §8.4): true color when `COLORTERM` says so, else 256
/// or 16 colors by `TERM`.
fn color_depth(env: &impl EnvLookup) -> crate::core::theme::ColorDepth {
    let colorterm = env.var_os("COLORTERM");
    let term = env.var_os("TERM");
    crate::core::theme::ColorDepth::detect(
        colorterm.as_ref().and_then(|v| v.to_str()),
        term.as_ref().and_then(|v| v.to_str()),
    )
}

/// The services the editor starts with.
struct Services {
    envs: EnvRegistry,
    /// How remote environments are reached, if a private directory for their sockets could
    /// be made.
    remote: Option<RemoteSetup>,
    files: files::ServiceConfig,
    persist: PersistConfig,
    recovery: RecoveryRegistry,
    /// The state file, unless `--clean` was given.
    state: Option<StateStore>,
    /// The `PATH` directories, where language servers are looked for.
    path: Vec<EnvPath>,
}

/// What the editor shows first: the files of the command line, how to arrange them, and the
/// `+{command}` arguments.
struct Startup {
    locations: Vec<Location>,
    commands: Vec<String>,
    arrangement: Option<(crate::core::editor::Arrangement, Option<usize>)>,
    /// Start in diff mode (`-d`).
    diff: bool,
}

async fn run_editor(
    terminal: &mut ratatui::DefaultTerminal,
    mut config: EditorConfig,
    startup: Startup,
    startup_errors: &[String],
    services: Services,
) -> ExitStatus {
    let Startup {
        locations,
        commands,
        arrangement,
        diff,
    } = startup;
    let Services {
        envs: registry,
        remote,
        files: service_config,
        persist: persist_config,
        recovery,
        state,
        path,
    } = services;
    let cancel = CancellationToken::new();
    let interrupt = Arc::new(AtomicBool::new(false));
    let (input_tx, input_rx) = mpsc::channel(INPUT_QUEUE);
    let (service_tx, service_rx) = mpsc::channel(SERVICE_QUEUE);
    let (signal_tx, signal_rx) = mpsc::channel(4);
    let (file_tx, file_rx) = mpsc::channel::<FileRequest>(FILE_QUEUE);
    config.interrupt = Some(Arc::clone(&interrupt));
    let clipboard_service = if config.clipboard == ClipboardAccess::ReadWrite {
        match clipboard::spawn(Box::new(SystemClipboard::default()), service_tx.clone()) {
            Ok(service) => Some(service),
            Err(error) => {
                tracing::warn!(%error, "could not start the clipboard service");
                config.clipboard = ClipboardAccess::WriteOnly;
                None
            }
        }
    } else {
        None
    };

    let persist = match persist::spawn(persist_config, recovery.clone(), service_tx.clone()) {
        Ok(persist) => Some(persist),
        Err(error) => {
            tracing::warn!(%error, "could not start the journal writer");
            None
        }
    };

    let mut editor = Editor::new(config, Arc::new(clock::SystemClock::new()));
    editor.report_errors(startup_errors);
    if persist.is_none() {
        editor.report_errors(&[
            "vied: crash recovery is off: the journal writer could not be started".to_string(),
        ]);
    }
    let mut startup = editor.open(locations);
    if let Some((arrangement, count)) = arrangement {
        startup.extend(editor.arrange(arrangement, count));
    }
    if diff {
        startup.extend(editor.diff_windows_of_tab());
    }
    startup.extend(editor.run_startup_commands(commands));

    // Remote environments: the askpass server, the registry's factory, and the service.
    let RemoteStarted {
        registry,
        service: remote_service,
        tasks: remote_tasks,
    } = start_remote(remote, registry, &service_tx, &cancel);

    let state_load = state
        .clone()
        .map(|store| spawn_state_load(store, service_tx.clone(), cancel.child_token()));
    if state.is_none() {
        // No state file (`--clean`): no trust decisions are kept, and vied asks again.
        let _ = service_tx.try_send(ServiceMessage::StateLoaded {
            state: Box::default(),
            notice: None,
        });
    }
    let (lsp_service, lsp_task) = crate::lsp::LspService::start(
        Arc::new(registry.clone()),
        service_tx.clone(),
        path,
        cancel.child_token(),
    );
    let (search_worker, search_task) = search::SearchWorker::spawn(service_tx.clone());
    let (syntax_worker, syntax_task) = syntax::SyntaxWorker::spawn(service_tx.clone());
    let (diff_worker, diff_task) = diff::DiffWorker::spawn(service_tx.clone());
    let (git_service, git_task) = crate::git::GitService::start(
        Arc::new(registry.clone()),
        service_tx.clone(),
        crate::git::GitConfig::default(),
        cancel.child_token(),
    );
    let jobs = jobs::JobRunner::new(registry.clone(), service_tx.clone());
    let background_jobs = jobs::BackgroundJobs::new(registry.clone(), service_tx.clone());
    let picker_service = match picker::spawn(
        Arc::new(registry.clone()),
        tokio::runtime::Handle::current(),
        service_tx.clone(),
        picker::PickerOptions::default(),
    ) {
        Ok(service) => Some(service),
        Err(error) => {
            tracing::warn!(%error, "could not start the picker service");
            None
        }
    };
    let file_service = tokio::spawn(files::run_service(
        file_rx,
        service_tx,
        Arc::new(registry.clone()),
        service_config,
        cancel.child_token(),
    ));
    let handed_over = Arc::new(AtomicBool::new(false));
    let mut screen = jobs::TerminalScreen::new(
        terminal,
        input_tx,
        Arc::clone(&interrupt),
        registry,
        Arc::clone(&handed_over),
    );
    let signals = spawn_signals(
        signal_tx,
        interrupt,
        handed_over,
        recovery.clone(),
        cancel.child_token(),
    );

    let (clipboard_tx, clipboard_thread) = clipboard_service.unzip();
    let (persist_tx, persist_done) = persist.unzip();
    let mut dispatcher = Dispatcher::new(file_tx)
        .with_search(search_worker)
        .with_syntax(syntax_worker)
        .with_diff(diff_worker)
        .with_git(git_service)
        .with_jobs(jobs)
        .with_background_jobs(background_jobs)
        .with_lsp(lsp_service);
    if let Some(store) = state.clone() {
        dispatcher = dispatcher.with_state(store);
    }
    if let Some(service) = remote_service {
        dispatcher = dispatcher.with_remote(service);
    }
    if let Some(sender) = clipboard_tx {
        dispatcher = dispatcher.with_clipboard(sender);
    }
    let (picker_tx, picker_thread) = picker_service.unzip();
    if let Some(sender) = picker_tx {
        dispatcher = dispatcher.with_picker(sender);
    }
    if let Some(sender) = persist_tx {
        dispatcher = dispatcher.with_persist(sender, recovery.clone());
    }
    let channels = LoopChannels {
        input: input_rx,
        services: service_rx,
        signals: signal_rx,
    };
    let status =
        event_loop::run(&mut editor, &mut screen, &mut dispatcher, channels, startup).await;

    cancel.cancel();
    if let Some(store) = state {
        if tokio::time::timeout(STATE_SHUTDOWN, dispatcher.finish_state_writes())
            .await
            .is_err()
        {
            tracing::warn!("the state file's earlier writes did not finish in time");
        }
        save_state(store, &editor).await;
    }
    // A clean exit removes this session's recovery data; any other keeps it for recovery.
    dispatcher.stop_persist(status == ExitStatus::SUCCESS);
    // The jobs kill their processes and wait for them; their answers go nowhere now.
    let job_tasks = dispatcher.stop_jobs();
    // Closing the request channel ends the clipboard thread, which is not waited for: a
    // clipboard call can block on a display server, and the process exits anyway.
    drop(dispatcher);
    if let Some(done) = persist_done
        && tokio::time::timeout(PERSIST_SHUTDOWN, done).await.is_err()
    {
        tracing::warn!("the journal writer did not finish in time");
    }
    if status != ExitStatus::SUCCESS {
        // Also when the loop ended (the terminal went away) before the signal task saw the
        // signal; snapshots it already wrote are not written again.
        let outcome = tokio::task::spawn_blocking(move || recovery.write_final_snapshots()).await;
        tracing::info!(?outcome, "final recovery snapshots after an unclean exit");
    }
    drop(clipboard_thread);
    // Closing its request channel ended the picker thread's loop; it stops what it started.
    if let Some(thread) = picker_thread {
        let join = tokio::task::spawn_blocking(move || thread.join());
        if tokio::time::timeout(TASK_SHUTDOWN, join).await.is_err() {
            tracing::warn!("the picker service did not stop in time");
        }
    }
    screen.stop().await;
    if tokio::time::timeout(TASK_SHUTDOWN, futures::future::join_all(job_tasks))
        .await
        .is_err()
    {
        tracing::warn!("the jobs did not stop in time");
    }
    // The LSP service stops its servers (`shutdown`, `exit`, then a kill) once cancelled.
    if tokio::time::timeout(LSP_SHUTDOWN, lsp_task).await.is_err() {
        tracing::warn!("the language servers did not stop in time");
    }
    stop_task("file service", file_service).await;
    stop_task("signals", signals).await;
    // Dropping the dispatcher dropped the worker's slot, which ends it.
    stop_task("search worker", search_task).await;
    stop_task("syntax worker", syntax_task).await;
    stop_task("diff worker", diff_task).await;
    stop_task("git service", git_task).await;
    for (name, task) in remote_tasks {
        // The remote service closes the connections first, within its own time limit.
        if tokio::time::timeout(REMOTE_SHUTDOWN, task).await.is_err() {
            tracing::warn!("the {name} did not stop in time");
        }
    }
    if let Some(task) = state_load {
        stop_task("state load", task).await;
    }
    status
}

/// How long the remote service may take to close its connections when vied exits.
const REMOTE_SHUTDOWN: Duration = Duration::from_secs(8);

/// What the remote service needs, prepared before the terminal is taken.
struct RemoteSetup {
    settings: remote::RemoteSettings,
    /// The askpass server's socket.
    socket: PathBuf,
}

/// Finds a private directory for SSH control sockets and the askpass socket, short enough for
/// the systems' socket-path limits: the runtime directory, the state directory's `run`, or
/// else a directory of the user's own in the temporary directory.
async fn remote_setup(
    dirs: &paths::Dirs,
    env: &impl EnvLookup,
    config: &config::RemoteConfig,
) -> Option<RemoteSetup> {
    let uid = rustix::process::geteuid().as_raw();
    let tmp = env
        .var_os("TMPDIR")
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    let candidates = dirs
        .runtime
        .iter()
        .cloned()
        .chain([dirs.state.join("run"), tmp.join(format!("vied-{uid}"))]);
    let socket_name = format!("askpass-{}.sock", std::process::id());
    for dir in candidates {
        let control = dir.join("ssh");
        // The longest control socket: `c-` and 16 hex digits.
        let fits = control.as_os_str().len() + 19 <= crate::env::MAX_CONTROL_PATH
            && dir.join(&socket_name).as_os_str().len() <= askpass::MAX_SOCKET_PATH;
        if !fits
            || paths::ensure_private_dir(&dir).await.is_err()
            || paths::ensure_private_dir(&control).await.is_err()
        {
            continue;
        }
        let ssh = crate::env::SshOptions::new(control);
        let settings = remote::RemoteSettings {
            ssh,
            container: crate::env::ContainerOptions {
                engine: PathBuf::from(&config.engine),
                ..crate::env::ContainerOptions::default()
            },
            devcontainer: PathBuf::from(&config.devcontainer),
            idle_disconnect: config.idle_disconnect,
            ssh_config: env
                .var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".ssh").join("config")),
        };
        return Some(RemoteSetup {
            settings,
            socket: dir.join(socket_name),
        });
    }
    tracing::warn!("no private directory for remote connections; they cannot be used");
    None
}

/// What starting remote environments gives the event loop.
struct RemoteStarted {
    /// The registry, with the factory of remote environments if they can be used.
    registry: EnvRegistry,
    service: Option<remote::RemoteService>,
    /// The tasks to wait for at exit.
    tasks: Vec<(&'static str, JoinHandle<()>)>,
}

/// Starts the askpass server and the remote service, and gives the registry its factory.
fn start_remote(
    setup: Option<RemoteSetup>,
    registry: EnvRegistry,
    service_tx: &mpsc::Sender<ServiceMessage>,
    cancel: &CancellationToken,
) -> RemoteStarted {
    let Some(RemoteSetup {
        mut settings,
        socket,
    }) = setup
    else {
        return RemoteStarted {
            registry,
            service: None,
            tasks: Vec::new(),
        };
    };
    let mut tasks = Vec::new();
    // `ssh` runs vied itself as its askpass helper.
    let askpass = match std::env::current_exe() {
        Ok(program) => match askpass::AskpassServer::start(
            socket,
            program,
            service_tx.clone(),
            cancel.child_token(),
        ) {
            Ok((server, task)) => {
                tasks.push(("askpass server", task));
                Some(server)
            }
            Err(error) => {
                tracing::warn!(%error, "could not start the askpass server");
                None
            }
        },
        Err(error) => {
            tracing::warn!(%error, "vied's own program is not known; no askpass helper");
            None
        }
    };
    if let Some(server) = &askpass {
        settings.ssh.askpass = Some(Arc::new(server.clone()));
    }
    let statuses = mpsc::unbounded_channel();
    let registry = registry.with_factory(remote::factory(&settings, statuses.0.clone()));
    let (service, task) = remote::start(
        settings,
        registry.clone(),
        askpass,
        statuses,
        service_tx.clone(),
        cancel.child_token(),
    );
    tasks.insert(0, ("remote service", task));
    RemoteStarted {
        registry,
        service: Some(service),
        tasks,
    }
}

/// Reads the state of earlier sessions in the background, so that it never delays the first
/// frame, and hands it to the editor (plan M2.11).
fn spawn_state_load(
    store: StateStore,
    services: mpsc::Sender<ServiceMessage>,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        // The editor keeps at most 'history' entries of what it is given.
        let read = tokio::task::spawn_blocking(move || store.load(usize::MAX));
        let loaded = tokio::select! {
            () = cancel.cancelled() => return,
            loaded = read => loaded,
        };
        // The editor is told even when there is nothing to load (the first run, an empty or
        // unreadable file): trust decisions are known only then, and language servers and
        // the project's configuration wait for them.
        let message = match loaded {
            Ok(loaded) => {
                if let Some(notice) = &loaded.notice {
                    tracing::warn!(error = %notice, "the state file was not used as it was");
                }
                ServiceMessage::StateLoaded {
                    state: Box::new(loaded.state),
                    notice: loaded.notice.map(|notice| format!("vied: {notice}")),
                }
            }
            Err(error) => {
                tracing::warn!(%error, "reading the state file failed");
                ServiceMessage::StateLoaded {
                    state: Box::default(),
                    notice: None,
                }
            }
        };
        tokio::select! {
            () = cancel.cancelled() => {}
            _ = services.send(message) => {}
        }
    })
}

/// Merges this session's state into the state file at exit, waiting a bounded time.
async fn save_state(store: StateStore, editor: &Editor) {
    let state = editor.saved_state();
    let limit = editor.history_limit();
    let write = tokio::task::spawn_blocking(move || store.save(&state, limit));
    match tokio::time::timeout(STATE_SHUTDOWN, write).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(error))) => tracing::warn!(%error, "the state file was not written"),
        Ok(Err(error)) => tracing::warn!(%error, "writing the state file failed"),
        Err(_) => tracing::warn!("the state file was not written in time"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The state the loader reports, after it has finished.
    async fn loaded_state(
        dir: &std::path::Path,
    ) -> Option<(crate::core::state::SavedState, Option<String>)> {
        let (tx, mut rx) = mpsc::channel(4);
        let task = spawn_state_load(StateStore::new(dir), tx, CancellationToken::new());
        task.await.ok()?;
        match rx.try_recv() {
            Ok(ServiceMessage::StateLoaded { state, notice }) => Some((*state, notice)),
            _ => None,
        }
    }

    #[tokio::test]
    async fn the_editor_is_told_the_state_loaded_on_the_first_run_and_with_an_empty_file()
    -> Result<(), Box<dyn std::error::Error>> {
        // Trust decisions are known only once the state has loaded; without the message no
        // language server could ever start (review M5 C-1).
        let tmp = tempfile::tempdir()?;
        let (state, notice) = loaded_state(tmp.path())
            .await
            .ok_or("no state was reported")?;
        assert!(state.is_empty() && notice.is_none());
        let store = StateStore::new(tmp.path());
        store.save(&crate::core::state::SavedState::default(), 100)?;
        assert!(store.path().exists());
        let (state, notice) = loaded_state(tmp.path())
            .await
            .ok_or("no state was reported")?;
        assert!(state.is_empty(), "{state:?}");
        assert!(notice.is_none(), "{notice:?}");
        Ok(())
    }

    #[test]
    fn the_recovery_list_names_files_and_owners_visibly() -> Result<(), Box<dyn std::error::Error>>
    {
        use crate::core::text::Text;
        use crate::persist::format::SnapshotInfo;
        use crate::persist::store;
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("data");
        let info = SnapshotInfo {
            location: Location::local(EnvPath::new("/home/a/notes\u{1b}[2J.txt")?),
            fingerprint: None,
            pid: 7,
            host: "box\u{7}".to_string(),
        };
        let _lock = store::lock(&dir)?;
        let snapshot = store::write_snapshot(&dir, store::SNAPSHOT_TMP, &info, 1, &Text::new())?;
        store::commit_snapshot(&dir, &snapshot)?;
        let listed = store::list(tmp.path())?;
        let modified = listed.first().and_then(|l| l.modified).ok_or("a listing")?;
        let report = recovery_report(
            &[(tmp.path().to_path_buf(), Ok(listed))],
            modified + Duration::from_secs(300),
        );
        assert_eq!(
            report,
            "Recovery data found:\n  /home/a/notes^[[2J.txt\n      made by process 7 on host \
             box^G, 5 minutes ago, in use\nRun `vied -r FILE` to recover a file.\n"
        );
        let none = recovery_report(&[(tmp.path().join("x"), Ok(Vec::new()))], modified);
        assert_eq!(none, "No recovery data found.\n");
        Ok(())
    }

    #[test]
    fn shell_starts_as_dollar_shell_unless_the_configuration_sets_it() {
        use crate::core::options::{OptionContext, OptionId, OptionValue};
        let shell = |config: &Config| {
            config
                .options
                .get(OptionId::Shell, OptionContext::default())
        };
        let with_shell =
            |name: &str| (name == "SHELL").then(|| std::ffi::OsString::from("/usr/bin/fish"));
        let mut config = Config::default();
        set_shell_default(&mut config, &with_shell);
        assert_eq!(shell(&config), OptionValue::String("/usr/bin/fish".into()));

        let mut config = Config::default();
        set_shell_default(&mut config, &|_: &str| None);
        assert_eq!(shell(&config), OptionValue::String("/bin/sh".into()));

        let (mut config, errors) = config::parse("[editor]\nshell = \"/bin/zsh\"\n", "c");
        assert!(errors.is_empty(), "{errors:?}");
        set_shell_default(&mut config, &with_shell);
        assert_eq!(shell(&config), OptionValue::String("/bin/zsh".into()));
    }

    #[tokio::test]
    async fn file_names_are_simplified_like_vim() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        std::fs::create_dir_all(root.join("a/b"))?;
        assert_eq!(normalize(&root.join("a/./b/../c")).await, root.join("a/c"));
        assert_eq!(normalize(Path::new("/../x")).await, PathBuf::from("/x"));
        // A directory that does not exist keeps its `..`, as in Vim.
        assert_eq!(
            normalize(&root.join("missing/../c")).await,
            root.join("missing/../c")
        );
        Ok(())
    }

    #[tokio::test]
    async fn dot_dot_after_a_symbolic_link_names_the_same_file_as_the_system() -> std::io::Result<()>
    {
        // Finding M0-1.4: `link/..` was removed lexically, naming `<root>/f` instead of the file
        // the system opens, `<root>/target/f`.
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        std::fs::create_dir_all(root.join("target/sub"))?;
        std::fs::write(root.join("target/f"), "target's file")?;
        std::fs::write(root.join("f"), "the wrong file")?;
        std::os::unix::fs::symlink(root.join("target/sub"), root.join("link"))?;

        let given = root.join("link/../f");
        let simplified = normalize(&given).await;
        assert_eq!(simplified, given, "the pair across the link is kept");
        assert_eq!(std::fs::read_to_string(&simplified)?, "target's file");
        Ok(())
    }
}
