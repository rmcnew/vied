//! The Git service (design §12, D18, plan M6.3 and M6.4): runs the `git` program in the
//! environment of the files it is about, and watches repositories' index and `HEAD`.
//!
//! The core asks for `git` only in trusted projects (plan A12); [`GitCommand::Discover`]
//! looks for `.git` through the environment and runs nothing. Every `git` runs without a
//! shell, from the repository's root, with `GIT_OPTIONAL_LOCKS=0` (so that `git status` never
//! writes the index, which would wake the watch again) and `GIT_TERMINAL_PROMPT=0`. Its output
//! is read up to a limit (design G28), and it is killed if it does not finish in time.

use std::collections::HashMap;
use std::ffi::OsString;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::core::event::ServiceMessage;
use crate::core::git::{GitCommand, GitError, GitEvent, Repository, parse_blame, parse_status};
use crate::core::location::{EnvId, EnvPath};
use crate::core::text::Text;
use crate::env::{CommandSpec, EnvErrorKind, EnvHandle, EnvResolver, StdioSpec};

/// How many commands wait for the service.
const COMMAND_QUEUE: usize = 256;

/// How many `git` processes run at once.
const MAX_RUNNING: usize = 4;

/// The most output `git status` and `git rev-parse` may give: 64 MiB.
const STATUS_LIMIT: u64 = 64 * 1024 * 1024;

/// The most output `git blame` of one line may give.
const BLAME_LIMIT: u64 = 1024 * 1024;

/// The most of a failing `git`'s standard error kept for its message.
const ERROR_LIMIT: u64 = 4096;

/// How `git` is run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitConfig {
    /// The program, looked up in `PATH`.
    pub program: OsString,
    /// Variables added to its environment, after vied's own (tests isolate `git` from the
    /// user's configuration with them).
    pub env: Vec<(OsString, OsString)>,
    /// How long one `git` may run.
    pub timeout: Duration,
}

impl Default for GitConfig {
    fn default() -> Self {
        Self {
            program: OsString::from("git"),
            env: Vec::new(),
            timeout: Duration::from_secs(10),
        }
    }
}

/// The event loop's side of the service.
#[derive(Debug, Clone)]
pub struct GitService {
    commands: mpsc::Sender<GitCommand>,
}

impl GitService {
    /// Starts the service, which sends its answers to `services`; it stops when `cancel`
    /// fires or every [`GitService`] is dropped.
    #[must_use]
    pub fn start(
        envs: Arc<dyn EnvResolver>,
        services: mpsc::Sender<ServiceMessage>,
        config: GitConfig,
        cancel: CancellationToken,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        let (commands, receiver) = mpsc::channel(COMMAND_QUEUE);
        let handle = tokio::spawn(run(envs, services, Arc::new(config), receiver, cancel));
        (Self { commands }, handle)
    }

    /// Hands `command` to the service without waiting.
    ///
    /// # Errors
    ///
    /// Returns the command if the service is busy or has stopped.
    pub fn send(&self, command: GitCommand) -> Result<(), Box<GitCommand>> {
        self.commands
            .try_send(command)
            .map_err(|e| Box::new(e.into_inner()))
    }
}

/// What a finished task asks of the service's loop.
enum Done {
    /// An answer for the core.
    Event(GitEvent),
    /// A repository was opened: watch it, then get its status.
    Opened {
        event: GitEvent,
        env: EnvId,
        root: EnvPath,
        git_dir: Option<EnvPath>,
    },
}

async fn run(
    envs: Arc<dyn EnvResolver>,
    services: mpsc::Sender<ServiceMessage>,
    config: Arc<GitConfig>,
    mut commands: mpsc::Receiver<GitCommand>,
    cancel: CancellationToken,
) {
    let running = Arc::new(Semaphore::new(MAX_RUNNING));
    let mut tasks: JoinSet<Option<Done>> = JoinSet::new();
    let mut watches: HashMap<(EnvId, EnvPath), Watch> = HashMap::new();
    let (changes_tx, mut changes) = mpsc::channel::<(EnvId, EnvPath)>(COMMAND_QUEUE);
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            command = commands.recv() => {
                let Some(command) = command else { break };
                if let GitCommand::Close { env, root } = &command {
                    watches.remove(&(*env, root.clone()));
                    continue;
                }
                let Some(env) = envs.resolve(command_env(&command)) else {
                    continue;
                };
                let config = Arc::clone(&config);
                let running = Arc::clone(&running);
                tasks.spawn(async move {
                    let _permit = running.acquire_owned().await.ok()?;
                    execute(&env, &config, command).await
                });
            }
            Some((env, root)) = changes.recv() => {
                // Changes from here on are sent again: the status the core now asks for may
                // be read before them.
                if let Some(watch) = watches.get(&(env, root.clone())) {
                    watch.pending.store(false, Ordering::Release);
                }
                if send(&services, GitEvent::Changed { env, root }).await.is_err() {
                    break;
                }
            }
            Some(done) = tasks.join_next(), if !tasks.is_empty() => {
                let event = match done {
                    Ok(Some(Done::Event(event))) => event,
                    Ok(Some(Done::Opened { event, env, root, git_dir })) => {
                        if send(&services, event).await.is_err() {
                            break;
                        }
                        let watched = git_dir.as_ref().is_some_and(|dir| {
                            watch(env, &root, dir, &changes_tx)
                                .map(|w| watches.insert((env, root.clone()), w))
                                .is_some()
                        });
                        if !watched
                            && send(&services, GitEvent::Unwatched { env, root: root.clone() })
                                .await
                                .is_err()
                        {
                            break;
                        }
                        // The status follows the opening.
                        if let Some(handle) = envs.resolve(env) {
                            let config = Arc::clone(&config);
                            let running = Arc::clone(&running);
                            tasks.spawn(async move {
                                let _permit = running.acquire_owned().await.ok()?;
                                let command = GitCommand::Status { env, root };
                                execute(&handle, &config, command).await
                            });
                        }
                        continue;
                    }
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(%error, "a git task failed");
                        continue;
                    }
                };
                if send(&services, event).await.is_err() {
                    break;
                }
            }
        }
    }
    tasks.shutdown().await;
}

async fn send(services: &mpsc::Sender<ServiceMessage>, event: GitEvent) -> Result<(), ()> {
    services
        .send(ServiceMessage::Git(Box::new(event)))
        .await
        .map_err(|_| ())
}

fn command_env(command: &GitCommand) -> EnvId {
    match command {
        GitCommand::Discover { env, .. }
        | GitCommand::Open { env, .. }
        | GitCommand::Status { env, .. }
        | GitCommand::IndexText { env, .. }
        | GitCommand::Blame { env, .. }
        | GitCommand::Close { env, .. } => *env,
    }
}

/// The watch of one repository.
struct Watch {
    /// Dropping it stops the watch.
    _watcher: RecommendedWatcher,
    /// Whether a change of the repository waits in the queue: a burst of changes (a rebase
    /// writes the index many times) is sent once, and the queue holds at most one change of
    /// each repository, so that none is lost while it has room for all of them.
    pending: Arc<AtomicBool>,
}

/// Watches the index and `HEAD` of a repository on the local machine: `git` replaces them by
/// renaming a lock file, so the Git directory itself is watched.
fn watch(
    env: EnvId,
    root: &EnvPath,
    git_dir: &EnvPath,
    changes: &mpsc::Sender<(EnvId, EnvPath)>,
) -> Option<Watch> {
    if env != EnvId::Local {
        return None;
    }
    let changes = changes.clone();
    let root = root.clone();
    let pending = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&pending);
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else { return };
        let touched = event.paths.iter().any(|path| {
            path.file_name()
                .is_some_and(|name| name == "index" || name == "HEAD")
        });
        if touched
            && !flag.swap(true, Ordering::AcqRel)
            && changes.try_send((env, root.clone())).is_err()
        {
            // The queue is full (more repositories than it holds) or the service stopped:
            // the next change tries again.
            flag.store(false, Ordering::Release);
        }
    })
    .ok()?;
    watcher
        .watch(&git_dir.to_local(), RecursiveMode::NonRecursive)
        .ok()?;
    Some(Watch {
        _watcher: watcher,
        pending,
    })
}

async fn execute(env: &EnvHandle, config: &GitConfig, command: GitCommand) -> Option<Done> {
    Some(match command {
        GitCommand::Discover { request, dir, .. } => Done::Event(GitEvent::Discovered {
            request,
            result: Ok(discover(env, &dir).await),
        }),
        GitCommand::Open { env: id, root } => {
            let result = open(env, config, &root).await;
            let git_dir = result.as_ref().ok().and_then(|r| r.git_dir.clone());
            // The core names the repository by the directory where it found `.git`, which
            // its buffers' paths start with, also where `git` spells the top directory
            // differently (through a symbolic link).
            Done::Opened {
                event: GitEvent::Opened {
                    env: id,
                    root: root.clone(),
                    result,
                },
                env: id,
                root,
                git_dir,
            }
        }
        GitCommand::Status { env: id, root } => {
            let result = git(
                env,
                config,
                &root,
                &["status", "--porcelain=v2", "--branch", "-z"],
                None,
                STATUS_LIMIT,
            )
            .await
            .and_then(|out| parse_status(&out).map_err(GitError::from));
            Done::Event(GitEvent::Status {
                env: id,
                root,
                result,
            })
        }
        GitCommand::IndexText {
            root,
            path,
            buffer,
            serial,
            limit,
            ..
        } => Done::Event(GitEvent::IndexText {
            buffer,
            serial,
            result: index_text(env, config, &root, &path, limit).await,
        }),
        GitCommand::Blame {
            request,
            root,
            path,
            line,
            contents,
            ..
        } => Done::Event(GitEvent::Blame {
            request,
            result: blame(env, config, &root, &path, line, &contents).await,
        }),
        // The service's loop handles it before it gets here.
        GitCommand::Close { .. } => return None,
    })
}

/// The nearest directory from `dir` up that has a `.git` entry (a directory, or a file in a
/// linked work tree or submodule), found without running `git`.
async fn discover(env: &EnvHandle, dir: &EnvPath) -> Option<EnvPath> {
    let mut at = Some(dir.clone());
    while let Some(candidate) = at {
        if let Ok(git) = candidate.join(b".git")
            && env.stat(&git).await.is_ok()
        {
            return Some(candidate);
        }
        at = candidate.parent();
    }
    None
}

/// `git rev-parse --show-toplevel --absolute-git-dir` in `root`.
async fn open(env: &EnvHandle, config: &GitConfig, root: &EnvPath) -> Result<Repository, GitError> {
    let out = git(
        env,
        config,
        root,
        &["rev-parse", "--show-toplevel", "--absolute-git-dir"],
        None,
        STATUS_LIMIT,
    )
    .await?;
    let mut lines = out.split(|&b| b == b'\n').filter(|l| !l.is_empty());
    let path = |line: Option<&[u8]>| line.and_then(|l| EnvPath::new(l.to_vec()).ok());
    let top = path(lines.next()).ok_or_else(|| GitError::Failed {
        command: "rev-parse".into(),
        message: "no top directory".into(),
    })?;
    Ok(Repository {
        root: top,
        git_dir: path(lines.next()),
    })
}

/// The index version of `path`: its size first (`git cat-file -s`), so that a file over the
/// limit is never read; `None` if the index does not have it.
async fn index_text(
    env: &EnvHandle,
    config: &GitConfig,
    root: &EnvPath,
    path: &[u8],
    limit: u64,
) -> Result<Option<Text>, GitError> {
    let mut spec = b":".to_vec();
    spec.extend_from_slice(path);
    let spec = os(spec);
    let size = match git_os(
        env,
        config,
        root,
        &[os("cat-file".into()), os("-s".into()), spec.clone()],
        None,
        ERROR_LIMIT,
    )
    .await
    {
        Ok(out) => String::from_utf8_lossy(&out)
            .trim()
            .parse::<u64>()
            .unwrap_or(u64::MAX),
        // Not in the index: a new file.
        Err(GitError::Failed { .. }) => return Ok(None),
        Err(error) => return Err(error),
    };
    if size > limit {
        return Err(GitError::TooLarge { size, limit });
    }
    let out = git_os(env, config, root, &[os("show".into()), spec], None, limit).await?;
    // The buffer's text keeps its final line break as 'endofline', so the base does too.
    let text = String::from_utf8_lossy(&out);
    let text = text.strip_suffix('\n').unwrap_or(&text);
    Ok(Some(Text::from(text)))
}

/// `git blame --porcelain -L <line>,<line> --contents - -- <path>`, with `contents` on
/// standard input.
async fn blame(
    env: &EnvHandle,
    config: &GitConfig,
    root: &EnvPath,
    path: &[u8],
    line: usize,
    contents: &Text,
) -> Result<crate::core::git::Blame, GitError> {
    let range = format!("{line},{line}");
    let mut input = contents.contents().into_bytes();
    input.push(b'\n');
    let args = [
        os("blame".into()),
        os("--porcelain".into()),
        os("-L".into()),
        os(range.into_bytes()),
        os("--contents".into()),
        os("-".into()),
        os("--".into()),
        os(path.to_vec()),
    ];
    let out = git_os(env, config, root, &args, Some(input), BLAME_LIMIT).await?;
    parse_blame(&out).map_err(GitError::from)
}

fn os(bytes: Vec<u8>) -> OsString {
    use std::os::unix::ffi::OsStringExt as _;
    OsString::from_vec(bytes)
}

async fn git(
    env: &EnvHandle,
    config: &GitConfig,
    root: &EnvPath,
    args: &[&str],
    input: Option<Vec<u8>>,
    limit: u64,
) -> Result<Vec<u8>, GitError> {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    git_os(env, config, root, &args, input, limit).await
}

/// Runs `git` with `args` in `root` and returns its standard output, at most `limit` bytes.
async fn git_os(
    env: &EnvHandle,
    config: &GitConfig,
    root: &EnvPath,
    args: &[OsString],
    input: Option<Vec<u8>>,
    limit: u64,
) -> Result<Vec<u8>, GitError> {
    let name = args
        .first()
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut spec = CommandSpec::new(config.program.clone())
        .args(args.iter().cloned())
        .current_dir(root.clone())
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(if input.is_some() {
            StdioSpec::Piped
        } else {
            StdioSpec::Null
        })
        .stdout(StdioSpec::Piped)
        .stderr(StdioSpec::Piped);
    for (key, value) in &config.env {
        spec = spec.env(key.clone(), value.clone());
    }
    let mut child = env.spawn(&spec).await.map_err(|e| match e.kind() {
        EnvErrorKind::NotFound => GitError::Missing,
        _ => GitError::Env {
            message: e.to_string(),
        },
    })?;
    let stdin = child.take_stdin();
    let stdout = child.take_stdout();
    let stderr = child.take_stderr();
    let work = async {
        let write = async move {
            if let (Some(mut stdin), Some(input)) = (stdin, input) {
                // `git` may stop reading early; that is no error here.
                let _ = stdin.write_all(&input).await;
                let _ = stdin.shutdown().await;
            }
        };
        let read = async {
            let out = read_limited(stdout, limit);
            let err = read_keeping(stderr, ERROR_LIMIT);
            tokio::pin!(out, err);
            let mut kept = None;
            let out = loop {
                tokio::select! {
                    out = &mut out => break out,
                    e = &mut err, if kept.is_none() => kept = Some(e),
                }
            };
            // Past the limit `git` is killed, so its standard error is not waited for.
            let Some(out) = out else {
                return (None, Vec::new());
            };
            let err = match kept {
                Some(err) => err,
                None => err.await,
            };
            (Some(out), err)
        };
        let ((), (out, err)) = tokio::join!(write, read);
        (out, err)
    };
    let Ok((out, err)) = tokio::time::timeout(config.timeout, work).await else {
        let _ = child.kill().await;
        return Err(GitError::Timeout { command: name });
    };
    let Some(out) = out else {
        let _ = child.kill().await;
        return Err(GitError::OutputTooLarge {
            command: name,
            limit,
        });
    };
    let status = match tokio::time::timeout(config.timeout, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => {
            return Err(GitError::Env {
                message: error.to_string(),
            });
        }
        Err(_) => {
            let _ = child.kill().await;
            return Err(GitError::Timeout { command: name });
        }
    };
    if !status.success() {
        let message = String::from_utf8_lossy(&err)
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        return Err(GitError::Failed {
            command: name,
            message,
        });
    }
    Ok(out)
}

/// Reads a stream to its end, keeping its first `keep` bytes, so that a process writing much
/// to it never blocks.
async fn read_keeping(stream: Option<crate::env::ChildOutput>, keep: u64) -> Vec<u8> {
    let Some(mut stream) = stream else {
        return Vec::new();
    };
    let keep = usize::try_from(keep).unwrap_or(usize::MAX);
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(read) = stream.read(&mut chunk).await {
        let Some(bytes) = chunk.get(..read).filter(|b| !b.is_empty()) else {
            break;
        };
        let room = keep.saturating_sub(out.len());
        out.extend_from_slice(bytes.get(..room.min(bytes.len())).unwrap_or_default());
    }
    out
}

/// Reads a stream to its end; `None` if it holds more than `limit` bytes. Never keeps more
/// than `limit` bytes.
async fn read_limited(stream: Option<crate::env::ChildOutput>, limit: u64) -> Option<Vec<u8>> {
    let Some(stream) = stream else {
        return Some(Vec::new());
    };
    let mut out = Vec::new();
    // One byte over the limit tells a stream at the limit from one past it.
    let mut taken = stream.take(limit.saturating_add(1));
    if taken.read_to_end(&mut out).await.is_err() {
        return Some(out);
    }
    (u64::try_from(out.len()).unwrap_or(u64::MAX) <= limit).then_some(out)
}

#[cfg(test)]
mod tests;
