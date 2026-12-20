//! Safe HTML serializer for a [`TextEdit`] range.

use std::ops::Range;

use rune_text_types::{Direction, Flow};

use super::{HtmlImage, ListKind, escape_html, escape_html_attr, is_safe_img_src};
use crate::{Block, Mark, MarkRange, ParagraphInfo, TextEdit};

const MARK_TAG_COUNT: usize = 7;

fn close_list(kind: ListKind, out: &mut String) {
    out.push_str(if kind == ListKind::Bullet { "</ul>" } else { "</ol>" });
}

struct InlineState<'a, 'b> {
    text: &'a str,
    export_image: Option<&'b mut dyn FnMut(&str, &str) -> Option<HtmlImage>>,
    scratch: MarkSweepScratch<'a>,
}

/// Reusable per-call scratch buffers for sweeping `edit.marks()` once across all serialized
/// paragraphs instead of rescanning every mark and allocating fresh vectors per paragraph.
struct MarkSweepScratch<'a> {
    /// Prefix of `edit.marks()` (sorted by `start`, not `end`) with `m.start <= range_end`.
    marks: &'a [MarkRange],
    /// Next unread index in `marks`; advances monotonically across paragraphs.
    cursor: usize,
    /// Non-pill marks in original order with `m.start <= para_end && m.end >= para_start`.
    active_marks: Vec<&'a MarkRange>,
    /// Pill marks in original order with `m.start <= para_end && m.end >= para_start`.
    active_pills: Vec<&'a MarkRange>,
    /// Intra-paragraph sweep over `active_marks` when splitting around one or more pills.
    sub: SubSweep<'a>,
    /// Reused boundary, covering-mark, and duplicate-order overflow buffers for [`serialize_marks`].
    span: SpanScratch<'a>,
}

#[derive(Default)]
struct SubSweep<'a> {
    cursor: usize,
    pos: usize,
    active: Vec<&'a MarkRange>,
}

#[derive(Default)]
struct SpanScratch<'a> {
    bounds: Vec<usize>,
    covering: Vec<&'a MarkRange>,
    /// Empty (unallocated) for canonical documents where each `order` in `0..MARK_TAG_COUNT`
    /// appears at most once per span; preserves duplicate-order tags in input order if
    /// unnormalized marks reach [`serialize_html_with`] directly.
    overflow: Vec<MarkTag<'a>>,
}

impl<'a> MarkSweepScratch<'a> {
    fn new(marks: &'a [MarkRange], end: usize) -> Self {
        let limit = marks.partition_point(|m| m.start <= end);
        Self {
            marks: &marks[..limit],
            cursor: 0,
            active_marks: Vec::new(),
            active_pills: Vec::new(),
            sub: SubSweep::default(),
            span: SpanScratch::default(),
        }
    }

    /// Advances the sweep to a non-decreasing paragraph slice `start..end`.
    ///
    /// Because `marks` is ordered by `start` rather than `end`, a long spanning mark such as
    /// `0..10_000` sits ahead of short marks like `50..60`; retain surviving marks across
    /// paragraphs and stop only on `m.start <= end` instead of binary-searching `m.end`.
    fn advance_to(&mut self, start: usize, end: usize) {
        self.active_marks.retain(|m| m.end >= start);
        self.active_pills.retain(|m| m.end >= start);
        while self.cursor < self.marks.len() && self.marks[self.cursor].start <= end {
            let m = &self.marks[self.cursor];
            if m.end >= start {
                if m.mark.is_pill() {
                    self.active_pills.push(m);
                } else {
                    self.active_marks.push(m);
                }
            }
            self.cursor += 1;
        }
    }
}

impl<'a> SubSweep<'a> {
    fn reset(&mut self) {
        self.cursor = 0;
        self.pos = 0;
        self.active.clear();
    }

    fn window(&mut self, marks: &[&'a MarkRange], start: usize, end: usize) -> &[&'a MarkRange] {
        if start < self.pos {
            self.reset();
        }
        self.pos = start;
        self.active.retain(|m| m.end >= start);
        while self.cursor < marks.len() && marks[self.cursor].start <= end {
            let m = marks[self.cursor];
            if m.end >= start {
                self.active.push(m);
            }
            self.cursor += 1;
        }
        &self.active
    }
}

fn emit_block(
    paras: &[(usize, Range<usize>, Block, bool)],
    dirs: &[&str],
    idx: &mut usize,
    tag: &str,
    block: Block,
    inline: &mut InlineState<'_, '_>,
    out: &mut String,
) {
    out.push('<');
    out.push_str(tag);
    out.push_str(dirs[*idx]);
    out.push('>');
    serialize_inline(inline, paras[*idx].1.clone(), out);
    *idx += 1;
    while *idx < paras.len() && paras[*idx].3 && paras[*idx].2 == block {
        out.push_str("<br>");
        serialize_inline(inline, paras[*idx].1.clone(), out);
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
    export_image: Option<&mut dyn FnMut(&str, &str) -> Option<HtmlImage>>,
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
    let mut inline = InlineState {
        text: &edit.text,
        export_image,
        scratch: MarkSweepScratch::new(edit.marks(), end),
    };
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
                    emit_block(&paras, &dirs, &mut idx, "li", blk, &mut inline, &mut out);
                }
                while let Some(k) = open_lists.pop() {
                    close_list(k, &mut out);
                }
            }
            Block::Quote => emit_block(&paras, &dirs, &mut idx, "blockquote", Block::Quote, &mut inline, &mut out),
            Block::Heading(l) => {
                let tag = match l.clamp(1, crate::MAX_HEADING_LEVEL) {
                    1 => "h1",
                    2 => "h2",
                    3 => "h3",
                    4 => "h4",
                    5 => "h5",
                    _ => "h6",
                };
                emit_block(&paras, &dirs, &mut idx, tag, block, &mut inline, &mut out);
            }
            Block::Rule => {
                out.push_str("<hr>");
                idx += 1;
            }
            Block::Paragraph => emit_block(&paras, &dirs, &mut idx, "p", Block::Paragraph, &mut inline, &mut out),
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
fn serialize_inline(inline: &mut InlineState<'_, '_>, range: Range<usize>, out: &mut String) {
    let text = inline.text;
    let export_image = &mut inline.export_image;
    let scratch = &mut inline.scratch;
    scratch.advance_to(range.start, range.end);
    let has_pill = scratch
        .active_pills
        .iter()
        .any(|m| range.start <= m.start && m.end <= range.end);
    if !has_pill {
        serialize_marks(text, range, &scratch.active_marks, &mut scratch.span, out);
        return;
    }
    scratch.sub.reset();
    let mut at = range.start;
    for &m in &scratch.active_pills {
        if m.start < range.start || m.end > range.end {
            continue;
        }
        let Some(id) = m.mark.pill_id() else { continue };
        if at < m.start {
            let cands = scratch.sub.window(&scratch.active_marks, at, m.start);
            serialize_marks(text, at..m.start, cands, &mut scratch.span, out);
        }
        let exported = export_image
            .as_deref_mut()
            .and_then(|cb| cb(id, &text[m.range()]))
            .filter(|img| is_safe_img_src(img.src()));
        if let Some(img) = exported {
            let mut outer = [None; MARK_TAG_COUNT];
            scratch.span.overflow.clear();
            let cands = scratch.sub.window(&scratch.active_marks, m.start, m.end);
            for &om in cands {
                if om.start <= m.start
                    && m.end <= om.end
                    && let Some(tag) = mark_tag(&om.mark)
                {
                    insert_mark_tag(&mut outer, &mut scratch.span.overflow, tag);
                }
            }
            open_mark_tags(&outer, &scratch.span.overflow, out);
            out.push_str("<img src=\"");
            escape_html_attr(img.src(), out);
            out.push('"');
            if let Some(alt) = img.alt_text() {
                out.push_str(" alt=\"");
                escape_html_attr(alt, out);
                out.push('"');
            }
            out.push('>');
            close_mark_tags(&outer, &scratch.span.overflow, out);
        } else {
            out.push_str("<span data-pill=\"");
            escape_html_attr(id, out);
            out.push_str("\">");
            if m.start < m.end {
                let cands = scratch.sub.window(&scratch.active_marks, m.start, m.end);
                serialize_marks(text, m.range(), cands, &mut scratch.span, out);
            }
            out.push_str("</span>");
        }
        at = m.end;
    }
    if at < range.end {
        let cands = scratch.sub.window(&scratch.active_marks, at, range.end);
        serialize_marks(text, at..range.end, cands, &mut scratch.span, out);
    }
}

#[derive(Clone, Copy)]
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

fn insert_mark_tag<'a>(
    slots: &mut [Option<MarkTag<'a>>; MARK_TAG_COUNT],
    overflow: &mut Vec<MarkTag<'a>>,
    tag: MarkTag<'a>,
) {
    let slot = &mut slots[tag.order as usize];
    if slot.is_none() {
        *slot = Some(tag);
    } else {
        overflow.push(tag);
    }
}

fn open_mark_tags(
    slots: &[Option<MarkTag<'_>>; MARK_TAG_COUNT],
    overflow: &[MarkTag<'_>],
    out: &mut String,
) {
    for (order, slot) in slots.iter().enumerate() {
        let Some(t) = slot else { continue };
        open_mark_tag(t, out);
        for extra in overflow {
            if extra.order as usize == order {
                open_mark_tag(extra, out);
            }
        }
    }
}

fn close_mark_tags(
    slots: &[Option<MarkTag<'_>>; MARK_TAG_COUNT],
    overflow: &[MarkTag<'_>],
    out: &mut String,
) {
    for (order, slot) in slots.iter().enumerate().rev() {
        let Some(t) = slot else { continue };
        for extra in overflow.iter().rev() {
            if extra.order as usize == order {
                close_mark_tag(extra, out);
            }
        }
        close_mark_tag(t, out);
    }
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

/// Serializes the inline marks other than pills within `range` from start-sorted `candidates`.
fn serialize_marks<'a>(
    text: &str,
    range: Range<usize>,
    candidates: &[&'a MarkRange],
    span: &mut SpanScratch<'a>,
    out: &mut String,
) {
    if range.is_empty() {
        return;
    }
    span.bounds.clear();
    for &m in candidates {
        if m.start < range.end && m.end > range.start {
            span.bounds.push(m.start.clamp(range.start, range.end));
            span.bounds.push(m.end.clamp(range.start, range.end));
        }
    }
    if span.bounds.is_empty() {
        escape_html(&text[range], out);
        return;
    }
    span.bounds.push(range.start);
    span.bounds.push(range.end);
    rune_core::sort::sort_usize(&mut span.bounds);
    span.bounds.dedup();

    // `candidates` is sorted by start (as `marks()` is): sweep it instead of rescanning.
    span.covering.clear();
    let mut next = 0;
    for w in span.bounds.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a >= b {
            continue;
        }
        span.covering.retain(|m| m.end > a);
        while next < candidates.len() && candidates[next].start <= a {
            let m = candidates[next];
            if m.end > a {
                span.covering.push(m);
            }
            next += 1;
        }
        // Canonical nesting order: Link, Color, Bold, Italic, Underline, Strike, Code.
        // Normalized marks never overlap within a kind, so `order` is unique per covering span.
        let mut slots = [None; MARK_TAG_COUNT];
        span.overflow.clear();
        for &m in &span.covering {
            if let Some(tag) = mark_tag(&m.mark) {
                insert_mark_tag(&mut slots, &mut span.overflow, tag);
            }
        }
        open_mark_tags(&slots, &span.overflow, out);
        escape_html(&text[a..b], out);
        close_mark_tags(&slots, &span.overflow, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_spanning_mark_survives_short_marks_and_trailing_slice() {
        let text = ["ab"; 20].join("\n");
        let mut marks = vec![MarkRange::new(0..text.len(), Mark::Bold)];
        let mut expected = String::new();
        for i in 0..20 {
            if i % 2 == 0 {
                marks.push(MarkRange::new(i * 3..i * 3 + 1, Mark::Italic));
                expected.push_str("<p><strong><em>a</em></strong><strong>b</strong></p>");
            } else {
                expected.push_str("<p><strong>ab</strong></p>");
            }
        }
        let edit = TextEdit::from_parts(text, marks, vec![Block::Paragraph; 20]);
        assert_eq!(edit.to_html(), expected);
        assert_eq!(
            edit.selected_html_range(54..59),
            "<p><strong><em>a</em></strong><strong>b</strong></p><p><strong>ab</strong></p>"
        );
        assert_eq!(
            edit.selected_html_range(55..58),
            "<p><strong>b</strong></p><p><strong>a</strong></p>"
        );
        assert_eq!(
            edit.selected_html_range(0..5),
            "<p><strong><em>a</em></strong><strong>b</strong></p><p><strong>ab</strong></p>"
        );
    }

    #[test]
    fn sweep_skips_code_and_rule_blocks_and_tracks_cursor() {
        let edit = TextEdit::from_parts(
            "hi\ncode\n\nbye",
            vec![MarkRange::new(0..12, Mark::Bold)],
            vec![Block::Paragraph, Block::Code, Block::Rule, Block::Paragraph],
        );
        assert_eq!(
            edit.to_html(),
            "<p><strong>hi</strong></p><pre><code>code</code></pre><hr><p><strong>bye</strong></p>"
        );

        let mut raw = TextEdit::from_parts(
            "hi\ncode\n\nbye",
            Vec::new(),
            vec![Block::Paragraph, Block::Code, Block::Rule, Block::Paragraph],
        );
        raw.marks = crate::SharedSlice::from_vec(vec![MarkRange::new(0..12, Mark::Bold)]);
        assert_eq!(
            serialize_html_with(&raw, 0..12, None),
            "<p><strong>hi</strong></p><pre><code>code</code></pre><hr><p><strong>bye</strong></p>"
        );

        let marks = [
            MarkRange::new(0..100, Mark::Bold),
            MarkRange::new(2..4, Mark::Italic),
            MarkRange::new(10..12, Mark::Code),
            MarkRange::new(80..90, Mark::Underline),
        ];
        let mut scratch = MarkSweepScratch::new(&marks, 20);
        assert_eq!(scratch.marks.len(), 3);
        scratch.advance_to(0, 5);
        assert_eq!((scratch.cursor, scratch.active_marks.len()), (2, 2));
        scratch.advance_to(10, 15);
        assert_eq!((scratch.cursor, scratch.active_marks.len()), (3, 2));
        assert_eq!(scratch.active_marks[0].mark, Mark::Bold);
        assert_eq!(scratch.active_marks[1].mark, Mark::Code);
    }

    #[test]
    fn pills_and_all_seven_canonical_mark_slots() {
        let edit = TextEdit::from_parts(
            "x @a@b y",
            vec![
                MarkRange::new(0..8, Mark::Link("https://ex.test".to_owned())),
                MarkRange::new(1..7, Mark::Color("#ff0000".to_owned())),
                MarkRange::new(2..4, Mark::Pill("p1".to_owned())),
                MarkRange::new(4..6, Mark::Pill("p2".to_owned())),
                MarkRange::new(2..4, Mark::Bold),
                MarkRange::new(5..6, Mark::Italic),
            ],
            vec![Block::Paragraph],
        );
        assert_eq!(
            edit.to_html_with_images(|id, label| {
                (id == "p1").then(|| HtmlImage::new("a.png").pill_alt(label))
            }),
            concat!(
                r#"<p><a href="https://ex.test">x</a>"#,
                r#"<a href="https://ex.test"><span style="color:#ff0000"> </span></a>"#,
                r#"<a href="https://ex.test"><span style="color:#ff0000"><strong><img src="a.png" alt="@a"></strong></span></a>"#,
                r#"<span data-pill="p2"><a href="https://ex.test"><span style="color:#ff0000">@</span></a>"#,
                r#"<a href="https://ex.test"><span style="color:#ff0000"><em>b</em></span></a></span>"#,
                r#"<a href="https://ex.test"><span style="color:#ff0000"> </span></a>"#,
                r#"<a href="https://ex.test">y</a></p>"#,
            )
        );

        let all = TextEdit::from_parts(
            "z",
            vec![
                MarkRange::new(0..1, Mark::Code),
                MarkRange::new(0..1, Mark::Strike),
                MarkRange::new(0..1, Mark::Underline),
                MarkRange::new(0..1, Mark::Italic),
                MarkRange::new(0..1, Mark::Bold),
                MarkRange::new(0..1, Mark::Color("#112233".to_owned())),
                MarkRange::new(0..1, Mark::Link("https://ex.test".to_owned())),
            ],
            vec![Block::Paragraph],
        );
        assert_eq!(
            all.to_html(),
            r#"<p><a href="https://ex.test"><span style="color:#112233"><strong><em><u><s><code>z</code></s></u></em></strong></span></a></p>"#
        );
    }

    #[test]
    fn duplicate_order_and_empty_marks_preserve_unnormalized_output() {
        let mut raw = TextEdit::new("ab");
        raw.marks = crate::SharedSlice::from_vec(vec![
            MarkRange::new(0..2, Mark::Link("https://a.test".to_owned())),
            MarkRange::new(0..2, Mark::Link("https://b.test".to_owned())),
            MarkRange::new(0..2, Mark::Bold),
            MarkRange::new(1..1, Mark::Italic),
        ]);
        assert_eq!(
            serialize_html_with(&raw, 0..2, None),
            r#"<p><a href="https://a.test"><a href="https://b.test"><strong>a</strong></a></a><a href="https://a.test"><a href="https://b.test"><strong>b</strong></a></a></p>"#
        );

        let mut empty_pill = TextEdit::new("ab");
        empty_pill.marks = crate::SharedSlice::from_vec(vec![
            MarkRange::new(0..0, Mark::Bold),
            MarkRange::new(0..0, Mark::Pill("ep".to_owned())),
            MarkRange::new(0..2, Mark::Italic),
            MarkRange::new(2..2, Mark::Pill("ep2".to_owned())),
        ]);
        let mut cb = |id: &str, _: &str| Some(HtmlImage::new(format!("{id}.png")));
        assert_eq!(
            serialize_html_with(&empty_pill, 0..2, Some(&mut cb)),
            r#"<p><strong><em><img src="ep.png"></em></strong><em>ab</em><em><img src="ep2.png"></em></p>"#
        );
    }
}
