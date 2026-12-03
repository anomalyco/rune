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

fn expand_tabs(line: &str) -> String {
    if !line.contains('\t') {
        return line.to_owned();
    }
    line.replace('\t', "  ")
}

fn visual_col(raw_line: &str, col_1based: usize) -> usize {
    let target = col_1based.saturating_sub(1);
    let mut visual = 0usize;
    for (idx, ch) in raw_line.chars().enumerate() {
        if idx >= target {
            break;
        }
        visual += if ch == '\t' { 2 } else { 1 };
    }
    visual
}

fn window_line(raw_line: &str, col_1based: Option<usize>) -> (String, Option<String>) {
    let expanded = expand_tabs(raw_line);
    let chars: Vec<char> = expanded.chars().collect();
    let caret_visual = col_1based.map(|c| visual_col(raw_line, c));

    if chars.len() <= MAX_CODE_CHARS {
        let caret = caret_visual.map(|v| format!("{}^", " ".repeat(v)));
        return (expanded, caret);
    }

    let focus = caret_visual.unwrap_or(0).min(chars.len());
    let max_start = chars.len().saturating_sub(MAX_CODE_CHARS);
    let win_start = focus.saturating_sub(MAX_CODE_CHARS / 2).min(max_start);
    let has_left = win_start > 0;
    let body_cap = MAX_CODE_CHARS - usize::from(has_left);
    let mut win_end = (win_start + body_cap).min(chars.len());
    let has_right = win_end < chars.len();
    if has_right && win_end > win_start {
        win_end -= 1;
    }

    let mut out = String::with_capacity(MAX_CODE_CHARS + 4);
    if has_left {
        out.push('…');
    }
    for &ch in &chars[win_start..win_end] {
        out.push(ch);
    }
    if has_right {
        out.push('…');
    }

    let caret = caret_visual.map(|v| {
        let rel = v.saturating_sub(win_start) + usize::from(has_left);
        format!("{}^", " ".repeat(rel.min(MAX_CODE_CHARS)))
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
    text(message.lines().next().unwrap_or("row failed").to_owned())
        .font(TextStyle::new(11.0, 400.0).mono())
        .color(danger)
        .truncate()
        .w_full()
}

#[cfg(test)]
#[path = "card_tests.rs"]
mod tests;
