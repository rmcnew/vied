//! Diagnostics (design §11.5, plan M5.4): the problems servers report in a buffer, kept in
//! buffer positions and moved through edits like marks, so that they stay on their text until
//! the server reports again.

use std::collections::BTreeMap;

use super::position::{PositionEncoding, from_lsp_clamped};
use super::protocol::ServerKey;
use crate::core::text::{Bias, ChangeSet, LineIdx, Position, Text};

/// How serious a diagnostic is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Severity {
    /// An error (also when the server gives no severity).
    #[default]
    Error,
    /// A warning.
    Warning,
    /// Information.
    Info,
    /// A hint.
    Hint,
}

impl Severity {
    /// The severity of an LSP diagnostic.
    #[must_use]
    pub fn from_lsp(severity: Option<lsp_types::DiagnosticSeverity>) -> Self {
        use lsp_types::DiagnosticSeverity as S;
        match severity {
            Some(S::WARNING) => Severity::Warning,
            Some(S::INFORMATION) => Severity::Info,
            Some(S::HINT) => Severity::Hint,
            _ => Severity::Error,
        }
    }

    /// The letter quickfix lists and the sign column show.
    #[must_use]
    pub fn letter(self) -> char {
        match self {
            Severity::Error => 'E',
            Severity::Warning => 'W',
            Severity::Info => 'I',
            Severity::Hint => 'H',
        }
    }

    /// The word messages use.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
            Severity::Hint => "hint",
        }
    }
}

/// One problem in a buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Where it starts.
    pub start: Position,
    /// Where it ends.
    pub end: Position,
    /// How serious it is.
    pub severity: Severity,
    /// The message, as the server wrote it (control characters are made visible when drawn).
    pub message: String,
    /// What reported it, such as `rustc` or `clippy`.
    pub source: Option<String>,
    /// Its code, such as `E0425`.
    pub code: Option<String>,
}

impl Diagnostic {
    /// A diagnostic from a server, its range converted to buffer positions in `text`.
    #[must_use]
    pub fn from_lsp(d: &lsp_types::Diagnostic, text: &Text, encoding: PositionEncoding) -> Self {
        let start = from_lsp_clamped(text, d.range.start, encoding);
        let end = from_lsp_clamped(text, d.range.end, encoding).max(start);
        let code = d.code.as_ref().map(|code| match code {
            lsp_types::NumberOrString::Number(n) => n.to_string(),
            lsp_types::NumberOrString::String(s) => s.clone(),
        });
        Self {
            start,
            end,
            severity: Severity::from_lsp(d.severity),
            message: d.message.clone(),
            source: d.source.clone(),
            code,
        }
    }

    /// The first line of the message with its source and code: `msg [rustc E0425]`.
    #[must_use]
    pub fn summary(&self) -> String {
        let first = self.message.lines().next().unwrap_or("");
        let tag: Vec<&str> = self
            .source
            .iter()
            .chain(self.code.iter())
            .map(String::as_str)
            .collect();
        if tag.is_empty() {
            first.to_string()
        } else {
            format!("{first} [{}]", tag.join(" "))
        }
    }
}

/// How a server reported diagnostics. A server can do both: rust-analyzer publishes the
/// results of `cargo check` and answers requests with its own, and neither replaces the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Report {
    /// Published by the server (`textDocument/publishDiagnostics`).
    #[default]
    Pushed,
    /// The answer to a request (`textDocument/diagnostic`).
    Pulled,
}

/// The diagnostics of one buffer, from each server that reported some. Servers of one name
/// for other project roots are other servers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BufferDiagnostics {
    by_server: BTreeMap<(ServerKey, Report), Vec<Diagnostic>>,
}

impl BufferDiagnostics {
    /// Replaces what `server` reported in this way.
    pub fn set(&mut self, server: &ServerKey, report: Report, mut diagnostics: Vec<Diagnostic>) {
        diagnostics.sort_by_key(|d| (d.start, d.severity));
        let key = (server.clone(), report);
        if diagnostics.is_empty() {
            self.by_server.remove(&key);
        } else {
            self.by_server.insert(key, diagnostics);
        }
    }

    /// Forgets everything `server` reported.
    pub fn clear(&mut self, server: &ServerKey) {
        self.by_server.retain(|(key, _), _| key != server);
    }

    /// Returns `true` if no server reported anything.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_server.is_empty()
    }

    /// Moves every diagnostic through an edit, as marks move.
    pub fn map(&mut self, change: &ChangeSet) {
        for list in self.by_server.values_mut() {
            for d in list.iter_mut() {
                d.start = change.map_position(d.start, Bias::Left);
                d.end = change.map_position(d.end, Bias::Right).max(d.start);
            }
        }
    }

    /// Every diagnostic, by position, then severity.
    #[must_use]
    pub fn all(&self) -> Vec<&Diagnostic> {
        let mut all: Vec<&Diagnostic> = self.by_server.values().flatten().collect();
        all.sort_by_key(|d| (d.start, d.severity));
        all
    }

    /// The number of diagnostics of each severity: errors, warnings, info, hints.
    #[must_use]
    pub fn counts(&self) -> [usize; 4] {
        let mut counts = [0; 4];
        for d in self.by_server.values().flatten() {
            let slot = match d.severity {
                Severity::Error => 0,
                Severity::Warning => 1,
                Severity::Info => 2,
                Severity::Hint => 3,
            };
            if let Some(count) = counts.get_mut(slot) {
                *count += 1;
            }
        }
        counts
    }

    /// The most serious severity on `line`, for the sign column.
    #[must_use]
    pub fn worst_on(&self, line: LineIdx) -> Option<Severity> {
        self.by_server
            .values()
            .flatten()
            .filter(|d| d.start.line == line)
            .map(|d| d.severity)
            .min()
    }

    /// The diagnostics that touch `line`, by column.
    #[must_use]
    pub fn on_line(&self, line: LineIdx) -> Vec<&Diagnostic> {
        let mut on: Vec<&Diagnostic> = self
            .by_server
            .values()
            .flatten()
            .filter(|d| d.start.line <= line && line <= d.end.line)
            .collect();
        on.sort_by_key(|d| (d.start, d.severity));
        on
    }

    /// The first diagnostic that starts after `pos` (`]d`), going round to the first one.
    #[must_use]
    pub fn next_after(&self, pos: Position) -> Option<&Diagnostic> {
        let all = self.all();
        all.iter()
            .find(|d| d.start > pos)
            .or_else(|| all.first())
            .copied()
    }

    /// The last diagnostic that starts before `pos` (`[d`), going round to the last one.
    #[must_use]
    pub fn previous_before(&self, pos: Position) -> Option<&Diagnostic> {
        let all = self.all();
        all.iter()
            .rev()
            .find(|d| d.start < pos)
            .or_else(|| all.last())
            .copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::text::{ByteCol, ByteIdx, Edit, Transaction};

    fn pos(line: usize, col: usize) -> Position {
        Position::new(LineIdx::new(line), ByteCol::new(col))
    }

    fn diag(line: usize, col: usize, severity: Severity) -> Diagnostic {
        Diagnostic {
            start: pos(line, col),
            end: pos(line, col + 1),
            severity,
            message: "m".into(),
            source: None,
            code: None,
        }
    }

    /// A server named `name` for the project at `/p`.
    fn server(name: &str) -> ServerKey {
        ServerKey {
            env: crate::core::location::EnvId::Local,
            name: name.into(),
            root: crate::core::location::EnvPath::new("/p").expect("absolute"),
        }
    }

    #[test]
    fn diagnostics_move_with_the_text() {
        let mut text = Text::from("ab\ncd\n");
        let mut all = BufferDiagnostics::default();
        all.set(
            &server("s"),
            Report::Pushed,
            vec![diag(1, 1, Severity::Error)],
        );
        let change = text
            .apply(&Transaction::single(Edit::insert(ByteIdx::new(0), "x\n")))
            .expect("applies");
        all.map(&change);
        assert_eq!(all.all()[0].start, pos(2, 1));
    }

    #[test]
    fn next_and_previous_go_round() {
        let mut all = BufferDiagnostics::default();
        all.set(
            &server("a"),
            Report::Pushed,
            vec![diag(3, 0, Severity::Warning)],
        );
        all.set(
            &server("b"),
            Report::Pushed,
            vec![diag(1, 2, Severity::Error)],
        );
        assert_eq!(all.next_after(pos(0, 0)).map(|d| d.start), Some(pos(1, 2)));
        assert_eq!(all.next_after(pos(1, 2)).map(|d| d.start), Some(pos(3, 0)));
        assert_eq!(all.next_after(pos(9, 0)).map(|d| d.start), Some(pos(1, 2)));
        assert_eq!(
            all.previous_before(pos(0, 0)).map(|d| d.start),
            Some(pos(3, 0))
        );
        assert_eq!(all.counts(), [1, 1, 0, 0]);
        assert_eq!(all.worst_on(LineIdx::new(1)), Some(Severity::Error));
        all.clear(&server("b"));
        assert_eq!(all.counts(), [0, 1, 0, 0]);
        all.set(&server("a"), Report::Pushed, Vec::new());
        assert!(all.is_empty());
    }

    #[test]
    fn pushed_and_pulled_diagnostics_of_a_server_are_kept_apart() {
        let mut all = BufferDiagnostics::default();
        all.set(
            &server("ra"),
            Report::Pushed,
            vec![diag(0, 0, Severity::Warning)],
        );
        all.set(
            &server("ra"),
            Report::Pulled,
            vec![diag(1, 0, Severity::Error)],
        );
        assert_eq!(all.counts(), [1, 1, 0, 0]);
        all.set(&server("ra"), Report::Pulled, Vec::new());
        assert_eq!(all.counts(), [0, 1, 0, 0], "the pushed ones stay");
        all.set(
            &server("ra"),
            Report::Pulled,
            vec![diag(1, 0, Severity::Error)],
        );
        all.clear(&server("ra"));
        assert!(all.is_empty(), "clearing a server clears both");
    }

    #[test]
    fn servers_of_one_name_for_other_roots_are_kept_apart() {
        let mut all = BufferDiagnostics::default();
        let other = ServerKey {
            root: crate::core::location::EnvPath::new("/q").expect("absolute"),
            ..server("ra")
        };
        all.set(
            &server("ra"),
            Report::Pushed,
            vec![diag(0, 0, Severity::Warning)],
        );
        all.set(&other, Report::Pushed, vec![diag(1, 0, Severity::Error)]);
        assert_eq!(all.counts(), [1, 1, 0, 0], "neither replaces the other");
        all.clear(&other);
        assert_eq!(all.counts(), [0, 1, 0, 0], "clearing one keeps the other's");
    }

    #[test]
    fn a_summary_names_the_source_and_code() {
        let d = Diagnostic {
            message: "cannot find value\nmore".into(),
            source: Some("rustc".into()),
            code: Some("E0425".into()),
            ..diag(0, 0, Severity::Error)
        };
        assert_eq!(d.summary(), "cannot find value [rustc E0425]");
    }
}
