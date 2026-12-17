//! Structured Markdown communication primitives (`facts`, `compare`, `steps`,
//! `size`, titled/marked code fences, and `> [!note]` callouts) layered over
//! [`Markdown`]. Plain Markdown, GFM tables, and `mermaid` blocks pass straight
//! through to [`Markdown`].

use std::borrow::Cow;
use std::ops::RangeInclusive;

use rune::{Color, El, Family, Spring, TextStyle, Transition, col, el, row, spacer, text};

use crate::{Kit, Markdown};

#[cfg(test)]
#[path = "notes_tests.rs"]
mod tests;

const CAPS: TextStyle = TextStyle { features: "'tnum' 1", ..TextStyle::new(11.0, 560.0).lh(18.0).tracking(0.5) };
const CELL: TextStyle = TextStyle { features: "'tnum' 1", ..TextStyle::new(13.5, 430.0).lh(20.0).tracking(-0.1) };
const CODE: TextStyle =
    TextStyle { family: Family::Mono, features: "'tnum' 1", ..TextStyle::new(12.2, 430.0).lh(19.0) };

/// A parsed piece of a [`Note`]: either plain Markdown or a structured block.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Piece {
    Markdown(String),
    Facts(Vec<(String, String)>),
    Compare(Vec<(String, String)>),
    Steps(Vec<StepRow>),
    Size(SizeBar),
    CodeFence { title: Option<String>, marks: Vec<RangeInclusive<usize>>, lines: Vec<String> },
    Callout { label: Option<String>, body: String },
}

/// One `{status} Title · note` row inside a ```` ```steps ```` fence.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StepRow {
    pub(crate) status: String,
    pub(crate) title: String,
    pub(crate) note: Option<String>,
}

/// Parsed diffstat breakdown inside a ```` ```size ```` fence.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SizeBar {
    pub(crate) parts: Vec<(String, i64, i64)>,
    pub(crate) files: Option<String>,
}

/// Builder for rendering a Markdown note containing structured communication
/// blocks (`facts`, `compare`, `steps`, `size`, `title="…" {1,3-4}` code
/// fences, and `> [!note]` callouts).
pub struct Note<'a> {
    key: &'a str,
    source: &'a str,
    gap: f32,
}

impl<'a> Note<'a> {
    pub fn new(source: &'a str) -> Self {
        Self { key: "note", source, gap: 12.0 }
    }

    pub fn key(mut self, key: &'a str) -> Self {
        self.key = key;
        self
    }

    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = if gap.is_finite() { gap.max(0.0) } else { 12.0 };
        self
    }

    pub fn build(self, k: &Kit) -> El {
        render_with_gap(self.key, self.source, self.gap, k)
    }
}

/// Render `src` into a vertical stack keyed by `key_prefix`.
pub fn render_note(key_prefix: &str, src: &str, k: &Kit) -> El {
    render_with_gap(key_prefix, src, 12.0, k)
}

fn render_with_gap(key_prefix: &str, src: &str, gap: f32, k: &Kit) -> El {
    let pieces = cut(src);
    let mut root = col().key(key_prefix).w_full().gap(gap).motion(Spring::new(0.34, 0.0));
    for (idx, piece) in pieces.into_iter().enumerate() {
        let key = format!("{key_prefix}/p{idx}");
        let child = match piece {
            Piece::Markdown(md) => Markdown::new(&md).build(k).key(&key),
            Piece::Facts(rows) => draw_facts(&key, &rows, k),
            Piece::Compare(sides) => draw_compare(&key, &sides, k),
            Piece::Steps(steps) => draw_steps(&key, &steps, k),
            Piece::Size(size) => draw_size(&key, &size, k),
            Piece::CodeFence { title, marks, lines } => draw_code(&key, title.as_deref(), &marks, &lines, k),
            Piece::Callout { label, body } => draw_callout(&key, label.as_deref(), &body, k),
        }
        .motion(Spring::new(0.32, 0.0))
        .transition(Transition::opacity());
        root = root.child(child);
    }
    root
}

/// Split `src` into plain Markdown chunks and structured [`Piece`] blocks.
pub(crate) fn cut(src: &str) -> Vec<Piece> {
    let lines: Vec<&str> = src.lines().collect();
    let mut out = Vec::new();
    let mut md: Vec<&str> = Vec::new();
    let flush_md = |md: &mut Vec<&str>, out: &mut Vec<Piece>| {
        let mut joined = md.join("\n");
        if !joined.trim().is_empty() {
            // Trim the newlines in place instead of copying the trimmed slice into a new String.
            joined.truncate(joined.trim_end_matches('\n').len());
            let lead = joined.len() - joined.trim_start_matches('\n').len();
            joined.drain(..lead);
            out.push(Piece::Markdown(joined));
        }
        md.clear();
    };

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();

        if indent < 4 && trimmed.starts_with('>') {
            let after_gt = trimmed[1..].trim_start();
            if let Some(rest) = after_gt.strip_prefix("[!")
                && let Some(close) = rest.find(']')
            {
                let raw_label = rest[..close].trim();
                let label =
                    (!raw_label.eq_ignore_ascii_case("note") && !raw_label.is_empty()).then(|| raw_label.to_owned());
                // Borrowed from `src`: `join` below makes the one owned body.
                let mut body_lines: Vec<&str> = Vec::new();
                let inline_tail = rest[close + 1..].trim();
                if !inline_tail.is_empty() {
                    body_lines.push(inline_tail);
                }
                i += 1;
                while i < lines.len() {
                    let next = lines[i].trim_start();
                    if let Some(stripped) = next.strip_prefix('>') {
                        body_lines.push(stripped.strip_prefix(' ').unwrap_or(stripped));
                        i += 1;
                    } else {
                        break;
                    }
                }
                flush_md(&mut md, &mut out);
                out.push(Piece::Callout { label, body: body_lines.join("\n") });
                continue;
            }
        }

        if indent < 4 && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
            let ch = trimmed.chars().next().unwrap();
            let fence_byte = ch as u8;
            let ticks = trimmed.len() - trimmed.trim_start_matches(ch).len();
            let info_raw = trimmed[ticks..].trim();
            let tag = info_raw.split_whitespace().next().unwrap_or("");
            let end = (i + 1..lines.len()).find(|&j| {
                let u = lines[j].trim_start();
                let leading = u.bytes().take_while(|&b| b == fence_byte).count();
                leading >= ticks && u[leading..].trim().is_empty()
            });
            if let Some(end) = end {
                let body = &lines[i + 1..end];
                let special = if eq_any_ascii_ci(tag, &["facts", "kv", "stats", "stat"]) {
                    Some(Piece::Facts(parse_pairs(body)))
                } else if eq_any_ascii_ci(tag, &["compare", "before-after"]) {
                    Some(Piece::Compare(parse_pairs(body)))
                } else if eq_any_ascii_ci(tag, &["steps", "status"]) {
                    Some(Piece::Steps(parse_steps(body)))
                } else if tag.eq_ignore_ascii_case("size") {
                    Some(Piece::Size(parse_size(body)))
                } else if info_raw.contains("title=") || info_raw.contains('{') {
                    let (title, marks) = parse_code_meta(info_raw);
                    Some(Piece::CodeFence {
                        title,
                        marks,
                        lines: body.iter().map(|s| (*s).to_owned()).collect(),
                    })
                } else {
                    None
                };
                if let Some(piece) = special {
                    flush_md(&mut md, &mut out);
                    out.push(piece);
                    i = end + 1;
                    continue;
                }
            }
        }

        md.push(line);
        i += 1;
    }
    flush_md(&mut md, &mut out);
    out
}

fn parse_pairs(lines: &[&str]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for &raw in lines {
        let line = raw.trim().trim_start_matches("- ").trim();
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            out.push((k.trim().to_owned(), v.trim().to_owned()));
        } else if let Some(last) = out.last_mut() {
            last.1.push(' ');
            last.1.push_str(line);
        }
    }
    out
}

fn parse_steps(lines: &[&str]) -> Vec<StepRow> {
    let mut out = Vec::new();
    for &raw in lines {
        let mut s = raw.trim().trim_start_matches("- ").trim();
        if s.is_empty() {
            continue;
        }
        let status = if let Some(rest) = s.strip_prefix('{')
            && let Some(end) = rest.find('}')
        {
            s = rest[end + 1..].trim();
            rest[..end].trim().to_owned()
        } else {
            "proposed".to_owned()
        };
        let (title, note) = match s.split_once(" · ") {
            Some((t, n)) => (t.trim().to_owned(), Some(n.trim().to_owned())),
            None => (s.to_owned(), None),
        };
        out.push(StepRow { status, title, note });
    }
    out
}

fn parse_size(lines: &[&str]) -> SizeBar {
    let joined = lines.join(" ");
    let mut parts = Vec::new();
    let mut files = None;
    for chunk in joined.split(" · ") {
        let chunk = chunk.trim();
        if chunk.is_empty() {
            continue;
        }
        if chunk.ends_with("files") || chunk.ends_with("file") {
            files = Some(chunk.to_owned());
            continue;
        }
        let mut tokens = chunk.split_whitespace();
        let Some(name) = tokens.next() else {
            continue;
        };
        let mut adds = 0_i64;
        let mut dels = 0_i64;
        for tok in tokens {
            if let Some(a) = tok.strip_prefix('+') {
                adds = parse_grouped(a);
            } else if let Some(d) = tok.strip_prefix('−').or_else(|| tok.strip_prefix('-')) {
                dels = parse_grouped(d);
            }
        }
        parts.push((name.to_owned(), adds, dels));
    }
    SizeBar { parts, files }
}

/// `s` as an integer with any `,` digit-group separators dropped (0 when it doesn't parse);
/// only a grouped number pays for the copy without commas.
fn parse_grouped(s: &str) -> i64 {
    let digits: Cow<'_, str> = if s.contains(',') { Cow::Owned(s.replace(',', "")) } else { Cow::Borrowed(s) };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return 0;
    }
    match digits.parse::<u64>() {
        Ok(v) => i64::try_from(v).unwrap_or(i64::MAX),
        Err(e) if *e.kind() == std::num::IntErrorKind::PosOverflow => i64::MAX,
        Err(_) => 0,
    }
}

fn parse_code_meta(info: &str) -> (Option<String>, Vec<RangeInclusive<usize>>) {
    let title = info.find("title=\"").and_then(|start| {
        let rest = &info[start + 7..];
        let end = rest.find('"')?;
        Some(rest[..end].to_owned())
    });
    let mut marks = Vec::new();
    if let Some(open) = info.rfind('{')
        && let Some(close) = info[open..].find('}')
    {
        for spec in info[open + 1..open + close].split(',') {
            let spec = spec.trim();
            if let Some((a, b)) = spec.split_once('-') {
                if let (Ok(lo), Ok(hi)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                    marks.push(lo..=hi);
                }
            } else if let Ok(line) = spec.parse::<usize>() {
                marks.push(line..=line);
            }
        }
    }
    (title, marks)
}

fn eq_any_ascii_ci(s: &str, options: &[&str]) -> bool {
    options.iter().any(|opt| s.eq_ignore_ascii_case(opt))
}

fn is_done_status(status: &str) -> bool {
    eq_any_ascii_ci(status, &["built", "done", "shipped", "merged"])
}

fn status_color(status: &str, k: &Kit) -> Color {
    let c = &k.c;
    if eq_any_ascii_ci(status, &["built", "done", "shipped", "merged", "verified", "green", "good"]) {
        c.success.fg
    } else if eq_any_ascii_ci(status, &["risk", "blocked", "failed", "red", "bad", "error"]) {
        c.danger.fg
    } else if eq_any_ascii_ci(status, &["proposal", "proposed", "warn", "warning", "hold"]) {
        c.warning.fg
    } else if eq_any_ascii_ci(status, &["working", "on a branch", "in flight"]) {
        c.info.fg
    } else {
        c.text_muted
    }
}

fn split_leading_status(val: &str) -> (Option<&str>, &str) {
    let s = val.trim();
    if let Some(rest) = s.strip_prefix('{')
        && let Some(end) = rest.find('}')
    {
        return (Some(rest[..end].trim()), rest[end + 1..].trim());
    }
    (None, s)
}

fn fnv1a(s: &str) -> u32 {
    let mut h = 0x811c_9dc5_u32;
    for &b in s.as_bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn draw_facts(key: &str, rows: &[(String, String)], k: &Kit) -> El {
    let c = &k.c;
    let mut list = col().key(key).role("list").w_full().radius(8.0).fill(c.layer_02).border(1.0, c.border_weak).px(14.0).py(6.0);
    for (idx, (label, val)) in rows.iter().enumerate() {
        if idx > 0 {
            list = list.child(el().w_full().h(1.0).fill(c.border_weak));
        }
        // Read as "Label: value", not the upper-cased label a letter at a time.
        let said = format!("{label}: {}", val.trim().replace(['{', '}'], ""));
        let val_key = format!("v-{:08x}", fnv1a(val));
        let (st, rest) = split_leading_status(val);
        let mut right = row()
            .key(val_key)
            .gap(6.0)
            .center_y()
            .ride_trailing()
            .motion(Spring::new(0.28, 0.0))
            .transition(Transition::blur_replace());
        if let Some(st) = st {
            let tone = status_color(st, k);
            right = right
                .child(el().w(k.text_size(7.0)).h(k.text_size(7.0)).radius(k.text_size(3.5)).fill(tone))
                .child(text(st).font(k.text(TextStyle::new(12.5, 580.0))).color(tone));
        }
        if !rest.is_empty() {
            right = right.child(text(rest).font(k.text(CELL)).color(c.text_base));
        }
        list = list.child(
            row()
                .key(format!("fact-{idx}"))
                .role("listitem")
                .label(said)
                .position_in_set(idx + 1, rows.len())
                .w_full()
                .py(7.0)
                .center_y()
                .gap(16.0)
                .child(text(label.to_uppercase()).font(k.text(CAPS)).color(c.text_muted).a11y_hidden())
                .child(spacer())
                .child(right.a11y_hidden()),
        );
    }
    list
}

fn draw_compare(key: &str, sides: &[(String, String)], k: &Kit) -> El {
    let c = &k.c;
    let mut grid = row().key(key).w_full().gap(10.0);
    for (idx, (label, body)) in sides.iter().enumerate() {
        let accent = if idx == 0 { c.danger.fg } else { c.success.fg };
        let pane = col()
            .key(format!("side-{idx}"))
            .role("group")
            .label(label.as_str())
            .grow(1.0)
            .shrink()
            .padding(12.0)
            .gap(6.0)
            .radius(8.0)
            .fill(c.layer_02)
            .border(1.0, c.border_weak)
            .child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(el().w(6.0).h(6.0).radius(3.0).fill(accent))
                    .child(text(label.to_uppercase()).font(k.text(CAPS)).color(accent))
                    .a11y_hidden(),
            )
            .child(text(body).wrap().font(k.text(CELL)).color(c.text_base));
        grid = grid.child(pane);
    }
    grid
}

fn draw_steps(key: &str, steps: &[StepRow], k: &Kit) -> El {
    let c = &k.c;
    let built = steps.iter().filter(|s| is_done_status(&s.status)).count();
    let summary = format!("{built} of {} built", steps.len());
    let mut wrap = col()
        .key(key)
        .role("list")
        .label(summary.as_str())
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(8.0)
        .fill(c.layer_02)
        .border(1.0, c.border_weak)
        .child(text(summary.as_str()).font(k.text(CAPS)).color(c.text_muted).a11y_hidden());
    for (idx, step) in steps.iter().enumerate() {
        let tone = status_color(&step.status, k);
        let done = is_done_status(&step.status);
        let dot = if done {
            el().w(k.text_size(9.0)).h(k.text_size(9.0)).radius(k.text_size(4.5)).fill(tone)
        } else {
            el().w(k.text_size(9.0)).h(k.text_size(9.0)).radius(k.text_size(4.5)).border(1.5, tone)
        };
        // The dot's colour says the status; the row says it in words.
        let said = match &step.note {
            Some(note) => format!("{}, {}, {note}", step.title, step.status),
            None => format!("{}, {}", step.title, step.status),
        };
        let mut r = row()
            .key(format!("step-{idx}"))
            .role("listitem")
            .label(said)
            .position_in_set(idx + 1, steps.len())
            .w_full()
            .gap(9.0)
            .center_y()
            .child(dot)
            .child(text(&step.title).font(k.text(TextStyle::new(13.5, 540.0))).color(c.text_base).a11y_hidden());
        if let Some(note) = &step.note {
            r = r.child(spacer()).child(text(note).font(k.ty.ui).color(c.text_muted).a11y_hidden());
        }
        wrap = wrap.child(r);
    }
    wrap
}

fn draw_size(key: &str, size: &SizeBar, k: &Kit) -> El {
    let c = &k.c;
    let totals: Vec<u128> =
        size.parts.iter().map(|(_, a, d)| ((*a).max(0) as u128).saturating_add((*d).max(0) as u128).max(1)).collect();
    let grand: u128 = totals.iter().copied().fold(0_u128, u128::saturating_add).max(1);
    let kind_color = |name: &str| {
        if eq_any_ascii_ci(name, &["app", "core", "render"]) {
            c.info.fg
        } else if eq_any_ascii_ci(name, &["tests", "test"]) {
            c.success.fg
        } else if eq_any_ascii_ci(name, &["docs", "doc"]) {
            c.warning.fg
        } else {
            c.text_muted
        }
    };

    let mut blocks = row().key("blocks").w_full().gap(3.0);
    let mut allocated = 0usize;
    for (idx, ((name, _, _), &part)) in size.parts.iter().zip(&totals).enumerate() {
        let count = if idx + 1 == size.parts.len() {
            10usize.saturating_sub(allocated)
        } else {
            ((part as f64 / grand as f64) * 10.0).round() as usize
        }
        .clamp(1, 10);
        allocated = allocated.saturating_add(count);
        let fill = kind_color(name);
        for b in 0..count {
            blocks = blocks.child(el().key(format!("b-{idx}-{b}")).grow(1.0).h(8.0).radius(2.5).fill(fill));
        }
    }

    let mut legend = row().key("legend").w_full().gap(12.0).center_y();
    for (name, adds, dels) in &size.parts {
        let fill = kind_color(name);
        legend =
            legend.child(
                row().gap(5.0).center_y().child(el().w(k.text_size(7.0)).h(k.text_size(7.0)).radius(2.0).fill(fill)).child(
                    text(format_args!("{name} +{adds} −{dels}")).font(k.text(TextStyle::new(12.0, 480.0))).color(c.text_base),
                ),
            );
    }
    if let Some(files) = &size.files {
        legend = legend.child(spacer()).child(text(files).font(k.text(CAPS)).color(c.text_muted));
    }

    // The bar's blocks draw the legend's shares; the legend reads them.
    col()
        .key(key)
        .role("group")
        .label("Change size")
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(8.0)
        .fill(c.layer_02)
        .border(1.0, c.border_weak)
        .child(blocks.a11y_hidden())
        .child(legend)
}

fn draw_code(key: &str, title: Option<&str>, marks: &[RangeInclusive<usize>], lines: &[String], k: &Kit) -> El {
    let c = &k.c;
    let mut card = col().key(key).role("code").w_full().radius(8.0).fill(c.bg_deep).border(1.0, c.border_weak);
    if let Some(title) = title {
        card = card.label(title);
        card = card
            .child(
                row().w_full().px(12.0).py(7.0).fill(c.layer_02).child(text(title).font(k.ty.ui).color(c.text_muted)),
            )
            .child(el().w_full().h(1.0).fill(c.border_weak));
    }
    let mut body = col().w_full().py(6.0);
    for (idx, raw) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let marked = marks.iter().any(|r| r.contains(&line_no));
        let added = raw.starts_with('+');
        let removed = raw.starts_with('-');
        let (bar, bg, ink) = if added {
            (c.success.fg, c.success.fg.alpha(0.12), c.success.fg)
        } else if removed {
            (c.danger.fg, c.danger.fg.alpha(0.12), c.danger.fg)
        } else if marked {
            (c.info.fg, c.info.fg.alpha(0.12), c.text_base)
        } else {
            (Color::TRANSPARENT, Color::TRANSPARENT, c.text_base)
        };
        body = body.child(
            row()
                .key(format!("line-{line_no}"))
                .w_full()
                .px(10.0)
                .py(1.5)
                .gap(8.0)
                .center_y()
                .fill(bg)
                .child(el().w(2.5).h(k.text_size(15.0)).radius(1.0).fill(bar))
                .child(text(format_args!("{line_no:>2}")).font(k.text(CODE)).color(c.text_muted).a11y_hidden())
                .child(text(raw).font(k.text(CODE)).color(ink)),
        );
    }
    card.child(body)
}

fn draw_callout(key: &str, label: Option<&str>, body: &str, k: &Kit) -> El {
    let c = &k.c;
    let mut inner = col().grow(1.0).shrink().gap(4.0);
    if let Some(label) = label {
        inner = inner.child(text(label.to_uppercase()).font(k.text(CAPS)).color(c.info.fg).a11y_hidden());
    }
    inner = inner.child(Markdown::new(body).build(k));
    row()
        .key(key)
        .role("note")
        .label(label.unwrap_or("Note"))
        .w_full()
        .padding(10.0)
        .gap(10.0)
        .radius(6.0)
        .fill(c.info.fg.alpha(0.08))
        .child(el().w(3.0).h_full().radius(1.5).fill(c.info.fg))
        .child(inner)
}
