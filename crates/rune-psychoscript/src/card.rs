//! Error card displayed in place of a failed render, with a 5-line source snippet, caret,
//! Reload button, and Copy stack button.

use std::rc::{Rc, Weak};

use rune::{Color, El, TextStyle, col, row, text};

use crate::script::Inner;
use crate::ui::{Attach, Palette};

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
    // 1. Stack frame or inline `file:line:col` / `file:line` inside parens or after `at `.
    if let (Some(open), Some(close)) = (line.rfind('('), line.rfind(')'))
        && open < close
    {
        let inside = &line[open + 1..close];
        if let Some(loc) = parse_file_line_col(inside, has_file) {
            return Some(loc);
        }
        // Handle `file: message (line:col)` format produced by `ScriptError::from(Diagnostic)`.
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

    // 2. Leading `at file:line:col` or bare `file:line:col: message` / `file:line: message`.
    let candidate = line.strip_prefix("at ").map_or(line, str::trim_start);
    if let Some(loc) = parse_file_line_col(candidate, has_file) {
        return Some(loc);
    }

    // 3. Token-by-token scan for embedded `file:line:col` / `file:line`.
    for tok in line.split_whitespace() {
        let tok = tok.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | '\'' | '"'));
        if let Some(loc) = parse_file_line_col(tok, has_file) {
            return Some(loc);
        }
    }
    None
}

fn parse_file_line_col(s: &str, has_file: &impl Fn(&str) -> bool) -> Option<SourceLocation> {
    // Try `file:line:col` (with optional `: trailing text`), then `file:line`.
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
/// line aligned to `location.col` when present.
pub(crate) fn build_snippet(source: &str, location: SourceLocation) -> Option<Snippet> {
    let all: Vec<&str> = source.lines().collect();
    if location.line == 0 || location.line > all.len() {
        return None;
    }
    let start = location.line.saturating_sub(2).max(1);
    let end = (location.line + 2).min(all.len());
    let gutter_width = end.to_string().len().max(2);
    let mut lines = Vec::with_capacity(end - start + 1);
    for number in start..=end {
        let raw = all[number - 1].trim_end_matches('\r');
        let code = expand_tabs(raw);
        let is_error = number == location.line;
        let caret = if is_error {
            location.col.map(|col| caret_for_column(raw, col))
        } else {
            None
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

fn caret_for_column(raw_line: &str, col_1based: usize) -> String {
    let target = col_1based.saturating_sub(1);
    let mut visual = 0usize;
    for (idx, ch) in raw_line.chars().enumerate() {
        if idx >= target {
            break;
        }
        visual += if ch == '\t' { 2 } else { 1 };
    }
    let mut s = String::with_capacity(visual + 1);
    for _ in 0..visual {
        s.push(' ');
    }
    s.push('^');
    s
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
        for line in &snip.lines {
            let gutter = format!("{:>w$} | ", line.number);
            let mut line_row = row()
                .w_full()
                .px(4.0)
                .py(1.0)
                .radius(3.0)
                .child(
                    text(gutter)
                        .font(
                            TextStyle::new(11.0, if line.is_error { 600.0 } else { 400.0 }).mono(),
                        )
                        .color(if line.is_error { danger } else { weak }),
                )
                .child(
                    text(line.code.clone())
                        .font(TextStyle::new(11.0, 400.0).mono())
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
                                .font(TextStyle::new(11.0, 400.0).mono())
                                .color(weak),
                        )
                        .child(
                            text(caret.clone())
                                .font(TextStyle::new(11.0, 700.0).mono())
                                .color(danger),
                        ),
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
