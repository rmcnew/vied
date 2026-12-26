//! Rendering help pages: a Markdown subset with explicit tags (plan M2.2, G18).
//!
//! A page is Markdown made of headings, paragraphs, lists, fenced code blocks, code spans,
//! and pipe tables, plus two additions that make it a help page:
//!
//! - `{#name}` defines the tag `name` where it stands (Vim's `*name*`). It is shown as
//!   `*name*`; tags at the end of a line are moved to its right edge, as in Vim's help.
//! - `[text](#name)` links to the tag `name` (Vim's `|name|`), and `[text](#)` to the tag
//!   named by its text. A link is shown as `|text|`, without the backticks of code spans in
//!   its text, and `CTRL-]` on it follows it.
//!
//! A backslash before ASCII punctuation outside code spans stands for the character itself,
//! so `\{#` and `\[` are literal; `\}` and `\)` also escape inside tag names and link targets.
//! Code spans and fenced code blocks are shown as written, except that `\|` in a table row is
//! `|`, as in GitHub's tables. Tables are laid out again in aligned columns separated by two
//! spaces, without their pipes, because links show as `|text|`. Everything else is shown as
//! written.

use contracts::*;
use unicode_width::UnicodeWidthStr;

/// The column at which tags at the end of a line end, as in Vim's help files.
pub const TAG_COLUMN: usize = 78;

/// A tag defined on a page: where `*name*` starts.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HelpTag {
    name: String,
    line: usize,
    col: usize,
}

impl HelpTag {
    /// Returns the tag's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the line of the page the tag is on, counted from 0.
    #[must_use]
    pub fn line(&self) -> usize {
        self.line
    }

    /// Returns the byte column of the tag's leading `*`.
    #[must_use]
    pub fn col(&self) -> usize {
        self.col
    }
}

/// A link on a page: the bytes `start..end` of `line`, `|text|` included.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HelpLink {
    line: usize,
    start: usize,
    end: usize,
    target: String,
}

impl HelpLink {
    /// Returns the line of the page the link is on, counted from 0.
    #[must_use]
    pub fn line(&self) -> usize {
        self.line
    }

    /// Returns the byte columns the link covers, `|text|` included.
    #[must_use]
    pub fn columns(&self) -> std::ops::Range<usize> {
        self.start..self.end
    }

    /// Returns the name of the tag the link goes to.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }
}

/// A help page as shown in a help buffer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HelpPage {
    name: String,
    text: String,
    tags: Vec<HelpTag>,
    links: Vec<HelpLink>,
}

impl HelpPage {
    /// Renders the page `name` from its Markdown `source`.
    ///
    /// # Examples
    ///
    /// ```
    /// use guru::core::help::HelpPage;
    ///
    /// let page = HelpPage::render("demo.md", "# Demo {#demo}\n\nSee [the index](#index).");
    /// assert_eq!(page.lines().nth(2), Some("See |the index|."));
    /// assert_eq!(page.tags()[0].name(), "demo");
    /// assert_eq!(page.links()[0].target(), "index");
    /// ```
    #[must_use]
    #[cfg_attr(test, test_ensures(ret.is_consistent(), "tags and links lie on the page"))]
    pub fn render(name: &str, source: &str) -> Self {
        let mut out = Output::default();
        let lines: Vec<&str> = source.lines().collect();
        let mut fence: Option<&str> = None;
        let mut i = 0;
        while let Some(&line) = lines.get(i) {
            let trimmed = line.trim_start();
            if let Some(open) = fence {
                if trimmed.starts_with(open) && trimmed.trim_end().trim_matches('`').is_empty() {
                    fence = None;
                }
                out.push_literal(line);
                i += 1;
            } else if trimmed.starts_with("```") {
                let run = trimmed.len() - trimmed.trim_start_matches('`').len();
                fence = trimmed.get(..run);
                out.push_literal(line);
                i += 1;
            } else if is_table_row(line) {
                let end = lines
                    .iter()
                    .skip(i)
                    .position(|l| !is_table_row(l))
                    .map_or(lines.len(), |n| i + n);
                out.push_table(lines.get(i..end).unwrap_or(&[]));
                i = end;
            } else {
                out.push_line(inline(line, false));
                i += 1;
            }
        }
        while out.lines.last().is_some_and(String::is_empty) {
            out.lines.pop();
        }
        Self {
            name: name.to_string(),
            text: out.lines.join("\n"),
            tags: out.tags,
            links: out.links,
        }
    }

    /// Returns the page's name, its file name in `runtime/doc/`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the rendered text, lines separated by `\n`, without a final line break.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Returns the rendered lines.
    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.text.split('\n')
    }

    /// Returns the tags defined on the page, in order.
    #[must_use]
    pub fn tags(&self) -> &[HelpTag] {
        &self.tags
    }

    /// Returns the links on the page, in order.
    #[must_use]
    pub fn links(&self) -> &[HelpLink] {
        &self.links
    }

    /// Returns the link that covers byte `col` of `line`, if any.
    #[must_use]
    #[ensures(
        ret.is_none_or(|l| l.line == line && l.columns().contains(&col)),
        "the link covers the position"
    )]
    pub fn link_at(&self, line: usize, col: usize) -> Option<&HelpLink> {
        self.links
            .iter()
            .find(|l| l.line == line && l.start <= col && col < l.end)
    }

    /// Returns `true` if every tag and link lies within its line, on character boundaries.
    #[cfg(test)]
    fn is_consistent(&self) -> bool {
        let lines: Vec<&str> = self.lines().collect();
        let fits = |line: usize, start: usize, end: usize| {
            lines.get(line).is_some_and(|l| {
                end <= l.len() && l.is_char_boundary(start) && l.is_char_boundary(end)
            })
        };
        self.tags
            .iter()
            .all(|t| fits(t.line, t.col, t.col + t.name.len() + 2))
            && self.links.iter().all(|l| fits(l.line, l.start, l.end))
    }
}

/// The rendered lines with their tags and links.
#[derive(Debug, Default)]
struct Output {
    lines: Vec<String>,
    tags: Vec<HelpTag>,
    links: Vec<HelpLink>,
}

impl Output {
    fn push_literal(&mut self, line: &str) {
        self.lines.push(line.to_string());
    }

    /// Adds a rendered line, moving tags at its end to the right edge.
    fn push_line(&mut self, rendered: Inline) {
        let line = self.lines.len();
        let rendered = align_trailing_tags(rendered);
        self.add_marks(&rendered, line, 0);
        self.lines.push(rendered.text);
    }

    fn add_marks(&mut self, rendered: &Inline, line: usize, offset: usize) {
        self.tags
            .extend(rendered.tags.iter().map(|(name, col)| HelpTag {
                name: name.clone(),
                line,
                col: col + offset,
            }));
        self.links
            .extend(rendered.links.iter().map(|(start, end, target)| HelpLink {
                line,
                start: start + offset,
                end: end + offset,
                target: target.clone(),
            }));
    }

    /// Lays out a pipe table in aligned columns separated by two spaces; the delimiter row
    /// becomes a row of dashes.
    fn push_table(&mut self, rows: &[&str]) {
        let indent: String = rows
            .first()
            .map(|r| r.chars().take_while(|c| c.is_whitespace()).collect())
            .unwrap_or_default();
        let cells: Vec<Option<Vec<Inline>>> = rows
            .iter()
            .map(|row| {
                let cells = split_cells(row);
                if cells.iter().all(|c| is_delimiter_cell(c)) {
                    None
                } else {
                    Some(cells.iter().map(|c| inline(c.trim(), true)).collect())
                }
            })
            .collect();
        let mut widths: Vec<usize> = Vec::new();
        for row in cells.iter().flatten() {
            for (i, cell) in row.iter().enumerate() {
                let width = cell.text.width();
                match widths.get_mut(i) {
                    Some(w) => *w = (*w).max(width),
                    None => widths.push(width),
                }
            }
        }
        for row in cells {
            let line = self.lines.len();
            let mut text = indent.clone();
            match row {
                None => {
                    let dashes: Vec<String> = widths.iter().map(|&w| "-".repeat(w)).collect();
                    text.push_str(&dashes.join("  "));
                }
                Some(row) => {
                    let count = row.len();
                    for (i, cell) in row.into_iter().enumerate() {
                        let offset = text.len();
                        self.add_marks(&cell, line, offset);
                        text.push_str(&cell.text);
                        if i + 1 < count {
                            let width = widths.get(i).copied().unwrap_or(0);
                            let pad = width.saturating_sub(cell.text.width()) + 2;
                            text.extend(std::iter::repeat_n(' ', pad));
                        }
                    }
                }
            }
            self.lines.push(text.trim_end().to_string());
        }
    }
}

/// Inline content rendered: the text, the tags (name and byte column of the leading `*`), and
/// the links (byte columns and target).
#[derive(Debug, Default)]
struct Inline {
    text: String,
    tags: Vec<(String, usize)>,
    links: Vec<(usize, usize, String)>,
}

/// Returns `true` for a line of a pipe table.
fn is_table_row(line: &str) -> bool {
    line.trim_start().starts_with('|')
}

/// Splits a table row at its unescaped pipes, without the outer ones.
fn split_cells(row: &str) -> Vec<String> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut chars = row.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                cell.push(c);
                if let Some(next) = chars.next() {
                    cell.push(next);
                }
            }
            '|' => cells.push(std::mem::take(&mut cell)),
            _ => cell.push(c),
        }
    }
    if !cell.trim().is_empty() {
        cells.push(cell);
    }
    cells
}

/// Returns `true` for a cell of a table's delimiter row, such as `---` or `:-:`.
fn is_delimiter_cell(cell: &str) -> bool {
    let cell = cell.trim();
    let inner = cell.strip_prefix(':').unwrap_or(cell);
    let inner = inner.strip_suffix(':').unwrap_or(inner);
    !inner.is_empty() && inner.chars().all(|c| c == '-')
}

/// Renders the inline content of one line or table cell.
fn inline(src: &str, in_table: bool) -> Inline {
    let mut out = Inline::default();
    let mut rest = src;
    while let Some(c) = rest.chars().next() {
        if c == '`' {
            let (span, after) = code_span(rest);
            push_code(&mut out.text, span, in_table);
            rest = after;
            continue;
        }
        if c == '\\'
            && let Some(next) = rest.get(1..).and_then(|r| r.chars().next())
            && next.is_ascii_punctuation()
        {
            out.text.push(next);
            rest = rest.get(1 + next.len_utf8()..).unwrap_or("");
            continue;
        }
        if let Some(after_open) = rest.strip_prefix("{#")
            && let Some((name, after)) = delimited(after_open, '}')
            && !name.is_empty()
        {
            out.tags.push((name.clone(), out.text.len()));
            out.text.push('*');
            out.text.push_str(&name);
            out.text.push('*');
            rest = after;
            continue;
        }
        if c == '['
            && let Some((label, target, after)) = link(rest, in_table)
        {
            let start = out.text.len();
            out.text.push('|');
            out.text.push_str(&label);
            out.text.push('|');
            let target = if target.is_empty() { label } else { target };
            out.links.push((start, out.text.len(), target));
            rest = after;
            continue;
        }
        out.text.push(c);
        rest = rest.get(c.len_utf8()..).unwrap_or("");
    }
    out
}

/// Splits off the code span at the start of `rest`, which starts with a backtick: the span
/// with its backticks, and the text after it. A run of backticks with no closing run of the
/// same length is literal text.
fn code_span(rest: &str) -> (&str, &str) {
    let run = rest.len() - rest.trim_start_matches('`').len();
    let fence = rest.get(..run).unwrap_or("");
    let body = rest.get(run..).unwrap_or("");
    let mut search = 0;
    while let Some(found) = body.get(search..).and_then(|b| b.find(fence)) {
        let at = search + found;
        let end = at + run;
        if body.get(end..).is_some_and(|r| r.starts_with('`')) {
            // A longer run does not close the span.
            let longer = body
                .get(at..)
                .map_or(0, |r| r.len() - r.trim_start_matches('`').len());
            search = at + longer;
            continue;
        }
        let total = run + end;
        return (
            rest.get(..total).unwrap_or(rest),
            rest.get(total..).unwrap_or(""),
        );
    }
    (fence, body)
}

/// Appends a code span as written; in a table row, `\|` stands for `|`.
fn push_code(text: &mut String, span: &str, in_table: bool) {
    if in_table {
        text.push_str(&span.replace("\\|", "|"));
    } else {
        text.push_str(span);
    }
}

/// Reads text up to `close`, where `\` escapes the next character; returns the text and
/// what follows `close`. Fails at white space or if `close` never comes.
fn delimited(src: &str, close: char) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = src.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => out.push(chars.next()?.1),
            c if c == close => return Some((out, src.get(i + c.len_utf8()..)?)),
            c if c.is_whitespace() => return None,
            c => out.push(c),
        }
    }
    None
}

/// Parses a link `[label](#target)` at the start of `rest`; returns the label as shown
/// (without the backticks of its code spans), the target (empty for `(#)`), and what
/// follows.
fn link(rest: &str, in_table: bool) -> Option<(String, String, &str)> {
    let body = rest.strip_prefix('[')?;
    let mut label = String::new();
    let mut tail = body;
    loop {
        let c = tail.chars().next()?;
        match c {
            ']' => break,
            '`' => {
                let (span, after) = code_span(tail);
                let mut code = String::new();
                push_code(&mut code, span, in_table);
                label.push_str(code.trim_matches('`'));
                tail = after;
            }
            '\\' => {
                let next = tail.get(1..)?.chars().next()?;
                label.push(next);
                tail = tail.get(1 + next.len_utf8()..)?;
            }
            '[' => return None,
            c => {
                label.push(c);
                tail = tail.get(c.len_utf8()..)?;
            }
        }
    }
    let after_label = tail.get(1..)?;
    let target_src = after_label.strip_prefix("(#")?;
    let (target, after) = delimited(target_src, ')')?;
    if label.is_empty() {
        return None;
    }
    Some((label, target, after))
}

/// Moves tags at the end of a line to its right edge, so that the line ends at
/// [`TAG_COLUMN`] where it fits (Vim's help style).
fn align_trailing_tags(mut rendered: Inline) -> Inline {
    let Some(first) = trailing_tags_start(&rendered) else {
        return rendered;
    };
    let head = rendered
        .text
        .get(..first)
        .unwrap_or("")
        .trim_end()
        .to_string();
    let tags: Vec<String> = rendered
        .tags
        .iter()
        .filter(|(_, col)| *col >= first)
        .map(|(name, _)| name.clone())
        .collect();
    let tail_width = tags.iter().map(|t| t.width() + 2).sum::<usize>() + tags.len() - 1;
    let pad = TAG_COLUMN
        .saturating_sub(head.width() + tail_width)
        .max(usize::from(!head.is_empty()));
    let mut text = head;
    text.extend(std::iter::repeat_n(' ', pad));
    rendered.tags.retain(|(_, col)| *col < first);
    for (i, name) in tags.into_iter().enumerate() {
        if i > 0 {
            text.push(' ');
        }
        rendered.tags.push((name.clone(), text.len()));
        text.push('*');
        text.push_str(&name);
        text.push('*');
    }
    rendered.text = text;
    rendered
}

/// Returns where the tags at the end of a rendered line start, if the line ends in tags
/// separated only by white space and no link lies among them.
fn trailing_tags_start(rendered: &Inline) -> Option<usize> {
    let mut end = rendered.text.trim_end().len();
    let mut first = None;
    for (name, col) in rendered.tags.iter().rev() {
        if col + name.len() + 2 != end {
            break;
        }
        first = Some(*col);
        end = rendered.text.get(..*col).unwrap_or("").trim_end().len();
    }
    let first = first?;
    if rendered.links.iter().any(|(start, _, _)| *start >= first) {
        return None;
    }
    Some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(source: &str) -> HelpPage {
        HelpPage::render("test.md", source)
    }

    #[test]
    fn tags_show_as_stars_and_trailing_tags_move_to_the_right_edge() {
        let p = page("# Title {#title} {#t}\n\nA {#mid} tag.");
        let first = p.lines().next().unwrap_or_default();
        assert_eq!(first.len(), TAG_COLUMN);
        assert!(first.starts_with("# Title "));
        assert!(first.ends_with("*title* *t*"));
        assert_eq!(p.lines().nth(2), Some("A *mid* tag."));
        let names: Vec<_> = p
            .tags()
            .iter()
            .map(|t| (t.name(), t.line(), t.col()))
            .collect();
        assert_eq!(
            names,
            [
                ("title", 0, TAG_COLUMN - 11),
                ("t", 0, TAG_COLUMN - 3),
                ("mid", 2, 2)
            ]
        );
    }

    #[test]
    fn a_line_of_tags_alone_is_right_aligned() {
        let p = page("{#a}");
        assert_eq!(p.text(), format!("{}*a*", " ".repeat(TAG_COLUMN - 3)));
    }

    #[test]
    fn links_show_their_text_between_bars() {
        let p = page("See [`:s`](#:s), [the index](#index) and [`:help`](#).");
        assert_eq!(p.text(), "See |:s|, |the index| and |:help|.");
        let links: Vec<_> = p
            .links()
            .iter()
            .map(|l| (l.columns(), l.target()))
            .collect();
        assert_eq!(links, [(4..8, ":s"), (10..21, "index"), (26..33, ":help")]);
        assert_eq!(p.link_at(0, 5).map(HelpLink::target), Some(":s"));
        assert_eq!(p.link_at(0, 8), None);
    }

    #[test]
    fn code_spans_and_escapes_keep_markers_literal() {
        let p = page("`{#x}` and \\{#y} and \\[a](#b) and `` a`b `` [x](https://e)");
        assert_eq!(
            p.text(),
            "`{#x}` and {#y} and [a](#b) and `` a`b `` [x](https://e)"
        );
        assert!(p.tags().is_empty());
        assert!(p.links().is_empty());
    }

    #[test]
    fn escapes_reach_into_tag_names_and_targets() {
        let p = page("{#\\}} [paren](#\\)) x");
        assert_eq!(p.tags()[0].name(), "}");
        assert_eq!(p.links()[0].target(), ")");
    }

    #[test]
    fn fenced_blocks_are_literal() {
        let p = page("```\n{#no} [x](#y)\n```\n{#yes}");
        assert_eq!(p.lines().nth(1), Some("{#no} [x](#y)"));
        assert_eq!(p.tags().len(), 1);
        assert_eq!(p.tags()[0].line(), 3);
    }

    #[test]
    fn tables_are_aligned_without_pipes() {
        let p = page(
            "| Key | Meaning |\n|-----|---|\n| [`x`](#x) | delete `a\\|b` |\n| `long key` | y |",
        );
        let lines: Vec<&str> = p.lines().collect();
        assert_eq!(
            lines,
            [
                "Key         Meaning",
                "----------  ------------",
                "|x|         delete `a|b`",
                "`long key`  y",
            ]
        );
        assert_eq!(p.links()[0].line(), 2);
        assert_eq!(p.links()[0].columns(), 0..3);
    }

    #[test]
    fn tags_in_table_cells_keep_their_columns() {
        let p = page("| a | {#tag} b |\n|---|---|");
        assert_eq!(p.lines().next(), Some("a  *tag* b"));
        assert_eq!(p.tags()[0].col(), 3);
    }

    #[test]
    fn unclosed_markers_are_literal() {
        let p = page("{#open [text](#also open `tick");
        assert_eq!(p.text(), "{#open [text](#also open `tick");
    }

    #[test]
    fn trailing_blank_lines_are_dropped() {
        assert_eq!(page("a\n\n\n").text(), "a");
    }
}
