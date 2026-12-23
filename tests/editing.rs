//! Table-driven editing tests and the Vim differential runner (plan M1.3, design §23).
//!
//! Every case in `tests/editing/*.toml` runs in vied's core, with no terminal and no runtime.
//! Where `vim` is installed, each case also runs in Vim (`vim -Nu NONE -i NONE -n -es`),
//! which must give the same result unless `tests/editing/vim_deviations.toml` lists the case as
//! an intentional difference. A listed case must actually differ from Vim, so that the list
//! stays accurate. Without `vim`, local runs skip the Vim comparison with a notice; in CI
//! (`CI` set) they fail.
//!
//! A case file holds `[[case]]` tables:
//!
//! ```toml
//! [[case]]
//! name = "dw_deletes_to_the_next_word"   # unique across all files
//! help = "dw"                            # the :help tag the behavior comes from (optional)
//! options = "sw=4 et"                    # :set arguments for both engines (optional)
//! before = "hello |world foo"            # the text, with `|` marking the cursor
//! keys = "dw"                            # keys in Vim notation
//! after = "hello |foo"                   # the expected text and cursor
//! registers = { '"' = "world " }         # expected register text (optional)
//! values = { ts = "4", nu = "1" }        # expected option values, as Vim's `&ts` (optional)
//! # registers = { a = { text = "x\n", type = "V" } } also checks the type: v, V, or b{width}
//! mode = "Insert"                        # the expected mode, when not Normal (vied only)
//! message = "3 fewer lines"              # the expected message (vied only)
//! marker = "#"                           # another cursor marker, for text with `|` (optional)
//! vim = false                            # vied only: Vim cannot run the case (optional)
//! quickfix = [{ line = 2, col = 3, text = "x" }]  # a quickfix list in the file (optional)
//! loclist = [{ line = 2, type = "E", text = "y" }] # the window's location list (optional)
//! qfidx = 2                              # the expected current quickfix entry (optional)
//! llidx = 1                              # the expected current location list entry
//! ```
//!
//! A list entry has `line`, and optionally `col`, `end_line`, `end_col`, `type` (`E`, `W`,
//! `I`, `N`), and `text`, all in the case's file, as `setqflist()` takes them; `valid = false`
//! makes an entry that is only text.
//!
//! `before` and `after` hold the buffer's lines joined by line breaks; one final line break is
//! ignored, so multi-line strings can end on their own line. Cases that end outside Normal
//! mode are not run in Vim, because the runner leaves Insert mode at the end of the keys.
//!
//! Captured shell commands (filters, `:r !`, and `:w !`) run with `sh -c`, as Vim runs them,
//! so cases use only commands that every system has, such as `tr` and `sort`. A command that
//! takes the terminal (`:!`) is not run, and Vim's Ex mode shows no "Press ENTER" prompt
//! after one, so cases leave them out.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use vied::core::buffer::FileMetadata;
use vied::core::clock::ManualClock;
use vied::core::editor::{ClipboardAccess, Editor, EditorConfig};
use vied::core::event::{
    ClipboardSelection, ClipboardText, Effect, Event, LoadedFile, ServiceMessage, ShellJob,
    ShellMode, ShellOutcome, TerminalEvent, TimerId,
};
use vied::core::keymap::{NotationContext, parse_keys};
use vied::core::location::{EnvPath, Location};
use vied::core::options::{
    OptionContext, OptionId, OptionKind, OptionScope, OptionStore, OptionValue, RawOptionValue,
};
use vied::core::quickfix::{Entry, EntryKind};
use vied::core::registers::{RegisterKind, RegisterName};
use vied::core::text::{ByteCol, LineIdx, Position, Text};

/// The terminal size both engines use: 22 text rows, a status line, and the command line.
const WIDTH: u16 = 80;
const HEIGHT: u16 = 24;
/// How long one Vim run may take.
const VIM_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseFile {
    #[serde(rename = "case", default)]
    cases: Vec<Case>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    #[serde(default)]
    help: Option<String>,
    #[serde(default)]
    options: String,
    before: String,
    keys: String,
    after: String,
    #[serde(default = "default_marker")]
    marker: char,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    registers: BTreeMap<String, ExpectedRegister>,
    /// Option values after the keys, as Vim's `&name` gives them (booleans as 0 and 1).
    #[serde(default)]
    values: BTreeMap<String, String>,
    /// The windows of the tab page after the keys, as `col(1, row(2, 3))` with window numbers
    /// (Vim's `winlayout()`).
    #[serde(default)]
    layout: Option<String>,
    /// The number of the current window.
    #[serde(default)]
    window: Option<usize>,
    /// The size of each window's text, as `{width}x{height}`, in window-number order (Vim's
    /// `winwidth()` and `winheight()`).
    #[serde(default)]
    sizes: Option<Vec<String>>,
    /// The current tab page and the number of tab pages, as `2/3`.
    #[serde(default)]
    tab: Option<String>,
    #[serde(default = "yes")]
    vim: bool,
    /// A quickfix list set before the keys, as `setqflist()` sets one.
    #[serde(default)]
    quickfix: Vec<ListEntry>,
    /// A location list of the window, set before the keys.
    #[serde(default)]
    loclist: Vec<ListEntry>,
    /// The current quickfix entry after the keys, from 1 (`getqflist({'idx': 0})`).
    #[serde(default)]
    qfidx: Option<usize>,
    /// The current location list entry after the keys, from 1.
    #[serde(default)]
    llidx: Option<usize>,
    /// The text of a second file, compared with the case's file in diff mode before the
    /// keys: `:vert diffsplit` of it, then back to the case's window (`:help diff`).
    #[serde(default)]
    other: Option<String>,
    /// The text of the second file's buffer after the keys.
    #[serde(default)]
    other_after: Option<String>,
    /// The file the case came from.
    #[serde(skip)]
    file: String,
}

fn default_marker() -> char {
    '|'
}

fn yes() -> bool {
    true
}

/// An entry of a quickfix or location list, in the case's file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListEntry {
    line: usize,
    #[serde(default)]
    col: usize,
    #[serde(default)]
    end_line: usize,
    #[serde(default)]
    end_col: usize,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    text: String,
    #[serde(default = "yes")]
    valid: bool,
}

impl ListEntry {
    /// The entry as vied's list holds it, in `location`.
    fn entry(&self, location: &Location) -> Entry {
        if !self.valid {
            return Entry::text_only(self.text.clone());
        }
        Entry {
            location: Some(location.clone()),
            line: self.line,
            col: self.col,
            end_line: self.end_line,
            end_col: self.end_col,
            kind: EntryKind::from_type(&self.kind),
            text: self.text.clone(),
            valid: true,
            ..Entry::default()
        }
    }

    /// The entry as `setqflist()` takes it, in the current buffer.
    fn vim(&self) -> String {
        if !self.valid {
            return format!("{{'text': {}}}", vim_quote(&self.text));
        }
        format!(
            "{{'bufnr': bufnr(''), 'lnum': {}, 'col': {}, 'end_lnum': {}, 'end_col': {}, \
             'type': {}, 'text': {}}}",
            self.line,
            self.col,
            self.end_line,
            self.end_col,
            vim_quote(&self.kind),
            vim_quote(&self.text)
        )
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum ExpectedRegister {
    Text(String),
    Typed {
        text: String,
        #[serde(rename = "type")]
        kind: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviationFile {
    #[serde(rename = "deviation", default)]
    deviations: Vec<Deviation>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Deviation {
    case: String,
    reason: String,
    reference: String,
}

/// What a run produced: the text, the cursor as (line, byte column), and registers as
/// (text, type).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Outcome {
    text: String,
    cursor: (usize, usize),
    registers: BTreeMap<String, (String, String)>,
    values: BTreeMap<String, String>,
    windows: Windows,
    /// The current quickfix and location list entries, from 1.
    lists: Lists,
    /// The text of the diff mode's second buffer.
    other: Option<String>,
}

/// The current entries of the lists; an expectation compares only what the case gives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Lists {
    qfidx: Option<usize>,
    llidx: Option<usize>,
}

/// The windows and tab pages; an expectation compares only what the case gives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Windows {
    layout: Option<String>,
    window: Option<usize>,
    sizes: Option<Vec<String>>,
    tab: Option<String>,
}

impl Case {
    fn label(&self) -> String {
        match &self.help {
            Some(help) => format!("{} ({}, :help {help})", self.name, self.file),
            None => format!("{} ({})", self.name, self.file),
        }
    }

    /// Splits `text` into the buffer text and the cursor position the marker shows.
    fn split_marker(&self, text: &str) -> Result<(String, (usize, usize)), String> {
        let text = text.strip_suffix('\n').unwrap_or(text);
        let at = text
            .find(self.marker)
            .ok_or_else(|| format!("{}: no cursor marker `{}`", self.label(), self.marker))?;
        let before = text.get(..at).unwrap_or_default();
        let rest = text.get(at + self.marker.len_utf8()..).unwrap_or_default();
        let line = before.matches('\n').count();
        let col = before
            .rfind('\n')
            .map_or(before.len(), |nl| before.len() - nl - 1);
        Ok((format!("{before}{rest}"), (line, col)))
    }

    fn expected(&self) -> Result<Outcome, String> {
        let (text, cursor) = self.split_marker(&self.after)?;
        let registers = self
            .registers
            .iter()
            .map(|(name, expected)| {
                let value = match expected {
                    ExpectedRegister::Text(text) => (text.clone(), String::new()),
                    ExpectedRegister::Typed { text, kind } => (text.clone(), kind.clone()),
                };
                (name.clone(), value)
            })
            .collect();
        Ok(Outcome {
            text,
            cursor,
            registers,
            values: self.values.clone(),
            windows: Windows {
                layout: self.layout.clone(),
                window: self.window,
                sizes: self.sizes.clone(),
                tab: self.tab.clone(),
            },
            lists: Lists {
                qfidx: self.qfidx,
                llidx: self.llidx,
            },
            other: self
                .other_after
                .as_ref()
                .map(|t| t.strip_suffix('\n').unwrap_or(t).to_string()),
        })
    }

    /// Whether Vim runs the case.
    fn runs_in_vim(&self) -> bool {
        self.vim && self.mode.as_deref().is_none_or(|mode| mode == "Normal")
    }
}

/// Compares an outcome with the expected one; register types are compared only where the
/// case gives one.
fn differences(expected: &Outcome, actual: &Outcome, marker: char) -> Vec<String> {
    let mut problems = Vec::new();
    if (&expected.text, expected.cursor) != (&actual.text, actual.cursor) {
        problems.push(format!(
            "text\n    expected: {:?}\n    actual:   {:?}",
            show(&expected.text, expected.cursor, marker),
            show(&actual.text, actual.cursor, marker)
        ));
    }
    for (name, value) in &expected.values {
        let actual_value = actual.values.get(name).cloned().unwrap_or_default();
        if *value != actual_value {
            problems.push(format!(
                "option {name}: expected {value:?}, actual {actual_value:?}"
            ));
        }
    }
    let (want, got) = (&expected.windows, &actual.windows);
    if want.layout.is_some() && want.layout != got.layout {
        problems.push(format!(
            "layout: expected {:?}, actual {:?}",
            want.layout, got.layout
        ));
    }
    if want.window.is_some() && want.window != got.window {
        problems.push(format!(
            "window: expected {:?}, actual {:?}",
            want.window, got.window
        ));
    }
    if want.sizes.is_some() && want.sizes != got.sizes {
        problems.push(format!(
            "sizes: expected {:?}, actual {:?}",
            want.sizes, got.sizes
        ));
    }
    if want.tab.is_some() && want.tab != got.tab {
        problems.push(format!(
            "tab: expected {:?}, actual {:?}",
            want.tab, got.tab
        ));
    }
    let (want, got) = (expected.lists, actual.lists);
    if want.qfidx.is_some() && want.qfidx != got.qfidx {
        problems.push(format!(
            "qfidx: expected {:?}, actual {:?}",
            want.qfidx, got.qfidx
        ));
    }
    if want.llidx.is_some() && want.llidx != got.llidx {
        problems.push(format!(
            "llidx: expected {:?}, actual {:?}",
            want.llidx, got.llidx
        ));
    }
    if expected.other.is_some() && expected.other != actual.other {
        problems.push(format!(
            "other buffer\n    expected: {:?}\n    actual:   {:?}",
            expected.other, actual.other
        ));
    }
    for (name, (text, kind)) in &expected.registers {
        let (actual_text, actual_kind) = actual.registers.get(name).cloned().unwrap_or_default();
        if *text != actual_text || (!kind.is_empty() && *kind != actual_kind) {
            problems.push(format!(
                "register {name}: expected {text:?} ({kind}), actual {actual_text:?} \
                 ({actual_kind})"
            ));
        }
    }
    problems
}

/// The text with the cursor marker inserted at the cursor.
fn show(text: &str, (line, col): (usize, usize), marker: char) -> String {
    let mut out = String::new();
    for (i, l) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if i == line {
            let col = col.min(l.len());
            let col = (0..=col)
                .rev()
                .find(|c| l.is_char_boundary(*c))
                .unwrap_or(0);
            out.push_str(l.get(..col).unwrap_or_default());
            out.push(marker);
            out.push_str(l.get(col..).unwrap_or_default());
        } else {
            out.push_str(l);
        }
    }
    out
}

fn editing_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("editing")
}

/// Reads every case file; an error names the file.
fn load_cases() -> Result<Vec<Case>, String> {
    let dir = editing_dir();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(|err| format!("{}: {err}", dir.display()))? {
        let path = entry
            .map_err(|err| format!("{}: {err}", dir.display()))?
            .path();
        if path.extension().is_some_and(|e| e == "toml")
            && path.file_name().is_some_and(|n| n != "vim_deviations.toml")
        {
            files.push(path);
        }
    }
    files.sort();
    let mut cases = Vec::new();
    for path in files {
        let source =
            std::fs::read_to_string(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        let file: CaseFile =
            toml::from_str(&source).map_err(|err| format!("{}: {err}", path.display()))?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        cases.extend(file.cases.into_iter().map(|mut case| {
            case.file.clone_from(&name);
            case
        }));
    }
    Ok(cases)
}

/// Reads the list of intentional differences from Vim.
fn load_deviations() -> Result<Vec<Deviation>, String> {
    let path = editing_dir().join("vim_deviations.toml");
    let source =
        std::fs::read_to_string(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    let file: DeviationFile =
        toml::from_str(&source).map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(file.deviations)
}

/// Parses `:set` arguments: `name=value`, `name`, and `noname`.
fn parse_options(spec: &str) -> Result<Vec<(OptionId, OptionValue)>, String> {
    spec.split_whitespace()
        .map(|item| {
            let (id, raw) = match item.split_once('=') {
                Some((name, value)) => {
                    let id = OptionId::from_name(name).ok_or(format!("unknown option {name}"))?;
                    let raw = if id.def().kind() == OptionKind::Number {
                        RawOptionValue::Integer(value.parse().map_err(|_| item.to_string())?)
                    } else {
                        RawOptionValue::String(value.to_string())
                    };
                    (id, raw)
                }
                None => match OptionId::from_name(item) {
                    Some(id) => (id, RawOptionValue::Bool(true)),
                    None => {
                        let id = item
                            .strip_prefix("no")
                            .and_then(OptionId::from_name)
                            .ok_or(format!("unknown option {item}"))?;
                        (id, RawOptionValue::Bool(false))
                    }
                },
            };
            let value = id.def().validate(raw).map_err(|err| err.to_string())?;
            Ok((id, value))
        })
        .collect()
}

fn register_type(kind: RegisterKind) -> String {
    match kind {
        RegisterKind::Charwise => "v".to_string(),
        RegisterKind::Linewise => "V".to_string(),
        RegisterKind::Blockwise { width } => format!("b{width}"),
    }
}

/// The result of running a case in vied, with what only vied reports.
struct ViedRun {
    outcome: Outcome,
    mode: String,
    message: Option<String>,
}

fn run_vied(case: &Case) -> Result<ViedRun, String> {
    let (text, (line, col)) = case.split_marker(&case.before)?;
    let mut options = OptionStore::default();
    for (id, value) in parse_options(&case.options)? {
        let _change = options
            .set_global(id, value)
            .map_err(|err| err.to_string())?;
    }
    let config = EditorConfig {
        options,
        width: WIDTH,
        height: HEIGHT,
        clipboard: ClipboardAccess::ReadWrite,
        ..EditorConfig::default()
    };
    let mut editor = Editor::new(config, Arc::new(ManualClock::default()));
    let path = EnvPath::new("/test/file.txt").map_err(|err| err.to_string())?;
    let location = Location::local(path);
    let effects = editor.open(vec![location.clone()]);
    let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
        return Err("opening a file did not read it".to_string());
    };
    let file = LoadedFile {
        bytes: u64::try_from(text.len()).unwrap_or(0),
        text: Text::from(text.as_str()),
        metadata: FileMetadata {
            end_of_line: true,
            ..FileMetadata::default()
        },
    };
    let mut world = World::default();
    if let Some(other) = &case.other {
        let other = other.strip_suffix('\n').unwrap_or(other);
        world
            .files
            .insert(OTHER_FILE.to_string(), other.to_string());
    }
    // The file service classifies a file before it answers with its text.
    if let Some(location) = editor.buffer(buffer).and_then(|b| b.location().cloned()) {
        let _ = editor.handle(Event::Service(ServiceMessage::FileClassified {
            buffer,
            location,
            skip_listed: false,
        }));
    }
    let effects = editor.handle(Event::Service(ServiceMessage::FileLoaded {
        buffer,
        result: Ok(file),
    }));
    world.serve(&mut editor, effects);
    if !case.quickfix.is_empty() {
        let entries = case.quickfix.iter().map(|e| e.entry(&location)).collect();
        editor.set_quickfix_list(":setqflist()", entries);
    }
    if !case.loclist.is_empty() {
        let entries = case.loclist.iter().map(|e| e.entry(&location)).collect();
        editor.set_location_list(":setloclist()", entries);
    }
    if case.other.is_some() {
        let setup = format!(":vert diffsplit {OTHER_FILE}<CR><C-w>p");
        for key in parse_keys(&setup, NotationContext::default()).map_err(|e| e.to_string())? {
            let effects = editor.handle(Event::Terminal(TerminalEvent::Key(key)));
            world.serve(&mut editor, effects);
        }
    }
    editor.set_cursor_position(Position::new(LineIdx::new(line), ByteCol::new(col)));
    let keys = parse_keys(&case.keys, NotationContext::default())
        .map_err(|err| format!("keys {:?}: {err}", case.keys))?;
    for key in keys {
        let effects = editor.handle(Event::Terminal(TerminalEvent::Key(key)));
        world.serve(&mut editor, effects);
    }
    // Vim decides a mapping that waits for more keys when the keys run out.
    world.fire_timers(&mut editor);
    let text = editor
        .current_buffer()
        .map(|b| b.text().contents())
        .unwrap_or_default();
    let cursor = editor.window().cursor();
    let mut registers = BTreeMap::new();
    for name in case.registers.keys() {
        let register = name
            .chars()
            .next()
            .and_then(RegisterName::from_char)
            .ok_or(format!("unknown register {name}"))?;
        let value = editor
            .registers()
            .get(register)
            .map(|v| (v.text(), register_type(v.kind())))
            .unwrap_or_default();
        registers.insert(name.clone(), value);
    }
    let mut values = BTreeMap::new();
    for name in case.values.keys() {
        values.insert(name.clone(), vied_option_value(&editor, name)?);
    }
    Ok(ViedRun {
        outcome: Outcome {
            text,
            cursor: (cursor.line.get(), cursor.col.get()),
            registers,
            values,
            windows: Windows {
                layout: Some(editor.layout_tree().describe()),
                window: Some(editor.window_number()),
                sizes: Some(
                    editor
                        .screen_windows()
                        .iter()
                        .map(|w| format!("{}x{}", w.area.width, w.area.height))
                        .collect(),
                ),
                tab: Some(format!("{}/{}", editor.tab_number(), editor.tab_count())),
            },
            lists: Lists {
                qfidx: editor.quickfix_list().map(|l| l.index() + 1),
                llidx: editor.location_list().map(|l| l.index() + 1),
            },
            other: case.other.as_ref().map(|_| other_text(&editor)),
        },
        mode: format!("{:?}", editor.mode()),
        message: editor.message().map(|m| m.text().to_string()),
    })
}

/// The file a case's `other` text is in, in vied.
const OTHER_FILE: &str = "/test/other.txt";

/// The text of the buffer of [`OTHER_FILE`].
fn other_text(editor: &Editor) -> String {
    editor
        .buffers()
        .find(|b| {
            b.location()
                .is_some_and(|l| l.path.as_bytes() == OTHER_FILE.as_bytes())
        })
        .map(|b| b.text().contents())
        .unwrap_or_default()
}

/// An option's value as Vim's `&name`, `&l:name`, or `&g:name` gives it.
fn vied_option_value(editor: &Editor, name: &str) -> Result<String, String> {
    let (scope, bare) = match name.split_once(':') {
        Some((scope, bare)) => (scope, bare),
        None => ("", name),
    };
    let id = OptionId::from_name(bare).ok_or(format!("unknown option {name}"))?;
    let context = editor.option_context();
    let value = match scope {
        "g" => editor.options().get(id, OptionContext::default()),
        "l" => {
            let local = match id.def().scope() {
                OptionScope::Buffer | OptionScope::GlobalBuffer => context.buffer,
                OptionScope::Window | OptionScope::GlobalWindow => context.window,
                OptionScope::Global => None,
            }
            .and_then(|l| l.get(id).cloned());
            let global_local = matches!(
                id.def().scope(),
                OptionScope::GlobalBuffer | OptionScope::GlobalWindow
            );
            match local {
                Some(value) => value,
                // Vim's "no local value": -1 for numbers and booleans, empty for strings.
                None if global_local => match id.def().kind() {
                    OptionKind::Bool | OptionKind::Number => return Ok("-1".to_string()),
                    _ => return Ok(String::new()),
                },
                None => editor.options().get(id, context),
            }
        }
        _ => editor.options().get(id, context),
    };
    Ok(match value {
        OptionValue::Bool(b) => u8::from(b).to_string(),
        other => other.to_string(),
    })
}

/// The outside world of a vied run: zero-delay timers fire at once, other timers when
/// [`World::fire_timers`] is called, and the clipboard is a map from selection to text.
#[derive(Default)]
struct World {
    clipboard: BTreeMap<u8, String>,
    timers: std::collections::BTreeSet<TimerId>,
    /// The files that can be read, by path, with their text.
    files: BTreeMap<String, String>,
}

impl World {
    fn serve(&mut self, editor: &mut Editor, effects: Vec<Effect>) {
        let mut queue = std::collections::VecDeque::from(effects);
        let mut steps = 0;
        while let Some(effect) = queue.pop_front() {
            steps += 1;
            assert!(steps < 1_000_000, "the editor keeps asking for timers");
            let event = match effect {
                Effect::SetTimer { id, after } if after.is_zero() => {
                    self.timers.remove(&id);
                    Event::Timer(id)
                }
                Effect::SetTimer { id, .. } => {
                    self.timers.insert(id);
                    continue;
                }
                Effect::CancelTimer { id } => {
                    self.timers.remove(&id);
                    continue;
                }
                Effect::SetClipboard {
                    selection, text, ..
                } => {
                    self.clipboard
                        .insert(selection_key(selection), text.into_string());
                    continue;
                }
                Effect::ReadClipboard { selection, request } => {
                    let text = self
                        .clipboard
                        .get(&selection_key(selection))
                        .map(|t| ClipboardText::new(t.clone()));
                    Event::Service(ServiceMessage::ClipboardText {
                        selection,
                        request,
                        text,
                    })
                }
                Effect::RunShell(job) => Event::Service(ServiceMessage::ShellDone {
                    id: job.id,
                    result: run_shell(&job),
                }),
                Effect::LoadFile {
                    buffer, location, ..
                } => {
                    let path = String::from_utf8_lossy(location.path.as_bytes()).into_owned();
                    let Some(text) = self.files.get(&path) else {
                        continue;
                    };
                    queue.extend(
                        editor.handle(Event::Service(ServiceMessage::FileClassified {
                            buffer,
                            location,
                            skip_listed: false,
                        })),
                    );
                    Event::Service(ServiceMessage::FileLoaded {
                        buffer,
                        result: Ok(LoadedFile {
                            bytes: u64::try_from(text.len()).unwrap_or(0),
                            text: Text::from(text.as_str()),
                            metadata: FileMetadata {
                                end_of_line: true,
                                ..FileMetadata::default()
                            },
                        }),
                    })
                }
                // Comparisons run at once, as the diff worker would run them.
                Effect::Diff(job) => Event::Service(ServiceMessage::DiffDone(Box::new(
                    vied::core::diff::run_job(&job),
                ))),
                _ => continue,
            };
            queue.extend(editor.handle(event));
        }
    }
}

/// Runs a captured shell command with `sh -c`, as the app runs it with 'shell'; a command
/// that takes the terminal ends at once without running.
fn run_shell(job: &ShellJob) -> Result<ShellOutcome, String> {
    use std::io::Write as _;
    let (ShellMode::Captured { input, .. }, Some(command)) = (&job.mode, &job.command) else {
        return Ok(ShellOutcome::default());
    };
    let mut child = Command::new("sh")
        .args(["-c", command])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("sh: {err}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // The cases' input is small enough for the pipe: writing it all first cannot block.
        stdin
            .write_all(input.as_deref().unwrap_or_default().as_bytes())
            .map_err(|err| format!("sh: {err}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|err| format!("sh: {err}"))?;
    Ok(ShellOutcome {
        code: output.status.code(),
        output: String::from_utf8_lossy(&output.stdout).into_owned(),
        ..ShellOutcome::default()
    })
}

impl World {
    /// Fires the timers that are set, as if their time had passed.
    fn fire_timers(&mut self, editor: &mut Editor) {
        while let Some(id) = self.timers.pop_first() {
            let effects = editor.handle(Event::Timer(id));
            self.serve(editor, effects);
        }
    }
}

fn selection_key(selection: ClipboardSelection) -> u8 {
    match selection {
        ClipboardSelection::Clipboard => b'+',
        ClipboardSelection::Primary => b'*',
    }
}

#[test]
fn editing_cases_pass_in_vied() {
    let cases = load_cases().expect("readable case files");
    assert!(!cases.is_empty(), "tests/editing holds cases");
    let mut names = std::collections::BTreeSet::new();
    let mut report = String::new();
    for case in &cases {
        assert!(
            names.insert(case.name.clone()),
            "duplicate case {}",
            case.name
        );
        let result = case.expected().and_then(|expected| {
            let run = run_vied(case)?;
            let mut problems = differences(&expected, &run.outcome, case.marker);
            let mode = case.mode.as_deref().unwrap_or("Normal");
            if run.mode != mode {
                problems.push(format!("mode: expected {mode}, actual {}", run.mode));
            }
            if let Some(message) = &case.message
                && run.message.as_deref() != Some(message.as_str())
            {
                problems.push(format!(
                    "message: expected {message:?}, actual {:?}",
                    run.message
                ));
            }
            Ok(problems)
        });
        match result {
            Ok(problems) if problems.is_empty() => {}
            Ok(problems) => {
                let _ = writeln!(report, "{}:\n  {}", case.label(), problems.join("\n  "));
            }
            Err(err) => {
                let _ = writeln!(report, "{}: {err}", case.label());
            }
        }
    }
    assert!(report.is_empty(), "{} cases run\n{report}", cases.len());
}

#[test]
fn the_deviation_list_names_vim_cases_with_reasons() {
    let cases = load_cases().expect("readable case files");
    for deviation in load_deviations().expect("a readable deviation list") {
        let case = cases
            .iter()
            .find(|c| c.name == deviation.case)
            .unwrap_or_else(|| panic!("deviation {}: no such case", deviation.case));
        assert!(
            case.runs_in_vim(),
            "deviation {}: the case does not run in Vim",
            deviation.case
        );
        assert!(
            !deviation.reason.trim().is_empty() && !deviation.reference.trim().is_empty(),
            "deviation {}: give a reason and a reference",
            deviation.case
        );
    }
}

/// Returns Vim's version line, or `None` when `vim` cannot run.
fn vim_version() -> Option<String> {
    let output = Command::new("vim")
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::to_string)
}

/// A Vim string literal: single-quoted, with quotes doubled.
fn vim_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Keys in Vim notation as the body of a double-quoted Vim string, for `feedkeys()`.
fn vim_keys(notation: &str) -> String {
    let mut out = String::new();
    let mut rest = notation;
    while let Some(c) = rest.chars().next() {
        if c == '<'
            && let Some(end) = rest.find('>')
            && let Some(name) = rest.get(1..end)
            && !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            if name.eq_ignore_ascii_case("lt") {
                out.push('<');
            } else {
                let _ = write!(out, "\\<{name}>");
            }
            rest = rest.get(end + 1..).unwrap_or_default();
            continue;
        }
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(c),
        }
        rest = rest.get(c.len_utf8()..).unwrap_or_default();
    }
    out
}

/// `:let` commands that give Vim vied's option defaults.
fn vim_defaults() -> String {
    let mut script = String::new();
    for id in OptionId::ALL {
        let def = id.def();
        let value = match def.default_value() {
            OptionValue::Bool(b) => u8::from(b).to_string(),
            OptionValue::Number(n) => n.to_string(),
            OptionValue::String(s) | OptionValue::FlagList(s) => vim_quote(&s),
            OptionValue::StringList(items) => vim_quote(&items.join(",")),
        };
        let _ = writeln!(script, "silent! let &{} = {value}", def.name());
    }
    script
}

/// The script that runs a case in Vim, on a file holding the case's text. The keys go through
/// `feedkeys()` as typed keys, so that recording, undo steps, failing commands, and mappings
/// behave as when a user types them; Insert mode left open at the end ends as with `<Esc>`,
/// and a mapping that waits for more keys at the end is decided without them.
fn vim_script(case: &Case, out: &Path) -> Result<String, String> {
    let (_, (line, col)) = case.split_marker(&case.before)?;
    let mut script = String::new();
    script.push_str(&vim_defaults());
    let _ = writeln!(script, "set lines={HEIGHT} columns={WIDTH} laststatus=2");
    if !case.options.trim().is_empty() {
        let _ = writeln!(script, "set {}", case.options);
    }
    if !case.quickfix.is_empty() {
        let entries: Vec<String> = case.quickfix.iter().map(ListEntry::vim).collect();
        let _ = writeln!(script, "call setqflist([{}])", entries.join(", "));
    }
    if !case.loclist.is_empty() {
        let entries: Vec<String> = case.loclist.iter().map(ListEntry::vim).collect();
        let _ = writeln!(script, "call setloclist(0, [{}])", entries.join(", "));
    }
    let other = other_path(out);
    if case.other.is_some() {
        let _ = writeln!(
            script,
            "exe 'vert diffsplit ' . fnameescape({})\nwincmd p",
            vim_quote(&other.to_string_lossy())
        );
    }
    let _ = writeln!(script, "call cursor({}, {})", line + 1, col + 1);
    let _ = writeln!(
        script,
        "try\n  call feedkeys(\"{}\", 'xt')\ncatch\nendtry",
        vim_keys(&case.keys)
    );
    let registers: Vec<String> = case
        .registers
        .keys()
        .map(|name| {
            let quoted = vim_quote(name);
            format!("{quoted}: [getreg({quoted}), getregtype({quoted})]")
        })
        .collect();
    let values: Vec<String> = case
        .values
        .keys()
        .map(|name| format!("{}: string(&{name})", vim_quote(name)))
        .collect();
    script.push_str(VIM_LAYOUT_FUNCTION);
    let _ = writeln!(
        script,
        "call writefile([json_encode({{'text': getline(1, '$'), 'pos': getcurpos(), \
         'regs': {{{}}}, 'values': {{{}}}, 'layout': VLayout(winlayout()), \
         'window': winnr(), 'sizes': map(range(1, winnr('$')), \
         'winwidth(v:val) . \"x\" . winheight(v:val)'), \
         'tab': tabpagenr() . '/' . tabpagenr('$'), \
         'qfidx': getqflist({{'idx': 0}}).idx, 'llidx': getloclist(0, {{'idx': 0}}).idx, \
         'other': getbufline(bufnr({}), 1, '$')}})], {})",
        registers.join(", "),
        values.join(", "),
        vim_quote(&other.to_string_lossy()),
        vim_quote(&out.to_string_lossy())
    );
    script.push_str("qa!\n");
    Ok(script)
}

/// The second file of a diff case in Vim, beside the output file `out`.
fn other_path(out: &Path) -> PathBuf {
    out.with_extension("other.txt")
}

/// Turns Vim's `winlayout()` into the form vied's `Layout::describe` gives:
/// `col(1, row(2, 3))`, with window numbers.
const VIM_LAYOUT_FUNCTION: &str = "function! VLayout(l)
  if a:l[0] ==# 'leaf'
    return string(win_id2win(a:l[1]))
  endif
  return a:l[0] . '(' . join(map(copy(a:l[1]), 'VLayout(v:val)'), ', ') . ')'
endfunction
";

#[derive(Debug, Deserialize)]
struct VimOutput {
    text: Vec<String>,
    pos: Vec<i64>,
    regs: BTreeMap<String, (String, String)>,
    values: BTreeMap<String, String>,
    layout: String,
    window: usize,
    sizes: Vec<String>,
    tab: String,
    qfidx: usize,
    llidx: usize,
    other: Vec<String>,
}

fn run_vim(case: &Case, dir: &Path, index: usize) -> Result<Outcome, String> {
    let script_path = dir.join(format!("case{index}.vim"));
    let out_path = dir.join(format!("case{index}.json"));
    let text_path = dir.join(format!("case{index}.txt"));
    let (text, _) = case.split_marker(&case.before)?;
    std::fs::write(&text_path, format!("{text}\n")).map_err(|e| e.to_string())?;
    if let Some(other) = &case.other {
        let other = other.strip_suffix('\n').unwrap_or(other);
        std::fs::write(other_path(&out_path), format!("{other}\n")).map_err(|e| e.to_string())?;
    }
    std::fs::write(&script_path, vim_script(case, &out_path)?).map_err(|e| e.to_string())?;
    let mut child = Command::new("vim")
        .args(["-Nu", "NONE", "-i", "NONE", "-n", "-es"])
        .args(["--cmd", "set encoding=utf-8", "-S"])
        .arg(&script_path)
        .arg(&text_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("vim: {err}"))?;
    let deadline = Instant::now() + VIM_TIMEOUT;
    loop {
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("vim timed out".to_string());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let json = std::fs::read_to_string(&out_path).map_err(|e| format!("no vim output: {e}"))?;
    let output: VimOutput = serde_json::from_str(&json).map_err(|e| e.to_string())?;
    let line = output.pos.get(1).copied().unwrap_or(1).max(1);
    let col = output.pos.get(2).copied().unwrap_or(1).max(1);
    let registers = output
        .regs
        .into_iter()
        .map(|(name, (text, kind))| {
            let kind = match kind.strip_prefix('\u{16}') {
                Some(width) => format!("b{width}"),
                None => kind,
            };
            (name, (text, kind))
        })
        .collect();
    Ok(Outcome {
        text: output.text.join("\n"),
        cursor: (
            usize::try_from(line - 1).unwrap_or(0),
            usize::try_from(col - 1).unwrap_or(0),
        ),
        registers,
        values: output
            .values
            .into_iter()
            .map(|(name, value)| {
                // `string()` quotes strings; numbers are plain.
                let value = value
                    .strip_prefix('\'')
                    .and_then(|v| v.strip_suffix('\''))
                    .map_or(value.clone(), |v| v.replace("''", "'"));
                (name, value)
            })
            .collect(),
        windows: Windows {
            layout: Some(output.layout),
            window: Some(output.window),
            sizes: Some(output.sizes),
            tab: Some(output.tab),
        },
        // Vim gives 0 where there is no list.
        lists: Lists {
            qfidx: (output.qfidx > 0).then_some(output.qfidx),
            llidx: (output.llidx > 0).then_some(output.llidx),
        },
        other: case.other.as_ref().map(|_| output.other.join("\n")),
    })
}

#[test]
fn editing_cases_match_vim() {
    let Some(version) = vim_version() else {
        assert!(
            std::env::var_os("CI").is_none(),
            "vim is required in CI for the Vim differential tests"
        );
        eprintln!("NOTICE: vim not found; skipping the Vim differential tests");
        return;
    };
    eprintln!("Vim differential tests against {version}");
    let cases: Vec<Case> = load_cases()
        .expect("readable case files")
        .into_iter()
        .filter(Case::runs_in_vim)
        .collect();
    let deviations: BTreeMap<String, Deviation> = load_deviations()
        .expect("a readable deviation list")
        .into_iter()
        .map(|d| (d.case.clone(), d))
        .collect();
    let dir = tempfile::tempdir().expect("temporary directory");
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    let results: Vec<(usize, Result<Outcome, String>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(case) = cases.get(i) else { break };
                        done.push((i, run_vim(case, dir.path(), i)));
                    }
                    done
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("vim worker"))
            .collect()
    });
    let mut report = String::new();
    let mut results = results;
    results.sort_by_key(|(i, _)| *i);
    for (i, result) in results {
        let Some(case) = cases.get(i) else { continue };
        let problems = case
            .expected()
            .and_then(|expected| result.map(|actual| differences(&expected, &actual, case.marker)));
        let listed = deviations.contains_key(&case.name);
        match problems {
            Err(err) => {
                let _ = writeln!(report, "{}: {err}", case.label());
            }
            Ok(problems) if problems.is_empty() && listed => {
                let _ = writeln!(
                    report,
                    "{}: listed in vim_deviations.toml but Vim agrees",
                    case.label()
                );
            }
            Ok(problems) if !problems.is_empty() && !listed => {
                let _ = writeln!(
                    report,
                    "{}: Vim differs:\n  {}",
                    case.label(),
                    problems.join("\n  ")
                );
            }
            Ok(_) => {}
        }
    }
    assert!(
        report.is_empty(),
        "{} cases run in {version}\n{report}",
        cases.len()
    );
}
