//! Remote environments in the editor (design §10, plan M7): the state of each connection,
//! command lines that wait for an environment to connect, `:Remote` and `:Container`,
//! authentication prompts relayed from `ssh` (design Q1, G23), and the slow timer that checks
//! visible remote files for changes made by others (design §10.3).

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use zeroize::Zeroizing;

use super::Editor;
use super::tree::InputPurpose;
use super::wincmd::DirScope;
use crate::core::buffer::LoadState;
use crate::core::event::{Effect, TimerId};
use crate::core::keymap::KeyInput;
use crate::core::location::{EnvId, EnvPath, Location, RemoteName, RemotePath, SSH_SCHEME};
use crate::core::remote::{
    AskpassKind, AskpassPrompt, ContainerSummary, ContainerUp, EnvInfo, EnvState, RemoteCommand,
    RemoteEvent, Secret,
};

/// The timer that checks visible remote files for changes (design §10.3).
pub(super) const REMOTE_POLL_TIMER: TimerId = TimerId(60);

/// How often visible remote files are checked for changes made by others by default: remote
/// files are not watched, so a slow timer stands in (design §10.3, `[remote]
/// poll_interval_seconds`).
pub const DEFAULT_REMOTE_POLL: Duration = Duration::from_secs(15);

/// The most bytes of `:Container up`'s log kept in its buffer (design G28); the rest is
/// dropped with a note.
const CONTAINER_LOG_LIMIT: usize = 1 << 20;

/// Room reserved for a secret typed on the command line, so that typing it does not move the
/// text and leave copies of it in freed memory (G23).
const SECRET_CAPACITY: usize = 1024;

/// Why a file name could not become a location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Unlocated {
    /// The message to show.
    Message(String),
    /// The name needs the home or default directory of an environment that has not
    /// connected yet.
    Connect(EnvId),
}

/// What runs once an environment has connected.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pending {
    /// A command line that needed the environment.
    Line(String),
    /// A tab page to open at a remote name (`:Container attach` after the listing,
    /// `:Container up`), asked for outside any command line.
    Tab(String),
}

/// The remote environments the editor knows of.
#[derive(Debug)]
pub(super) struct RemoteState {
    /// Each environment's last known state, and what it reported when it connected.
    envs: HashMap<EnvId, (EnvState, EnvInfo)>,
    /// Host aliases of `~/.ssh/config`, for completion.
    hosts: Vec<String>,
    /// What runs once its environment has connected.
    pending: Vec<(EnvId, Pending)>,
    /// The environment a file name just needed, set while a command runs.
    awaiting: Option<EnvId>,
    /// The authentication prompt shown, and those waiting for the command line.
    askpass: Option<AskpassPrompt>,
    queued: VecDeque<AskpassPrompt>,
    /// `:Container attach` without a name waits for the list of containers.
    listing_containers: bool,
    /// `:Container up` runs; its log goes to this text.
    container_log: Option<String>,
    /// Whether the poll timer is set.
    poll_timer: bool,
    /// How often the poll timer runs.
    poll_interval: Duration,
}

impl RemoteState {
    /// The names of the remote environments vied has used, sorted, for completion.
    pub(super) fn env_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.envs.keys().map(ToString::to_string).collect();
        names.sort();
        names
    }

    /// No environments yet; visible remote files are checked every `poll_interval`.
    pub(super) fn new(poll_interval: Duration) -> Self {
        Self {
            envs: HashMap::new(),
            hosts: Vec::new(),
            pending: Vec::new(),
            awaiting: None,
            askpass: None,
            queued: VecDeque::new(),
            listing_containers: false,
            container_log: None,
            poll_timer: false,
            poll_interval,
        }
    }

    /// The host aliases for completion.
    pub(super) fn hosts(&self) -> &[String] {
        &self.hosts
    }
}

impl Editor {
    // ---------------------------------------------------------------------------------------
    // Environments.
    // ---------------------------------------------------------------------------------------

    /// The home directory of an environment, if known.
    pub(super) fn env_home(&self, env: &EnvId) -> Option<&EnvPath> {
        match env {
            EnvId::Local => self.home.as_ref(),
            _ => self.remote.envs.get(env)?.1.home.as_ref(),
        }
    }

    /// The default directory of a remote environment, if known: its working directory, or
    /// else its home.
    fn env_workdir(&self, env: &EnvId) -> Option<&EnvPath> {
        let info = &self.remote.envs.get(env)?.1;
        info.workdir.as_ref().or(info.home.as_ref())
    }

    /// The environment's name with its state, as the status line shows it
    /// (`ssh://build-01 [disconnected]`), or `None` for the local machine.
    #[must_use]
    pub fn env_label(&self, env: &EnvId) -> Option<String> {
        if env.is_local() {
            return None;
        }
        let state = self
            .remote
            .envs
            .get(env)
            .and_then(|(state, _)| state.label());
        Some(match state {
            Some(state) => format!("{env} [{state}]"),
            None => env.to_string(),
        })
    }

    /// Turns a remote location name into a location, if the environment's directories it
    /// needs are known.
    pub(super) fn locate_remote(&self, name: &RemoteName) -> Result<Location, Unlocated> {
        // Connected without reporting the directory: connecting again would not tell it.
        let connected = matches!(
            self.remote.envs.get(&name.env),
            Some((EnvState::Connected(_), _))
        );
        let connect = || {
            if connected {
                Unlocated::Message(format!(
                    "vied: {} did not tell its home directory",
                    name.env
                ))
            } else {
                Unlocated::Connect(name.env.clone())
            }
        };
        let path = match &name.path {
            RemotePath::Absolute(path) => super::files::join_lexically(b"/", path.as_bytes()),
            RemotePath::Home(rest) => {
                let home = self.env_home(&name.env).ok_or_else(connect)?;
                super::files::join_lexically(home.as_bytes(), rest.as_bytes())
            }
            RemotePath::Default => self
                .env_workdir(&name.env)
                .ok_or_else(connect)?
                .as_bytes()
                .to_vec(),
        };
        EnvPath::new(path)
            .map(|path| Location::new(name.env.clone(), path))
            .map_err(|error| Unlocated::Message(format!("vied: {error}")))
    }

    /// A file name needs `env` to connect first: the command running now runs again once it
    /// has (see [`Editor::run_ex`]).
    pub(super) fn await_env(&mut self, env: EnvId) {
        self.info(format!("vied: connecting to {env}"));
        self.remote.awaiting = Some(env);
    }

    /// After a command of `line` ran: if it needed an environment to connect, the line runs
    /// again once it has. Returns `true` if it waits.
    pub(super) fn line_waits_for_env(&mut self, line: &str) -> bool {
        let Some(env) = self.remote.awaiting.take() else {
            return false;
        };
        self.wait_for_env(env, Pending::Line(line.to_owned()));
        true
    }

    /// Runs `action` once `env` has connected, asking it to connect unless it is already.
    fn wait_for_env(&mut self, env: EnvId, action: Pending) {
        let connecting = self.remote.pending.iter().any(|(e, _)| *e == env);
        self.remote.pending.push((env.clone(), action));
        if !connecting {
            self.effects
                .push(Effect::Remote(Box::new(RemoteCommand::Connect(env))));
        }
    }

    /// News from the environment registry.
    pub(super) fn remote_event(&mut self, event: RemoteEvent) {
        match event {
            RemoteEvent::Status { env, state } => self.env_status(env, state),
            RemoteEvent::SshHosts(hosts) => self.remote.hosts = hosts,
            RemoteEvent::Askpass(prompt) => {
                self.remote.queued.push_back(prompt);
                self.next_askpass();
            }
            RemoteEvent::AskpassClosed { id } => self.askpass_closed(id),
            RemoteEvent::Containers(result) => self.containers_listed(result),
            RemoteEvent::ContainerUpLog(text) => self.container_log(&text),
            RemoteEvent::ContainerUpDone(result) => self.container_up_done(result),
        }
        self.redraw = true;
    }

    /// An environment's connection changed.
    fn env_status(&mut self, env: EnvId, state: EnvState) {
        let entry = self
            .remote
            .envs
            .entry(env.clone())
            .or_insert_with(|| (EnvState::Connecting, EnvInfo::default()));
        if let EnvState::Connected(info) = &state {
            entry.1 = info.clone();
        }
        entry.0 = state.clone();
        match state {
            EnvState::Connected(_) => {
                let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.remote.pending)
                    .into_iter()
                    .partition(|(e, _)| *e == env);
                self.remote.pending = waiting;
                // The "connecting" message gives way; a repeated report leaves messages alone.
                if !ready.is_empty() {
                    self.clear_message();
                }
                for (_, action) in ready {
                    match action {
                        Pending::Line(line) => self.run_ex(&line),
                        Pending::Tab(name) => self.open_env_tab(&name),
                    }
                }
                self.start_remote_poll();
            }
            EnvState::Failed { message } => {
                let had = self.remote.pending.len();
                self.remote.pending.retain(|(e, _)| *e != env);
                self.drop_askpass_of(&env);
                if had != self.remote.pending.len() || self.buffer_env_is(&env) {
                    self.error(format!("vied: cannot connect to {env}: {message}"));
                }
            }
            EnvState::Disconnected { reason } => {
                self.drop_askpass_of(&env);
                if self.buffer_env_is(&env) {
                    self.warn(format!("vied: {env} disconnected: {reason}"));
                }
            }
            EnvState::Connecting => {}
        }
    }

    /// Whether the current buffer's file is in `env`.
    fn buffer_env_is(&self, env: &EnvId) -> bool {
        self.current_buffer()
            .and_then(|b| b.location())
            .is_some_and(|l| l.env == *env)
    }

    /// The environment of the current buffer's file, or else of the current directory.
    fn current_env(&self) -> EnvId {
        self.current_buffer()
            .and_then(|b| b.location())
            .map(|l| l.env.clone())
            .or_else(|| self.current_dir().map(|d| d.env.clone()))
            .unwrap_or_default()
    }

    // ---------------------------------------------------------------------------------------
    // Commands.
    // ---------------------------------------------------------------------------------------

    /// `:Remote`, `:Remote ssh {host}`, `:Remote reconnect [env]`, `:Remote disconnect [env]`
    /// (design §10.1, §10.3).
    pub(super) fn ex_remote(&mut self, args: &str) {
        let args = args.trim();
        let (action, rest) = match args.split_once(char::is_whitespace) {
            Some((action, rest)) => (action, rest.trim()),
            None => (args, ""),
        };
        match action {
            "" | "list" if rest.is_empty() => self.list_envs(),
            "ssh" if !rest.is_empty() => {
                let name = if rest.starts_with(SSH_SCHEME) {
                    rest.to_owned()
                } else {
                    format!("{SSH_SCHEME}{rest}")
                };
                self.open_env_tab(&name);
            }
            "reconnect" | "disconnect" => {
                let env = match self.env_argument(rest) {
                    Some(env) => env,
                    None => return,
                };
                let command = if action == "reconnect" {
                    RemoteCommand::Reconnect(env)
                } else {
                    RemoteCommand::Disconnect(env)
                };
                self.effects.push(Effect::Remote(Box::new(command)));
            }
            _ => self.error(format!(
                "vied: :Remote {args}: use ssh {{host}}, reconnect, disconnect, or list"
            )),
        }
    }

    /// The environment a `:Remote` command names, or that of the current buffer or
    /// directory; `None` (after an error) for the local machine.
    fn env_argument(&mut self, text: &str) -> Option<EnvId> {
        let env = if text.is_empty() {
            self.current_env()
        } else {
            match RemoteName::parse(text) {
                Ok(Some(name)) => name.env,
                Ok(None) => match RemoteName::parse(&format!("{SSH_SCHEME}{text}")) {
                    Ok(Some(name)) => name.env,
                    Ok(None) => EnvId::Local,
                    Err(error) => {
                        self.error(format!("vied: {error}"));
                        return None;
                    }
                },
                Err(error) => {
                    self.error(format!("vied: {error}"));
                    return None;
                }
            }
        };
        if env.is_local() {
            self.error("vied: the local machine has no connection");
            return None;
        }
        Some(env)
    }

    /// `:Remote` lists the remote environments and their states.
    fn list_envs(&mut self) {
        if self.remote.envs.is_empty() {
            self.info("vied: no remote environments");
            return;
        }
        let mut lines: Vec<String> = self
            .remote
            .envs
            .iter()
            .map(|(env, (state, _))| {
                let state = match state {
                    EnvState::Connecting => "connecting".to_owned(),
                    EnvState::Connected(_) => "connected".to_owned(),
                    EnvState::Disconnected { reason } => format!("disconnected: {reason}"),
                    EnvState::Failed { message } => format!("failed: {message}"),
                };
                format!("{env}  {state}")
            })
            .collect();
        lines.sort();
        self.info(lines.join("\n"));
    }

    /// Opens a tab page whose working location is `name`'s (`:Remote ssh`,
    /// `:Container attach`).
    fn open_env_tab(&mut self, name: &str) {
        let remote = match RemoteName::parse(name) {
            Ok(Some(remote)) => remote,
            Ok(None) => {
                self.error(format!("vied: not a remote location: {name}"));
                return;
            }
            Err(error) => {
                self.error(format!("vied: {error}"));
                return;
            }
        };
        let location = match self.locate_remote(&remote) {
            Ok(location) => location,
            Err(Unlocated::Connect(env)) => {
                // Not through the command line: this also runs for a service's answer.
                self.info(format!("vied: connecting to {env}"));
                self.wait_for_env(env, Pending::Tab(name.to_owned()));
                return;
            }
            Err(Unlocated::Message(message)) => {
                self.error(message);
                return;
            }
        };
        self.new_tab(self.tab_index + 1);
        self.previous_cwd = self.current_dir().cloned();
        self.set_dir(DirScope::Tab, location.clone());
        self.effects.push(Effect::CheckDirectory {
            location: location.clone(),
        });
        self.update_file_registers();
        self.info(location.to_string());
        self.redraw = true;
    }

    /// `:Container attach [name]` and `:Container up [config]` (design §10.4).
    pub(super) fn ex_container(&mut self, args: &str) {
        let args = args.trim();
        let (action, rest) = match args.split_once(char::is_whitespace) {
            Some((action, rest)) => (action, rest.trim()),
            None => (args, ""),
        };
        match action {
            "attach" if rest.is_empty() => {
                self.remote.listing_containers = true;
                self.effects
                    .push(Effect::Remote(Box::new(RemoteCommand::ListContainers)));
            }
            "attach" => {
                let name = rest.strip_prefix("container://").unwrap_or(rest);
                self.open_env_tab(&format!("container://{name}"));
            }
            "up" => self.container_up(rest),
            _ => self.error(format!(
                "vied: :Container {args}: use attach [name] or up [config]"
            )),
        }
    }

    /// The running containers arrived for `:Container attach`.
    fn containers_listed(&mut self, result: Result<Vec<ContainerSummary>, String>) {
        if !std::mem::take(&mut self.remote.listing_containers) {
            return;
        }
        match result {
            Err(message) => self.error(format!("vied: cannot list containers: {message}")),
            Ok(list) if list.is_empty() => self.info("vied: no running containers"),
            Ok(list) if list.len() == 1 => {
                if let Some(only) = list.first() {
                    let name = format!("container://{}", only.name);
                    self.open_env_tab(&name);
                }
            }
            Ok(list) => {
                let lines: Vec<String> = list
                    .iter()
                    .map(|c| match &c.local_folder {
                        Some(folder) => {
                            format!("{}  {}  (devcontainer of {folder})", c.name, c.image)
                        }
                        None => format!("{}  {}", c.name, c.image),
                    })
                    .chain(std::iter::once(
                        "Attach with :Container attach {name}".to_owned(),
                    ))
                    .collect();
                self.info(lines.join("\n"));
            }
        }
    }

    /// `:Container up [config]`: starts the devcontainer of the local working directory.
    fn container_up(&mut self, config: &str) {
        if self.remote.container_log.is_some() {
            self.error("vied: :Container up is already running");
            return;
        }
        let Some(dir) = self.current_dir().cloned() else {
            self.error("vied: :Container up needs a working directory");
            return;
        };
        if !dir.env.is_local() {
            self.error("vied: :Container up starts devcontainers of local folders");
            return;
        }
        let config = if config.is_empty() {
            None
        } else {
            match self.resolve_file(config) {
                Some(location) if location.env.is_local() => Some(location.path),
                Some(_) => {
                    self.error("vied: the devcontainer.json must be a local file");
                    return;
                }
                None => return,
            }
        };
        self.remote.container_log = Some(String::new());
        self.info(format!("vied: starting the devcontainer of {}", dir.path));
        self.effects
            .push(Effect::Remote(Box::new(RemoteCommand::ContainerUp {
                workspace: dir.path,
                config,
            })));
    }

    /// More of `:Container up`'s log: kept up to a limit and shown when it ends badly, with
    /// its last line on the command line meanwhile.
    fn container_log(&mut self, text: &str) {
        let Some(log) = self.remote.container_log.as_mut() else {
            return;
        };
        let room = CONTAINER_LOG_LIMIT.saturating_sub(log.len());
        if room > 0 {
            let mut cut = text.len().min(room);
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            log.push_str(text.get(..cut).unwrap_or_default());
            if cut < text.len() {
                log.push_str("\n[log cut at its limit]\n");
            }
        }
        if let Some(last) = text.lines().rev().find(|l| !l.trim().is_empty()) {
            let last = last.trim().to_owned();
            self.echo(format!("Container up: {last}"));
        }
    }

    /// `:Container up` ended: a tab page opens in the container's workspace, or the log is
    /// shown.
    fn container_up_done(&mut self, result: Result<ContainerUp, String>) {
        let log = self.remote.container_log.take().unwrap_or_default();
        match result {
            Ok(up) => {
                let mut name = format!("container://{}", up.container);
                if let Some(workspace) = up.workspace.filter(|w| w.starts_with('/')) {
                    name.push_str(&workspace);
                }
                self.open_env_tab(&name);
            }
            Err(message) => {
                let mut lines: Vec<(super::MessageKind, String)> = log
                    .lines()
                    .map(|l| (super::MessageKind::Info, l.to_owned()))
                    .collect();
                lines.push((
                    super::MessageKind::Error,
                    format!("vied: :Container up failed: {message}"),
                ));
                self.open_output(lines);
                self.failed = true;
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // Authentication prompts.
    // ---------------------------------------------------------------------------------------

    /// Shows the next authentication prompt once the command line is free: in Normal mode,
    /// with no other question or line being asked for.
    pub(super) fn next_askpass(&mut self) {
        if self.remote.askpass.is_some()
            || self.mode != crate::core::edit::Mode::Normal
            || self.prompt.is_some()
            || self.input.is_some()
        {
            return;
        }
        let Some(prompt) = self.remote.queued.pop_front() else {
            return;
        };
        // The prompt names the connection it is for (G23).
        let question = format!("{}: {}", prompt.env, prompt.text.trim_end());
        match prompt.kind {
            AskpassKind::Notice => {
                self.info(question);
                self.remote.askpass = Some(prompt);
            }
            AskpassKind::Secret | AskpassKind::Confirm => {
                let hidden = prompt.kind == AskpassKind::Secret;
                let id = prompt.id;
                self.remote.askpass = Some(prompt);
                self.ask_input(
                    format!("{question} "),
                    String::with_capacity(SECRET_CAPACITY),
                    InputPurpose::Askpass { id, hidden },
                );
            }
        }
    }

    /// The answer to an authentication prompt: `None` if it was cancelled.
    pub(super) fn askpass_answered(&mut self, id: u64, answer: Option<Zeroizing<String>>) {
        if self.remote.askpass.as_ref().is_some_and(|p| p.id == id) {
            self.remote.askpass = None;
        }
        self.effects
            .push(Effect::Remote(Box::new(RemoteCommand::AskpassAnswer {
                id,
                answer: answer.map(Secret::new),
            })));
        self.next_askpass();
    }

    /// Whether an authentication prompt is asking on the command line.
    pub(super) fn askpass_input_active(&self) -> bool {
        self.input
            .as_ref()
            .is_some_and(|i| matches!(i.purpose, InputPurpose::Askpass { .. }))
    }

    /// A key typed at an authentication prompt. It goes to the prompt at once, past the keys
    /// that wait in the typeahead: those may wait for a file that is read over the very
    /// connection that asks, which would never be made. The keys held before the prompt stay
    /// held, and are never taken as the answer; they run once the prompt is gone and nothing
    /// holds them.
    pub(super) fn askpass_key(&mut self, key: KeyInput) {
        // A `<C-c>` typed now cancels the prompt, and interrupts nothing that runs later.
        let _ = self.take_interrupt();
        self.key_typed = true;
        self.process_key(key);
        self.after_key();
        if !self.askpass_input_active() {
            self.run_typeahead();
        }
    }

    /// A prompt is no longer wanted.
    fn askpass_closed(&mut self, id: u64) {
        self.remote.queued.retain(|p| p.id != id);
        if self.remote.askpass.as_ref().is_some_and(|p| p.id == id) {
            self.remote.askpass = None;
            if self.input.as_ref().is_some_and(
                |i| matches!(i.purpose, InputPurpose::Askpass { id: i, .. } if i == id),
            ) {
                // The typed text is cleared with the prompt.
                let typed = Zeroizing::new(std::mem::take(&mut self.command_line));
                drop(typed);
                self.input = None;
                self.mode = crate::core::edit::Mode::Normal;
            }
            self.clear_message();
        }
        self.next_askpass();
        if !self.askpass_input_active() {
            self.run_typeahead();
        }
    }

    /// Drops the prompts of an environment whose connection ended.
    fn drop_askpass_of(&mut self, env: &EnvId) {
        let ids: Vec<u64> = self
            .remote
            .queued
            .iter()
            .chain(self.remote.askpass.iter())
            .filter(|p| p.env == *env)
            .map(|p| p.id)
            .collect();
        for id in ids {
            self.askpass_closed(id);
        }
    }

    /// Whether the command line hides what is typed (a password).
    #[must_use]
    pub fn command_line_hidden(&self) -> bool {
        self.input
            .as_ref()
            .is_some_and(|i| matches!(i.purpose, InputPurpose::Askpass { hidden: true, .. }))
    }

    // ---------------------------------------------------------------------------------------
    // Changes made by others.
    // ---------------------------------------------------------------------------------------

    /// Sets the poll timer if it is not set.
    fn start_remote_poll(&mut self) {
        if !self.remote.poll_timer {
            self.remote.poll_timer = true;
            self.effects.push(Effect::SetTimer {
                id: REMOTE_POLL_TIMER,
                after: self.remote.poll_interval,
            });
        }
    }

    /// The poll timer: checks the remote files the windows of the current tab page show,
    /// as the file service's watcher does for local files.
    pub(super) fn remote_poll_timer(&mut self) {
        self.remote.poll_timer = false;
        let mut buffers: Vec<_> = self
            .tab
            .windows
            .values()
            .map(|window| window.buffer())
            .chain(std::iter::once(self.window.buffer()))
            .collect();
        buffers.sort();
        buffers.dedup();
        let mut any = false;
        for buffer in buffers {
            let Some(buf) = self.buffers.get(buffer) else {
                continue;
            };
            let Some(location) = buf.location().filter(|l| !l.env.is_local()) else {
                continue;
            };
            any = true;
            let connected = matches!(
                self.remote.envs.get(&location.env),
                Some((EnvState::Connected(_), _))
            );
            let writing = self.is_writing(buffer);
            if !connected
                || writing
                || buf.load_state() != LoadState::Loaded
                || self.reloading.contains(&buffer)
            {
                continue;
            }
            if let Some(expected) = buf.seen_fingerprint() {
                self.effects.push(Effect::CheckFile {
                    buffer,
                    location: location.clone(),
                    expected,
                });
            }
        }
        if any
            || self
                .remote
                .envs
                .values()
                .any(|(s, _)| matches!(s, EnvState::Connected(_)))
        {
            self.start_remote_poll();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{editor_with_config, files_config, keys};
    use super::*;
    use crate::core::event::{Event, ServiceMessage, ShellJob};
    use crate::core::registers::RegisterName;

    fn host() -> EnvId {
        "ssh://build".parse().expect("an ssh id")
    }

    fn path(text: &str) -> EnvPath {
        EnvPath::new(text).expect("an absolute path")
    }

    fn remote(editor: &mut Editor, event: RemoteEvent) -> Vec<Effect> {
        editor.handle(Event::Service(ServiceMessage::Remote(Box::new(event))))
    }

    fn connected(editor: &mut Editor, env: &EnvId) -> Vec<Effect> {
        let info = EnvInfo {
            home: Some(path("/home/b")),
            workdir: Some(path("/home/b")),
        };
        remote(
            editor,
            RemoteEvent::Status {
                env: env.clone(),
                state: EnvState::Connected(info),
            },
        )
    }

    fn loads(effects: &[Effect]) -> Vec<Location> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::LoadFile { location, .. } => Some(location.clone()),
                _ => None,
            })
            .collect()
    }

    fn remote_commands(effects: &[Effect]) -> Vec<RemoteCommand> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Remote(command) => Some((**command).clone()),
                _ => None,
            })
            .collect()
    }

    fn shell_jobs(effects: &[Effect]) -> Vec<ShellJob> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::RunShell(job) => Some((**job).clone()),
                _ => None,
            })
            .collect()
    }

    fn message(editor: &Editor) -> String {
        editor
            .message()
            .map(|m| m.text().to_owned())
            .unwrap_or_default()
    }

    fn prompt(id: u64, kind: AskpassKind) -> RemoteEvent {
        RemoteEvent::Askpass(AskpassPrompt {
            id,
            env: host(),
            text: "build's password: ".to_owned(),
            kind,
        })
    }

    #[test]
    fn a_name_in_the_remote_home_waits_for_the_connection_then_opens() {
        let (mut editor, _) = editor_with_config("", files_config());
        let effects = keys(&mut editor, ":e ssh://build/~/notes.md<CR>");
        assert!(
            loads(&effects).is_empty(),
            "nothing is read before the home is known"
        );
        assert_eq!(remote_commands(&effects), [RemoteCommand::Connect(host())]);
        assert!(message(&editor).contains("connecting to ssh://build"));
        let effects = connected(&mut editor, &host());
        assert_eq!(
            loads(&effects),
            [Location::new(host(), path("/home/b/notes.md"))]
        );
        // A second report of the same connection opens nothing again.
        assert!(loads(&connected(&mut editor, &host())).is_empty());
    }

    #[test]
    fn an_absolute_remote_name_opens_at_once() {
        let (mut editor, _) = editor_with_config("", files_config());
        let effects = keys(&mut editor, ":e ssh://build/etc/hosts<CR>");
        assert_eq!(loads(&effects), [Location::new(host(), path("/etc/hosts"))]);
        assert!(remote_commands(&effects).is_empty());
    }

    #[test]
    fn a_failed_connection_drops_the_waiting_command_and_says_why() {
        let (mut editor, _) = editor_with_config("", files_config());
        let _ = keys(&mut editor, ":e ssh://build/~/x<CR>");
        let failed = EnvState::Failed {
            message: "Permission denied (publickey)".to_owned(),
        };
        let _ = remote(
            &mut editor,
            RemoteEvent::Status {
                env: host(),
                state: failed,
            },
        );
        assert!(message(&editor).contains("cannot connect to ssh://build: Permission denied"));
        assert!(
            loads(&connected(&mut editor, &host())).is_empty(),
            "the command was dropped"
        );
    }

    #[test]
    fn a_connection_without_a_home_fails_instead_of_connecting_again() {
        let (mut editor, _) = editor_with_config("", files_config());
        let _ = remote(
            &mut editor,
            RemoteEvent::Status {
                env: host(),
                state: EnvState::Connected(EnvInfo::default()),
            },
        );
        let effects = keys(&mut editor, ":e ssh://build/~/x<CR>");
        assert!(remote_commands(&effects).is_empty());
        assert!(message(&editor).contains("did not tell its home directory"));
    }

    #[test]
    fn a_password_prompt_hides_what_is_typed_and_sends_it_once() {
        let (mut editor, _) = editor_with_config("", files_config());
        let _ = remote(&mut editor, prompt(7, AskpassKind::Secret));
        assert!(editor.command_line_hidden());
        let _ = keys(&mut editor, "hunter2");
        assert_eq!(editor.command_line(), "", "the typed text is never shown");
        let effects = keys(&mut editor, "<CR>");
        let answers: Vec<_> = remote_commands(&effects)
            .into_iter()
            .filter_map(|c| match c {
                RemoteCommand::AskpassAnswer { id, answer } => {
                    Some((id, answer.map(|s| s.expose().to_owned())))
                }
                _ => None,
            })
            .collect();
        assert_eq!(answers, [(7, Some("hunter2".to_owned()))]);
        assert!(!editor.command_line_hidden());
        assert_eq!(editor.mode(), crate::core::edit::Mode::Normal);
    }

    /// Regression: keys wait while the window's file is read, and the read of a remote file
    /// waited for the password, so the password could not be typed and vied hung.
    #[test]
    fn a_password_can_be_typed_while_the_remote_file_it_is_for_is_read() {
        let (mut editor, _) = editor_with_config("", files_config());
        let opened = keys(&mut editor, ":e ssh://build/etc/hosts<CR>");
        let envs: Vec<EnvId> = loads(&opened).into_iter().map(|l| l.env).collect();
        assert_eq!(envs, [host()]);
        // Typed before the prompt: held for the file, and never taken as the password.
        let _ = keys(&mut editor, "ix");
        let _ = remote(&mut editor, prompt(4, AskpassKind::Secret));
        assert!(editor.command_line_hidden());
        let effects = keys(&mut editor, "pw<CR>");
        let answers: Vec<_> = remote_commands(&effects)
            .into_iter()
            .filter_map(|c| match c {
                RemoteCommand::AskpassAnswer { id, answer } => {
                    Some((id, answer.map(|s| s.expose().to_owned())))
                }
                _ => None,
            })
            .collect();
        assert_eq!(answers, [(4, Some("pw".to_owned()))]);
        assert!(!editor.command_line_hidden());
        // Once read, the file takes the keys held for it.
        super::super::tests::answer_reads(&mut editor, opened);
        assert_eq!(editor.mode(), crate::core::edit::Mode::Insert);
        let text = editor
            .current_buffer()
            .map(|b| b.text().contents())
            .unwrap_or_default();
        assert_eq!(text, "xhosts");
    }

    #[test]
    fn escape_cancels_a_prompt() {
        let (mut editor, _) = editor_with_config("", files_config());
        let _ = remote(&mut editor, prompt(3, AskpassKind::Confirm));
        assert!(
            !editor.command_line_hidden(),
            "a question shows what is typed"
        );
        let effects = keys(&mut editor, "ye<Esc>");
        assert_eq!(
            remote_commands(&effects),
            [RemoteCommand::AskpassAnswer {
                id: 3,
                answer: None
            }]
        );
    }

    #[test]
    fn what_is_typed_at_a_password_prompt_is_not_recorded_in_a_macro() {
        let (mut editor, _) = editor_with_config("", files_config());
        let _ = keys(&mut editor, "qa");
        let _ = remote(&mut editor, prompt(1, AskpassKind::Secret));
        let _ = keys(&mut editor, "s3cret<CR>q");
        let recorded = editor
            .registers()
            .get(RegisterName::from_char('a').expect("a register"))
            .map(|v| v.text())
            .unwrap_or_default();
        assert!(!recorded.contains("s3cret"), "recorded {recorded:?}");
    }

    #[test]
    fn prompts_wait_for_the_command_line_and_go_away_when_withdrawn() {
        let (mut editor, _) = editor_with_config("", files_config());
        let _ = keys(&mut editor, ":");
        let _ = remote(&mut editor, prompt(1, AskpassKind::Secret));
        assert!(
            !editor.command_line_hidden(),
            "the command line being typed is left alone"
        );
        let _ = keys(&mut editor, "<Esc>");
        assert!(
            editor.command_line_hidden(),
            "shown once the command line is free"
        );
        let _ = keys(&mut editor, "abc");
        let _ = remote(&mut editor, RemoteEvent::AskpassClosed { id: 1 });
        assert!(!editor.command_line_hidden());
        assert_eq!(editor.mode(), crate::core::edit::Mode::Normal);
    }

    #[test]
    fn a_remote_tab_page_resolves_names_and_runs_commands_there() {
        let (mut editor, _) = editor_with_config("", files_config());
        let effects = keys(&mut editor, ":Remote ssh build<CR>");
        assert_eq!(remote_commands(&effects), [RemoteCommand::Connect(host())]);
        let effects = connected(&mut editor, &host());
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::CheckDirectory { location } if *location == Location::new(host(), path("/home/b"))
        )));
        assert_eq!(editor.tab_count(), 2);
        let effects = keys(&mut editor, ":e src/main.rs<CR>");
        assert_eq!(
            loads(&effects),
            [Location::new(host(), path("/home/b/src/main.rs"))]
        );
        super::super::tests::answer_reads(&mut editor, effects);
        // `~` is the remote home, and an absolute path stays on the host.
        let effects = keys(&mut editor, ":e ~/.profile<CR>");
        assert_eq!(
            loads(&effects),
            [Location::new(host(), path("/home/b/.profile"))]
        );
        super::super::tests::answer_reads(&mut editor, effects);
        let effects = keys(&mut editor, ":!ls<CR>");
        let jobs = shell_jobs(&effects);
        let job = jobs
            .first()
            .unwrap_or_else(|| panic!("no shell job: {:?} {effects:?}", message(&editor)));
        assert_eq!(
            (&job.env, job.cwd.clone(), job.shell.as_str()),
            (&host(), Some(path("/home/b")), "sh")
        );
    }

    #[test]
    fn the_shell_command_starts_the_remote_login_shell() {
        let (mut editor, _) = editor_with_config("", files_config());
        let _ = keys(&mut editor, ":Remote ssh build<CR>");
        let _ = connected(&mut editor, &host());
        let jobs = shell_jobs(&keys(&mut editor, ":shell<CR>"));
        let job = jobs.first().expect("a shell job");
        assert_eq!(job.shell, "sh");
        assert_eq!(
            job.command.as_deref(),
            Some(super::super::shell::REMOTE_LOGIN_SHELL)
        );
    }

    #[test]
    fn the_status_label_shows_the_connections_state() {
        let (mut editor, _) = editor_with_config("", files_config());
        assert_eq!(editor.env_label(&EnvId::Local), None);
        assert_eq!(editor.env_label(&host()).as_deref(), Some("ssh://build"));
        let _ = connected(&mut editor, &host());
        assert_eq!(editor.env_label(&host()).as_deref(), Some("ssh://build"));
        let _ = remote(
            &mut editor,
            RemoteEvent::Status {
                env: host(),
                state: EnvState::Disconnected {
                    reason: "idle".to_owned(),
                },
            },
        );
        assert_eq!(
            editor.env_label(&host()).as_deref(),
            Some("ssh://build [disconnected]")
        );
    }

    #[test]
    fn visible_remote_files_are_checked_on_a_timer() {
        let (mut editor, _) = editor_with_config("", files_config());
        let effects = connected(&mut editor, &host());
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::SetTimer { id, .. } if *id == REMOTE_POLL_TIMER
        )));
        let effects = keys(&mut editor, ":e ssh://build/etc/hosts<CR>");
        let Some(Effect::LoadFile { buffer, .. }) = effects
            .iter()
            .find(|e| matches!(e, Effect::LoadFile { .. }))
            .cloned()
        else {
            panic!("the file is read");
        };
        super::super::tests::classify(&mut editor, buffer);
        let file = crate::core::event::LoadedFile {
            text: crate::core::text::Text::from("127.0.0.1 localhost\n"),
            metadata: crate::core::buffer::FileMetadata {
                end_of_line: true,
                fingerprint: Some(crate::core::buffer::Fingerprint {
                    size: 20,
                    modified: None,
                    hash: Some([1; 32]),
                }),
                ..crate::core::buffer::FileMetadata::default()
            },
            bytes: 20,
        };
        let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(file),
        }));
        let effects = editor.handle(Event::Timer(REMOTE_POLL_TIMER));
        assert!(
            effects.iter().any(|e| matches!(
                e,
                Effect::CheckFile { location, .. } if location.env == host()
            )),
            "{effects:?}"
        );
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::SetTimer { id, .. } if *id == REMOTE_POLL_TIMER
        )));
    }

    #[test]
    fn attaching_to_the_only_container_opens_it() {
        let (mut editor, _) = editor_with_config("", files_config());
        let effects = keys(&mut editor, ":Container attach<CR>");
        assert_eq!(remote_commands(&effects), [RemoteCommand::ListContainers]);
        let effects = remote(
            &mut editor,
            RemoteEvent::Containers(Ok(vec![ContainerSummary {
                name: "web".to_owned(),
                image: "alpine".to_owned(),
                local_folder: None,
            }])),
        );
        let web: EnvId = "container://web".parse().expect("a container id");
        assert_eq!(remote_commands(&effects), [RemoteCommand::Connect(web)]);
    }

    #[test]
    fn container_up_opens_the_workspace_or_shows_the_log() {
        let (mut editor, _) = editor_with_config("", files_config());
        let effects = keys(&mut editor, ":Container up<CR>");
        assert_eq!(
            remote_commands(&effects),
            [RemoteCommand::ContainerUp {
                workspace: path("/test"),
                config: None,
            }]
        );
        let _ = remote(
            &mut editor,
            RemoteEvent::ContainerUpLog("Step 1/3\n".to_owned()),
        );
        assert!(message(&editor).contains("Step 1/3"));
        let effects = remote(
            &mut editor,
            RemoteEvent::ContainerUpDone(Ok(ContainerUp {
                container: "proj".to_owned(),
                workspace: Some("/workspaces/proj".to_owned()),
            })),
        );
        let proj: EnvId = "container://proj".parse().expect("a container id");
        assert!(
            effects.iter().any(|e| matches!(
                e,
                Effect::CheckDirectory { location }
                    if *location == Location::new(proj.clone(), path("/workspaces/proj"))
            )),
            "{effects:?}"
        );
    }

    #[test]
    fn remote_hosts_and_actions_complete() {
        let (mut editor, _) = editor_with_config("", files_config());
        let _ = remote(
            &mut editor,
            RemoteEvent::SshHosts(vec!["build".to_owned(), "bastion".to_owned()]),
        );
        let _ = keys(&mut editor, ":Remote ssh bu<Tab>");
        assert_eq!(editor.command_line(), "Remote ssh build");
        let _ = keys(&mut editor, "<Esc>:e ssh://ba<Tab>");
        assert_eq!(editor.command_line(), "e ssh://bastion");
        let _ = keys(&mut editor, "<Esc>:Container a<Tab>");
        assert_eq!(editor.command_line(), "Container attach");
    }
}
