//! Error card displayed in place of a failed render, with a 5-line source snippet, caret,
//! Reload button, and Copy stack button.

use std::rc::{Rc, Weak};

use rune::{Color, El, TextStyle, col, row, text};

use crate::script::Inner;
use crate::ui::{Attach, Palette};

/// Maximum characters displayed per source snippet line before horizontal windowing with `…`.
const MAX_CODE_CHARS: usize = 120;

/// Parsed source location extracted from an error message or stack frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourceLocation {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) col: Option<usize>,
}

/// One rendered line of a source excerpt around the failing line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SnippetLine {
    pub(crate) number: usize,
    pub(crate) code: String,
    pub(crate) is_error: bool,
    pub(crate) caret: Option<String>,
}

/// Extracted 5-line source excerpt ready to display inside [`error_card`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snippet {
    pub(crate) location: SourceLocation,
    pub(crate) gutter_width: usize,
    pub(crate) lines: Vec<SnippetLine>,
}

/// Scans `message` (first line and stack frames) for the first `file:line:col`, `file:line`,
/// or `file: ... (line:col)` reference whose file exists according to `has_file`.
pub(crate) fn extract_location(
    message: &str,
    has_file: impl Fn(&str) -> bool,
) -> Option<SourceLocation> {
    for raw_line in message.lines() {
        let trimmed = raw_line.trim();
        if let Some(loc) = parse_line_location(trimmed, &has_file) {
            return Some(loc);
        }
    }
    None
}

fn parse_line_location(line: &str, has_file: &impl Fn(&str) -> bool) -> Option<SourceLocation> {
    if let (Some(open), Some(close)) = (line.rfind('('), line.rfind(')'))
        && open < close
    {
        let inside = &line[open + 1..close];
        if let Some(loc) = parse_file_line_col(inside, has_file) {
            return Some(loc);
        }
        if let Some((ln, col)) = parse_line_col_pair(inside)
            && let Some(colon) = line[..open].find(':')
        {
            let file = line[..colon].trim();
            if has_file(file) {
                return Some(SourceLocation {
                    file: file.to_owned(),
                    line: ln,
                    col: Some(col),
                });
            }
        }
    }

    let candidate = line.strip_prefix("at ").map_or(line, str::trim_start);
    if let Some(loc) = parse_file_line_col(candidate, has_file) {
        return Some(loc);
    }

    for tok in line.split_whitespace() {
        let tok = tok.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | '\'' | '"'));
        if let Some(loc) = parse_file_line_col(tok, has_file) {
            return Some(loc);
        }
    }
    None
}

fn parse_file_line_col(s: &str, has_file: &impl Fn(&str) -> bool) -> Option<SourceLocation> {
    let mut parts = s.splitn(4, ':');
    let file = parts.next()?.trim();
    if file.is_empty() || !has_file(file) {
        return None;
    }
    let line_str = parts.next()?.trim();
    let line: usize = line_str.parse().ok()?;
    if line == 0 {
        return None;
    }
    let col = parts
        .next()
        .and_then(|c| c.trim().parse::<usize>().ok())
        .filter(|&c| c > 0);
    Some(SourceLocation {
        file: file.to_owned(),
        line,
        col,
    })
}

fn parse_line_col_pair(s: &str) -> Option<(usize, usize)> {
    let (l, c) = s.split_once(':')?;
    let line: usize = l.trim().parse().ok()?;
    let col: usize = c.trim().parse().ok()?;
    (line > 0 && col > 0).then_some((line, col))
}

/// Builds a 5-line source excerpt (2 lines before, offending line, 2 lines after) with a caret
/// line aligned to `location.col` when present. Clamps EOF errors (`len + 1`) to the last line
/// and horizontally windows lines longer than [`MAX_CODE_CHARS`].
pub(crate) fn build_snippet(source: &str, location: SourceLocation) -> Option<Snippet> {
    let all: Vec<&str> = source.lines().collect();
    if all.is_empty() || location.line == 0 || location.line > all.len() + 1 {
        return None;
    }
    let focus_line = location.line.min(all.len());
    let start = focus_line.saturating_sub(2).max(1);
    let end = (focus_line + 2).min(all.len());
    let gutter_width = end.to_string().len().max(2);
    let mut lines = Vec::with_capacity(end - start + 1);
    for number in start..=end {
        let raw = all[number - 1].trim_end_matches('\r');
        let is_error = number == focus_line;
        let (code, caret) = if is_error {
            window_line(raw, location.col)
        } else {
            let (code, _) = window_line(raw, None);
            (code, None)
        };
        lines.push(SnippetLine {
            number,
            code,
            is_error,
            caret,
        });
    }
    Some(Snippet {
        location,
        gutter_width,
        lines,
    })
}

const TAB_WIDTH: usize = 2;

fn expand_tabs(line: &str) -> String {
    if !line.contains('\t') {
        return line.to_owned();
    }
    line.replace('\t', "  ")
}

/// Approximate monospace cell width of an expanded-line `ch` (0 for combining/zero-width marks
/// and emoji skin-tone modifiers, 2 for wide CJK, fullwidth forms, and emoji-presentation symbols,
/// 1 otherwise).
fn char_display_width(ch: char) -> usize {
    let cp = ch as u32;
    if matches!(
        cp,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200F
            | 0x20D0..=0x20FF
            | 0x3099..=0x309A
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0x1F3FB..=0x1F3FF
            | 0xE0100..=0xE01EF
    ) {
        return 0;
    }
    if matches!(
        cp,
        0x1100..=0x115F
            | 0x231A..=0x231B
            | 0x2329..=0x232A
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F000..=0x1FAFF
            | 0x20000..=0x3FFFD
    ) {
        return 2;
    }
    1
}

/// Maps a 1-based UTF-16 code-unit column in `raw_line` to the corresponding `char` index in
/// `expand_tabs(raw_line)`.
fn utf16_col_to_expanded_char(raw_line: &str, col_1based: usize) -> usize {
    let target = col_1based.saturating_sub(1);
    let mut utf16 = 0usize;
    let mut expanded_idx = 0usize;
    for ch in raw_line.chars() {
        if utf16 >= target {
            break;
        }
        utf16 += ch.len_utf16();
        expanded_idx += if ch == '\t' { TAB_WIDTH } else { 1 };
    }
    expanded_idx
}

fn caret_for_column(
    chars: &[char],
    win_start: usize,
    focus_char: usize,
    prefix_cells: usize,
) -> String {
    let end = focus_char.min(chars.len());
    let start = win_start.min(end);
    let cells: usize = prefix_cells
        + chars[start..end]
            .iter()
            .map(|&ch| char_display_width(ch))
            .sum::<usize>();
    caret_line(cells)
}

/// `cells` spaces followed by a `^`.
fn caret_line(cells: usize) -> String {
    let mut out = String::with_capacity(cells + 1);
    out.extend(std::iter::repeat_n(' ', cells));
    out.push('^');
    out
}

/// The char window `(start, end, has_left, has_right)` of a `len`-char line around `focus`,
/// leaving room for a `…` on each cut side.
fn window_bounds(len: usize, focus: usize) -> (usize, usize, bool, bool) {
    let focus = focus.min(len);
    let max_start = len.saturating_sub(MAX_CODE_CHARS);
    let win_start = focus.saturating_sub(MAX_CODE_CHARS / 2).min(max_start);
    let has_left = win_start > 0;
    let body_cap = MAX_CODE_CHARS - usize::from(has_left);
    let mut win_end = (win_start + body_cap).min(len);
    let has_right = win_end < len;
    if has_right && win_end > win_start {
        win_end -= 1;
    }
    (win_start, win_end, has_left, has_right)
}

fn window_line(raw_line: &str, col_1based: Option<usize>) -> (String, Option<String>) {
    let expanded = expand_tabs(raw_line);
    let focus_char = col_1based.map(|c| utf16_col_to_expanded_char(raw_line, c));
    if expanded.is_ascii() {
        return window_ascii_line(expanded, focus_char);
    }
    let chars: Vec<char> = expanded.chars().collect();

    if chars.len() <= MAX_CODE_CHARS {
        let caret = focus_char.map(|f| caret_for_column(&chars, 0, f, 0));
        return (expanded, caret);
    }

    let (win_start, win_end, has_left, has_right) =
        window_bounds(chars.len(), focus_char.unwrap_or(0));
    let mut out = String::with_capacity(MAX_CODE_CHARS + 4);
    if has_left {
        out.push('…');
    }
    out.extend(&chars[win_start..win_end]);
    if has_right {
        out.push('…');
    }

    let caret = focus_char
        .map(|f| caret_for_column(&chars, win_start, f.min(win_end), usize::from(has_left)));
    (out, caret)
}

/// [`window_line`] for an ASCII line: every char is one byte and one cell (`char_display_width`
/// is 1 below U+0300), so the window slices bytes directly with no `Vec<char>`.
fn window_ascii_line(expanded: String, focus_char: Option<usize>) -> (String, Option<String>) {
    let len = expanded.len();
    if len <= MAX_CODE_CHARS {
        return (expanded, focus_char.map(|f| caret_line(f.min(len))));
    }
    let (win_start, win_end, has_left, has_right) = window_bounds(len, focus_char.unwrap_or(0));
    let mut out = String::with_capacity(MAX_CODE_CHARS + 4);
    if has_left {
        out.push('…');
    }
    out.push_str(&expanded[win_start..win_end]);
    if has_right {
        out.push('…');
    }
    let caret = focus_char.map(|f| {
        let end = f.min(win_end);
        caret_line(usize::from(has_left) + end - win_start.min(end))
    });
    (out, caret)
}

pub(crate) fn error_card(
    message: &str,
    snippet: Option<&Snippet>,
    palette: &Palette,
    dark: bool,
    attach: &'static Attach,
    script: Weak<Inner>,
) -> El {
    let color = |name: &str, fallback: Color| palette(name, dark).unwrap_or(fallback);
    let fg = color("text", if dark { Color::WHITE } else { Color::BLACK });
    let weak = color("text-secondary", fg.alpha(0.7));
    let danger = rune::color::hex("#e5484d").unwrap_or(fg);
    let border = color("card-border", weak.alpha(0.25));
    let code_bg = color("bg", fg.alpha(0.05));
    let btn_bg = color("control-off", weak.alpha(0.2));
    let btn_hover = color("hover", weak.alpha(0.1));

    let mut lines = message.lines();
    let first = lines.next().unwrap_or("script error");
    let rest: Vec<&str> = lines.filter(|l| !l.trim().is_empty()).take(10).collect();

    let mut card = col()
        .key("js-error")
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(8.0)
        .fill(color("card", Color::TRANSPARENT))
        .border(1.0, danger)
        .child(
            text(format!("Stopped drawing: {first}"))
                .font(TextStyle::new(13.0, 500.0))
                .color(fg)
                .wrap()
                .w_full(),
        );

    if let Some(snip) = snippet {
        let loc_label = match snip.location.col {
            Some(col) => format!("{}:{}:{col}", snip.location.file, snip.location.line),
            None => format!("{}:{}", snip.location.file, snip.location.line),
        };
        let mut excerpt = col()
            .key("js-error-snippet")
            .w_full()
            .padding(8.0)
            .gap(2.0)
            .radius(6.0)
            .fill(code_bg)
            .border(1.0, border)
            .child(
                text(loc_label)
                    .font(TextStyle::new(10.5, 500.0).mono())
                    .color(weak),
            );
        let w = snip.gutter_width;
        let empty_gutter = " ".repeat(w);
        let mono_style = TextStyle::new(11.0, 400.0).mono();
        for line in &snip.lines {
            let gutter = format!("{:>w$} | ", line.number);
            let mut line_row = row()
                .w_full()
                .px(4.0)
                .py(1.0)
                .radius(3.0)
                .child(text(gutter).font(mono_style).color(if line.is_error {
                    danger
                } else {
                    weak
                }))
                .child(
                    text(line.code.clone())
                        .font(mono_style)
                        .color(if line.is_error { fg } else { weak }),
                );
            if line.is_error {
                line_row = line_row.fill(danger.alpha(0.14));
            }
            excerpt = excerpt.child(line_row);
            if let Some(caret) = &line.caret {
                excerpt = excerpt.child(
                    row()
                        .w_full()
                        .px(4.0)
                        .child(
                            text(format!("{empty_gutter} | "))
                                .font(mono_style)
                                .color(weak),
                        )
                        .child(text(caret.clone()).font(mono_style).color(danger)),
                );
            }
        }
        card = card.child(excerpt);
    }

    if !rest.is_empty() {
        card = card.child(
            text(rest.join("\n"))
                .font(TextStyle::new(11.0, 400.0).mono())
                .color(weak)
                .wrap()
                .w_full(),
        );
    }

    let reload = row()
        .key("js-reload")
        .px(10.0)
        .py(4.0)
        .radius(6.0)
        .fill(btn_bg)
        .hover(btn_hover)
        .child(text("Reload").font(TextStyle::new(12.0, 500.0)).color(fg))
        .label("Reload script");

    let copy = row()
        .key("js-copy-stack")
        .px(10.0)
        .py(4.0)
        .radius(6.0)
        .fill(btn_bg)
        .hover(btn_hover)
        .child(
            text("Copy stack")
                .font(TextStyle::new(12.0, 500.0))
                .color(fg),
        )
        .label("Copy error stack trace");

    let full_stack: Rc<str> = Rc::from(message);
    let card = card.child(
        row()
            .gap(8.0)
            .child((attach.reload)(reload, script))
            .child((attach.copy)(copy, full_stack)),
    );
    col().w_full().child(card)
}

/// Fallback element when a `virtualList` `renderRow` call fails.
pub(crate) fn row_error(message: &str) -> El {
    let danger = rune::color::hex("#e5484d").unwrap_or(Color::WHITE);
    text(message.lines().next().unwrap_or("row failed"))
        .font(TextStyle::new(11.0, 400.0).mono())
        .color(danger)
        .truncate()
        .w_full()
}

#[cfg(test)]
#[path = "card_tests.rs"]
mod tests;
