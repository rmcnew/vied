//! The file service: reads and writes files in the background, checks them for changes made
//! by others, and reports to the event loop.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::decode::DecodeOptions;
use super::load::{LoadOptions, load_with};
use super::watch::{self, Activity, Watches};
use super::write::{WriteConfig, check_file, write_file};
use crate::core::buffer::{BufferId, Encoding, Fingerprint};
use crate::core::event::{
    ConfigUpdate, DirectoryCheck, ListedEntry, LoadFailure, LoadFailureKind, ServiceMessage,
    WriteFailure, WriteRequest,
};
use crate::core::location::{EnvId, EnvPath, Location};
use crate::core::text::Text;
use crate::core::tree::TreeOperation;
use crate::env::{EnvHandle, EnvResolver, FileKind};
use crate::persist::SkipList;

/// How many link targets of watched files wait for the service loop.
const TARGET_QUEUE: usize = 16;

/// How long the watcher waits for a burst of activity to end before reporting it.
const DEBOUNCE: Duration = Duration::from_millis(100);

/// A request to the file service.
#[derive(Debug, Clone, PartialEq)]
pub enum FileRequest {
    /// Read a file into a buffer.
    Load {
        /// The buffer to fill.
        buffer: BufferId,
        /// The file.
        location: Location,
        /// Read it byte for byte.
        binary: bool,
        /// Decode it with this encoding instead of detecting one.
        encoding: Option<Encoding>,
    },
    /// Write a buffer to a file.
    Write(Box<WriteRequest>),
    /// Check whether a buffer's file changed.
    Check {
        /// The buffer.
        buffer: BufferId,
        /// Its file.
        location: Location,
        /// The file as last read or written.
        expected: Fingerprint,
    },
    /// Watch a buffer's file.
    Watch {
        /// The buffer.
        buffer: BufferId,
        /// Its file.
        location: Location,
    },
    /// Stop watching a buffer's file.
    Unwatch {
        /// The buffer.
        buffer: BufferId,
    },
    /// Check a buffer's file against the skip list, after the buffer was renamed.
    Classify {
        /// The buffer.
        buffer: BufferId,
        /// Its file.
        location: Location,
    },
    /// Check that a directory exists (`:cd`).
    CheckDirectory {
        /// The directory.
        location: Location,
    },
    /// Read the configuration file again (`:Config reload`).
    LoadConfig {
        /// The configuration file, in the local environment.
        path: EnvPath,
        /// The approved project configuration, applied over it.
        project: Option<Box<crate::core::trust::ProjectConfigFile>>,
    },
    /// Look for `.guru/config.toml` at or above a directory (design §17.1).
    FindProjectConfig {
        /// Where to start.
        dir: EnvPath,
    },
    /// Read the approved copy of a project configuration (`:Trust`'s differences).
    ReadApprovedConfig {
        /// The hash the copy is named by.
        hash: String,
    },
    /// Read a theme file (`:colorscheme`).
    LoadTheme {
        /// The theme's name.
        name: String,
        /// The file, in the local environment.
        path: EnvPath,
    },
    /// List a directory, for completion.
    ListDirectory {
        /// The request's id.
        id: u64,
        /// The directory.
        location: Location,
    },
    /// List a directory and read its `.gitignore`, for the file tree.
    ListTree {
        /// The directory.
        location: Location,
    },
    /// Create, rename, remove, or copy files for the file tree.
    TreeOperation(TreeOperation),
    /// Watch a directory the file tree shows expanded.
    WatchDirectory {
        /// The directory.
        location: Location,
    },
    /// Stop watching a directory.
    UnwatchDirectory {
        /// The directory.
        location: Location,
    },
}

/// The most entries a directory listed for completion gives.
const MAX_LISTED: usize = 10_000;

/// How the file service reads and writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceConfig {
    /// The largest file read, in bytes.
    pub max_file_size: u64,
    /// Backups and hashing for writes.
    pub write: WriteConfig,
    /// The persistence skip list (D38, G26).
    pub skip: SkipList,
    /// Where approved copies of project configurations are kept (the state directory's
    /// `trust/`), if anywhere.
    pub trust_dir: Option<EnvPath>,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            max_file_size: super::DEFAULT_MAX_FILE_SIZE,
            write: WriteConfig {
                hash_limit: super::DEFAULT_HASH_LIMIT,
                ..WriteConfig::default()
            },
            skip: SkipList::default(),
            trust_dir: None,
        }
    }
}

/// Runs the file service until `cancel` fires or the request channel closes.
///
/// Each request runs as its own task, so a slow file never delays another. Results go to
/// `results`, which the event loop always drains; progress reports are dropped when that
/// channel is full, because a newer report will follow. Watched files are reported once a
/// burst of activity has been quiet for 100 ms.
pub async fn run(
    mut requests: mpsc::Receiver<FileRequest>,
    results: mpsc::Sender<ServiceMessage>,
    envs: Arc<dyn EnvResolver>,
    config: ServiceConfig,
    cancel: CancellationToken,
) {
    let config = Arc::new(config);
    let mut tasks = JoinSet::new();
    let (mut watches, mut activity) = Watches::new();
    // The targets of watched files reached through links, found by tasks.
    let (targets_tx, mut targets) = mpsc::channel::<(BufferId, PathBuf, PathBuf)>(TARGET_QUEUE);
    let mut touched: HashSet<BufferId> = HashSet::new();
    let mut touched_dirs: HashSet<PathBuf> = HashSet::new();
    let mut report_at: Option<tokio::time::Instant> = None;
    loop {
        let quiet = async {
            match report_at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            request = requests.recv() => {
                let Some(request) = request else { break };
                match request {
                    FileRequest::Watch { buffer, location } => {
                        if location.env == EnvId::Local {
                            let file = location.path.to_local();
                            watches.watch(buffer, file.clone());
                            let targets_tx = targets_tx.clone();
                            tasks.spawn(async move {
                                if let Some(target) = watch::link_target(&file).await {
                                    let _ = targets_tx.send((buffer, file, target)).await;
                                }
                            });
                        }
                    }
                    FileRequest::Unwatch { buffer } => {
                        watches.unwatch(buffer);
                        touched.remove(&buffer);
                    }
                    FileRequest::WatchDirectory { location } => {
                        if location.env == EnvId::Local {
                            watches.watch_directory(location.path.to_local());
                        }
                    }
                    FileRequest::UnwatchDirectory { location } => {
                        if location.env == EnvId::Local {
                            let dir = location.path.to_local();
                            watches.unwatch_directory(&dir);
                            touched_dirs.remove(&dir);
                        }
                    }
                    other => {
                        let results = results.clone();
                        let envs = Arc::clone(&envs);
                        let config = Arc::clone(&config);
                        let cancel = cancel.child_token();
                        tasks.spawn(async move {
                            let message =
                                serve(other, &results, envs.as_ref(), &config, &cancel).await;
                            if let Some(message) = message {
                                // The loop always drains this channel, so waiting is safe.
                                let _ = results.send(message).await;
                            }
                        });
                    }
                }
            }
            Some((buffer, file, target)) = targets.recv() => {
                watches.follow(buffer, &file, target);
            }
            Some(event) = activity.recv() => {
                let mut affected = watches.affected(&event);
                let mut dirs = watches.affected_directories(&event);
                if watches.take_lost() {
                    affected.extend(watches.affected(&Activity::Lost));
                    dirs.extend(watches.affected_directories(&Activity::Lost));
                }
                if !affected.is_empty() || !dirs.is_empty() {
                    touched.extend(affected);
                    touched_dirs.extend(dirs);
                    report_at = Some(tokio::time::Instant::now() + DEBOUNCE);
                }
            }
            () = quiet => {
                report_at = None;
                // A report that does not fit waits for the next quiet moment rather than
                // being lost; the editor checks the file when it gets it.
                touched.retain(|&buffer| {
                    results
                        .try_send(ServiceMessage::FileTouched { buffer })
                        .is_err()
                });
                touched_dirs.retain(|dir| {
                    let Ok(path) = EnvPath::from_local(dir) else {
                        return false;
                    };
                    let location = Location::local(path);
                    results
                        .try_send(ServiceMessage::DirectoryChanged { location })
                        .is_err()
                });
                if !touched.is_empty() || !touched_dirs.is_empty() {
                    report_at = Some(tokio::time::Instant::now() + DEBOUNCE);
                }
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }
    tasks.abort_all();
}

/// Serves one load, write, or check.
async fn serve(
    request: FileRequest,
    results: &mpsc::Sender<ServiceMessage>,
    envs: &dyn EnvResolver,
    config: &ServiceConfig,
    cancel: &CancellationToken,
) -> Option<ServiceMessage> {
    match request {
        FileRequest::Load {
            buffer,
            location,
            binary,
            encoding,
        } => {
            let decode = DecodeOptions {
                binary,
                encoding,
                ..DecodeOptions::default()
            };
            load_one(buffer, &location, decode, results, envs, config, cancel).await
        }
        FileRequest::Write(mut request) => {
            let result = match envs.resolve(request.location.env.clone()) {
                Some(env) => {
                    // The target may be another file than the buffer's, so it is checked on
                    // its own; a backup of a file on the skip list stays in the runtime
                    // directory.
                    let skip =
                        classify(&env, &request.location, request.buffer, results, config).await;
                    request.skip_listed |= skip;
                    write_file(&env, &request, &config.write, cancel).await
                }
                None => {
                    unclassifiable(&request.location, request.buffer, results).await;
                    Err(WriteFailure::Other {
                        detail: format!("environment {} is not available", request.location.env),
                    })
                }
            };
            if let Err(failure) = &result {
                tracing::info!(path = %request.location, ?failure, "could not write file");
            }
            Some(ServiceMessage::FileWritten {
                buffer: request.buffer,
                revision: request.revision,
                location: request.location,
                result,
            })
        }
        FileRequest::Check {
            buffer,
            location,
            expected,
        } => {
            let env = envs.resolve(location.env)?;
            let change =
                check_file(&env, &location.path, &expected, config.write.hash_limit).await?;
            Some(ServiceMessage::FileChanged { buffer, change })
        }
        FileRequest::Classify { buffer, location } => {
            match envs.resolve(location.env.clone()) {
                Some(env) => {
                    let _ = classify(&env, &location, buffer, results, config).await;
                }
                None => unclassifiable(&location, buffer, results).await,
            }
            None
        }
        FileRequest::CheckDirectory { location } => {
            let check = match envs.resolve(location.env.clone()) {
                Some(env) => check_directory(&env, &location.path).await,
                None => DirectoryCheck::Missing,
            };
            Some(ServiceMessage::DirectoryChecked { location, check })
        }
        FileRequest::ListDirectory { id, location } => {
            let entries = match envs.resolve(location.env) {
                Some(env) => list_directory(&env, &location.path).await,
                None => None,
            };
            Some(ServiceMessage::DirectoryListed { id, entries })
        }
        FileRequest::LoadConfig { path, project } => {
            let (config, errors) = match envs.resolve(EnvId::Local) {
                Some(env) => {
                    crate::config::load_with_project(&env, &path, project.as_deref()).await
                }
                None => (crate::config::Config::default(), Vec::new()),
            };
            for error in &errors {
                tracing::warn!(%error, "configuration error");
            }
            Some(ServiceMessage::ConfigLoaded(Box::new(ConfigUpdate {
                options: config.editor_options,
                leader: config.leader,
                mappings: config.mappings,
                presentation: config.presentation,
                quickfix: config.quickfix,
                lsp: config.lsp,
                agents: config.agents,
                errors: errors.iter().map(ToString::to_string).collect(),
            })))
        }
        FileRequest::FindProjectConfig { dir } => {
            let found = match envs.resolve(EnvId::Local) {
                Some(env) => crate::config::find_project(&env, &dir).await,
                None => None,
            };
            Some(ServiceMessage::ProjectConfigFound(found.map(Box::new)))
        }
        FileRequest::ReadApprovedConfig { hash } => {
            let result = match (envs.resolve(EnvId::Local), &config.trust_dir) {
                (Some(env), Some(dir)) => crate::config::read_approved_copy(&env, dir, &hash)
                    .await
                    .map(|text| Text::from(text.as_str())),
                _ => Err("approved copies are not kept in this session".to_string()),
            };
            Some(ServiceMessage::ApprovedConfigRead { hash, result })
        }
        FileRequest::LoadTheme { name, path } => {
            let result = match envs.resolve(EnvId::Local) {
                Some(env) => crate::config::read_theme(&env, &path).await,
                None => Ok(None),
            };
            Some(ServiceMessage::ThemeLoaded {
                name,
                path: path.to_string(),
                result,
            })
        }
        FileRequest::ListTree { location } => {
            let result = match envs.resolve(location.env.clone()) {
                Some(env) => super::tree::list_tree(&env, &location.path).await,
                None => Err(format!("{} cannot be reached", location.path)),
            };
            Some(ServiceMessage::TreeListed { location, result })
        }
        FileRequest::TreeOperation(operation) => {
            let env = match &operation {
                TreeOperation::Create { location, .. } | TreeOperation::Remove { location, .. } => {
                    location.env.clone()
                }
                TreeOperation::Rename { from, .. } | TreeOperation::Copy { from, .. } => {
                    from.env.clone()
                }
            };
            let result = match envs.resolve(env) {
                Some(env) => super::tree::run_operation(&env, &operation).await,
                None => Err("the files cannot be reached".to_string()),
            };
            Some(ServiceMessage::TreeOperationDone { operation, result })
        }
        FileRequest::Watch { .. }
        | FileRequest::Unwatch { .. }
        | FileRequest::WatchDirectory { .. }
        | FileRequest::UnwatchDirectory { .. } => None,
    }
}

/// The entries of a directory whose names are UTF-8, at most [`MAX_LISTED`], telling
/// directories and links to them apart.
async fn list_directory(env: &EnvHandle, path: &EnvPath) -> Option<Vec<ListedEntry>> {
    let entries = env.read_dir(path).await.ok()?;
    let mut listed = Vec::new();
    for entry in entries.into_iter().take(MAX_LISTED) {
        let Ok(name) = String::from_utf8(entry.name) else {
            continue;
        };
        let directory = match entry.kind {
            FileKind::Directory => true,
            FileKind::Symlink => match path.join(name.as_bytes()) {
                Ok(target) => env
                    .stat(&target)
                    .await
                    .is_ok_and(|stat| stat.kind == FileKind::Directory),
                Err(_) => false,
            },
            FileKind::File | FileKind::Other => false,
        };
        listed.push(ListedEntry { name, directory });
    }
    Some(listed)
}

/// What a path named in `:cd` is: a directory, with its canonical path, or not.
async fn check_directory(env: &EnvHandle, path: &EnvPath) -> DirectoryCheck {
    match env.stat(path).await {
        Ok(stat) if stat.kind == FileKind::Directory => match env.canonicalize(path).await {
            Ok(canonical) => DirectoryCheck::Directory(canonical),
            Err(_) => DirectoryCheck::Directory(path.clone()),
        },
        Ok(_) => DirectoryCheck::NotADirectory,
        Err(_) => DirectoryCheck::Missing,
    }
}

async fn load_one(
    buffer: BufferId,
    location: &Location,
    decode: DecodeOptions,
    results: &mpsc::Sender<ServiceMessage>,
    envs: &dyn EnvResolver,
    config: &ServiceConfig,
    cancel: &CancellationToken,
) -> Option<ServiceMessage> {
    let Some(env) = envs.resolve(location.env.clone()) else {
        unclassifiable(location, buffer, results).await;
        return Some(ServiceMessage::FileLoaded {
            buffer,
            result: Err(LoadFailure {
                kind: LoadFailureKind::Other,
                detail: format!("environment {} is not available", location.env),
            }),
        });
    };
    classify(&env, location, buffer, results, config).await;
    let progress = |bytes: u64, total: Option<u64>| {
        let _ = results.try_send(ServiceMessage::LoadProgress {
            buffer,
            bytes,
            total,
        });
    };
    let options = LoadOptions {
        max_size: config.max_file_size,
        hash_limit: config.write.hash_limit,
        decode,
    };
    match load_with(&env, &location.path, &options, &progress, cancel).await {
        Ok(file) => Some(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(file),
        }),
        Err(super::LoadError::Cancelled) => None,
        Err(error) => {
            tracing::info!(path = %location, %error, "could not load file");
            Some(ServiceMessage::FileLoaded {
                buffer,
                result: Err(error.to_failure()),
            })
        }
    }
}

/// Reports a file whose environment is not available as on the skip list: the editor journals
/// a buffer's text only once its file is classified, and a file that cannot be checked may be
/// one that should never reach persistent storage.
async fn unclassifiable(
    location: &Location,
    buffer: BufferId,
    results: &mpsc::Sender<ServiceMessage>,
) {
    // The loop always drains this channel, so waiting is safe.
    let _ = results
        .send(ServiceMessage::FileClassified {
            buffer,
            location: location.clone(),
            skip_listed: true,
        })
        .await;
}

/// Checks a file against the skip list and reports it, before the result of reading or writing
/// it, on the same channel, so the editor knows before any of the file's text is journaled.
async fn classify(
    env: &EnvHandle,
    location: &Location,
    buffer: BufferId,
    results: &mpsc::Sender<ServiceMessage>,
    config: &ServiceConfig,
) -> bool {
    let skip_listed = config.skip.classify(env, &location.path).await;
    // The loop always drains this channel, so waiting is safe.
    let _ = results
        .send(ServiceMessage::FileClassified {
            buffer,
            location: location.clone(),
            skip_listed,
        })
        .await;
    skip_listed
}
