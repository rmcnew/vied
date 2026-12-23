//! Background jobs: `:grep`, `:make`, and `:Job` (plan M4.3, design §15, gap G6).
//!
//! `:grep` and `:make` run 'grepprg' or 'makeprg' through 'shell' as a job that the app runs
//! in the background ([`Effect::StartJob`]); typing goes on while it runs. Its output comes
//! back in pieces of whole lines ([`ServiceMessage::JobOutput`]), which are added to the
//! job's buffer and read with the error formats of `[grep]` or `[make]` into the list the job
//! made when it started, so that the list fills while the job runs. The job's output is shown
//! in the list's window (its "slot", see `quickfix`), which follows the output; `CTRL-C` there
//! stops the job.
//!
//! When the job ends with valid entries, its window shows the list instead (as `:cwindow`
//! would), and without `!` the cursor goes to the first valid entry, unless a key was typed
//! since the command was given: then a message says how many entries there are, and the
//! place being edited stays (a deliberate difference from Vim, whose `:make` blocks until it
//! is done). A new job for the same list stops the one before it.
//!
//! Inside `:g`, `:normal`, or `:cdo`, the commands wait for the job, as Vim's do, and so do
//! typed keys; the cursor then goes to the first entry (without `!`) before they go on.
//!
//! [`Effect::StartJob`]: crate::core::event::Effect::StartJob
//! [`ServiceMessage::JobOutput`]: crate::core::event::ServiceMessage::JobOutput

use std::sync::Arc;

use crate::core::buffer::{BufferId, BufferKind};
use crate::core::edit::Mode;
use crate::core::event::{Effect, JobEnd, JobFallback, JobSpec};
use crate::core::ex::ListKind;
use crate::core::location::{EnvId, EnvPath, Location};
use crate::core::options::OptionId;
use crate::core::quickfix::format::{OutputParser, ParsedEntry, QuickfixConfig};
use crate::core::quickfix::{Entry, ListStack, QuickfixList};
use crate::core::text::{ByteCol, LineIdx, Position, Text};

use super::Editor;
use super::excmd::ExCall;
use super::files::join_lexically;
use super::quickfix::ListTarget;

/// The most finished jobs kept for `:Job list` and `:Job view`; older ones are forgotten.
pub(super) const FINISHED_JOBS: usize = 10;

/// What a job runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobKind {
    /// `:grep`; with `add`, `:grepadd`.
    Grep { add: bool },
    /// `:make`.
    Make,
}

/// How far a job has got.
#[derive(Debug, Clone, PartialEq, Eq)]
enum JobState {
    /// Asked for; the app has not said it runs yet.
    Starting,
    /// Running.
    Running,
    /// Ended, or could not run.
    Done(Result<JobEnd, String>),
}

/// A background job and what it fills.
#[derive(Debug, Clone)]
pub(super) struct Job {
    pub(super) id: u64,
    /// The command line that started it, such as `:grep foo`; the title of its list.
    title: String,
    /// The command it runs, before it is given to the shell.
    command: String,
    /// The list it fills.
    pub(super) target: ListTarget,
    /// The id of that list in its stack.
    list: u64,
    /// The buffer that shows its output.
    pub(super) buffer: BufferId,
    parser: OutputParser,
    /// The environment it runs in, where the files its output names are.
    env: EnvId,
    /// The directory it runs in, which relative file names are relative to.
    cwd: Option<EnvPath>,
    state: JobState,
    /// Go to the first valid entry when it ends: it was started without `!`.
    jump: bool,
    /// The editor's input count when it started; another key typed since means the user
    /// moved on, and the cursor stays.
    serial: u64,
    /// A valid entry was added; the first one became the list's current entry.
    found_valid: bool,
    /// Output has been added to its buffer.
    has_output: bool,
    /// The most output it may give, in bytes.
    limit: usize,
    /// A newer job for the same list stopped it, or its list was forgotten.
    pub(super) superseded: bool,
}

impl Job {
    /// Returns `true` until the job has ended.
    pub(super) fn running(&self) -> bool {
        !matches!(self.state, JobState::Done(_))
    }

    /// How the job's state reads in `:Job list` and at the end of its output.
    fn state_text(&self) -> String {
        match &self.state {
            JobState::Starting | JobState::Running => "running".to_string(),
            JobState::Done(Err(_)) => "failed".to_string(),
            JobState::Done(Ok(end)) => end_text(end),
        }
    }
}

/// A job's end in words: `exited 0`, `stopped`, `killed by signal 9`.
fn end_text(end: &JobEnd) -> String {
    if end.over_limit {
        "over the limit".to_string()
    } else if end.stopped {
        "stopped".to_string()
    } else if let Some(code) = end.code {
        format!("exited {code}")
    } else if let Some(signal) = end.signal {
        format!("killed by signal {signal}")
    } else {
        "ended".to_string()
    }
}

impl Editor {
    /// Returns the job whose output a buffer shows.
    pub(super) fn job_of_buffer(&self, buffer: BufferId) -> Option<&Job> {
        self.jobs.iter().find(|job| job.buffer == buffer)
    }

    /// Returns the ids of the jobs that are running, oldest first.
    #[must_use]
    pub fn running_jobs(&self) -> Vec<u64> {
        self.jobs
            .iter()
            .filter(|job| job.running())
            .map(|job| job.id)
            .collect()
    }

    /// `:grep {args}`, `:grepadd`, `:lgrep`, `:lgrepadd` (`:help :grep`).
    pub(super) fn ex_grep(&mut self, call: &ExCall, kind: ListKind, add: bool) {
        self.start_list_job(call, kind, JobKind::Grep { add });
    }

    /// `:make [args]` and `:lmake` (`:help :make`).
    pub(super) fn ex_make(&mut self, call: &ExCall, kind: ListKind) {
        self.start_list_job(call, kind, JobKind::Make);
    }

    /// Starts a job that runs 'grepprg' or 'makeprg' with `call`'s arguments and fills a
    /// list with what its output names.
    fn start_list_job(&mut self, call: &ExCall, kind: ListKind, job_kind: JobKind) {
        let target = self.list_target(kind);
        let option = match job_kind {
            JobKind::Grep { .. } => OptionId::GrepPrg,
            JobKind::Make => OptionId::MakePrg,
        };
        let program = self.string_option(option);
        let raw_args = call.command.args.trim();
        let Ok(args) = self.expand_special(raw_args, true) else {
            return;
        };
        let command = if program.contains("$*") {
            program.replace("$*", &args)
        } else if args.is_empty() {
            program.clone()
        } else {
            format!("{program} {args}")
        };
        let fallback = (job_kind != JobKind::Make
            && option.def().default_value().to_string() == program)
            .then(|| JobFallback {
                program: "rg".to_string(),
                command: grep_fallback(&args),
            });
        let name = call.command.spec.map_or("grep", |spec| spec.name());
        let bang = if call.command.bang { "!" } else { "" };
        let title = if raw_args.is_empty() {
            format!(":{name}{bang}")
        } else {
            format!(":{name}{bang} {raw_args}")
        };
        let (formats, limit) = match job_kind {
            JobKind::Grep { .. } => (
                Arc::clone(&self.quickfix_config.grep_formats),
                self.quickfix_config.grep_limit,
            ),
            JobKind::Make => (
                Arc::clone(&self.quickfix_config.make_formats),
                self.quickfix_config.make_limit,
            ),
        };
        let id = self.next_job;
        self.next_job = self.next_job.wrapping_add(1);
        // A new job for the same list stops the one before it.
        let earlier: Vec<u64> = self
            .jobs
            .iter_mut()
            .filter(|job| job.target == target && job.running())
            .map(|job| {
                job.superseded = true;
                job.id
            })
            .collect();
        for earlier in earlier {
            self.effects.push(Effect::StopJob { id: earlier });
        }
        let add = matches!(job_kind, JobKind::Grep { add: true });
        let existing = self
            .list_stack(target)
            .and_then(ListStack::current)
            .map(|list| list.id())
            .filter(|_| add);
        let list = match existing {
            Some(list) => list,
            None => self.set_list(target, &title, Vec::new()),
        };
        let buffer = self.add_buffer(None, None);
        if let Some(buf) = self.buffers.get_mut(buffer) {
            buf.set_listing(BufferKind::Job, &format!("[Job {id}] {title}"), Text::new());
        }
        let env = self
            .current_buffer()
            .and_then(|b| b.location())
            .map_or(EnvId::Local, |l| l.env);
        let cwd = self.current_dir().cloned();
        self.jobs.push(Job {
            id,
            title,
            command: command.clone(),
            target,
            list,
            buffer,
            parser: OutputParser::new(formats),
            env,
            cwd: cwd.clone(),
            state: JobState::Starting,
            jump: !call.command.bang,
            serial: self.input_serial,
            // As in Vim, the first valid entry becomes current in a new list only, also one
            // that `:grepadd` makes because there is none; a list added to keeps its entry.
            found_valid: existing.is_some(),
            has_output: false,
            limit,
            superseded: false,
        });
        self.forget_finished_jobs();
        self.effects.push(Effect::StartJob(Box::new(JobSpec {
            id,
            env,
            cwd,
            shell: self.string_option(OptionId::Shell),
            command: format!("({command}) 2>&1"),
            fallback,
            limit,
        })));
        let _ = self.open_list_window(target, buffer, None);
        self.info(format!("[Job {id}] {command}"));
        if self.in_frame() {
            // The commands that run this one wait for it (see `global`).
            self.waiting_job = Some(id);
        }
        // So does the rest of its line, if there is one.
        self.started_job = Some(id);
        self.redraw = true;
    }

    /// `CTRL-C` while commands wait for job `id`: it is stopped, and does not go to its
    /// first entry when it ends.
    pub(super) fn stop_waited_job(&mut self, id: u64) {
        if let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) {
            job.jump = false;
        }
        if self.jobs.iter().any(|job| job.id == id && job.running()) {
            self.effects.push(Effect::StopJob { id });
        }
    }

    /// Forgets the oldest finished jobs beyond [`FINISHED_JOBS`], with their buffers unless a
    /// window shows one.
    fn forget_finished_jobs(&mut self) {
        let finished = self.jobs.iter().filter(|job| !job.running()).count();
        let mut excess = finished.saturating_sub(FINISHED_JOBS);
        let mut forgotten = Vec::new();
        self.jobs.retain(|job| {
            if excess > 0 && !job.running() {
                excess -= 1;
                forgotten.push(job.buffer);
                return false;
            }
            true
        });
        for buffer in forgotten {
            if self.windows_showing(buffer) == 0 {
                self.buffers.remove(buffer);
                self.search.texts.remove(buffer);
            }
        }
    }

    /// The app runs job `id`; with `fallback`, its fallback command, read with the formats
    /// of that command.
    pub(super) fn job_started(&mut self, id: u64, fallback: bool) {
        let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) else {
            return;
        };
        if job.state == JobState::Starting {
            job.state = JobState::Running;
        }
        if fallback {
            job.parser
                .set_formats(QuickfixConfig::fallback_grep_formats());
            let id = job.id;
            self.info(format!(
                "[Job {id}] rg is not installed here; running grep -rnIH"
            ));
        }
    }

    /// Output of job `id`: added to its buffer, and read into entries of its list.
    pub(super) fn job_output(&mut self, id: u64, text: &str) {
        let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) else {
            return;
        };
        let mut parsed = Vec::new();
        for line in text.split_inclusive('\n') {
            parsed.extend(job.parser.line(line.strip_suffix('\n').unwrap_or(line)));
        }
        let entries: Vec<Entry> = parsed
            .into_iter()
            .map(|p| located(p, job.env, job.cwd.as_ref()))
            .collect();
        let body = text.strip_suffix('\n').unwrap_or(text);
        let shown = if job.has_output {
            format!("\n{body}")
        } else {
            body.to_string()
        };
        job.has_output |= !text.is_empty();
        let buffer = job.buffer;
        self.append_job_output(buffer, &shown);
        self.add_job_entries(id, entries);
    }

    /// Adds text to a job's buffer; the windows whose cursor was on its last line follow
    /// it to the new last line.
    fn append_job_output(&mut self, buffer: BufferId, text: &str) {
        if text.is_empty() {
            return;
        }
        let Some(last) = self.buffers.get(buffer).map(|b| b.text().last_line()) else {
            return;
        };
        let following: Vec<_> = self
            .window_ids()
            .into_iter()
            .filter(|&id| {
                self.window_by_id(id)
                    .is_some_and(|w| w.buffer() == buffer && w.cursor().line == last)
            })
            .collect();
        if let Some(buf) = self.buffers.get_mut(buffer) {
            buf.append_listing(text);
        }
        let Some(last) = self.buffers.get(buffer).map(|b| b.text().last_line()) else {
            return;
        };
        for id in following {
            let _ = self.with_window(id, |editor| {
                editor.set_cursor_position(Position::new(last, ByteCol::ZERO));
            });
        }
        self.redraw = true;
    }

    /// Adds entries read from job `id`'s output to its list. The first valid entry of a new
    /// list becomes its current entry, as in Vim's `qf_init_ext()`.
    fn add_job_entries(&mut self, id: u64, entries: Vec<Entry>) {
        if entries.is_empty() {
            return;
        }
        let Some((target, list_id, found_valid)) = self
            .jobs
            .iter()
            .find(|job| job.id == id)
            .map(|job| (job.target, job.list, job.found_valid))
        else {
            return;
        };
        let Some(list) = self
            .list_stack_mut(target)
            .and_then(|stack| stack.by_id_mut(list_id))
        else {
            return;
        };
        let start = list.len();
        list.extend(entries);
        let first_valid = (!found_valid)
            .then(|| {
                list.entries()
                    .get(start..)
                    .and_then(|added| added.iter().position(|e| e.valid))
            })
            .flatten();
        if let Some(offset) = first_valid {
            list.set_index(start + offset);
            if let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) {
                job.found_valid = true;
            }
        }
        self.sync_list_buffers(target);
    }

    /// Job `id` ended, after all its output: the entry still open is added, its buffer says
    /// how it ended, and the list is shown and gone to as the module documentation says;
    /// `waited` if commands waited for it.
    pub(super) fn job_done(&mut self, id: u64, result: Result<JobEnd, String>, waited: bool) {
        let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) else {
            return;
        };
        let last = job
            .parser
            .finish()
            .map(|p| located(p, job.env, job.cwd.as_ref()));
        job.state = JobState::Done(result.clone());
        let status = match &result {
            Ok(end) if end.over_limit => format!(
                "[output reached the limit of {} bytes; the job was stopped]",
                job.limit
            ),
            Ok(end) => format!("[{}]", end_text(end)),
            Err(message) => format!("[could not run: {message}]"),
        };
        let status = if job.has_output {
            format!("\n{status}")
        } else {
            status
        };
        job.has_output = true;
        let (buffer, target, list_id, title) =
            (job.buffer, job.target, job.list, job.title.clone());
        let (superseded, jump, serial) = (job.superseded, job.jump, job.serial);
        self.append_job_output(buffer, &status);
        self.add_job_entries(id, last.into_iter().collect());
        self.forget_finished_jobs();
        if superseded {
            return;
        }
        let stack = self.list_stack(target);
        let is_current = stack
            .and_then(ListStack::current)
            .is_some_and(|list| list.id() == list_id);
        let list = stack.and_then(|stack| stack.by_id(list_id));
        let valid = list.map_or(0, QuickfixList::valid_count);
        let index = list.map_or(0, QuickfixList::index);
        if let Err(message) = &result {
            self.error(format!("vied: {title} could not run: {message}"));
            return;
        }
        if valid == 0 {
            let how = match &result {
                Ok(end) => end_text(end),
                Err(_) => String::new(),
            };
            self.info(format!("{title}: no entries ({how})"));
            return;
        }
        let shows_job = self.list_window(target).filter(|&window| {
            self.window_by_id(window)
                .is_some_and(|w| w.buffer() == buffer)
        });
        if let Some(window) = shows_job {
            self.show_list_in(window, target);
        }
        if let Ok(end) = &result
            && end.over_limit
        {
            self.warn(format!(
                "{title}: the output reached the limit of {} bytes; the rest was dropped",
                self.jobs
                    .iter()
                    .find(|job| job.id == id)
                    .map_or(0, |job| job.limit)
            ));
        }
        // Typed keys waited with the commands that waited for the job.
        let moved_on = !waited
            && (self.input_serial != serial
                || self.mode != Mode::Normal
                || self.prompt.is_some()
                || self.confirm.is_some()
                || self.output.is_some()
                || self.picker.is_some()
                || self.input.is_some());
        if jump && !moved_on && is_current {
            let _ = self.go_to_entry(target, index, false);
        } else {
            let noun = if valid == 1 { "entry" } else { "entries" };
            self.info(format!("{title}: {valid} {noun}"));
        }
    }

    /// Asks the app to stop job `id`.
    pub(super) fn stop_job(&mut self, id: u64) {
        if self.jobs.iter().any(|job| job.id == id && job.running()) {
            self.effects.push(Effect::StopJob { id });
            self.info(format!("[Job {id}] stopping"));
        }
    }

    /// `:Job`, `:Job list`, `:Job stop [id]`, `:Job view [id]` (gap G6).
    pub(super) fn ex_job(&mut self, call: &ExCall) {
        let mut words = call.command.args.split_whitespace();
        let action = words.next();
        let id = match words.next().map(str::parse::<u64>) {
            Some(Ok(id)) => Some(id),
            Some(Err(_)) => {
                self.error(format!(
                    "vied: not a job number: {}",
                    call.command.args.trim()
                ));
                return;
            }
            None => None,
        };
        if let Some(extra) = words.next() {
            self.error(format!("E488: Trailing characters: {extra}"));
            return;
        }
        match (action, id) {
            (None | Some("list"), None) => self.job_list(),
            (None | Some("list"), Some(id)) => {
                self.error(format!("E488: Trailing characters: {id}"));
            }
            (Some("stop"), _) => self.job_stop(id),
            (Some("view"), _) => self.job_view(id),
            (Some(other), _) => self.error(format!("vied: unknown :Job action \"{other}\"")),
        }
    }

    /// `:Job list`: the jobs kept, with their state, list, and command.
    fn job_list(&mut self) {
        if self.jobs.is_empty() {
            self.info("vied: there are no jobs");
            return;
        }
        let mut lines = vec!["  # state            list      command".to_string()];
        for job in &self.jobs {
            let list = match job.target {
                ListTarget::Quickfix => "quickfix",
                ListTarget::Location(_) => "location",
            };
            lines.push(format!(
                "{:>3} {:<16} {:<9} {}",
                job.id,
                job.state_text(),
                list,
                job.command
            ));
        }
        self.show_output(lines);
    }

    /// `:Job stop [id]`: stops job `id`, or the newest that runs.
    fn job_stop(&mut self, id: Option<u64>) {
        let job = match id {
            Some(id) => self.jobs.iter().find(|job| job.id == id),
            None => self.jobs.iter().rev().find(|job| job.running()),
        };
        match job {
            Some(job) if job.running() => {
                let id = job.id;
                self.stop_job(id);
            }
            Some(job) => {
                let id = job.id;
                self.error(format!("vied: job {id} is not running"));
            }
            None => match id {
                Some(id) => self.error(format!("vied: there is no job {id}")),
                None => self.error("vied: no job is running"),
            },
        }
    }

    /// `:Job view [id]`: shows the output of job `id`, or of the newest job, in its list's
    /// window, and goes there.
    fn job_view(&mut self, id: Option<u64>) {
        let job = match id {
            Some(id) => self.jobs.iter().find(|job| job.id == id),
            None => self.jobs.last(),
        };
        let Some((target, buffer)) = job.map(|job| (job.target, job.buffer)) else {
            match id {
                Some(id) => self.error(format!("vied: there is no job {id}")),
                None => self.error("vied: there are no jobs"),
            }
            return;
        };
        if !self.buffers.contains_key(buffer) {
            let id = self
                .jobs
                .iter()
                .find(|job| job.buffer == buffer)
                .map(|job| job.id);
            self.error(format!(
                "vied: the output of job {} was wiped out",
                id.unwrap_or_default()
            ));
            return;
        }
        let previous = self.window_id();
        let Some(window) = self.open_list_window(target, buffer, None) else {
            return;
        };
        self.enter_window(window);
        if previous != window {
            self.tab.previous = Some(previous);
        }
        let last = self.text().map_or(LineIdx::ZERO, Text::last_line);
        self.set_cursor_position(Position::new(last, ByteCol::ZERO));
    }
}

/// Makes an entry of a parsed line: its file name, relative to `cwd` unless absolute,
/// becomes a location in `env`. An entry whose file cannot be placed is not valid.
fn located(parsed: ParsedEntry, env: EnvId, cwd: Option<&EnvPath>) -> Entry {
    let mut entry = parsed.entry;
    let Some(file) = parsed.file else {
        return entry;
    };
    let base = if file.starts_with('/') {
        Some(b"/".as_slice())
    } else {
        cwd.map(EnvPath::as_bytes)
    };
    match base.and_then(|base| EnvPath::new(join_lexically(base, file.as_bytes())).ok()) {
        Some(path) => entry.location = Some(Location { env, path }),
        None => entry.valid = false,
    }
    entry
}

/// The command `:grep` runs where `rg` cannot: `grep -rnIH -D skip` with the same
/// arguments, in the working directory when they name no file or directory. `-H` names the
/// file on every line, as the `grep` format needs: without it, `grep` leaves the name out when
/// it searches one file (`:grep foo main.c`). Devices, FIFOs, and sockets are skipped, as a
/// read of one could wait forever.
fn grep_fallback(args: &str) -> String {
    let dir = if grep_names_files(args) { "" } else { " ." };
    format!("(grep -rnIH -D skip {args}{dir}) 2>&1")
}

/// Returns `true` if `grep` arguments name a file or directory to search: an operand besides
/// the pattern, which is the first operand unless `-e` or `-f` gives it. An option that
/// takes a value (`-m 5`, `--include '*.rs'`) takes the next word unless the value is
/// attached (`-m5`, `--include=*.rs`), and every word after `--` is an operand.
fn grep_names_files(args: &str) -> bool {
    /// The short options of GNU and BSD `grep` that take a value.
    const SHORT_WITH_VALUE: &[u8] = b"efmABCdD";
    /// The long options of GNU `grep` that take a value.
    const LONG_WITH_VALUE: &[&str] = &[
        "regexp",
        "file",
        "max-count",
        "after-context",
        "before-context",
        "context",
        "include",
        "exclude",
        "exclude-dir",
        "exclude-from",
        "label",
        "binary-files",
        "devices",
        "directories",
        "group-separator",
    ];
    let words = shlex::split(args).unwrap_or_default();
    let mut words = words.iter();
    let mut operands = 0usize;
    let mut pattern_given = false;
    while let Some(word) = words.next() {
        if word == "--" {
            operands += words.len();
            break;
        }
        if let Some(long) = word.strip_prefix("--") {
            let (name, attached) = long
                .split_once('=')
                .map_or((long, false), |(n, _)| (n, true));
            pattern_given |= matches!(name, "regexp" | "file");
            if LONG_WITH_VALUE.contains(&name) && !attached {
                let _ = words.next();
            }
        } else if let Some(letters) = word.strip_prefix('-').filter(|l| !l.is_empty()) {
            // Letters up to the first that takes a value; the rest of the word is the value,
            // or else the next word is.
            if let Some(at) = letters.bytes().position(|l| SHORT_WITH_VALUE.contains(&l)) {
                pattern_given |= matches!(letters.as_bytes().get(at), Some(b'e' | b'f'));
                if at + 1 == letters.len() {
                    let _ = words.next();
                }
            }
        } else {
            operands += 1;
        }
    }
    operands > usize::from(!pattern_given)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::grep_fallback;
    use crate::core::buffer::{BufferKind, FileMetadata, Fingerprint};
    use crate::core::clock::ManualClock;
    use crate::core::editor::tests::{classify, files_config, keys, message_text, printed};
    use crate::core::editor::{Editor, Effect};
    use crate::core::event::{Event, ExternalChange, JobEnd, JobSpec, LoadedFile, ServiceMessage};
    use crate::core::location::{EnvPath, Location};
    use crate::core::quickfix::EntryKind;
    use crate::core::text::Text;

    /// Answers the reads among `effects` with three numbered lines; returns the others.
    fn answer(editor: &mut Editor, effects: Vec<Effect>) -> Vec<Effect> {
        let mut pending = effects;
        let mut others = Vec::new();
        while !pending.is_empty() {
            let mut next = Vec::new();
            for effect in pending {
                let Effect::LoadFile { buffer, .. } = effect else {
                    others.push(effect);
                    continue;
                };
                let text = "one\ntwo\nthree four";
                classify(editor, buffer);
                next.extend(editor.handle(Event::Service(ServiceMessage::FileLoaded {
                    buffer,
                    result: Ok(LoadedFile {
                        text: Text::from(text),
                        metadata: FileMetadata {
                            end_of_line: true,
                            ..FileMetadata::default()
                        },
                        bytes: 18,
                    }),
                })));
            }
            pending = next;
        }
        others
    }

    fn press(editor: &mut Editor, notation: &str) -> Vec<Effect> {
        let effects = keys(editor, notation);
        answer(editor, effects)
    }

    fn started() -> Editor {
        let mut editor = Editor::new(files_config(), Arc::new(ManualClock::default()));
        let path = EnvPath::new("/test/main.c").expect("absolute path");
        let effects = editor.open(vec![Location::local(path)]);
        let _ = answer(&mut editor, effects);
        editor
    }

    fn started_job(effects: &[Effect]) -> JobSpec {
        effects
            .iter()
            .find_map(|e| match e {
                Effect::StartJob(spec) => Some((**spec).clone()),
                _ => None,
            })
            .expect("a job starts")
    }

    fn send(editor: &mut Editor, message: ServiceMessage) -> Vec<Effect> {
        let effects = editor.handle(Event::Service(message));
        answer(editor, effects)
    }

    fn output(editor: &mut Editor, id: u64, text: &str) {
        let _ = send(
            editor,
            ServiceMessage::JobOutput {
                id,
                text: text.to_string(),
            },
        );
    }

    fn exited(code: i32) -> Result<JobEnd, String> {
        Ok(JobEnd {
            code: Some(code),
            ..JobEnd::default()
        })
    }

    fn done(editor: &mut Editor, id: u64, result: Result<JobEnd, String>) -> Vec<Effect> {
        send(editor, ServiceMessage::JobDone { id, result })
    }

    fn current_file(editor: &Editor) -> String {
        editor
            .current_buffer()
            .and_then(|b| b.location())
            .map(ToString::to_string)
            .unwrap_or_default()
    }

    fn current_kind(editor: &Editor) -> Option<BufferKind> {
        editor.current_buffer().map(|b| b.kind())
    }

    fn cursor(editor: &Editor) -> (usize, usize) {
        let pos = editor.window().cursor();
        (pos.line.get() + 1, pos.col.get() + 1)
    }

    /// The text of the buffer the last window shows: the list's slot.
    fn slot_text(editor: &Editor) -> (Option<BufferKind>, String) {
        let Some(buffer) = editor
            .window_ids()
            .last()
            .and_then(|&id| editor.window_by_id(id))
            .and_then(|w| editor.buffer(w.buffer()))
        else {
            return (None, String::new());
        };
        (Some(buffer.kind()), buffer.text().contents())
    }

    #[test]
    fn grep_runs_grepprg_with_the_arguments_through_the_shell() {
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":grep foo %<CR>"));
        assert_eq!(job.command, "(rg --vimgrep --smart-case foo main.c) 2>&1");
        assert_eq!(job.cwd, EnvPath::new("/test").ok());
        let fallback = job.fallback.expect("the default 'grepprg' has a fallback");
        assert_eq!(fallback.program, "rg");
        assert_eq!(fallback.command, "(grep -rnIH -D skip foo main.c) 2>&1");
        // `$*` stands for the arguments.
        let job = started_job(&press(
            &mut editor,
            ":set grepprg=grep\\ -n\\ $*\\ /dev/null<CR>:grep -w x<CR>",
        ));
        assert_eq!(job.command, "(grep -n -w x /dev/null) 2>&1");
        assert!(job.fallback.is_none());
        let job = started_job(&press(&mut editor, ":make -j2<CR>"));
        assert_eq!(job.command, "(make -j2) 2>&1");
        assert!(job.fallback.is_none());
        let _ = press(&mut editor, ":grep<CR>");
        assert_eq!(message_text(&editor), "E471: Argument required");
    }

    #[test]
    fn the_fallback_searches_the_working_directory_when_no_path_is_given() {
        assert_eq!(grep_fallback("foo"), "(grep -rnIH -D skip foo .) 2>&1");
        assert_eq!(
            grep_fallback("-w 'a b'"),
            "(grep -rnIH -D skip -w 'a b' .) 2>&1"
        );
        assert_eq!(
            grep_fallback("foo src"),
            "(grep -rnIH -D skip foo src) 2>&1"
        );
    }

    #[test]
    fn the_fallback_knows_the_options_that_take_a_value() {
        // Review finding M-1: the value of `-m 5` was taken for a file, so nothing was
        // searched, and a pattern given with `-e` was taken for the pattern operand.
        use super::grep_names_files;
        for searches_the_directory in [
            "foo",
            "-A 2 foo",
            "-m 5 foo",
            "-im5 foo",
            "-iC 3 foo",
            "--include '*.rs' foo",
            "--include='*.rs' foo",
            "--exclude-dir target -w foo",
            "-e foo",
            "-e foo -e bar",
            "--regexp=foo",
            "-f patterns.txt",
            "-ie foo",
            "-- -foo",
            "-",
            "'unbalanced",
            "",
        ] {
            assert!(
                !grep_names_files(searches_the_directory),
                "{searches_the_directory}"
            );
        }
        for names_files in [
            "foo src",
            "-A 2 foo src",
            "-e -foo src",
            "-efoo src",
            "--regexp -foo src",
            "-f patterns.txt src",
            "-- -foo src",
            "-w -- foo -src",
            "foo a b",
        ] {
            assert!(grep_names_files(names_files), "{names_files}");
        }
    }

    #[test]
    fn a_very_long_line_is_kept_whole_in_the_job_buffer_and_parsed_only_at_its_start() {
        // Review finding H-2 (a deliberate difference from Vim, which parses every byte): the
        // formats read only the start of a long line, so that it never holds up the editor.
        use crate::core::quickfix::format::MAX_PARSED_LINE;
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":grep three<CR>"));
        let long = format!("main.c:3:1:{}", "t".repeat(MAX_PARSED_LINE * 4));
        output(&mut editor, job.id, &format!("{long}\n"));
        assert_eq!(slot_text(&editor), (Some(BufferKind::Job), long));
        let list = editor.quickfix_list().expect("a list");
        let entry = list.entries().first().expect("an entry");
        assert!(entry.valid, "the start of the line is recognized");
        assert_eq!(entry.line, 3);
        assert_eq!(entry.text.len(), MAX_PARSED_LINE - "main.c:3:1:".len());
    }

    #[test]
    fn a_job_window_closed_without_hidden_keeps_the_output() {
        // Review finding H-4: with 'nohidden', closing the window removed the job's buffer
        // and its output, and `:Job view` then did nothing.
        let mut editor = started();
        let _ = press(&mut editor, ":set nohidden<CR>");
        let job = started_job(&press(&mut editor, ":grep three<CR>"));
        output(&mut editor, job.id, "searching...\n");
        let _ = press(&mut editor, ":Job view<CR>:close<CR>");
        assert_eq!(editor.window_ids().len(), 1);
        let _ = press(&mut editor, ":Job view<CR>");
        assert_eq!(current_kind(&editor), Some(BufferKind::Job));
        assert_eq!(
            editor.text().map(Text::contents).as_deref(),
            Some("searching...")
        );
        // A buffer wiped out is gone, and `:Job view` says so.
        let _ = press(&mut editor, ":bwipeout<CR>");
        let _ = press(&mut editor, &format!(":Job view {}<CR>", job.id));
        assert_eq!(
            message_text(&editor),
            format!("vied: the output of job {} was wiped out", job.id)
        );
    }

    #[test]
    fn a_window_moved_to_a_tab_page_keeps_the_job_that_fills_its_location_list() {
        // Review finding H-4: CTRL-W T dropped the window's location list and stopped the job.
        let mut editor = started();
        let _ = press(&mut editor, ":split<CR>");
        let job = started_job(&press(&mut editor, ":lgrep three<CR>"));
        let effects = press(&mut editor, "<C-w>T");
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::StopJob { .. })),
            "the job goes on"
        );
        output(&mut editor, job.id, "main.c:3:1:three four\n");
        let _ = done(&mut editor, job.id, exited(0));
        assert_eq!(editor.location_list().map(|l| l.len()), Some(1));
    }

    #[test]
    fn output_fills_the_list_as_it_comes_and_the_end_goes_to_the_first_entry() {
        // The job's window follows its output, and shows the list once the job is done.
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":grep three<CR>"));
        let _ = send(
            &mut editor,
            ServiceMessage::JobStarted {
                id: job.id,
                fallback: false,
            },
        );
        assert_eq!(current_file(&editor), "/test/main.c", "focus stays");
        assert_eq!(editor.window_ids().len(), 2, "the job's window opened");
        output(&mut editor, job.id, "searching...\nmain.c:3:1:three four\n");
        assert_eq!(
            editor.quickfix_list().map(|l| l.len()),
            Some(2),
            "the list fills while the job runs"
        );
        assert_eq!(
            editor.quickfix_list().map(|l| l.index()),
            Some(1),
            "the first valid entry is current"
        );
        assert_eq!(
            slot_text(&editor),
            (
                Some(BufferKind::Job),
                "searching...\nmain.c:3:1:three four".to_string()
            )
        );
        output(&mut editor, job.id, "other.c:9:2:three\n");
        let _ = done(&mut editor, job.id, exited(0));
        assert_eq!(slot_text(&editor).0, Some(BufferKind::Quickfix));
        assert_eq!(current_file(&editor), "/test/main.c");
        assert_eq!(cursor(&editor), (3, 1), "the first valid entry");
        assert_eq!(message_text(&editor), "(2 of 3): three four");
        let list = editor.quickfix_list().expect("a list");
        assert_eq!(list.title(), ":grep three");
        assert_eq!(
            list.entries()
                .get(2)
                .and_then(|e| e.location.as_ref())
                .map(ToString::to_string),
            Some("/test/other.c".to_string()),
            "names are relative to the job's directory"
        );
        // The output stays: `:Job view` shows it with its end.
        let _ = press(&mut editor, ":Job view<CR>");
        assert_eq!(current_kind(&editor), Some(BufferKind::Job));
        assert!(
            editor
                .text()
                .map(Text::contents)
                .unwrap_or_default()
                .ends_with("other.c:9:2:three\n[exited 0]")
        );
    }

    #[test]
    fn a_key_typed_while_the_job_runs_keeps_the_cursor_where_it_is() {
        // A deliberate difference from Vim, whose :grep blocks (runtime/doc/differences.md).
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":grep three<CR>"));
        let _ = press(&mut editor, "j");
        output(
            &mut editor,
            job.id,
            "main.c:3:1:three four\nmain.c:3:7:four\n",
        );
        let _ = done(&mut editor, job.id, exited(0));
        assert_eq!(cursor(&editor), (2, 1), "the cursor stays");
        assert_eq!(message_text(&editor), ":grep three: 2 entries");
        let _ = press(&mut editor, ":cc<CR>");
        assert_eq!(cursor(&editor), (3, 1));
        // With `!` the cursor never moves.
        let job = started_job(&press(&mut editor, ":make!<CR>"));
        output(&mut editor, job.id, "main.c:1:1: error: bad\n");
        let _ = done(&mut editor, job.id, exited(2));
        assert_eq!(cursor(&editor), (3, 1));
        assert_eq!(message_text(&editor), ":make!: 1 entry");
        assert_eq!(
            editor
                .quickfix_list()
                .and_then(|l| l.current())
                .map(|e| e.kind),
            Some(EntryKind::Error)
        );
    }

    #[test]
    fn a_job_without_entries_keeps_its_output_shown() {
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":make<CR>"));
        output(&mut editor, job.id, "make: *** No targets.  Stop.\n");
        let _ = done(&mut editor, job.id, exited(2));
        assert_eq!(message_text(&editor), ":make: no entries (exited 2)");
        assert_eq!(slot_text(&editor).0, Some(BufferKind::Job));
        let job = started_job(&press(&mut editor, ":lmake<CR>"));
        let _ = done(&mut editor, job.id, Err("sh: not found".to_string()));
        assert_eq!(
            message_text(&editor),
            "vied: :lmake could not run: sh: not found"
        );
    }

    #[test]
    fn ctrl_c_in_the_jobs_window_and_job_stop_stop_it() {
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":grep x<CR>"));
        let _ = press(&mut editor, ":Job view<CR>");
        let effects = press(&mut editor, "<C-c>");
        assert!(effects.contains(&Effect::StopJob { id: job.id }));
        let effects = press(&mut editor, ":Job stop<CR>");
        assert!(effects.contains(&Effect::StopJob { id: job.id }));
        let ended = Ok(JobEnd {
            stopped: true,
            ..JobEnd::default()
        });
        let _ = done(&mut editor, job.id, ended);
        let _ = press(&mut editor, ":Job stop<CR>");
        assert_eq!(message_text(&editor), "vied: no job is running");
        let _ = press(&mut editor, &format!(":Job stop {}<CR>", job.id));
        assert_eq!(
            message_text(&editor),
            format!("vied: job {} is not running", job.id)
        );
        assert!(
            editor
                .text()
                .map(Text::contents)
                .unwrap_or_default()
                .ends_with("[stopped]")
        );
    }

    #[test]
    fn grep_inside_normal_or_global_waits_for_the_job() {
        // `:help :grep`: Vim runs the command to its end before the next one. Inside
        // `:normal`, `:g`, and `:cdo` vied waits for the job, and typed keys wait with it;
        // without `!` the cursor then goes to the first entry, as in Vim.
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":normal :grep four<C-v><CR>x<CR>"));
        assert!(editor.holds_input(), "typed keys wait for the job");
        let _ = press(&mut editor, "0");
        assert_eq!(cursor(&editor), (1, 1));
        output(&mut editor, job.id, "main.c:3:7:four\n");
        let _ = done(&mut editor, job.id, exited(0));
        assert_eq!(
            editor.text().map(Text::contents).unwrap_or_default(),
            "one\ntwo\nthree our",
            "the keys after :grep ran at the entry"
        );
        assert_eq!(cursor(&editor), (3, 1), "then the typed key ran");
        assert!(editor.normal_runs.is_empty() && !editor.holds_input());
        // `:g` runs its next line once the job has ended.
        let first = started_job(&press(&mut editor, ":g/o/grep zebra<CR>"));
        assert!(editor.global.is_some());
        let second = started_job(&done(&mut editor, first.id, exited(1)));
        let third = started_job(&done(&mut editor, second.id, exited(1)));
        let effects = done(&mut editor, third.id, exited(1));
        assert!(!effects.iter().any(|e| matches!(e, Effect::StartJob(_))));
        assert!(editor.global.is_none() && !editor.holds_input());
    }

    #[test]
    fn the_rest_of_a_line_after_grep_waits_for_the_job() {
        // Review finding H-1: `:cnext` ran at once, on the empty list. Vim runs `:grep` to
        // its end before the command after `|`.
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":grep four | cnext<CR>"));
        assert!(
            editor.holds_input(),
            "typed keys wait with the rest of the line"
        );
        output(&mut editor, job.id, "main.c:1:1:one\nmain.c:3:7:four\n");
        let _ = done(&mut editor, job.id, exited(0));
        assert_eq!(
            cursor(&editor),
            (3, 7),
            ":grep went to entry 1, then :cnext to 2"
        );
        assert!(editor.line_runs.is_empty() && !editor.holds_input());
        // `<C-c>` stops the job and drops the rest of the line.
        let job = started_job(&press(&mut editor, ":grep four | cfirst<CR>"));
        let effects = press(&mut editor, "<C-c>");
        assert!(effects.contains(&Effect::StopJob { id: job.id }));
        assert!(editor.line_runs.is_empty() && !editor.holds_input());
    }

    #[test]
    fn keys_after_a_waited_grep_wait_for_the_file_it_goes_to() {
        // Review finding H-1: `x` ran while other.c was still being read.
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":normal :grep four<C-v><CR>x<CR>"));
        output(&mut editor, job.id, "other.c:3:7:four\n");
        let effects = editor.handle(Event::Service(ServiceMessage::JobDone {
            id: job.id,
            result: exited(0),
        }));
        assert_eq!(current_file(&editor), "/test/other.c");
        assert_eq!(editor.normal_runs.len(), 1, "x waits for the read");
        assert!(editor.holds_input());
        let _ = answer(&mut editor, effects);
        assert_eq!(
            editor.text().map(Text::contents).unwrap_or_default(),
            "one\ntwo\nthree our",
            "x ran at the entry once the file was read"
        );
        assert!(editor.normal_runs.is_empty() && !editor.holds_input());
    }

    #[test]
    fn a_file_change_is_checked_once_the_commands_that_wait_have_ended() {
        // Review finding M-3: W12 was asked while `:normal` waited for the job, and the keys
        // typed to answer it waited with the commands.
        let mut editor = started();
        let _ = press(&mut editor, "x");
        let buffer = editor.window().buffer();
        let read = Fingerprint {
            size: 18,
            ..Fingerprint::default()
        };
        editor
            .buffers
            .get_mut(buffer)
            .expect("the buffer exists")
            .set_seen(Some(read));
        let job = started_job(&press(&mut editor, ":normal :grep zebra<C-v><CR><CR>"));
        let effects = send(
            &mut editor,
            ServiceMessage::FileChanged {
                buffer,
                change: ExternalChange::Changed(Fingerprint {
                    size: 20,
                    ..Fingerprint::default()
                }),
            },
        );
        assert!(
            editor.prompt.is_none(),
            "no question while the commands wait"
        );
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::CheckFile { .. }))
        );
        let effects = done(&mut editor, job.id, exited(1));
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::CheckFile { .. })),
            "the file is checked once they have ended"
        );
    }

    #[test]
    fn a_failed_job_that_normal_waited_for_drops_the_rest_of_its_keys() {
        // As an error does in Vim, it ends the keys of `:normal` that are left.
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":normal :grep four<C-v><CR>x<CR>"));
        let _ = done(&mut editor, job.id, Err("cannot run 'sh'".to_string()));
        assert_eq!(
            editor.text().map(Text::contents).unwrap_or_default(),
            "one\ntwo\nthree four",
            "x did not run"
        );
        assert!(editor.normal_runs.is_empty() && !editor.holds_input());
        assert!(message_text(&editor).contains("could not run"));
    }

    #[test]
    fn ctrl_c_stops_the_job_that_commands_wait_for_and_the_commands() {
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":normal :grep four<C-v><CR>x<CR>"));
        let _ = press(&mut editor, "0");
        let effects = press(&mut editor, "<C-c>");
        assert!(effects.contains(&Effect::StopJob { id: job.id }));
        assert_eq!(message_text(&editor), "Interrupted");
        assert!(editor.normal_runs.is_empty() && !editor.holds_input());
        output(&mut editor, job.id, "main.c:3:7:four\n");
        let stopped = Ok(JobEnd {
            stopped: true,
            ..JobEnd::default()
        });
        let _ = done(&mut editor, job.id, stopped);
        assert_eq!(
            editor.text().map(Text::contents).unwrap_or_default(),
            "one\ntwo\nthree four",
            "the rest of :normal did not run"
        );
        assert_eq!(cursor(&editor), (1, 1), "the cursor stays");
    }

    #[test]
    fn a_location_list_job_stops_when_no_window_shows_its_list() {
        let mut editor = started();
        let _ = press(&mut editor, ":split<CR>");
        let job = started_job(&press(&mut editor, ":lgrep three<CR>"));
        // The window whose list the job fills closes; its output is still shown.
        let effects = press(&mut editor, ":close<CR>");
        assert!(!effects.contains(&Effect::StopJob { id: job.id }));
        let slot = editor
            .window_ids()
            .into_iter()
            .find(|&id| {
                editor
                    .window_by_id(id)
                    .and_then(|w| editor.buffer(w.buffer()))
                    .is_some_and(|b| b.kind() == BufferKind::Job)
            })
            .expect("the job's window stays");
        assert!(editor.enter_window(slot));
        let effects = press(&mut editor, ":close<CR>");
        assert!(effects.contains(&Effect::StopJob { id: job.id }));
    }

    #[test]
    fn a_new_job_for_the_same_list_stops_the_one_before() {
        let mut editor = started();
        let first = started_job(&press(&mut editor, ":grep a<CR>"));
        let effects = press(&mut editor, ":grep b<CR>");
        let second = started_job(&effects);
        assert!(effects.contains(&Effect::StopJob { id: first.id }));
        assert_eq!(editor.quickfix_stack().len(), 2);
        // The first job's late output goes to its own list, which is no longer current.
        output(&mut editor, first.id, "main.c:1:1:a\n");
        let _ = done(&mut editor, first.id, exited(0));
        assert_eq!(editor.quickfix_list().map(|l| l.len()), Some(0));
        assert_eq!(slot_text(&editor).0, Some(BufferKind::Job));
        // A location list job does not stop a quickfix one.
        let effects = press(&mut editor, ":lgrep c<CR>");
        assert!(!effects.contains(&Effect::StopJob { id: second.id }));
        assert_eq!(editor.running_jobs().len(), 2);
        assert_eq!(
            printed(&mut editor, "Job list"),
            [
                "  # state            list      command",
                "  1 exited 0         quickfix  rg --vimgrep --smart-case a",
                "  2 running          quickfix  rg --vimgrep --smart-case b",
                "  3 running          location  rg --vimgrep --smart-case c",
            ]
        );
    }

    #[test]
    fn grepadd_adds_to_the_current_list() {
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":grep a<CR>"));
        output(&mut editor, job.id, "main.c:1:1:one\n");
        let _ = done(&mut editor, job.id, exited(0));
        let job = started_job(&press(&mut editor, ":grepadd b<CR>"));
        output(&mut editor, job.id, "main.c:2:1:two\n");
        let _ = done(&mut editor, job.id, exited(0));
        assert_eq!(editor.quickfix_stack().len(), 1);
        assert_eq!(editor.quickfix_list().map(|l| l.len()), Some(2));
    }

    #[test]
    fn grepadd_without_a_list_goes_to_the_first_valid_entry_of_the_one_it_makes() {
        // Review finding M-2. Checked against Vim 9.1 with `vim -es`: `:grepadd` that makes a
        // list goes to its first valid entry, and one that adds to a list without valid
        // entries keeps the list's current entry.
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":grepadd two<CR>"));
        output(&mut editor, job.id, "status\nmain.c:2:1:two\n");
        let _ = done(&mut editor, job.id, exited(0));
        assert_eq!(editor.quickfix_list().map(|l| l.index()), Some(1));
        assert_eq!(cursor(&editor), (2, 1));
        let job = started_job(&press(&mut editor, ":grep none<CR>"));
        output(&mut editor, job.id, "a note\n");
        let _ = done(&mut editor, job.id, exited(0));
        let _ = press(&mut editor, "gg");
        let job = started_job(&press(&mut editor, ":grepadd three<CR>"));
        output(&mut editor, job.id, "status\nmain.c:3:1:three\n");
        let _ = done(&mut editor, job.id, exited(0));
        let list = editor.quickfix_list().expect("a list");
        assert_eq!((list.len(), list.index()), (3, 0));
        assert_eq!(cursor(&editor), (1, 1), "entry 1 names no file");
    }

    #[test]
    fn the_fallback_reads_grep_output() {
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":grep two<CR>"));
        let _ = send(
            &mut editor,
            ServiceMessage::JobStarted {
                id: job.id,
                fallback: true,
            },
        );
        assert_eq!(
            message_text(&editor),
            format!(
                "[Job {}] rg is not installed here; running grep -rnIH",
                job.id
            )
        );
        output(&mut editor, job.id, "./main.c:2:two\n");
        let _ = done(&mut editor, job.id, exited(0));
        assert_eq!(cursor(&editor), (2, 1));
    }

    #[test]
    fn output_over_the_limit_is_reported() {
        let mut editor = started();
        let job = started_job(&press(&mut editor, ":grep two<CR>"));
        let _ = press(&mut editor, "l");
        output(&mut editor, job.id, "main.c:2:1:two\n");
        let ended = Ok(JobEnd {
            over_limit: true,
            ..JobEnd::default()
        });
        let _ = done(&mut editor, job.id, ended);
        let limit = job.limit;
        assert_eq!(
            message_text(&editor),
            ":grep two: 1 entry",
            "the count follows the warning"
        );
        assert!(
            editor
                .buffers()
                .any(|b| b.text().contents().ends_with(&format!(
                    "[output reached the limit of {limit} bytes; the job was stopped]"
                )))
        );
    }

    #[test]
    fn job_commands_check_their_arguments() {
        let mut editor = started();
        let _ = press(&mut editor, ":Job view<CR>");
        assert_eq!(message_text(&editor), "vied: there are no jobs");
        let _ = press(&mut editor, ":Job<CR>");
        assert_eq!(message_text(&editor), "vied: there are no jobs");
        let _ = press(&mut editor, ":Job stop 9<CR>");
        assert_eq!(message_text(&editor), "vied: there is no job 9");
        let _ = press(&mut editor, ":Job frob<CR>");
        assert_eq!(message_text(&editor), "vied: unknown :Job action \"frob\"");
        let _ = press(&mut editor, ":Job stop x<CR>");
        assert_eq!(message_text(&editor), "vied: not a job number: stop x");
        let _ = press(&mut editor, ":Job stop 1 2<CR>");
        assert_eq!(message_text(&editor), "E488: Trailing characters: 2");
        let _ = press(&mut editor, ":Job list 3<CR>");
        assert_eq!(message_text(&editor), "E488: Trailing characters: 3");
    }
}
