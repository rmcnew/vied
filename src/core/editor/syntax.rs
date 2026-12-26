//! File types, syntax highlighting, and themes in the editor (design §8.2, §8.4, §9, plan
//! M3.1–M3.4).
//!
//! The editor detects a buffer's file type when its file is read, gives the buffer the
//! language's grammar and defaults, and keeps the buffer's syntax tree aligned with every
//! change. Once an event is handled, it asks the syntax worker to parse each buffer whose text
//! changed ([`Effect::Parse`]). Before a frame is drawn, [`Editor::prepare_draw`] highlights
//! the lines the windows show, within a time budget, and hands the lines it had no time for to
//! the worker ([`Effect::Highlight`]).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use crate::core::buffer::{Buffer, BufferId, BufferKind};
use crate::core::event::Effect;

use crate::core::options::{OptionId, OptionValue};
use crate::core::presentation::{PresentationConfig, StatusLineLayout};
use crate::core::syntax::{
    Grammar, HighlightKey, HighlightResult, JobContext, Languages, SyntaxLimits, SyntaxResult,
};
use crate::core::text::{ChangeSet, LineIdx};
use crate::core::theme::{self, ColorDepth, Style, StyleSpec, Theme, ThemeError};

use super::Editor;
use super::excmd::ExCall;

/// How long [`Editor::prepare_draw`] may highlight before it leaves lines to the worker.
const HIGHLIGHT_BUDGET: Duration = Duration::from_millis(4);

/// The most bytes of the first line read for a shebang.
const SHEBANG_BYTES: usize = 256;

/// The theme files' extension.
const THEME_EXTENSION: &str = ".toml";

/// What the editor knows about how things look.
#[derive(Debug)]
pub(super) struct Presentation {
    /// The languages, built-in and configured (design §9.1).
    pub(super) languages: Arc<Languages>,
    /// When tree-sitter is used.
    pub(super) limits: SyntaxLimits,
    /// The theme, with the configuration's overrides.
    pub(super) theme: Theme,
    /// The groups the configuration overrides, applied to every theme.
    pub(super) overrides: Vec<(String, StyleSpec)>,
    /// The terminal's color depth.
    pub(super) depth: ColorDepth,
    /// The styles of each grammar's captures in the theme, by capture index.
    pub(super) captures: HashMap<Grammar, Arc<[Style]>>,
    /// The components of the status line.
    pub(super) status_line: StatusLineLayout,
    /// The directory of the user's theme files.
    pub(super) themes_dir: Option<crate::core::location::EnvPath>,
}

impl Presentation {
    /// Builds what the configuration says, with the theme it names; an error comes back when
    /// that theme cannot be used, and the default theme is used instead.
    pub(super) fn new(
        config: PresentationConfig,
        depth: ColorDepth,
        themes_dir: Option<crate::core::location::EnvPath>,
    ) -> (Self, Option<ThemeError>) {
        let (theme, error) = match configured_theme(&config, depth) {
            Ok(theme) => (theme, None),
            Err(error) => (default_theme(depth), Some(error)),
        };
        let presentation = Presentation {
            languages: Arc::new(Languages::new(&config.languages)),
            limits: config.syntax,
            theme: theme.with_overrides(&config.theme_overrides),
            overrides: config.theme_overrides,
            depth,
            captures: HashMap::new(),
            status_line: config.status_line,
            themes_dir,
        };
        (presentation, error)
    }
}

/// The theme the configuration names, read from its file when it has one.
fn configured_theme(config: &PresentationConfig, depth: ColorDepth) -> Result<Theme, ThemeError> {
    let name = config
        .theme
        .clone()
        .unwrap_or_else(|| theme::default_name(depth).to_string());
    match &config.theme_file {
        Some(file) => Theme::parse(&name, &file.text, &file.path, depth),
        None => Theme::built_in(&name, depth),
    }
}

/// The built-in theme for terminals of `depth`.
fn default_theme(depth: ColorDepth) -> Theme {
    Theme::built_in(theme::default_name(depth), depth).unwrap_or_default()
}

impl Editor {
    /// Returns the theme.
    #[must_use]
    pub fn theme(&self) -> &Theme {
        &self.presentation.theme
    }

    /// Returns the languages, built-in and configured.
    #[must_use]
    pub fn languages(&self) -> &Languages {
        &self.presentation.languages
    }

    /// The directory of the user's theme files.
    pub(super) fn themes_dir(&self) -> Option<crate::core::location::EnvPath> {
        self.presentation.themes_dir.clone()
    }

    /// Returns the components of the status line.
    #[must_use]
    pub fn status_line_layout(&self) -> &StatusLineLayout {
        &self.presentation.status_line
    }

    /// Returns the style of a syntax highlight in the theme.
    #[must_use]
    pub fn capture_style(&self, key: HighlightKey) -> Style {
        if let Some(styles) = self.presentation.captures.get(&key.grammar)
            && let Some(style) = styles.get(usize::from(key.capture))
        {
            return *style;
        }
        key.name()
            .map_or(Style::PLAIN, |name| self.presentation.theme.capture(name))
    }

    /// Gets the lines the windows show ready for drawing: highlights what it has time for
    /// and returns jobs for the syntax worker that highlight the rest. The event loop calls it
    /// before every frame.
    pub fn prepare_draw(&mut self) -> Vec<Effect> {
        let started = self.clock.now();
        let clock = Arc::clone(&self.clock);
        let mut stop = move || clock.now().saturating_sub(started) > HIGHLIGHT_BUDGET;
        let shown: Vec<(BufferId, usize, usize)> = self
            .screen_windows()
            .iter()
            .map(|shown| {
                let top = shown.window.top_line().get();
                (shown.window.buffer(), top, top + shown.area.height)
            })
            .collect();
        let mut effects = Vec::new();
        let mut grammars = Vec::new();
        for (buffer, first, end) in shown {
            let Some(buf) = self.buffers.get_mut(buffer) else {
                continue;
            };
            let (syntax, text, revision) = buf.syntax_parts();
            if let Some(tree) = syntax.tree() {
                grammars.extend(tree.layers().iter().map(|layer| layer.grammar()));
            }
            if let Some(job) = syntax.prepare(buffer, text, revision, first..end, &mut stop) {
                effects.push(Effect::Highlight(Box::new(job)));
            }
        }
        for grammar in grammars {
            self.capture_styles(grammar);
        }
        effects
    }

    /// Computes the styles of `grammar`'s captures, once per theme.
    fn capture_styles(&mut self, grammar: Grammar) {
        if self.presentation.captures.contains_key(&grammar) {
            return;
        }
        let Ok(syntax) = grammar.syntax() else {
            return;
        };
        let theme = &self.presentation.theme;
        let styles: Arc<[Style]> = syntax
            .highlights()
            .capture_names()
            .iter()
            .map(|name| theme.capture(name))
            .collect();
        self.presentation.captures.insert(grammar, styles);
    }

    // ---------------------------------------------------------------------------------------
    // File types (`:help filetype`).
    // ---------------------------------------------------------------------------------------

    /// Detects the file type of `buffer` from its file name and first line (design §9.1),
    /// and sets it up as [`Editor::filetype_changed`] does.
    pub(super) fn detect_filetype(&mut self, buffer: BufferId) {
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        let Some(location) = buf.location() else {
            return;
        };
        let path = location.path.to_string();
        let first_line = buf.text().line(LineIdx::ZERO).map(|line| {
            let mut bytes = Vec::with_capacity(SHEBANG_BYTES);
            for chunk in line.chunks() {
                let room = SHEBANG_BYTES - bytes.len();
                bytes.extend(chunk.bytes().take(room));
                if bytes.len() == SHEBANG_BYTES {
                    break;
                }
            }
            String::from_utf8_lossy(&bytes).into_owned()
        });
        let name = self
            .presentation
            .languages
            .detect(&path, first_line.as_deref())
            .map_or_else(String::new, |language| language.name().to_string());
        let _ = buf
            .options_mut()
            .set(OptionId::FileType, OptionValue::String(name));
        self.filetype_changed(buffer);
    }

    /// Detects the file type of `buffer` if it has none, after it got a file name.
    pub(super) fn detect_filetype_if_unset(&mut self, buffer: BufferId) {
        let unset = self
            .buffers
            .get(buffer)
            .is_some_and(|buf| filetype(buf).is_empty());
        if unset {
            self.detect_filetype(buffer);
        }
    }

    /// Sets `buffer` up for its 'filetype': the language's indentation and comment defaults,
    /// as Vim's file-type plugins set them, and its grammar.
    pub(super) fn filetype_changed(&mut self, buffer: BufferId) {
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        let name = filetype(buf);
        let language = self.presentation.languages.get(&name);
        let grammar = language.and_then(|language| language.grammar());
        if let Some(language) = language {
            let indentation = language.indentation();
            let local = buf.options_mut();
            let numbers = [
                (OptionId::ShiftWidth, indentation.shiftwidth),
                (OptionId::TabStop, indentation.tabstop),
                (OptionId::SoftTabStop, indentation.softtabstop),
                (OptionId::TextWidth, indentation.textwidth),
            ];
            for (id, value) in numbers {
                if let Some(value) = value {
                    let _ = local.set(id, OptionValue::Number(value));
                }
            }
            if let Some(expand) = indentation.expandtab {
                let _ = local.set(OptionId::ExpandTab, OptionValue::Bool(expand));
            }
            if let Some(comment) = language.commentstring() {
                let _ = local.set(OptionId::CommentString, OptionValue::String(comment));
            }
        }
        // Help buffers keep their own look.
        let grammar = grammar.filter(|_| buf.kind() != BufferKind::Help);
        let (syntax, text, revision) = buf.syntax_parts();
        syntax.set_grammar(grammar, text, revision, &self.presentation.limits);
        let message = syntax.off().and_then(|off| off.message());
        if let Some(message) = message
            && buffer == self.window.buffer()
        {
            self.warn(message);
        }
        self.redraw = true;
    }

    /// Gives a buffer whose text was replaced wholesale its grammar again.
    pub(super) fn restart_syntax(&mut self, buffer: BufferId) {
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        if !buf.syntax().is_unset() {
            return;
        }
        let grammar = self
            .presentation
            .languages
            .get(&filetype(buf))
            .and_then(|language| language.grammar())
            .filter(|_| buf.kind() != BufferKind::Help);
        let (syntax, text, revision) = buf.syntax_parts();
        syntax.set_grammar(grammar, text, revision, &self.presentation.limits);
    }

    /// Applies a change to the buffer's syntax tree.
    pub(super) fn syntax_edited(&mut self, buffer: BufferId, change: &ChangeSet) {
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        let (syntax, text, revision) = buf.syntax_parts();
        let turned_off = syntax.edited(change.records(), text, revision, &self.presentation.limits);
        let message = syntax.off().and_then(|off| off.message());
        if turned_off
            && let Some(message) = message
            && buffer == self.window.buffer()
        {
            self.warn(message);
        }
    }

    /// Asks the syntax worker to parse every buffer whose text changed since its last job.
    pub(super) fn collect_syntax(&mut self) {
        let languages = &self.presentation.languages;
        let limits = &self.presentation.limits;
        for (buffer, buf) in &mut self.buffers {
            if buf.syntax().grammar().is_none() {
                continue;
            }
            // The buffer's language says what its text injects: `javascriptreact` and
            // `javascript` share a grammar but not their rules.
            let language = match buf.options().get(OptionId::FileType) {
                Some(OptionValue::String(name)) if !name.is_empty() => languages.get(name),
                _ => None,
            };
            let (syntax, text, revision) = buf.syntax_parts();
            let context = JobContext {
                buffer,
                languages,
                limits,
                language,
            };
            if let Some(job) = syntax.job(text, revision, context) {
                self.effects.push(Effect::Parse(Box::new(job)));
            }
        }
    }

    /// Takes a parse from the syntax worker.
    pub(super) fn syntax_parsed(&mut self, result: SyntaxResult) {
        let buffer = result.buffer;
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        let (syntax, _, _) = buf.syntax_parts();
        if !syntax.parsed(result) {
            return;
        }
        let message = syntax.off().and_then(|off| off.message());
        if let Some(message) = message
            && buffer == self.window.buffer()
        {
            self.warn(message);
        }
        if self.is_shown(buffer) {
            self.redraw = true;
        }
    }

    /// Takes highlights from the syntax worker.
    pub(super) fn syntax_highlighted(&mut self, result: HighlightResult) {
        let buffer = result.buffer;
        let Some(buf) = self.buffers.get_mut(buffer) else {
            return;
        };
        let (syntax, _, _) = buf.syntax_parts();
        if syntax.highlighted(result) && self.is_shown(buffer) {
            self.redraw = true;
        }
    }

    /// Returns `true` if a window of the current tab page shows `buffer`.
    pub(super) fn is_shown(&self, buffer: BufferId) -> bool {
        self.screen_windows()
            .iter()
            .any(|shown| shown.window.buffer() == buffer)
    }

    // ---------------------------------------------------------------------------------------
    // Themes (`:help :colorscheme`).
    // ---------------------------------------------------------------------------------------

    /// `:colo[rscheme] [{name}]`: shows the theme's name, or switches to the theme `name`,
    /// read from the user's theme directory or built in.
    pub(super) fn ex_colorscheme(&mut self, call: &ExCall) {
        let name = call.command.args.trim();
        if name.is_empty() {
            let name = self.presentation.theme.name().to_string();
            self.info(name);
            return;
        }
        if !is_theme_name(name) {
            self.error(format!("E185: Cannot find color scheme '{name}'"));
            return;
        }
        let file = self
            .presentation
            .themes_dir
            .as_ref()
            .and_then(|dir| dir.join(format!("{name}{THEME_EXTENSION}").as_bytes()).ok());
        match file {
            Some(path) => self.effects.push(Effect::LoadTheme {
                name: name.to_string(),
                path,
            }),
            None => {
                let loaded = Theme::built_in(name, self.presentation.depth);
                self.use_theme(loaded);
            }
        }
    }

    /// Takes a theme file read for `:colorscheme`.
    pub(super) fn theme_loaded(
        &mut self,
        name: &str,
        path: &str,
        result: Result<Option<String>, String>,
    ) {
        let depth = self.presentation.depth;
        let loaded = match result {
            Ok(Some(text)) => Theme::parse(name, &text, path, depth),
            Ok(None) => Theme::built_in(name, depth),
            Err(message) => {
                self.error(format!("guru: could not read \"{path}\": {message}"));
                return;
            }
        };
        self.use_theme(loaded);
    }

    /// Switches to a theme, or shows why it cannot be used.
    fn use_theme(&mut self, theme: Result<Theme, ThemeError>) {
        match theme {
            Ok(theme) => {
                self.presentation.theme = theme.with_overrides(&self.presentation.overrides);
                self.presentation.captures.clear();
                self.redraw = true;
            }
            Err(error) => self.error(error.to_string()),
        }
    }

    /// Takes the presentation part of a reloaded configuration: its languages, limits, status
    /// line, and theme with its overrides replace the current ones. Every buffer is parsed
    /// again when the languages or the `[syntax]` limits changed, and a buffer with no file
    /// type gets the one a new rule gives its file.
    pub(super) fn presentation_loaded(&mut self, config: PresentationConfig) -> Option<String> {
        let depth = self.presentation.depth;
        let themes_dir = self.presentation.themes_dir.clone();
        let (presentation, error) = Presentation::new(config, depth, themes_dir);
        let languages_changed = presentation.languages != self.presentation.languages;
        let limits_changed = presentation.limits != self.presentation.limits;
        self.presentation = presentation;
        if languages_changed || limits_changed {
            let buffers: Vec<BufferId> = self.buffers.keys().collect();
            for buffer in buffers {
                if let Some(buf) = self.buffers.get_mut(buffer) {
                    buf.syntax_parts().0.reset();
                }
                if languages_changed {
                    // Sets the grammar of a buffer it finds a file type for.
                    self.detect_filetype_if_unset(buffer);
                }
                self.restart_syntax(buffer);
            }
        }
        self.redraw = true;
        error.map(|error| error.to_string())
    }
}

/// The buffer's 'filetype'.
fn filetype(buf: &Buffer) -> String {
    match buf.options().get(OptionId::FileType) {
        Some(OptionValue::String(name)) => name.clone(),
        _ => String::new(),
    }
}

/// Returns `true` if `name` can name a theme file: letters, digits, `_`, `-`, and `.`, not
/// starting with `.`, so that it never names a path outside the theme directory.
fn is_theme_name(name: &str) -> bool {
    !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::FileMetadata;
    use crate::core::clock::ManualClock;
    use crate::core::editor::EditorConfig;
    use crate::core::editor::tests::{classify, keys, message_text, run_parses};
    use crate::core::event::{Event, LoadedFile, ServiceMessage};
    use crate::core::location::{EnvPath, Location};
    use crate::core::syntax::SyntaxOff;
    use crate::core::text::Text;

    /// An editor showing `/test/{name}`, which holds `text`, with its file read and parsed.
    fn editor_on(name: &str, text: &str, config: EditorConfig) -> (Editor, BufferId) {
        let mut editor = Editor::new(config, Arc::new(ManualClock::default()));
        let path = EnvPath::new(format!("/test/{name}")).expect("absolute path");
        let effects = editor.open(vec![Location::local(path)]);
        let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
            panic!("opening a file asks to load it");
        };
        classify(&mut editor, buffer);
        let file = LoadedFile {
            text: Text::from(text),
            metadata: FileMetadata {
                end_of_line: true,
                ..FileMetadata::default()
            },
            bytes: u64::try_from(text.len()).unwrap_or(0),
        };
        let effects = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Ok(file),
        }));
        let _ = run_parses(&mut editor, effects);
        (editor, buffer)
    }

    fn filetype_of(editor: &Editor, buffer: BufferId) -> String {
        editor.buffer(buffer).map(filetype).unwrap_or_default()
    }

    fn grammar_of(editor: &Editor, buffer: BufferId) -> Option<Grammar> {
        editor.buffer(buffer).and_then(|b| b.syntax().grammar())
    }

    /// The names of the captures on `line`, in order.
    fn captures(editor: &Editor, buffer: BufferId, line: usize) -> Vec<String> {
        editor
            .buffer(buffer)
            .and_then(|b| b.syntax().spans(line))
            .map(|spans| {
                spans
                    .iter()
                    .filter_map(|span| span.key.name().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn theme_names_cannot_leave_the_theme_directory() {
        assert!(is_theme_name("dark"));
        assert!(is_theme_name("solarized-light.v2"));
        assert!(!is_theme_name("../etc/passwd"));
        assert!(!is_theme_name(".hidden"));
        assert!(!is_theme_name("a/b"));
        assert!(!is_theme_name("a b"));
    }

    #[test]
    fn a_file_type_is_detected_when_the_file_is_read_and_sets_its_defaults() {
        let (editor, buffer) =
            editor_on("main.py", "def f():\n    pass\n", EditorConfig::default());
        assert_eq!(filetype_of(&editor, buffer), "python");
        assert_eq!(grammar_of(&editor, buffer), Some(Grammar::Python));
        assert_eq!(editor.number_option(OptionId::ShiftWidth), 4);
        assert!(editor.flag_option(OptionId::ExpandTab));
        let comment = editor
            .options()
            .get(OptionId::CommentString, editor.option_context());
        assert_eq!(comment, OptionValue::String("# %s".into()));
        // A shebang names the file type of a file without an extension.
        let (editor, buffer) = editor_on(
            "run",
            "#!/usr/bin/env bash\necho\n",
            EditorConfig::default(),
        );
        assert_eq!(filetype_of(&editor, buffer), "sh");
        let (editor, buffer) = editor_on("notes.unknown", "text", EditorConfig::default());
        assert_eq!(filetype_of(&editor, buffer), "");
        assert_eq!(grammar_of(&editor, buffer), None);
    }

    #[test]
    fn a_new_file_gets_its_file_type_from_its_name() {
        let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
        let path = EnvPath::new("/test/new.rs").expect("absolute path");
        let effects = editor.open(vec![Location::local(path)]);
        let Some(Effect::LoadFile { buffer, .. }) = effects.first().cloned() else {
            panic!("opening a file asks to load it");
        };
        classify(&mut editor, buffer);
        let _ = editor.handle(Event::Service(ServiceMessage::FileLoaded {
            buffer,
            result: Err(crate::core::event::LoadFailure {
                kind: crate::core::event::LoadFailureKind::NotFound,
                detail: String::new(),
            }),
        }));
        assert_eq!(filetype_of(&editor, buffer), "rust");
    }

    #[test]
    fn setting_filetype_changes_the_grammar_and_the_highlights() {
        let (mut editor, buffer) = editor_on("code.txt", "fn main() {}\n", EditorConfig::default());
        assert_eq!(grammar_of(&editor, buffer), None);
        let effects = keys(&mut editor, ":set ft=rust<CR>");
        assert!(effects.iter().any(|e| matches!(e, Effect::Parse(_))));
        let _ = run_parses(&mut editor, effects);
        assert_eq!(grammar_of(&editor, buffer), Some(Grammar::Rust));
        assert!(
            editor.prepare_draw().is_empty(),
            "the screen is highlighted in time"
        );
        let names = captures(&editor, buffer, 0);
        assert!(
            names
                .iter()
                .any(|n| n == "keyword.function" || n == "keyword"),
            "{names:?}"
        );
        assert!(names.iter().any(|n| n.starts_with("function")), "{names:?}");
        // An alias names the same language.
        keys(&mut editor, ":set ft=rs<CR>");
        assert_eq!(grammar_of(&editor, buffer), Some(Grammar::Rust));
        keys(&mut editor, ":set ft=<CR>");
        assert_eq!(grammar_of(&editor, buffer), None);
        assert!(captures(&editor, buffer, 0).is_empty());
    }

    #[test]
    fn edits_are_parsed_again_and_highlighted() {
        let (mut editor, buffer) = editor_on("a.rs", "let x = 1;\n", EditorConfig::default());
        let _ = editor.prepare_draw();
        assert!(captures(&editor, buffer, 0).iter().any(|n| n == "keyword"));
        let effects = keys(&mut editor, "Ofn f() {}<Esc>");
        let parses = effects
            .iter()
            .filter(|e| matches!(e, Effect::Parse(_)))
            .count();
        assert!(parses >= 1, "each change asks for a parse");
        let _ = run_parses(&mut editor, effects);
        let _ = editor.prepare_draw();
        let first = captures(&editor, buffer, 0);
        assert!(first.iter().any(|n| n.starts_with("function")), "{first:?}");
        assert!(captures(&editor, buffer, 1).iter().any(|n| n == "keyword"));
    }

    #[test]
    fn a_parse_older_than_the_tree_is_dropped() {
        let (mut editor, buffer) = editor_on("a.rs", "let x = 1;\n", EditorConfig::default());
        let parses = |effects: Vec<Effect>| -> Vec<Effect> {
            effects
                .into_iter()
                .filter(|e| matches!(e, Effect::Parse(_)))
                .collect()
        };
        let old = parses(keys(&mut editor, "x"));
        let newer = parses(keys(&mut editor, "x"));
        assert_eq!((old.len(), newer.len()), (1, 1));
        let _ = run_parses(&mut editor, newer);
        let version = editor.buffer(buffer).map(|b| b.syntax().version());
        // The first job's result arrives after the second's: it is not used.
        let _ = run_parses(&mut editor, old);
        assert_eq!(editor.buffer(buffer).map(|b| b.syntax().version()), version);
        // Nor is one from before the grammar changed.
        let old = parses(keys(&mut editor, "x"));
        keys(&mut editor, ":set ft=c<CR>");
        let version = editor.buffer(buffer).map(|b| b.syntax().version());
        let _ = run_parses(&mut editor, old);
        assert_eq!(editor.buffer(buffer).map(|b| b.syntax().version()), version);
    }

    #[test]
    fn files_over_the_limits_are_plain_text_with_a_message() {
        let mut config = EditorConfig::default();
        config.presentation.syntax.max_line_bytes = 10;
        let (editor, buffer) = editor_on("long.rs", "let s = \"a long line\";\n", config);
        let off = editor
            .buffer(buffer)
            .and_then(|b| b.syntax().off().cloned());
        assert!(
            matches!(off, Some(SyntaxOff::LineTooLong { .. })),
            "{off:?}"
        );
        assert_eq!(
            message_text(&editor),
            "syntax highlighting is off: line 1 has 22 bytes, more than 10"
        );
        let mut config = EditorConfig::default();
        config.presentation.syntax.max_bytes = 4;
        let (editor, buffer) = editor_on("big.rs", "fn main() {}\n", config);
        let off = editor
            .buffer(buffer)
            .and_then(|b| b.syntax().off().cloned());
        assert!(matches!(off, Some(SyntaxOff::TooLarge { .. })), "{off:?}");
    }

    #[test]
    fn reloading_the_configuration_applies_new_limits_and_file_type_rules() {
        // Regression (M3 review M-6): a reload with other `[syntax]` limits left buffers as
        // they were, and a new `[languages]` rule did not reach a buffer with no file type.
        let mut config = EditorConfig::default();
        config.presentation.syntax.max_line_bytes = 10;
        let (mut editor, buffer) = editor_on("long.rs", "let s = \"a long line\";\n", config);
        let off = |editor: &Editor| {
            editor
                .buffer(buffer)
                .and_then(|b| b.syntax().off().cloned())
        };
        assert!(matches!(off(&editor), Some(SyntaxOff::LineTooLong { .. })));
        assert_eq!(
            editor.presentation_loaded(PresentationConfig::default()),
            None
        );
        assert_eq!(off(&editor), None, "a higher limit turns highlighting on");
        let mut lower = PresentationConfig::default();
        lower.syntax.max_line_bytes = 10;
        assert_eq!(editor.presentation_loaded(lower), None);
        assert!(
            matches!(off(&editor), Some(SyntaxOff::LineTooLong { .. })),
            "a lower limit turns it off"
        );

        let (mut editor, buffer) =
            editor_on("main.guru", "fn main() {}\n", EditorConfig::default());
        let filetype_of = |editor: &Editor| editor.buffer(buffer).map(filetype);
        assert_eq!(filetype_of(&editor).as_deref(), Some(""));
        let rule = PresentationConfig {
            languages: vec![crate::core::syntax::LanguageConfig {
                name: "rust".to_string(),
                extensions: vec!["guru".to_string()],
                ..Default::default()
            }],
            ..PresentationConfig::default()
        };
        assert_eq!(editor.presentation_loaded(rule), None);
        assert_eq!(filetype_of(&editor).as_deref(), Some("rust"));
        assert_eq!(
            editor
                .buffer(buffer)
                .and_then(|b| b.syntax().off().cloned()),
            None,
            "it is highlighted"
        );
    }

    fn with_config_file() -> EditorConfig {
        EditorConfig {
            config_file: Some(EnvPath::new("/home/u/.config/guru/config.toml").expect("path")),
            color_depth: ColorDepth::TrueColor,
            ..EditorConfig::default()
        }
    }

    #[test]
    fn colorscheme_reads_the_theme_directory_before_the_built_in_themes() {
        let (mut editor, _) = editor_on("a.txt", "text", with_config_file());
        let start = editor.theme().name().to_string();
        let effects = keys(&mut editor, ":colo light<CR>");
        let Some(Effect::LoadTheme { name, path }) = effects
            .iter()
            .find(|e| matches!(e, Effect::LoadTheme { .. }))
            .cloned()
        else {
            panic!("`:colorscheme` reads the theme file: {effects:?}");
        };
        assert_eq!(name, "light");
        assert_eq!(path.to_string(), "/home/u/.config/guru/themes/light.toml");
        // No such file: the built-in theme of that name.
        let _ = editor.handle(Event::Service(ServiceMessage::ThemeLoaded {
            name,
            path: path.to_string(),
            result: Ok(None),
        }));
        assert_eq!(editor.theme().name(), "light");
        assert_ne!(start, "light");
        keys(&mut editor, ":colorscheme<CR>");
        assert_eq!(message_text(&editor), "light");
        // A file of the user's.
        let _ = keys(&mut editor, ":colo mine<CR>");
        let _ = editor.handle(Event::Service(ServiceMessage::ThemeLoaded {
            name: "mine".into(),
            path: "/home/u/.config/guru/themes/mine.toml".into(),
            result: Ok(Some("[groups]\nNormal = { fg = \"#ff0000\" }\n".into())),
        }));
        assert_eq!(editor.theme().name(), "mine");
        assert_eq!(
            editor.theme().group(crate::core::theme::Group::Normal).fg,
            Some(crate::core::theme::Color::Rgb(255, 0, 0))
        );
    }

    #[test]
    fn colorscheme_reports_unknown_and_broken_themes_and_keeps_the_theme() {
        let (mut editor, _) = editor_on("a.txt", "text", with_config_file());
        let start = editor.theme().name().to_string();
        keys(&mut editor, ":colo ../../etc/passwd<CR>");
        assert_eq!(
            message_text(&editor),
            "E185: Cannot find color scheme '../../etc/passwd'"
        );
        let _ = keys(&mut editor, ":colo nosuch<CR>");
        let _ = editor.handle(Event::Service(ServiceMessage::ThemeLoaded {
            name: "nosuch".into(),
            path: "/home/u/.config/guru/themes/nosuch.toml".into(),
            result: Ok(None),
        }));
        assert_eq!(
            message_text(&editor),
            "E185: Cannot find color scheme 'nosuch'"
        );
        let _ = editor.handle(Event::Service(ServiceMessage::ThemeLoaded {
            name: "broken".into(),
            path: "/t/broken.toml".into(),
            result: Ok(Some(
                "[groups]\nNormal = { fg = \"red\", bold = 3 }\n".into(),
            )),
        }));
        assert!(
            message_text(&editor).starts_with("/t/broken.toml:2:"),
            "{}",
            message_text(&editor)
        );
        assert_eq!(editor.theme().name(), start);
        // Without a configuration directory, only the built-in themes.
        let (mut editor, _) = editor_on("a.txt", "text", EditorConfig::default());
        let effects = keys(&mut editor, ":colo light<CR>");
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::LoadTheme { .. }))
        );
        assert_eq!(editor.theme().name(), "light");
    }
}
