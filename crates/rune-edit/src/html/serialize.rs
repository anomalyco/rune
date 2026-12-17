//! Safe HTML serializer for a [`TextEdit`] range.

use std::ops::Range;

use rune_text_types::{Direction, Flow};

use super::{HtmlImage, ListKind, escape_html, escape_html_attr, is_safe_img_src};
use crate::{Block, Mark, MarkRange, ParagraphInfo, TextEdit};

fn close_list(kind: ListKind, out: &mut String) {
    out.push_str(if kind == ListKind::Bullet { "</ul>" } else { "</ol>" });
}

fn emit_block(
    edit: &TextEdit,
    paras: &[(usize, Range<usize>, Block, bool)],
    dirs: &[&str],
    idx: &mut usize,
    tag: &str,
    block: Block,
    export_image: &mut Option<&mut dyn FnMut(&str, &str) -> Option<HtmlImage>>,
    out: &mut String,
) {
    out.push('<');
    out.push_str(tag);
    out.push_str(dirs[*idx]);
    out.push('>');
    serialize_inline(edit, paras[*idx].1.clone(), export_image, out);
    *idx += 1;
    while *idx < paras.len() && paras[*idx].3 && paras[*idx].2 == block {
        out.push_str("<br>");
        serialize_inline(edit, paras[*idx].1.clone(), export_image, out);
        *idx += 1;
    }
    out.push_str("</");
    out.push_str(tag);
    out.push('>');
}

/// Serializes byte range `range` of `edit` to HTML, optionally mapping [`Mark::Pill`] runs to
/// `<img>` elements via `export_image`.
pub(crate) fn serialize_html_with(
    edit: &TextEdit,
    range: Range<usize>,
    mut export_image: Option<&mut dyn FnMut(&str, &str) -> Option<HtmlImage>>,
) -> String {
    let start = range.start.min(edit.text.len());
    let end = range.end.min(edit.text.len()).max(start);
    if start == end && edit.blocks.is_empty() {
        return String::new();
    }

    let all_paras = edit.paragraphs();
    // Collect paragraphs intersecting `start..end`
    let mut paras: Vec<(usize, Range<usize>, Block, bool)> = Vec::with_capacity(all_paras.len());
    for p in &all_paras {
        let p_end_with_nl = if p.range.end < edit.text.len() { p.range.end + 1 } else { p.range.end };
        if p.range.start <= end && p_end_with_nl >= start {
            let sub_start = p.range.start.max(start);
            let sub_end = p.range.end.min(end);
            if sub_start <= sub_end
                && (sub_start < sub_end || start == end || (p.range.start >= start && p.range.end <= end))
            {
                paras.push((p.index, sub_start..sub_end, p.block, p.soft_break && p.range.start > start));
            }
        }
    }

    let dirs = block_dirs(edit, &all_paras, &paras);
    let mut out = String::with_capacity(end.saturating_sub(start));
    let mut idx = 0;
    while idx < paras.len() {
        let (_, _, block, _) = paras[idx];
        match block {
            Block::Code => {
                out.push_str("<pre");
                out.push_str(dirs[idx]);
                out.push_str("><code>");
                let mut first = true;
                while idx < paras.len() && paras[idx].2 == Block::Code {
                    if !first {
                        out.push('\n');
                    }
                    first = false;
                    let r = &paras[idx].1;
                    escape_html(&edit.text[r.clone()], &mut out);
                    idx += 1;
                }
                out.push_str("</code></pre>");
            }
            Block::Bullet(_) | Block::Numbered(_) => {
                // Group consecutive list items and emit properly nested `<ul>` / `<ol>`
                let mut open_lists: Vec<ListKind> = Vec::new();
                while idx < paras.len() && paras[idx].2.is_list() {
                    let blk = paras[idx].2;
                    let (kind, level) = match blk {
                        Block::Bullet(l) => (ListKind::Bullet, l as usize),
                        Block::Numbered(l) => (ListKind::Numbered, l as usize),
                        _ => unreachable!(),
                    };
                    let target_depth = level + 1;
                    while open_lists.len() > target_depth && let Some(k) = open_lists.pop() { close_list(k, &mut out); }
                    if open_lists.len() == target_depth && open_lists.last() != Some(&kind) && let Some(k) = open_lists.pop() { close_list(k, &mut out); }
                    while open_lists.len() < target_depth {
                        let k = if open_lists.len() + 1 == target_depth {
                            kind
                        } else {
                            *open_lists.last().unwrap_or(&kind)
                        };
                        out.push_str(if k == ListKind::Bullet { "<ul" } else { "<ol" });
                        out.push_str(dirs[idx]);
                        out.push('>');
                        open_lists.push(k);
                    }
                    emit_block(edit, &paras, &dirs, &mut idx, "li", blk, &mut export_image, &mut out);
                }
                while let Some(k) = open_lists.pop() {
                    close_list(k, &mut out);
                }
            }
            Block::Quote => emit_block(edit, &paras, &dirs, &mut idx, "blockquote", Block::Quote, &mut export_image, &mut out),
            Block::Heading(l) => {
                let tag = match l.clamp(1, crate::MAX_HEADING_LEVEL) {
                    1 => "h1",
                    2 => "h2",
                    3 => "h3",
                    4 => "h4",
                    5 => "h5",
                    _ => "h6",
                };
                emit_block(edit, &paras, &dirs, &mut idx, tag, block, &mut export_image, &mut out);
            }
            Block::Rule => {
                out.push_str("<hr>");
                idx += 1;
            }
            Block::Paragraph => emit_block(edit, &paras, &dirs, &mut idx, "p", Block::Paragraph, &mut export_image, &mut out),
        }
    }
    out
}

/// Each copied block's ` dir` attribute, by `paras` index: the direction the field showed it in
/// (its first strong character's, else the paragraph before it's, or the one Ctrl+Shift set),
/// and code left to right. Word, Mail and browsers then lay a right-to-left copy out as it was
/// shown. A copy with no right-to-left block has none, so it is as it always was.
fn block_dirs(
    edit: &TextEdit,
    all_paras: &[ParagraphInfo],
    paras: &[(usize, Range<usize>, Block, bool)],
) -> Vec<&'static str> {
    let Some(last_idx) = paras.last().map(|p| p.0) else {
        return Vec::new();
    };
    let forced = edit.forced_dir().map(|f| if f == Flow::Rtl { Direction::Rtl } else { Direction::Ltr });
    let end_idx = (last_idx + 1).min(all_paras.len());
    let mut last = None;
    let shown: Vec<Option<Direction>> = all_paras[..end_idx]
        .iter()
        .map(|p| {
            last = forced.or_else(|| Direction::of(&edit.text[p.range.clone()])).or(last);
            last
        })
        .collect();
    let at = |i: usize| shown.get(i).copied().flatten();
    let rtl = paras.iter().any(|p| p.2 != Block::Code && at(p.0) == Some(Direction::Rtl));
    paras
        .iter()
        .map(|p| match (p.2, at(p.0)) {
            _ if !rtl => "",
            (Block::Code, _) | (_, Some(Direction::Ltr)) => " dir=\"ltr\"",
            (_, Some(Direction::Rtl)) => " dir=\"rtl\"",
            _ => "",
        })
        .collect()
}

/// Serializes inline marks within `range` (a single line/paragraph slice) to HTML. A pill
/// wholly inside `range` is exported via `export_image` when provided and safe (wrapped in any
/// non-pill marks covering the entire pill range), or else as one `<span data-pill>` around its
/// label's own marks so marks crossing its edges never split it; a pill cut by `range` is plain
/// text.
fn serialize_inline(
    edit: &TextEdit,
    range: Range<usize>,
    export_image: &mut Option<&mut dyn FnMut(&str, &str) -> Option<HtmlImage>>,
    out: &mut String,
) {
    let mut at = range.start;
    for m in edit.marks().iter().filter(|m| range.start <= m.start && m.end <= range.end) {
        let Some(id) = m.mark.pill_id() else { continue };
        serialize_marks(edit, at..m.start, out);
        let exported = export_image
            .as_deref_mut()
            .and_then(|cb| cb(id, &edit.text[m.range()]))
            .filter(|img| is_safe_img_src(img.src()));
        if let Some(img) = exported {
            let mut outer: Vec<MarkTag<'_>> = edit
                .marks()
                .iter()
                .filter(|om| !om.mark.is_pill() && om.start <= m.start && m.end <= om.end)
                .filter_map(|om| mark_tag(&om.mark))
                .collect();
            rune_core::sort::small_sort_unstable_by(&mut outer, |a, b| a.order < b.order);
            for t in &outer {
                open_mark_tag(t, out);
            }
            out.push_str("<img src=\"");
            escape_html_attr(img.src(), out);
            out.push('"');
            if let Some(alt) = img.alt_text() {
                out.push_str(" alt=\"");
                escape_html_attr(alt, out);
                out.push('"');
            }
            out.push('>');
            for t in outer.iter().rev() {
                close_mark_tag(t, out);
            }
        } else {
            out.push_str("<span data-pill=\"");
            escape_html_attr(id, out);
            out.push_str("\">");
            serialize_marks(edit, m.range(), out);
            out.push_str("</span>");
        }
        at = m.end;
    }
    serialize_marks(edit, at..range.end, out);
}

struct MarkTag<'a> {
    order: u8,
    tag: &'static str,
    attr: Option<(&'static str, &'a str)>,
}

/// Canonical nesting order, HTML tag name, and optional `(attr_prefix, attr_value)` for an inline `Mark`.
fn mark_tag(m: &Mark) -> Option<MarkTag<'_>> {
    let (order, tag, attr) = match m {
        Mark::Link(url) => (0, "a", Some((" href=\"", url.as_str()))),
        Mark::Color(color) => (1, "span", Some((" style=\"color:", color.as_str()))),
        Mark::Bold => (2, "strong", None),
        Mark::Italic => (3, "em", None),
        Mark::Underline => (4, "u", None),
        Mark::Strike => (5, "s", None),
        Mark::Code => (6, "code", None),
        Mark::Pill(_) => return None,
    };
    Some(MarkTag { order, tag, attr })
}

fn open_mark_tag(t: &MarkTag<'_>, out: &mut String) {
    out.push('<');
    out.push_str(t.tag);
    if let Some((prefix, val)) = t.attr {
        out.push_str(prefix);
        escape_html_attr(val, out);
        out.push('"');
    }
    out.push('>');
}

fn close_mark_tag(t: &MarkTag<'_>, out: &mut String) {
    out.push_str("</");
    out.push_str(t.tag);
    out.push('>');
}

/// Serializes the inline marks other than pills within `range`.
fn serialize_marks(edit: &TextEdit, range: Range<usize>, out: &mut String) {
    if range.is_empty() {
        return;
    }
    let overlapping: Vec<&MarkRange> = edit
        .marks()
        .iter()
        .filter(|m| m.start < range.end && m.end > range.start && !m.mark.is_pill())
        .collect();
    if overlapping.is_empty() {
        escape_html(&edit.text[range], out);
        return;
    }
    let mut bounds = Vec::with_capacity(2 + overlapping.len() * 2);
    bounds.push(range.start);
    bounds.push(range.end);
    for m in &overlapping {
        bounds.push(m.start.clamp(range.start, range.end));
        bounds.push(m.end.clamp(range.start, range.end));
    }
    rune_core::sort::sort_usize(&mut bounds);
    bounds.dedup();

    // `overlapping` is sorted by start (as `marks()` is): sweep it instead of rescanning.
    let mut covering: Vec<&MarkRange> = Vec::with_capacity(overlapping.len());
    let mut active: Vec<MarkTag<'_>> = Vec::with_capacity(7);
    let mut next = 0;
    for w in bounds.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a >= b {
            continue;
        }
        covering.retain(|m| m.end > a);
        while next < overlapping.len() && overlapping[next].start <= a {
            if overlapping[next].end > a {
                covering.push(overlapping[next]);
            }
            next += 1;
        }
        active.clear();
        active.extend(covering.iter().filter_map(|m| mark_tag(&m.mark)));
        // Canonical nesting order: Link, Color, Bold, Italic, Underline, Strike, Code.
        // Normalized marks never overlap within a kind, so `order` is unique per covering span.
        rune_core::sort::small_sort_unstable_by(&mut active, |a, b| a.order < b.order);
        for t in &active {
            open_mark_tag(t, out);
        }
        escape_html(&edit.text[a..b], out);
        for t in active.iter().rev() {
            close_mark_tag(t, out);
        }
    }
}
