//! The remote service (design §10, plan M7): makes SSH hosts and containers on demand for the
//! registry, carries out the core's [`RemoteCommand`]s, reports each environment's state, and
//! closes connections that have not been used for a while.
//!
//! Every change of an environment's state goes through one queue to the core, in order: the
//! environments report from inside their operations, which cannot wait for the core, and there
//! are only a few such changes per connection attempt (attempts back off), so the queue is
//! unbounded.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use super::askpass::AskpassServer;
use super::registry::{EnvFactory, EnvRegistry};
use crate::core::event::ServiceMessage;
use crate::core::location::{ContainerName, EnvId};
use crate::core::remote::{
    ContainerSummary, ContainerUp, EnvState, RemoteCommand, RemoteEvent, ssh_config_hosts,
};
use crate::env::{
    ContainerEnv, ContainerOptions, EnvResolver, Environment, SshEnv, SshOptions, StatusSink,
};

/// The most commands waiting for the service.
const COMMAND_QUEUE: usize = 64;

/// How often idle connections are looked for.
const IDLE_CHECK: Duration = Duration::from_secs(60);

/// How long closing the connections may take when vied exits.
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The largest `~/.ssh/config` read for host names.
const SSH_CONFIG_LIMIT: u64 = 1024 * 1024;

/// The most output read from the container engine's `ps`.
const PS_LIMIT: u64 = 16 * 1024 * 1024;

/// How long `ps` and `inspect` may take.
const ENGINE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long `devcontainer up` may take: building an image can be slow.
const UP_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// The longest line of `devcontainer up`'s output passed on.
const LOG_LINE_LIMIT: usize = 4096;

/// The longest line of `devcontainer up`'s standard output read, where its JSON result is.
const RESULT_LINE_LIMIT: usize = 1024 * 1024;

/// How much of a program's output is read at a time.
const READ_CHUNK: usize = 8192;

/// How the remote service connects.
#[derive(Debug, Clone)]
pub struct RemoteSettings {
    /// SSH options; their status sink is set per host.
    pub ssh: SshOptions,
    /// Container options; their status sink is set per container.
    pub container: ContainerOptions,
    /// The Dev Containers CLI.
    pub devcontainer: PathBuf,
    /// How long a connection may go unused before it is closed; `None` keeps it open.
    pub idle_disconnect: Option<Duration>,
    /// The user's `ssh_config`, read for host names to complete.
    pub ssh_config: Option<PathBuf>,
}

/// The handle the dispatcher sends commands with.
#[derive(Debug, Clone)]
pub struct RemoteService {
    commands: mpsc::Sender<RemoteCommand>,
}

impl RemoteService {
    /// Sends a command without waiting; gives it back if the service is busy or gone.
    ///
    /// # Errors
    ///
    /// Returns the command if it could not be queued.
    pub fn send(&self, command: RemoteCommand) -> Result<(), Box<RemoteCommand>> {
        self.commands.try_send(command).map_err(|e| match e {
            mpsc::error::TrySendError::Full(c) | mpsc::error::TrySendError::Closed(c) => {
                Box::new(c)
            }
        })
    }
}

/// A change of an environment's connection, as its status sink reports it.
pub type StatusReport = (EnvId, EnvState);

/// Both ends of the queue that carries [`StatusReport`]s from the environments [`factory`]
/// makes to the service [`start`]s.
pub type StatusQueue = (
    mpsc::UnboundedSender<StatusReport>,
    mpsc::UnboundedReceiver<StatusReport>,
);

/// Makes the registry's factory: SSH hosts and containers that report their state to
/// `statuses`.
#[must_use]
pub fn factory(
    settings: &RemoteSettings,
    statuses: mpsc::UnboundedSender<StatusReport>,
) -> EnvFactory {
    let ssh = settings.ssh.clone();
    let container = settings.container.clone();
    Arc::new(move |id: &EnvId| {
        let sink = status_sink(id.clone(), statuses.clone());
        match id {
            EnvId::Local => None,
            EnvId::Ssh(host) => {
                let options = SshOptions {
                    status: Some(sink),
                    ..ssh.clone()
                };
                Some(Arc::new(SshEnv::new(host.clone(), options)) as Arc<dyn Environment>)
            }
            EnvId::Container(name) => {
                let options = ContainerOptions {
                    status: Some(sink),
                    ..container.clone()
                };
                Some(Arc::new(ContainerEnv::new(name.clone(), options)) as Arc<dyn Environment>)
            }
        }
    })
}

fn status_sink(id: EnvId, statuses: mpsc::UnboundedSender<StatusReport>) -> StatusSink {
    Arc::new(move |state| {
        // Only fails once the service has stopped, when nothing waits for the state.
        let _ = statuses.send((id.clone(), state));
    })
}

/// Starts the service. `statuses` is the receiving end of the queue given to [`factory`].
#[must_use]
pub fn start(
    settings: RemoteSettings,
    registry: EnvRegistry,
    askpass: Option<AskpassServer>,
    statuses: StatusQueue,
    events: mpsc::Sender<ServiceMessage>,
    cancel: CancellationToken,
) -> (RemoteService, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel(COMMAND_QUEUE);
    let service = Service {
        settings,
        registry,
        shown: Vec::new(),
        askpass,
        statuses: statuses.0,
        events,
        work: JoinSet::new(),
    };
    let task = tokio::spawn(service.run(rx, statuses.1, cancel));
    (RemoteService { commands: tx }, task)
}

struct Service {
    settings: RemoteSettings,
    registry: EnvRegistry,
    /// The environments whose files windows show, which stay connected (review M7 M-5).
    shown: Vec<EnvId>,
    askpass: Option<AskpassServer>,
    statuses: mpsc::UnboundedSender<StatusReport>,
    events: mpsc::Sender<ServiceMessage>,
    /// Connections, listings, and `devcontainer up`, stopped when vied exits.
    work: JoinSet<()>,
}

impl Service {
    async fn run(
        mut self,
        mut commands: mpsc::Receiver<RemoteCommand>,
        mut statuses: mpsc::UnboundedReceiver<StatusReport>,
        cancel: CancellationToken,
    ) {
        if let Some(config) = self.settings.ssh_config.clone() {
            let events = self.events.clone();
            self.work.spawn(async move {
                let hosts = read_ssh_hosts(&config).await;
                let _ = events
                    .send(ServiceMessage::Remote(Box::new(RemoteEvent::SshHosts(
                        hosts,
                    ))))
                    .await;
            });
        }
        let mut idle = tokio::time::interval(IDLE_CHECK);
        idle.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                command = commands.recv() => match command {
                    Some(command) => self.command(command),
                    None => break,
                },
                Some((env, state)) = statuses.recv() => {
                    let event = RemoteEvent::Status { env, state };
                    if self.events.send(ServiceMessage::Remote(Box::new(event))).await.is_err() {
                        break;
                    }
                }
                _ = idle.tick() => self.close_idle(),
                Some(_) = self.work.join_next(), if !self.work.is_empty() => {}
            }
        }
        self.work.abort_all();
        // Closes every connection: masters stop, and no container command keeps running.
        let closing = futures::future::join_all(
            self.registry
                .remotes()
                .into_iter()
                .map(|env| async move { env.disconnect().await }),
        );
        if tokio::time::timeout(DISCONNECT_TIMEOUT, closing)
            .await
            .is_err()
        {
            tracing::warn!("remote connections did not close in time");
        }
    }

    fn command(&mut self, command: RemoteCommand) {
        match command {
            RemoteCommand::Connect(env) => self.connect(env, false),
            RemoteCommand::Reconnect(env) => self.connect(env, true),
            RemoteCommand::Disconnect(env) => {
                if let Some(handle) = self.resolve(&env) {
                    self.work.spawn(async move { handle.disconnect().await });
                }
            }
            RemoteCommand::AskpassAnswer { id, answer } => {
                if let Some(askpass) = &self.askpass {
                    askpass.answer(id, answer);
                }
            }
            RemoteCommand::ListContainers => {
                let engine = self.settings.container.engine.clone();
                let events = self.events.clone();
                self.work.spawn(async move {
                    let listed = list_containers(&engine).await;
                    let event = RemoteEvent::Containers(listed);
                    let _ = events.send(ServiceMessage::Remote(Box::new(event))).await;
                });
            }
            RemoteCommand::Shown(envs) => self.shown = envs,
            RemoteCommand::ContainerUp { workspace, config } => {
                let up = ContainerUpRun {
                    cli: self.settings.devcontainer.clone(),
                    engine: self.settings.container.engine.clone(),
                    workspace: workspace.to_local(),
                    config: config.map(|c| c.to_local()),
                };
                let events = self.events.clone();
                self.work.spawn(async move {
                    let result = up.run(&events).await;
                    let event = RemoteEvent::ContainerUpDone(result);
                    let _ = events.send(ServiceMessage::Remote(Box::new(event))).await;
                });
            }
        }
    }

    /// The environment of `env`, or a failure reported to the core.
    fn resolve(&self, env: &EnvId) -> Option<crate::env::EnvHandle> {
        let handle = self.registry.resolve(env.clone());
        if handle.is_none() {
            let _ = self.statuses.send((
                env.clone(),
                EnvState::Failed {
                    message: "this environment cannot be used".to_owned(),
                },
            ));
        }
        handle
    }

    /// Connects (again, if `fresh`). The environment reports its own changes; a connection
    /// that was already open is reported here, for a core that asked again.
    fn connect(&mut self, env: EnvId, fresh: bool) {
        let Some(handle) = self.resolve(&env) else {
            return;
        };
        let statuses = self.statuses.clone();
        self.work.spawn(async move {
            if fresh {
                handle.disconnect().await;
            }
            if let Ok(info) = handle.connect().await {
                let _ = statuses.send((env, EnvState::Connected(info)));
            }
        });
    }

    fn close_idle(&mut self) {
        let Some(limit) = self.settings.idle_disconnect else {
            return;
        };
        let now = Instant::now();
        for env in self.registry.remotes() {
            if self.shown.contains(&env.id()) {
                continue;
            }
            if env.idle_for(now).is_some_and(|idle| idle >= limit) {
                tracing::info!(env = %env.id(), "closing an idle connection");
                self.work.spawn(async move { env.disconnect().await });
            }
        }
    }
}

/// The host aliases of an `ssh_config`, or none if it cannot be read.
async fn read_ssh_hosts(path: &Path) -> Vec<String> {
    let Ok(file) = tokio::fs::File::open(path).await else {
        return Vec::new();
    };
    let mut text = String::new();
    if file
        .take(SSH_CONFIG_LIMIT)
        .read_to_string(&mut text)
        .await
        .is_err()
    {
        return Vec::new();
    }
    ssh_config_hosts(&text)
}

/// Runs the container engine with `args` and returns its standard output.
async fn engine_output(engine: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let run = tokio::process::Command::new(engine)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let mut child = run.map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("{} is not installed", engine.display()),
        _ => format!("{} could not start: {e}", engine.display()),
    })?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let read = async {
        if let Some(stdout) = stdout {
            stdout.take(PS_LIMIT).read_to_end(&mut out).await?;
        }
        if let Some(stderr) = stderr {
            stderr.take(64 * 1024).read_to_end(&mut err).await?;
        }
        child.wait().await
    };
    let status = tokio::time::timeout(ENGINE_TIMEOUT, read)
        .await
        .map_err(|_| format!("{} took too long", engine.display()))?
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(out)
    } else {
        let err = String::from_utf8_lossy(&err);
        Err(err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("failed")
            .trim()
            .to_owned())
    }
}

/// The running containers, from `ps --format json`.
async fn list_containers(engine: &Path) -> Result<Vec<ContainerSummary>, String> {
    let out = engine_output(engine, &["ps", "--format", "json"]).await?;
    Ok(parse_ps(&String::from_utf8_lossy(&out)))
}

/// Parses `ps --format json`: a JSON array with Podman, one object per line with Docker.
pub(crate) fn parse_ps(text: &str) -> Vec<ContainerSummary> {
    let values: Vec<serde_json::Value> = match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Array(list)) => list,
        Ok(value @ serde_json::Value::Object(_)) => vec![value],
        _ => text
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect(),
    };
    values
        .iter()
        .filter_map(|c| {
            let name = match c.get("Names")? {
                serde_json::Value::Array(names) => names.first()?.as_str()?,
                serde_json::Value::String(names) => names.split(',').next()?,
                _ => return None,
            };
            let name = name.trim_start_matches('/');
            // Only names that locations can hold.
            ContainerName::new(name).ok()?;
            let image = c
                .get("Image")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let local_folder = match c.get("Labels") {
                Some(serde_json::Value::Object(labels)) => labels
                    .get("devcontainer.local_folder")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
                Some(serde_json::Value::String(labels)) => labels
                    .split(',')
                    .find_map(|l| l.strip_prefix("devcontainer.local_folder="))
                    .map(str::to_owned),
                _ => None,
            };
            Some(ContainerSummary {
                name: name.to_owned(),
                image: image.to_owned(),
                local_folder,
            })
        })
        .collect()
}

/// One run of `devcontainer up`.
struct ContainerUpRun {
    cli: PathBuf,
    engine: PathBuf,
    workspace: PathBuf,
    config: Option<PathBuf>,
}

impl ContainerUpRun {
    /// Runs the CLI with its log going to the core, and reads its result.
    async fn run(&self, events: &mpsc::Sender<ServiceMessage>) -> Result<ContainerUp, String> {
        let mut cmd = tokio::process::Command::new(&self.cli);
        cmd.arg("up")
            .arg("--workspace-folder")
            .arg(&self.workspace)
            .arg("--docker-path")
            .arg(&self.engine);
        if let Some(config) = &self.config {
            cmd.arg("--config").arg(config);
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!(
                "the Dev Containers CLI ({}) is not installed; install it with \
                 `npm install -g @devcontainers/cli`, or start the container another way and \
                 use :Container attach",
                self.cli.display()
            ),
            _ => format!("{} could not start: {e}", self.cli.display()),
        })?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let log = |line: String| {
            let events = events.clone();
            async move {
                let event = RemoteEvent::ContainerUpLog(line);
                let _ = events.send(ServiceMessage::Remote(Box::new(event))).await;
            }
        };
        let result = Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
        let read_out = {
            let result = Arc::clone(&result);
            async move {
                let Some(stdout) = stdout else { return };
                let mut lines = BoundedLines::new(stdout, RESULT_LINE_LIMIT);
                while let Some((line, _)) = lines.next().await {
                    // The result is a JSON object on a line of its own; the rest is log.
                    match serde_json::from_str::<serde_json::Value>(&line) {
                        Ok(value) if value.get("outcome").is_some() => {
                            *result
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(value);
                        }
                        _ => log(clip(line)).await,
                    }
                }
            }
        };
        let read_err = async {
            let Some(stderr) = stderr else { return };
            let mut lines = BoundedLines::new(stderr, LOG_LINE_LIMIT);
            while let Some((mut line, cut)) = lines.next().await {
                if cut {
                    line.push('…');
                }
                log(line).await;
            }
        };
        let finished = tokio::time::timeout(UP_TIMEOUT, async {
            tokio::join!(read_out, read_err);
            child.wait().await
        })
        .await
        .map_err(|_| "devcontainer up took too long".to_owned())?
        .map_err(|e| e.to_string())?;
        let value = result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let value = value.ok_or_else(|| {
            if finished.success() {
                "devcontainer up gave no result".to_owned()
            } else {
                "devcontainer up failed; see its log".to_owned()
            }
        })?;
        let up = parse_up(&value)?;
        // The container's name, which reads better than its id in locations.
        let name = engine_output(
            &self.engine,
            &["inspect", "--format", "{{.Name}}", &up.container],
        )
        .await
        .ok()
        .map(|out| {
            String::from_utf8_lossy(&out)
                .trim()
                .trim_start_matches('/')
                .to_owned()
        })
        .filter(|name| ContainerName::new(name).is_ok());
        Ok(ContainerUp {
            container: name.unwrap_or(up.container),
            ..up
        })
    }
}

/// The lines of a program's output, each at most a limit long (review M7 M-1): a line ends at
/// `\n`, `\r` (a progress line drawn over the last), or `\r\n`, and the rest of a longer line
/// is dropped as it is read, so that a line that never ends takes no more memory than the
/// limit.
struct BoundedLines<R> {
    reader: R,
    /// Read and not yet split, from `start`.
    pending: Vec<u8>,
    start: usize,
    limit: usize,
    /// The last line ended at `\r`: a `\n` right after it ends nothing.
    after_cr: bool,
    ended: bool,
}

impl<R: tokio::io::AsyncRead + Unpin> BoundedLines<R> {
    fn new(reader: R, limit: usize) -> Self {
        Self {
            reader,
            pending: Vec::new(),
            start: 0,
            limit,
            after_cr: false,
            ended: false,
        }
    }

    /// The next line, and whether it was cut short; `None` at the end of the output or after
    /// an error reading it.
    async fn next(&mut self) -> Option<(String, bool)> {
        let mut line = Vec::new();
        let mut cut = false;
        loop {
            let rest = self.pending.get(self.start..).unwrap_or_default();
            if self.after_cr && !rest.is_empty() {
                self.after_cr = false;
                if rest.first() == Some(&b'\n') {
                    self.start += 1;
                    continue;
                }
            }
            let end = rest.iter().position(|&b| b == b'\n' || b == b'\r');
            let piece = rest.get(..end.unwrap_or(rest.len())).unwrap_or_default();
            let room = self.limit.saturating_sub(line.len());
            cut |= piece.len() > room;
            line.extend_from_slice(piece.get(..room.min(piece.len())).unwrap_or_default());
            if let Some(end) = end {
                self.after_cr = rest.get(end) == Some(&b'\r');
                self.start += end + 1;
                return Some((text_of(line, cut), cut));
            }
            self.pending.clear();
            self.start = 0;
            if self.ended {
                return (!line.is_empty()).then(|| (text_of(line, cut), cut));
            }
            let mut chunk = [0u8; READ_CHUNK];
            match self.reader.read(&mut chunk).await {
                Ok(0) | Err(_) => self.ended = true,
                Ok(n) => self
                    .pending
                    .extend_from_slice(chunk.get(..n).unwrap_or_default()),
            }
        }
    }
}

/// A line's text; a line cut short loses a character split by the cut.
fn text_of(mut line: Vec<u8>, cut: bool) -> String {
    if cut
        && let Err(e) = std::str::from_utf8(&line)
        && e.error_len().is_none()
    {
        line.truncate(e.valid_up_to());
    }
    String::from_utf8_lossy(&line).into_owned()
}

/// Keeps a log line short.
fn clip(mut line: String) -> String {
    if line.len() > LOG_LINE_LIMIT {
        let mut end = LOG_LINE_LIMIT;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
        line.push('…');
    }
    line
}

/// Reads `devcontainer up`'s result.
pub(crate) fn parse_up(value: &serde_json::Value) -> Result<ContainerUp, String> {
    let text = |key: &str| value.get(key).and_then(serde_json::Value::as_str);
    if text("outcome") != Some("success") {
        let message = text("message").unwrap_or("devcontainer up failed");
        return Err(match text("description") {
            Some(description) => format!("{message}: {description}"),
            None => message.to_owned(),
        });
    }
    let container = text("containerId")
        .filter(|id| ContainerName::new(id).is_ok())
        .ok_or("devcontainer up gave no usable container id")?;
    Ok(ContainerUp {
        container: container.to_owned(),
        workspace: text("remoteWorkspaceFolder").map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn podman_and_docker_listings_both_parse() {
        let podman = r#"[{"Names":["web"],"Image":"alpine","Labels":{"devcontainer.local_folder":"/p"}},
                         {"Names":["-bad"],"Image":"x"}]"#;
        assert_eq!(
            parse_ps(podman),
            [ContainerSummary {
                name: "web".into(),
                image: "alpine".into(),
                local_folder: Some("/p".into()),
            }]
        );
        let docker = "{\"Names\":\"db\",\"Image\":\"pg\",\"Labels\":\"a=b,devcontainer.local_folder=/q\"}\n\
                      {\"Names\":\"/other\",\"Image\":\"x\",\"Labels\":\"\"}\n";
        let listed = parse_ps(docker);
        assert_eq!(listed.len(), 2);
        assert_eq!(
            listed.first().and_then(|c| c.local_folder.clone()),
            Some("/q".into())
        );
        assert_eq!(listed.get(1).map(|c| c.name.as_str()), Some("other"));
        assert!(parse_ps("").is_empty());
    }

    #[test]
    fn devcontainer_results_give_the_container_or_the_error() {
        let ok = serde_json::json!({
            "outcome": "success",
            "containerId": "f00d",
            "remoteUser": "vscode",
            "remoteWorkspaceFolder": "/workspaces/p"
        });
        assert_eq!(
            parse_up(&ok),
            Ok(ContainerUp {
                container: "f00d".into(),
                workspace: Some("/workspaces/p".into()),
            })
        );
        let failed = serde_json::json!({
            "outcome": "error",
            "message": "Command failed",
            "description": "An error occurred building the image."
        });
        assert_eq!(
            parse_up(&failed),
            Err("Command failed: An error occurred building the image.".into())
        );
    }

    /// Every line of `input` read with `limit`.
    async fn lines_of(input: &[u8], limit: usize) -> Vec<(String, bool)> {
        let mut lines = BoundedLines::new(input, limit);
        let mut all = Vec::new();
        while let Some(line) = lines.next().await {
            all.push(line);
        }
        all
    }

    #[tokio::test]
    async fn output_lines_end_at_line_feeds_and_carriage_returns() {
        // Review M7 M-1: progress lines drawn over each other with `\r` made one endless line.
        let read = lines_of(b"a\r\nb\rc\n\nd\r\re", 10).await;
        let texts: Vec<&str> = read.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!(texts, ["a", "b", "c", "", "d", "", "e"]);
        assert!(read.iter().all(|(_, cut)| !cut));
        assert!(lines_of(b"", 10).await.is_empty());
    }

    #[tokio::test]
    async fn a_long_output_line_is_cut_and_its_rest_dropped_as_it_is_read() {
        // Review M7 M-1: a line was read whole, however long, before it was clipped.
        let mut input = vec![b'x'; 10 * READ_CHUNK + 3];
        input.extend_from_slice("\nnext é".as_bytes());
        assert_eq!(
            lines_of(&input, 100).await,
            [("x".repeat(100), true), ("next é".to_owned(), false)]
        );
        // A cut through a character leaves out the part before the cut.
        assert_eq!(lines_of("aé".as_bytes(), 2).await, [("a".to_owned(), true)]);
        // A line that never ends keeps only the limit, and a chunk, in memory.
        let endless = tokio::io::AsyncReadExt::take(tokio::io::repeat(b'y'), 64 << 20);
        let mut lines = BoundedLines::new(endless, LOG_LINE_LIMIT);
        let (text, cut) = lines.next().await.expect("a line");
        assert_eq!((text.len(), cut), (LOG_LINE_LIMIT, true));
        assert!(lines.pending.capacity() <= 2 * READ_CHUNK);
        assert!(lines.next().await.is_none());
    }

    #[tokio::test]
    async fn container_up_passes_on_progress_lines_and_reads_its_result() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = dir.path().join("devcontainer");
        let script = r#"#!/bin/sh
i=0
while [ "$i" -lt 50 ]; do printf 'step %s\r' "$i" >&2; i=$((i+1)); done
head -c 3000000 /dev/zero | tr '\0' z >&2
printf '\n' >&2
printf '%s\n' '{"outcome":"success","containerId":"f00d","remoteWorkspaceFolder":"/w"}'
"#;
        std::fs::write(&cli, script).expect("write");
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let run = ContainerUpRun {
            cli,
            engine: dir.path().join("no-engine"),
            workspace: dir.path().to_path_buf(),
            config: None,
        };
        let (tx, mut rx) = mpsc::channel(1000);
        let up = run.run(&tx).await.expect("a result");
        assert_eq!(up.container, "f00d");
        drop(tx);
        let mut log = Vec::new();
        while let Some(message) = rx.recv().await {
            if let ServiceMessage::Remote(event) = message
                && let RemoteEvent::ContainerUpLog(line) = *event
            {
                log.push(line);
            }
        }
        assert_eq!(log.len(), 51, "each progress line, and the long one");
        assert_eq!(log.first().map(String::as_str), Some("step 0"));
        let long = log.last().expect("the long line");
        assert!(long.len() <= LOG_LINE_LIMIT + '…'.len_utf8());
        assert!(long.ends_with('…'));
    }

    #[tokio::test]
    async fn idle_connections_close_unless_their_files_are_shown() {
        // Review M7 M-5: a connection whose files were on screen closed when it was idle.
        use crate::env::{EnvHandle, LocalEnv};
        use crate::testing::MemoryEnv;
        let shown_host: EnvId = "ssh://shown".parse().expect("an id");
        let idle_host: EnvId = "ssh://idle".parse().expect("an id");
        let envs = [
            MemoryEnv::with_id(shown_host.clone()),
            MemoryEnv::with_id(idle_host.clone()),
        ];
        for env in &envs {
            env.set_idle(Some(Duration::from_secs(3600)));
        }
        let made = envs.clone();
        let factory: super::super::registry::EnvFactory = Arc::new(move |id: &EnvId| {
            made.iter()
                .find(|env| env.id() == *id)
                .map(|env| Arc::new(env.clone()) as Arc<dyn Environment>)
        });
        let registry =
            EnvRegistry::new(EnvHandle::new(Arc::new(LocalEnv::new()))).with_factory(factory);
        assert!(registry.resolve(shown_host.clone()).is_some());
        assert!(registry.resolve(idle_host).is_some());
        let (events, _events) = mpsc::channel(8);
        let (statuses, _statuses) = mpsc::unbounded_channel();
        let mut service = Service {
            settings: RemoteSettings {
                ssh: SshOptions::new(PathBuf::from("/nonexistent")),
                container: ContainerOptions::default(),
                devcontainer: PathBuf::from("devcontainer"),
                idle_disconnect: Some(Duration::from_secs(60)),
                ssh_config: None,
            },
            registry,
            shown: Vec::new(),
            askpass: None,
            statuses,
            events,
            work: JoinSet::new(),
        };
        service.command(RemoteCommand::Shown(vec![shown_host]));
        service.close_idle();
        while service.work.join_next().await.is_some() {}
        let [shown, idle] = &envs;
        assert_eq!((shown.disconnects(), idle.disconnects()), (0, 1));
        // Once no window shows its files, it closes too.
        service.command(RemoteCommand::Shown(Vec::new()));
        service.close_idle();
        while service.work.join_next().await.is_some() {}
        assert_eq!(shown.disconnects(), 1);
    }

    #[test]
    fn long_log_lines_are_clipped_at_a_character_boundary() {
        let line = "é".repeat(LOG_LINE_LIMIT);
        let clipped = clip(line);
        assert!(clipped.len() <= LOG_LINE_LIMIT + '…'.len_utf8());
        assert!(clipped.ends_with('…'));
    }

    #[tokio::test]
    async fn host_names_come_from_the_ssh_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");
        std::fs::write(&config, "Host a b\nHost *\n").expect("write");
        assert_eq!(read_ssh_hosts(&config).await, ["a", "b"]);
        assert!(read_ssh_hosts(&dir.path().join("missing")).await.is_empty());
    }
}
