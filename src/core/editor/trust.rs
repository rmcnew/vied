//! Project trust in the editor (design §17.1, D29, plan M5.1): the question vied asks before a
//! project's language servers start or its `.vied/config.toml` applies, `:Trust`, and the
//! project configuration.
//!
//! The question lists the language servers that would start and every command the project
//! configuration sets (design G21). "Not now", the default, keeps the project untrusted for
//! this session; "Trust" and "Don't trust" are kept in the state file at once. A trusted
//! project's configuration applies only while its hash matches the one the user approved; a
//! changed file is ignored until `:Trust` approves it again.

use std::collections::VecDeque;

use super::files::{Prompt, PromptChoice, PromptPurpose};
use super::{Editor, MessageKind};
use crate::core::event::Effect;
use crate::core::location::{EnvId, EnvPath};
use crate::core::trust::{ProjectConfigFile, SavedTrust, TrustDecision, TrustStore};

/// The most lines of a project configuration the question shows.
const SHOWN_CONFIG_LINES: usize = 20;

/// The editor's trust state.
#[derive(Debug, Default)]
pub(super) struct TrustState {
    /// The decisions, as the state file keeps them.
    pub(super) store: TrustStore,
    /// Roots the user answered "Not now" for in this session.
    declined: Vec<(EnvId, EnvPath)>,
    /// Questions waiting for the prompt to be free.
    queue: VecDeque<(EnvId, EnvPath)>,
    /// The project configuration found from the working directory, if any.
    pub(super) project: Option<ProjectConfigFile>,
    /// Whether the project configuration applies (it is trusted and approved).
    pub(super) project_applied: bool,
}

impl Editor {
    /// The decision that covers `path`: `Some(true)` if trusted, `Some(false)` if not (also
    /// for this session only), `None` if undecided.
    pub(super) fn trust_of(&self, env: EnvId, path: &EnvPath) -> Option<bool> {
        let declined = self.trust.declined.iter().any(|(e, root)| {
            *e == env
                && path.as_bytes().starts_with(root.as_bytes())
                && (path.as_bytes().len() == root.as_bytes().len()
                    || path.as_bytes().get(root.as_bytes().len()) == Some(&b'/'))
        });
        if declined {
            return Some(false);
        }
        self.trust
            .store
            .lookup(env, path)
            .map(|r| r.decision == TrustDecision::Trusted)
    }

    /// The trust records, for the state file.
    pub(super) fn trust_records(&self) -> Vec<SavedTrust> {
        self.trust.store.records().to_vec()
    }

    /// The state file was read: its trust decisions are known now, and the project
    /// configuration is looked for.
    pub(super) fn trust_state_loaded(&mut self, records: &[SavedTrust]) {
        if self.lsp.trust_known {
            return;
        }
        // Decisions made before the file was read (none can be) are newer than the file's.
        let mine = self.trust.store.records().to_vec();
        self.trust.store = TrustStore::new(crate::core::trust::merge_trust(records, &mine));
        self.lsp.trust_known = true;
        if let Some(dir) = self.current_dir().cloned() {
            self.effects.push(Effect::FindProjectConfig { dir });
        }
    }

    /// Asks whether to trust a project, now or once the prompt is free.
    pub(super) fn ask_trust(&mut self, env: EnvId, root: &EnvPath) {
        let entry = (env, root.clone());
        if !self.trust.queue.contains(&entry) {
            self.trust.queue.push_back(entry);
        }
        self.next_trust_question();
    }

    /// Asks the next waiting trust question, if the prompt is free.
    pub(super) fn next_trust_question(&mut self) {
        if self.prompt.is_some() {
            return;
        }
        let Some((env, root)) = self.trust.queue.pop_front() else {
            return;
        };
        let mut message = format!("Trust the project {root}?");
        let servers: Vec<String> = self
            .lsp
            .waiting
            .get(&(env, root.clone()))
            .into_iter()
            .flatten()
            .filter_map(|(_, key)| self.lsp.config.server(&key.name))
            .map(|s| format!("{} ({})", s.name, s.command_line()))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if !servers.is_empty() {
            message.push_str(&format!(
                "\nLanguage servers that can run the project's code would start: {}.",
                servers.join(", ")
            ));
        }
        if let Some(project) = self.trust.project.as_ref().filter(|p| p.root == root) {
            message.push_str(&format!("\n{} would apply.", project.path));
            if project.commands.is_empty() {
                message.push_str(" It sets no commands.");
            } else {
                message.push_str(" It sets these commands:");
                for command in &project.commands {
                    message.push_str(&format!("\n  {command}"));
                }
            }
        }
        message.push_str(
            "\nAn untrusted project gets editing, highlighting, and search, but no language \
             servers and no project configuration.",
        );
        let choices = vec![
            PromptChoice {
                label: "Not now".into(),
                key: 'n',
            },
            PromptChoice {
                label: "Trust".into(),
                key: 't',
            },
            PromptChoice {
                label: "Don't trust".into(),
                key: 'd',
            },
        ];
        self.ask(
            Prompt { message, choices },
            PromptPurpose::Trust { env, root },
        );
    }

    /// The user answered a trust question: 0 "Not now", 1 "Trust", 2 "Don't trust".
    pub(super) fn trust_answered(&mut self, env: EnvId, root: EnvPath, picked: usize) {
        self.lsp.asking.remove(&(env, root.clone()));
        let waiting = self
            .lsp
            .waiting
            .remove(&(env, root.clone()))
            .unwrap_or_default();
        match picked {
            1 => {
                let approved = self.trust.project.clone().filter(|p| p.root == root);
                let hash = approved.as_ref().map(|p| p.hash.clone());
                let time = self.wall_time();
                self.trust
                    .store
                    .decide(env, &root, TrustDecision::Trusted, hash, time);
                self.save_state_now(approved);
                self.trust.declined.retain(|d| *d != (env, root.clone()));
                for (buffer, key) in waiting {
                    self.lsp_attach(buffer, key);
                }
                self.apply_project_config_if_approved();
                self.info(format!("vied: {root} is trusted"));
            }
            2 => {
                let time = self.wall_time();
                self.trust
                    .store
                    .decide(env, &root, TrustDecision::Untrusted, None, time);
                self.save_state_now(None);
                self.mark_untrusted(&waiting, &root);
            }
            _ => {
                self.trust.declined.push((env, root.clone()));
                self.mark_untrusted(&waiting, &root);
            }
        }
        self.next_trust_question();
    }

    fn mark_untrusted(
        &mut self,
        waiting: &[(
            crate::core::buffer::BufferId,
            crate::core::lsp::protocol::ServerKey,
        )],
        root: &EnvPath,
    ) {
        use super::lsp::Unattached;
        for (buffer, key) in waiting {
            if let Some(state) = self.lsp.buffers.get_mut(buffer) {
                state.unattached.retain(
                    |u| !matches!(u, Unattached::Asking { server, .. } if *server == key.name),
                );
                state.unattached.push(Unattached::NotTrusted {
                    server: key.name.clone(),
                    root: root.clone(),
                });
            }
        }
    }

    /// Writes the state file now, so that a trust decision outlives a crash; with the project
    /// configuration just approved, if any, whose copy is kept.
    fn save_state_now(&mut self, approved: Option<ProjectConfigFile>) {
        let state = self.saved_state();
        let limit = self.history_limit();
        self.effects.push(Effect::SaveState {
            state: Box::new(state),
            limit,
            approved: approved.map(Box::new),
        });
    }

    /// The project configuration was looked for.
    pub(super) fn project_config_found(&mut self, found: Option<ProjectConfigFile>) {
        let Some(project) = found else {
            return;
        };
        let root = project.root.clone();
        self.trust.project = Some(project);
        let record = self.trust.store.lookup(EnvId::Local, &root).cloned();
        let declined = self.trust_of(EnvId::Local, &root) == Some(false);
        match record {
            Some(r) if r.decision == TrustDecision::Trusted => {
                if !self.apply_project_config_if_approved() {
                    self.set_message(
                        MessageKind::Warning,
                        format!(
                            "vied: {} is not approved or changed since it was; :Trust shows \
                             it",
                            self.trust
                                .project
                                .as_ref()
                                .map(|p| p.path.to_string())
                                .unwrap_or_default()
                        ),
                    );
                }
            }
            _ if declined => {}
            Some(_) => {}
            None => self.ask_trust(EnvId::Local, &root),
        }
    }

    /// Applies the project configuration if its project is trusted and its hash is the one
    /// approved; returns whether it applies.
    fn apply_project_config_if_approved(&mut self) -> bool {
        let Some(project) = self.trust.project.clone() else {
            return false;
        };
        let approved = self
            .trust
            .store
            .lookup(EnvId::Local, &project.root)
            .is_some_and(|r| {
                r.decision == TrustDecision::Trusted
                    && r.config_hash.as_deref() == Some(&project.hash)
            });
        if !approved {
            return false;
        }
        self.trust.project_applied = true;
        self.reload_config_with_project();
        true
    }

    /// Reads the configuration again, with the project configuration over it if it applies.
    pub(super) fn reload_config_with_project(&mut self) {
        let project = self
            .trust
            .project
            .clone()
            .filter(|_| self.trust.project_applied)
            .map(Box::new);
        match self.config_file.clone() {
            Some(path) => self.effects.push(Effect::LoadConfig { path, project }),
            None if project.is_some() => {
                // Without a user configuration file, the project configuration alone.
                if let Some(path) = project.as_ref().map(|p| p.path.clone()) {
                    self.effects.push(Effect::LoadConfig { path, project });
                }
            }
            None => self.error("vied: the configuration file is not known"),
        }
    }

    /// The project root `:Trust` acts on: `dir` if given, else the project of the project
    /// configuration, else the root of the current buffer's language servers, else the
    /// working directory.
    fn trust_target(&mut self, dir: Option<&str>) -> Option<EnvPath> {
        if let Some(dir) = dir {
            return self.resolve_file(dir).map(|l| l.path);
        }
        if let Some(project) = &self.trust.project {
            return Some(project.root.clone());
        }
        let buffer = self.window.buffer();
        if let Some(state) = self.lsp.buffers.get(&buffer) {
            if let Some(a) = state.attachments.first() {
                return Some(a.key.root.clone());
            }
            for u in &state.unattached {
                if let super::lsp::Unattached::NotTrusted { root, .. }
                | super::lsp::Unattached::Asking { root, .. } = u
                {
                    return Some(root.clone());
                }
            }
        }
        self.current_dir().cloned()
    }

    /// `:Trust [dir]`, `:Trust show`, `:Trust revoke [dir]` (design §17.1).
    pub(super) fn ex_trust(&mut self, args: &str) {
        let args = args.trim();
        let (action, rest) = match args.split_once(char::is_whitespace) {
            Some((action, rest)) => (action, Some(rest.trim()).filter(|r| !r.is_empty())),
            None => (args, None),
        };
        match action {
            "show" if rest.is_none() => self.trust_show(),
            "show" => self.error(format!("E488: Trailing characters: {}", rest.unwrap_or(""))),
            "revoke" => {
                let Some(root) = self.trust_target(rest) else {
                    return;
                };
                self.trust_revoke(&root);
            }
            "" => {
                let Some(root) = self.trust_target(None) else {
                    return;
                };
                self.trust_ask_now(root);
            }
            dir => {
                let target = match rest {
                    Some(more) => format!("{dir} {more}"),
                    None => dir.to_string(),
                };
                let Some(root) = self.trust_target(Some(&target)) else {
                    return;
                };
                self.trust_ask_now(root);
            }
        }
    }

    /// `:Trust`: shows the project configuration, if it is the project's, and asks.
    fn trust_ask_now(&mut self, root: EnvPath) {
        self.trust.declined.retain(|(_, r)| *r != root);
        if let Some(project) = self.trust.project.as_ref().filter(|p| p.root == root) {
            let mut lines = vec![format!("{}:", project.path)];
            let all: Vec<&str> = project.text.lines().collect();
            lines.extend(
                all.iter()
                    .take(SHOWN_CONFIG_LINES)
                    .map(|l| format!("  {l}")),
            );
            if all.len() > SHOWN_CONFIG_LINES {
                lines.push(format!("  ({} more lines)", all.len() - SHOWN_CONFIG_LINES));
            }
            self.show_output(lines);
        }
        // Buffers of that project wait for the answer, as when a server would start.
        let mut waiting = Vec::new();
        for (buffer, state) in &self.lsp.buffers {
            for u in &state.unattached {
                if let super::lsp::Unattached::NotTrusted { server, root: r }
                | super::lsp::Unattached::Asking { server, root: r } = u
                    && r.as_bytes().starts_with(root.as_bytes())
                {
                    waiting.push((
                        *buffer,
                        crate::core::lsp::protocol::ServerKey {
                            env: EnvId::Local,
                            name: server.clone(),
                            root: r.clone(),
                        },
                    ));
                }
            }
        }
        let entry = (EnvId::Local, root.clone());
        let list = self.lsp.waiting.entry(entry.clone()).or_default();
        for item in waiting {
            if !list.contains(&item) {
                list.push(item);
            }
        }
        self.lsp.asking.insert(entry);
        self.ask_trust(EnvId::Local, &root);
    }

    /// `:Trust show`: the decisions kept.
    fn trust_show(&mut self) {
        let records: Vec<String> = self
            .trust
            .store
            .records()
            .iter()
            .filter(|r| r.decision != TrustDecision::Revoked)
            .map(|r| {
                let root = r
                    .root_path()
                    .map_or_else(|| r.root.clone(), |p| p.to_string());
                let decision = match r.decision {
                    TrustDecision::Trusted => "trusted",
                    _ => "untrusted",
                };
                let config = r
                    .config_hash
                    .as_ref()
                    .map(|h| format!("  (configuration {})", h.get(..12).unwrap_or(h)))
                    .unwrap_or_default();
                format!("{decision:<10} {:<6} {root}{config}", r.env)
            })
            .collect();
        if records.is_empty() {
            self.info("vied: no project has been trusted or distrusted");
            return;
        }
        let mut lines = vec!["decision   env    project".to_string()];
        lines.extend(records);
        self.show_output(lines);
    }

    /// `:Trust revoke`: forgets the decision about a project; its servers stop and its
    /// configuration no longer applies.
    fn trust_revoke(&mut self, root: &EnvPath) {
        let time = self.wall_time();
        if !self.trust.store.revoke(EnvId::Local, root, time) {
            self.error(format!("vied: no decision about {root} to revoke"));
            return;
        }
        self.save_state_now(None);
        self.lsp_detach_root(EnvId::Local, root);
        let applied_here = self
            .trust
            .project
            .as_ref()
            .is_some_and(|p| p.root.as_bytes().starts_with(root.as_bytes()));
        if applied_here && self.trust.project_applied {
            self.trust.project_applied = false;
            self.reload_config_with_project();
        }
        self.info(format!("vied: the decision about {root} is revoked"));
    }
}
