//! Project trust in the editor (design §17.1, D29, plan M5.1): the question guru asks before a
//! project's language servers start or its `.guru/config.toml` applies, `:Trust`, and the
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
use crate::core::location::{EnvId, EnvPath, Location};
use crate::core::text::Text;
use crate::core::trust::{ProjectConfigFile, SavedTrust, TrustDecision, TrustStore, covers};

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
    /// The project configuration is being looked for, asked about, or read: language
    /// servers wait, so that they start as the project configures them.
    pub(super) project_pending: bool,
    /// `:Trust` waits for the approved copy of the project configuration, named by this
    /// hash, to show what changed before it asks about this project.
    config_diff: Option<(EnvId, EnvPath, String)>,
}

impl Editor {
    /// The decision that covers `path`: `Some(true)` if trusted, `Some(false)` if not (also
    /// for this session only), `None` if undecided.
    pub(super) fn trust_of(&self, env: EnvId, path: &EnvPath) -> Option<bool> {
        let declined = self
            .trust
            .declined
            .iter()
            .any(|(e, root)| *e == env && covers(root, path));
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
        // The project configuration is read from local projects only.
        if let Some(dir) = self.current_dir().filter(|d| d.env.is_local()).cloned() {
            self.effects
                .push(Effect::FindProjectConfig { dir: dir.path });
            self.trust.project_pending = true;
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
        // A remote project is named with its environment (`ssh://host/path`), so that it is
        // not taken for a local directory of the same path.
        let mut message = format!(
            "Trust the project {}?",
            Location::new(env.clone(), root.clone())
        );
        let servers: Vec<String> = self
            .lsp
            .waiting
            .get(&(env.clone(), root.clone()))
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
        if let Some(project) = self
            .trust
            .project
            .as_ref()
            .filter(|p| env.is_local() && p.root == root)
        {
            message.push_str(&format!("\n{} would apply.", project.path));
            if project.commands.is_empty() {
                message.push_str(" It sets no commands and no mappings.");
            } else {
                message.push_str(
                    " It sets these commands and mappings, each of which can run commands:",
                );
                for command in &project.commands {
                    message.push_str(&format!("\n  {command}"));
                }
            }
        }
        if let Some(line) = self.container_up_question(&env, &root) {
            message.push('\n');
            message.push_str(&line);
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
        self.lsp.asking.remove(&(env.clone(), root.clone()));
        let waiting = self
            .lsp
            .waiting
            .remove(&(env.clone(), root.clone()))
            .unwrap_or_default();
        match picked {
            1 => {
                let approved = self
                    .trust
                    .project
                    .clone()
                    .filter(|p| env.is_local() && p.root == root);
                let hash = approved.as_ref().map(|p| p.hash.clone());
                let time = self.wall_time();
                self.trust
                    .store
                    .decide(env.clone(), &root, TrustDecision::Trusted, hash, time);
                self.save_state_now(approved);
                // "Not now" about this project or one inside it was for this session only, and
                // is overruled; a kept decision about a project inside it still holds.
                self.trust
                    .declined
                    .retain(|(e, r)| !(*e == env && covers(&root, r)));
                // The project configuration, if this is its project, applies first: the
                // servers start once it is read, as it configures them.
                let configuring = env == EnvId::Local
                    && self.trust.project.as_ref().is_some_and(|p| p.root == root)
                    && self.apply_project_config_if_approved();
                self.trust.project_pending = configuring;
                // A server whose own root has a decision of its own (a project inside this
                // one that is not trusted) still waits for it.
                for (buffer, key) in waiting {
                    if self.trust_of(key.env.clone(), &key.root) != Some(true) {
                        continue;
                    }
                    if configuring {
                        if let Some(state) = self.lsp.buffers.get_mut(&buffer) {
                            state.forget_roots();
                        }
                    } else {
                        self.lsp_attach(buffer, key);
                    }
                }
                let name = Location::new(env.clone(), root.clone());
                self.info(format!("guru: {name} is trusted"));
            }
            2 => {
                let time = self.wall_time();
                self.trust
                    .store
                    .decide(env.clone(), &root, TrustDecision::Untrusted, None, time);
                self.save_state_now(None);
                self.mark_untrusted(&waiting, &root);
                self.project_not_applied(env.clone(), &root);
            }
            _ => {
                self.trust.declined.push((env.clone(), root.clone()));
                self.mark_untrusted(&waiting, &root);
                self.project_not_applied(env.clone(), &root);
            }
        }
        self.container_up_trust_answered(&env, &root);
        self.next_trust_question();
    }

    /// The project configuration's project was not trusted: servers stop waiting for it.
    fn project_not_applied(&mut self, env: EnvId, root: &EnvPath) {
        if env == EnvId::Local && self.trust.project.as_ref().is_some_and(|p| p.root == *root) {
            self.trust.project_pending = false;
        }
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
        // Language servers wait no longer unless the configuration applies (then until it is
        // read) or is asked about (until the answer).
        self.trust.project_pending = false;
        let Some(project) = found else {
            return;
        };
        let root = project.root.clone();
        self.trust.project = Some(project);
        let record = self.trust.store.lookup(EnvId::Local, &root).cloned();
        let declined = self.trust_of(EnvId::Local, &root) == Some(false);
        match record {
            Some(r) if r.decision == TrustDecision::Trusted => {
                if self.apply_project_config_if_approved() {
                    self.trust.project_pending = true;
                } else {
                    self.set_message(
                        MessageKind::Warning,
                        format!(
                            "guru: {} is not approved or changed since it was; :Trust shows \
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
            None => {
                self.trust.project_pending = true;
                self.ask_trust(EnvId::Local, &root);
            }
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
        self.reload_config_with_project()
    }

    /// Reads the configuration again, with the project configuration over it if it applies;
    /// returns whether it is being read.
    pub(super) fn reload_config_with_project(&mut self) -> bool {
        let project = self
            .trust
            .project
            .clone()
            .filter(|_| self.trust.project_applied)
            .map(Box::new);
        match self.config_file.clone() {
            Some(path) => {
                self.effects.push(Effect::LoadConfig { path, project });
                true
            }
            None => match project.as_ref().map(|p| p.path.clone()) {
                // Without a user configuration file, the project configuration alone.
                Some(path) => {
                    self.effects.push(Effect::LoadConfig { path, project });
                    true
                }
                None => {
                    self.error("guru: the configuration file is not known");
                    false
                }
            },
        }
    }

    /// The project root `:Trust` acts on, with its environment: `dir` if given, else the
    /// project the current buffer's file is in (its working directory's, if it has no file):
    /// the project of the project configuration, if it covers that place, else the root of
    /// the buffer's language servers, else its Git repository, else the working directory
    /// (or the project or repository holding it). The project configuration is found from
    /// a local working directory only, so a file in another environment is never in its
    /// project (review M7 H-2).
    fn trust_target(&mut self, dir: Option<&str>) -> Option<(EnvId, EnvPath)> {
        if let Some(dir) = dir {
            return self.resolve_file(dir).map(|l| (l.env, l.path));
        }
        let buffer = self.window.buffer();
        let file = self.buffers.get(buffer).and_then(|b| b.location()).cloned();
        let place = file.or_else(|| self.current_dir().cloned());
        if let Some(root) = place.as_ref().and_then(|p| self.project_root_at(p)) {
            return Some((EnvId::Local, root));
        }
        let env = place.as_ref().map_or(EnvId::Local, |p| p.env.clone());
        if let Some(state) = self.lsp.buffers.get(&buffer) {
            if let Some(a) = state.attachments.first() {
                return Some((a.key.env.clone(), a.key.root.clone()));
            }
            for u in &state.unattached {
                if let super::lsp::Unattached::NotTrusted { root, .. }
                | super::lsp::Unattached::Asking { root, .. } = u
                {
                    return Some((env, root.clone()));
                }
            }
        }
        if let Some(place) = &place
            && let Some(root) = self.repo_root_at(place.env.clone(), &place.path)
        {
            return Some((place.env.clone(), root));
        }
        let dir = self.current_dir().cloned()?;
        if let Some(root) = self.project_root_at(&dir) {
            return Some((EnvId::Local, root));
        }
        let root = self
            .repo_root_at(dir.env.clone(), &dir.path)
            .unwrap_or(dir.path);
        Some((dir.env, root))
    }

    /// The root of the project configuration's project, if `place` is in it.
    fn project_root_at(&self, place: &Location) -> Option<EnvPath> {
        self.trust
            .project
            .as_ref()
            .filter(|p| place.env.is_local() && covers(&p.root, &place.path))
            .map(|p| p.root.clone())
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
                let Some((env, root)) = self.trust_target(rest) else {
                    return;
                };
                self.trust_revoke(env, &root);
            }
            "" => {
                let Some((env, root)) = self.trust_target(None) else {
                    return;
                };
                self.trust_ask_now(env, root);
            }
            dir => {
                let target = match rest {
                    Some(more) => format!("{dir} {more}"),
                    None => dir.to_string(),
                };
                let Some((env, root)) = self.trust_target(Some(&target)) else {
                    return;
                };
                self.trust_ask_now(env, root);
            }
        }
    }

    /// `:Trust`: shows the project configuration, if it is the project's, and asks.
    fn trust_ask_now(&mut self, env: EnvId, root: EnvPath) {
        self.trust
            .declined
            .retain(|d| *d != (env.clone(), root.clone()));
        let local_project = env == EnvId::Local;
        if let Some(project) = self
            .trust
            .project
            .as_ref()
            .filter(|p| local_project && p.root == root)
        {
            // A file approved before and changed since is shown as its changes (design
            // §17.1), once the approved copy is read; else the whole file (at most the
            // configuration's size limit), so that nothing it sets is hidden below a cut.
            let approved = self
                .trust
                .store
                .lookup(env.clone(), &root)
                .filter(|r| r.root_path().as_ref() == Some(&root))
                .and_then(|r| r.config_hash.clone())
                .filter(|hash| *hash != project.hash);
            match approved {
                Some(hash) => {
                    self.trust.config_diff = Some((env.clone(), root.clone(), hash.clone()));
                    self.effects.push(Effect::ReadApprovedConfig { hash });
                }
                None => {
                    let lines = whole_file(project);
                    self.show_output(lines);
                }
            }
        }
        // Buffers of that project, and of projects inside it, wait for the answer, as when a
        // server would start.
        let mut waiting = Vec::new();
        for (buffer, state) in &self.lsp.buffers {
            let buffer_env = self
                .buffers
                .get(*buffer)
                .and_then(|b| b.location())
                .map_or(EnvId::Local, |l| l.env.clone());
            if buffer_env != env {
                continue;
            }
            for u in &state.unattached {
                if let super::lsp::Unattached::NotTrusted { server, root: r }
                | super::lsp::Unattached::Asking { server, root: r } = u
                    && covers(&root, r)
                {
                    waiting.push((
                        *buffer,
                        crate::core::lsp::protocol::ServerKey {
                            env: env.clone(),
                            name: server.clone(),
                            root: r.clone(),
                        },
                    ));
                }
            }
        }
        let entry = (env.clone(), root.clone());
        let list = self.lsp.waiting.entry(entry.clone()).or_default();
        for item in waiting {
            if !list.contains(&item) {
                list.push(item);
            }
        }
        self.lsp.asking.insert(entry);
        if self.trust.config_diff.is_none() {
            self.ask_trust(env, &root);
        }
    }

    /// The approved copy of the project configuration was read: shows how the file changed
    /// since, or the whole file if the copy could not be read, and asks.
    pub(super) fn approved_config_read(&mut self, hash: &str, result: Result<Text, String>) {
        let Some((env, root, wanted)) = self.trust.config_diff.take() else {
            return;
        };
        if wanted != hash {
            self.trust.config_diff = Some((env, root, wanted));
            return;
        }
        if let Some(project) = self.trust.project.as_ref().filter(|p| p.root == root) {
            let lines = match result {
                Ok(approved) => config_changes(project, &approved.contents()),
                Err(error) => {
                    let mut lines = vec![format!(
                        "guru: the approved copy of {} could not be read: {error}",
                        project.path
                    )];
                    lines.extend(whole_file(project));
                    lines
                }
            };
            self.show_output(lines);
        }
        self.ask_trust(env, &root);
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
            self.info("guru: no project has been trusted or distrusted");
            return;
        }
        let mut lines = vec!["decision   env    project".to_string()];
        lines.extend(records);
        self.show_output(lines);
    }

    /// `:Trust revoke`: forgets the decision about a project; its servers stop and its
    /// configuration no longer applies.
    fn trust_revoke(&mut self, env: EnvId, root: &EnvPath) {
        let time = self.wall_time();
        let name = Location::new(env.clone(), root.clone());
        if !self.trust.store.revoke(env.clone(), root, time) {
            // The decision that applies may be about a directory above.
            let covering = self
                .trust
                .store
                .lookup(env.clone(), root)
                .and_then(crate::core::trust::SavedTrust::root_path)
                .filter(|r| r != root)
                .map(|above| Location::new(env, above));
            let root = name;
            match covering {
                Some(above) => self.error(format!(
                    "guru: {root} has no decision of its own; the decision about {above} \
                     covers it (:Trust revoke {above} takes that back)"
                )),
                None => self.error(format!("guru: no decision about {root} to revoke")),
            }
            return;
        }
        self.save_state_now(None);
        self.lsp_detach_root(env.clone(), root);
        let applied_here = env == EnvId::Local
            && self
                .trust
                .project
                .as_ref()
                .is_some_and(|p| covers(root, &p.root));
        if applied_here && self.trust.project_applied {
            self.trust.project_applied = false;
            self.reload_config_with_project();
        }
        self.info(format!("guru: the decision about {name} is revoked"));
    }
}

/// The project configuration in full, indented under its name.
fn whole_file(project: &ProjectConfigFile) -> Vec<String> {
    let mut lines = vec![format!("{}:", project.path)];
    lines.extend(project.text.lines().map(|l| format!("  {l}")));
    lines
}

/// How the project configuration changed since the approved copy `approved`: each change
/// with up to three unchanged lines around it, removed lines marked `-` and added ones `+`,
/// as `diff -u` shows them.
fn config_changes(project: &ProjectConfigFile, approved: &str) -> Vec<String> {
    const CONTEXT: usize = 3;
    let before: Vec<&str> = approved.lines().collect();
    let after: Vec<&str> = project.text.lines().collect();
    let mut lines = vec![format!("{} changed since it was approved:", project.path)];
    let Ok(hunks) =
        crate::core::diff::diff_lines(&before, &after, &crate::core::diff::DiffOptions::default())
    else {
        lines.extend(whole_file(project).into_iter().skip(1));
        return lines;
    };
    // Changes closer than twice the context share one group of lines.
    let mut groups: Vec<Vec<&crate::core::diff::Hunk>> = Vec::new();
    for hunk in &hunks {
        match groups.last_mut() {
            Some(group)
                if group
                    .last()
                    .is_some_and(|last| hunk.after.start - last.after.end <= 2 * CONTEXT) =>
            {
                group.push(hunk);
            }
            _ => groups.push(vec![hunk]),
        }
    }
    for group in groups {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            continue;
        };
        let start = first.after.start.saturating_sub(CONTEXT);
        let end = (last.after.end + CONTEXT).min(after.len());
        // The unchanged lines around the changes are the same in both versions.
        let before_start = first.before.start.saturating_sub(first.after.start - start);
        let before_end = last.before.end + (end - last.after.end);
        lines.push(format!(
            "@@ -{},{} +{},{} @@",
            before_start + 1,
            before_end.saturating_sub(before_start),
            start + 1,
            end - start
        ));
        let mut at = start;
        for hunk in group {
            lines.extend(
                after
                    .get(at..hunk.after.start)
                    .unwrap_or_default()
                    .iter()
                    .map(|l| format!("  {l}")),
            );
            lines.extend(
                before
                    .get(hunk.before.clone())
                    .unwrap_or_default()
                    .iter()
                    .map(|l| format!("- {l}")),
            );
            lines.extend(
                after
                    .get(hunk.after.clone())
                    .unwrap_or_default()
                    .iter()
                    .map(|l| format!("+ {l}")),
            );
            at = hunk.after.end;
        }
        lines.extend(
            after
                .get(at..end)
                .unwrap_or_default()
                .iter()
                .map(|l| format!("  {l}")),
        );
    }
    lines
}
