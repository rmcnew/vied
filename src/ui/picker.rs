//! Drawing the picker (design §14.2): a box over the windows with the query on its first line
//! and the results below, their matched characters highlighted, and beside it, when the
//! screen is wide enough, the preview of the selected result.
//!
//! Item text, file names, and preview lines come from outside vied, so every one of them goes
//! through [`sanitize`](super::sanitize) before it is drawn.

use ratatui::buffer::Buffer;
use ratatui::layout::{Position as ScreenPos, Rect};
use ratatui::style::Style;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::render::{Look, fill, put, put_str, screen_rect, tui};
use super::sanitize::{sanitize, sanitize_tail, sanitize_to_width};
use crate::core::editor::Editor;
use crate::core::options::OptionId;
use crate::core::picker::{PickTarget, PickedItem, PickerLayout, PickerState, Preview};
use crate::core::theme::{self, Group};

/// The prompt before the query.
const PROMPT: &str = "> ";

/// Draws the picker, if it is open, and returns where the cursor goes: at the end of the
/// query.
pub(super) fn draw_picker(
    buf: &mut Buffer,
    area: Rect,
    editor: &Editor,
    look: &Look<'_>,
) -> Option<ScreenPos> {
    let picker = editor.picker()?;
    let layout = PickerLayout::new(usize::from(area.width), usize::from(area.height));
    if layout.height == 0 {
        return None;
    }
    let list = screen_rect(area, layout.x, layout.y, layout.list_width, layout.height);
    let results = picker.results();
    let mut counts = format!("{}/{}", results.matched, results.total);
    if results.running {
        counts.push_str(" ...");
    }
    draw_box(buf, list, picker.source().title(), Some(&counts), look);
    let cursor = draw_query(buf, list, picker, look);
    draw_results(buf, list, picker, look);
    if layout.preview_width > 0 {
        let x = layout.x + layout.list_width;
        let rect = screen_rect(area, x, layout.y, layout.preview_width, layout.height);
        draw_preview(buf, rect, editor, picker, look);
    }
    Some(cursor)
}

/// Draws a box's border, with `title` at the left of its top edge and `counts` at the right,
/// and clears its inside.
fn draw_box(buf: &mut Buffer, rect: Rect, title: &str, counts: Option<&str>, look: &Look<'_>) {
    if rect.width < 2 || rect.height < 2 {
        return;
    }
    let border = look.style(Group::FloatBorder);
    fill(buf, rect, tui(look.normal));
    let (left, right, top, bottom) = (rect.left(), rect.right() - 1, rect.top(), rect.bottom() - 1);
    for x in left..=right {
        put(buf, x, top, "─", border);
        put(buf, x, bottom, "─", border);
    }
    for y in top..=bottom {
        put(buf, left, y, "│", border);
        put(buf, right, y, "│", border);
    }
    put(buf, left, top, "┌", border);
    put(buf, right, top, "┐", border);
    put(buf, left, bottom, "└", border);
    put(buf, right, bottom, "┘", border);
    let room = usize::from(rect.width).saturating_sub(4);
    let counts = counts.map(|c| sanitize_to_width(&format!(" {c} "), room / 2));
    let counts_width = counts.as_deref().map_or(0, UnicodeWidthStr::width);
    let title = sanitize_to_width(&format!(" {title} "), room.saturating_sub(counts_width));
    put_str(buf, left + 1, top, &title, look.style(Group::Title));
    if let Some(counts) = counts {
        let x = right.saturating_sub(u16::try_from(counts_width).unwrap_or(0));
        put_str(buf, x, top, &counts, border);
    }
}

/// Draws the query on the list's first line and returns the cell after it.
fn draw_query(buf: &mut Buffer, list: Rect, picker: &PickerState, look: &Look<'_>) -> ScreenPos {
    let x = list.x + 1;
    let y = list.y + 1;
    let room = usize::from(list.width.saturating_sub(2));
    let prompt = sanitize_to_width(PROMPT, room);
    put_str(buf, x, y, &prompt, look.style(Group::Question));
    let used = prompt.width();
    // The end of the query, where it is typed, stays in view; one cell is left for the cursor.
    let query = sanitize_tail(picker.query(), room.saturating_sub(used + 1));
    let qx = x + u16::try_from(used).unwrap_or(0);
    put_str(buf, qx, y, &query, tui(look.normal));
    let end = qx + u16::try_from(query.width()).unwrap_or(0);
    ScreenPos::new(end.min(list.right().saturating_sub(2)), y)
}

/// Draws the results shown, the selected one marked, and the source's note on the bottom
/// edge.
fn draw_results(buf: &mut Buffer, list: Rect, picker: &PickerState, look: &Look<'_>) {
    let rows = usize::from(list.height.saturating_sub(3));
    let x = list.x + 1;
    let width = usize::from(list.width.saturating_sub(2));
    let results = picker.results();
    for (index, picked) in results
        .items
        .iter()
        .enumerate()
        .skip(picker.top())
        .take(rows)
    {
        let y = list.y + 2 + u16::try_from(index - picker.top()).unwrap_or(0);
        let selected = index == picker.selected();
        let (style, matched) = if selected {
            (
                look.style(Group::PmenuSel),
                look.style(Group::PmenuMatchSel),
            )
        } else {
            (tui(look.normal), look.style(Group::PmenuMatch))
        };
        fill(
            buf,
            Rect::new(x, y, u16::try_from(width).unwrap_or(0), 1),
            style,
        );
        put(buf, x, y, if selected { ">" } else { " " }, style);
        draw_item(
            buf,
            (x + 1, y),
            width.saturating_sub(1),
            picked,
            (style, matched),
        );
    }
    let empty = results.items.is_empty() && !results.running && rows > 0;
    if empty && results.note.is_none() {
        let text = if picker.query().is_empty() {
            "nothing to pick"
        } else {
            "no matches"
        };
        put_str(
            buf,
            x + 1,
            list.y + 2,
            &sanitize_to_width(text, width),
            look.style(Group::NonText),
        );
    }
    if let Some(note) = &results.note {
        let room = usize::from(list.width).saturating_sub(4);
        let note = sanitize_to_width(&format!(" {note} "), room);
        put_str(
            buf,
            list.x + 1,
            list.bottom() - 1,
            &note,
            look.style(Group::ErrorMsg),
        );
    }
}

/// Draws an item's text in `room` cells with its matched characters highlighted. A file name
/// too long for the room keeps its end, behind a `<`; other text keeps its start.
fn draw_item(
    buf: &mut Buffer,
    (x, y): (u16, u16),
    room: usize,
    picked: &PickedItem,
    (style, matched_style): (Style, Style),
) {
    let mut cells: Vec<(std::borrow::Cow<'_, str>, usize, bool)> = Vec::new();
    let mut matched = picked.matched.iter().peekable();
    let mut chars = 0u32;
    for grapheme in picked.item.text.graphemes(true) {
        let count = u32::try_from(grapheme.chars().count()).unwrap_or(u32::MAX);
        let end = chars.saturating_add(count);
        while matched.next_if(|&&i| i < chars).is_some() {}
        let hit = matched.peek().is_some_and(|&&i| i < end);
        chars = end;
        let visible = sanitize(grapheme);
        let width = visible.width();
        cells.push((visible, width, hit));
    }
    let total: usize = cells.iter().map(|c| c.1).sum();
    let keep_end = matches!(
        picked.item.target,
        PickTarget::File { line: None, .. } | PickTarget::Buffer(_)
    );
    let mut cx = x;
    let mut skip = 0;
    let mut room = room;
    if total > room && keep_end && room > 1 {
        put(buf, cx, y, "<", style);
        cx += 1;
        room -= 1;
        let mut dropped = 0;
        while total - dropped > room {
            dropped += cells.get(skip).map_or(1, |c| c.1);
            skip += 1;
        }
    }
    let mut used = 0;
    for (visible, width, hit) in cells.iter().skip(skip) {
        if used + width > room {
            break;
        }
        buf.set_string(cx, y, visible, if *hit { matched_style } else { style });
        cx += u16::try_from(*width).unwrap_or(0);
        used += width;
    }
}

/// Draws the preview of the selected result: the file's lines with their numbers, the line
/// picked marked with `CursorLine`, highlighted as the file's language is.
fn draw_preview(
    buf: &mut Buffer,
    rect: Rect,
    editor: &Editor,
    picker: &PickerState,
    look: &Look<'_>,
) {
    let preview = picker.preview();
    let title = preview
        .and_then(|p| p.location.as_ref())
        .map(|location| editor.location_name(location))
        .or_else(|| picker.selected_item().map(|i| i.item.text.clone()))
        .unwrap_or_default();
    draw_box(buf, rect, &title, None, look);
    let Some(preview) = preview else {
        return;
    };
    let inner = Rect::new(
        rect.x + 1,
        rect.y + 1,
        rect.width.saturating_sub(2),
        rect.height.saturating_sub(2),
    );
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if let Some(note) = &preview.note {
        let note = sanitize_to_width(note, usize::from(inner.width));
        put_str(buf, inner.x, inner.y, &note, look.style(Group::NonText));
        return;
    }
    let tabstop = usize::try_from(
        editor
            .options()
            .number(OptionId::TabStop, editor.option_context()),
    )
    .unwrap_or(8)
    .max(1);
    draw_preview_lines(buf, inner, editor, preview, tabstop, look);
}

/// Draws the lines of a preview into `inner`, scrolled so that the line picked shows.
fn draw_preview_lines(
    buf: &mut Buffer,
    inner: Rect,
    editor: &Editor,
    preview: &Preview,
    tabstop: usize,
    look: &Look<'_>,
) {
    let rows = usize::from(inner.height);
    let last = preview.first_line + preview.lines.len();
    let digits = last.to_string().len();
    // The line picked is a few lines from the top when the preview starts before it.
    let skip = preview
        .target
        .and_then(|t| t.checked_sub(preview.first_line))
        .map_or(0, |offset| offset.saturating_sub(rows.saturating_sub(1)));
    let lines = preview.lines.iter().enumerate().skip(skip).take(rows);
    for (row, (index, line)) in lines.enumerate() {
        let number = preview.first_line + index;
        let y = inner.y + u16::try_from(row).unwrap_or(0);
        let target = preview.target == Some(number);
        let base = if target {
            look.group(Group::CursorLine)
        } else {
            look.normal
        };
        fill(buf, Rect::new(inner.x, y, inner.width, 1), tui(base));
        let number_group = if target {
            Group::CursorLineNr
        } else {
            Group::LineNr
        };
        let label = format!("{:>digits$} ", number + 1);
        let label = sanitize_to_width(&label, usize::from(inner.width));
        put_str(buf, inner.x, y, &label, look.style(number_group));
        let used = label.width();
        let spans: Vec<(usize, usize, theme::Style)> = preview
            .spans
            .get(index)
            .map(|spans| {
                spans
                    .iter()
                    .map(|s| (s.start, s.end, editor.capture_style(s.key)))
                    .collect()
            })
            .unwrap_or_default();
        let x = inner.x + u16::try_from(used).unwrap_or(0);
        let room = usize::from(inner.width).saturating_sub(used);
        draw_code(buf, (x, y), room, line, (&spans, base), tabstop);
    }
}

/// Draws a line of a file in `room` cells: tabs expanded, non-printable characters made
/// visible, and the highlighted bytes in their capture's style on top of `base`.
fn draw_code(
    buf: &mut Buffer,
    (x, y): (u16, u16),
    room: usize,
    line: &str,
    (spans, base): (&[(usize, usize, theme::Style)], theme::Style),
    tabstop: usize,
) {
    let mut column = 0;
    let mut span = 0;
    for (byte, grapheme) in line.grapheme_indices(true) {
        while spans.get(span).is_some_and(|&(_, end, _)| end <= byte) {
            span += 1;
        }
        let style = spans
            .get(span)
            .filter(|&&(start, _, _)| start <= byte)
            .map_or(base, |&(_, _, s)| base.patch(s));
        let cx = x + u16::try_from(column).unwrap_or(u16::MAX);
        if grapheme == "\t" {
            let width = tabstop - column % tabstop;
            let width = width.min(room.saturating_sub(column));
            for i in 0..width {
                put(buf, cx + u16::try_from(i).unwrap_or(0), y, " ", tui(style));
            }
            column += width;
        } else {
            let visible = sanitize(grapheme);
            let width = visible.width();
            if column + width > room {
                break;
            }
            buf.set_string(cx, y, &visible, tui(style));
            column += width;
        }
        if column >= room {
            break;
        }
    }
}
