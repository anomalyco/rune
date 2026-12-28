//! Safe HTML serializer for a [`TextEdit`] range.

use std::cell::{Cell, RefCell};
use std::ops::Range;

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_text_types::{Direction, Flow};

use super::{HtmlImage, ListKind, escape_html, escape_html_attr, find_byte, is_safe_href, is_safe_img_src};
use crate::{Block, Mark, MarkRange, TextEdit};

const MARK_TAG_COUNT: usize = 7;
/// Maximum element capacity kept warm per pooled buffer after an active trim hook fires.
const ACTIVE_TRIM_CAP: usize = 64;
/// Maximum element capacity kept warm per pooled buffer between calls in steady state.
const MAX_RETAINED_CAP: usize = 256;
const DIR_NONE: u8 = 0;
const DIR_LTR: u8 = 1;
const DIR_RTL: u8 = 2;

fn close_list(kind: ListKind, out: &mut String) {
    out.push_str(if kind == ListKind::Bullet { "</ul>" } else { "</ol>" });
}

#[inline]
fn dir_attr(dirs_rtl: &[u8], idx: usize) -> &'static str {
    match dirs_rtl.get(idx).copied().unwrap_or(DIR_NONE) {
        DIR_LTR => " dir=\"ltr\"",
        DIR_RTL => " dir=\"rtl\"",
        _ => "",
    }
}

/// Per-thread `'static` scratch buffers reused across [`serialize_html_with`] calls.
#[derive(Default)]
struct HtmlSerializeScratch {
    paras: Vec<(Range<usize>, Block, bool)>,
    /// Populated only when at least one collected non-code block resolves to RTL.
    dirs_rtl: Vec<u8>,
    open_lists: Vec<ListKind>,
    marks: MarkSweepScratch,
}

#[inline]
fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) -> usize {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap { *vec = Vec::new(); }
    }
    vec.capacity()
}

impl HtmlSerializeScratch {
    fn clear_and_cap(&mut self, cap: usize) -> bool {
        self.marks.cursor = 0;
        self.marks.sub.cursor = 0;
        self.marks.sub.pos = 0;
        let kept = clear_and_cap_vec(&mut self.paras, cap)
            | clear_and_cap_vec(&mut self.dirs_rtl, cap)
            | clear_and_cap_vec(&mut self.open_lists, cap)
            | clear_and_cap_vec(&mut self.marks.active_marks, cap)
            | clear_and_cap_vec(&mut self.marks.active_pills, cap)
            | clear_and_cap_vec(&mut self.marks.sub.active, cap)
            | clear_and_cap_vec(&mut self.marks.span.bounds, cap)
            | clear_and_cap_vec(&mut self.marks.span.covering, cap)
            | clear_and_cap_vec(&mut self.marks.span.overflow, cap);
        kept > 0
    }
}

rune_core::tls::thread_local! {
    static HTML_SERIALIZE_SCRATCH: RefCell<Option<HtmlSerializeScratch>> = const { RefCell::new(None) };
    static HTML_SERIALIZE_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static HTML_SERIALIZE_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn park_scratch(scratch: HtmlSerializeScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    HTML_SERIALIZE_SCRATCH.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut()
            && slot.is_none()
            && HTML_SERIALIZE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) == expected_epoch
        {
            *slot = incoming.take();
        }
    }).ok();
    drop(incoming);
}

fn take_parked_scratch() -> Option<HtmlSerializeScratch> {
    HTML_SERIALIZE_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

fn trim_html_serialize_scratch() {
    let epoch = HTML_SERIALIZE_REST_EPOCH
        .try_with(|e| { let next = e.get().wrapping_add(1); e.set(next); next })
        .ok();
    let Some(mut scratch) = take_parked_scratch() else { return };
    if let Some(epoch) = epoch && scratch.clear_and_cap(ACTIVE_TRIM_CAP) {
        park_scratch(scratch, epoch);
    }
}

fn release_html_serialize_scratch() {
    HTML_SERIALIZE_REST_EPOCH.try_with(|e| e.set(e.get().wrapping_add(1))).ok();
    drop(take_parked_scratch());
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_html_serialize_scratch);
    register_thread_rest_hook(release_html_serialize_scratch);
}

struct HtmlSerializeScratchGuard {
    scratch: HtmlSerializeScratch,
    rest_epoch: u64,
}

impl Drop for HtmlSerializeScratchGuard {
    fn drop(&mut self) {
        let stale = self.rest_epoch.wrapping_add(1);
        if HTML_SERIALIZE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch { return; }
        let mut scratch = std::mem::take(&mut self.scratch);
        if scratch.clear_and_cap(MAX_RETAINED_CAP) { park_scratch(scratch, self.rest_epoch); }
    }
}

/// Runs `f` with a cleared [`HtmlSerializeScratch`] from TLS, or a fresh fallback on re-entry or teardown.
fn with_html_serialize_scratch<R>(f: impl FnOnce(&mut HtmlSerializeScratch) -> R) -> R {
    if !HTML_SERIALIZE_HOOKS_REGISTERED.try_with(|flag| flag.replace(true)).unwrap_or(true) {
        register_hooks();
    }
    let rest_epoch = HTML_SERIALIZE_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let mut guard = HtmlSerializeScratchGuard { scratch: take_parked_scratch().unwrap_or_default(), rest_epoch };
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

struct InlineState<'a, 'b, 'c> {
    text: &'a str,
    marks: &'a [MarkRange],
    export_image: Option<&'b mut dyn FnMut(&str, &str) -> Option<HtmlImage>>,
    scratch: &'c mut MarkSweepScratch,
}

/// Reusable `'static` scratch buffers for sweeping `edit.marks()` once across serialized paragraphs.
#[derive(Default)]
struct MarkSweepScratch {
    cursor: usize,
    active_marks: Vec<usize>,
    active_pills: Vec<usize>,
    sub: SubSweep,
    span: SpanScratch,
}

#[derive(Default)]
struct SubSweep {
    cursor: usize,
    pos: usize,
    active: Vec<usize>,
}

#[derive(Default)]
struct SpanScratch {
    bounds: Vec<usize>,
    covering: Vec<usize>,
    /// `(order, mark_idx)` pairs; empty (unallocated) when each `order` appears at most once per span.
    overflow: Vec<(u8, usize)>,
}

impl MarkSweepScratch {
    fn reset<'a>(&mut self, marks: &'a [MarkRange], end: usize) -> &'a [MarkRange] {
        self.cursor = 0;
        self.active_marks.clear();
        self.active_pills.clear();
        self.sub.reset();
        self.span.bounds.clear();
        self.span.covering.clear();
        self.span.overflow.clear();
        &marks[..marks.partition_point(|m| m.start <= end)]
    }

    /// Advances the sweep to non-decreasing `start..end` (marks are sorted by `start`, not `end`).
    fn advance_to(&mut self, marks: &[MarkRange], start: usize, end: usize) {
        self.active_marks.retain(|&i| marks[i].end >= start);
        self.active_pills.retain(|&i| marks[i].end >= start);
        while self.cursor < marks.len() && marks[self.cursor].start <= end {
            let m = &marks[self.cursor];
            if m.end >= start {
                if m.mark.is_pill() { self.active_pills.push(self.cursor); } else { self.active_marks.push(self.cursor); }
            }
            self.cursor += 1;
        }
    }
}

impl SubSweep {
    fn reset(&mut self) {
        self.cursor = 0;
        self.pos = 0;
        self.active.clear();
    }

    fn window(&mut self, marks: &[MarkRange], active: &[usize], start: usize, end: usize) -> &[usize] {
        if start < self.pos { self.reset(); }
        self.pos = start;
        self.active.retain(|&i| marks[i].end >= start);
        while self.cursor < active.len() && marks[active[self.cursor]].start <= end {
            let idx = active[self.cursor];
            if marks[idx].end >= start { self.active.push(idx); }
            self.cursor += 1;
        }
        &self.active
    }
}

/// Returns `true` when HTML flow whitespace collapsing would alter `line` (tabs, runs of two or
/// more spaces, or a leading/trailing space).
fn needs_pre_wrap(line: &str) -> bool {
    let bytes = line.as_bytes();
    let Some((&first, &last)) = bytes.first().zip(bytes.last()) else {
        return false;
    };
    if first == b' ' || last == b' ' {
        return true;
    }
    let mut prev_space = false;
    for &b in bytes {
        if b == b'\t' || (b == b' ' && prev_space) {
            return true;
        }
        prev_space = b == b' ';
    }
    false
}

fn emit_block(
    paras: &[(Range<usize>, Block, bool)],
    dirs_rtl: &[u8],
    idx: &mut usize,
    tag: &str,
    block: Block,
    inline: &mut InlineState<'_, '_, '_>,
    out: &mut String,
) {
    let mut end_idx = *idx + 1;
    let mut pre_wrap = needs_pre_wrap(&inline.text[paras[*idx].0.clone()]);
    while end_idx < paras.len() && paras[end_idx].2 && paras[end_idx].1 == block {
        pre_wrap |= needs_pre_wrap(&inline.text[paras[end_idx].0.clone()]);
        end_idx += 1;
    }
    out.push('<');
    out.push_str(tag);
    out.push_str(dir_attr(dirs_rtl, *idx));
    if pre_wrap {
        out.push_str(" style=\"white-space:pre-wrap\"");
    }
    out.push('>');
    serialize_inline(inline, paras[*idx].0.clone(), out);
    *idx += 1;
    while *idx < end_idx {
        out.push_str("<br>");
        serialize_inline(inline, paras[*idx].0.clone(), out);
        *idx += 1;
    }
    out.push_str("</");
    out.push_str(tag);
    out.push('>');
}

/// Streams `\n`-delimited lines up through `end`, matching `edit.paragraphs()` and inherited direction,
/// and populates `dirs_rtl` only once a collected non-code block resolves to RTL.
fn collect_paragraphs(
    edit: &TextEdit,
    start: usize,
    end: usize,
    paras: &mut Vec<(Range<usize>, Block, bool)>,
    dirs_rtl: &mut Vec<u8>,
) {
    let (bytes, soft) = (edit.text.as_bytes(), edit.soft_breaks.as_slice());
    let len = bytes.len();
    let forced = edit.forced_dir().map(|f| if f == Flow::Rtl { Direction::Rtl } else { Direction::Ltr });
    let (mut sb, mut line_start, mut line_idx) = (0usize, 0usize, 0usize);
    let (mut last_dir, mut first_strong_para, mut rtl) = (None, None, false);
    while line_start <= end {
        let line_end = find_byte(&bytes[line_start..], b'\n').map_or(len, |rel| line_start + rel);
        last_dir = forced.or_else(|| Direction::of(&edit.text[line_start..line_end])).or(last_dir);
        let p_end_with_nl = if line_end < len { line_end + 1 } else { line_end };
        if p_end_with_nl >= start {
            let (sub_start, sub_end) = (line_start.max(start), line_end.min(end));
            if sub_start <= sub_end
                && (sub_start < sub_end || start == end || (line_start >= start && line_end <= end))
            {
                let block = edit.blocks.get(line_idx);
                let soft_break = if line_start > start && !soft.is_empty() {
                    let key = line_idx as u32;
                    while sb < soft.len() && soft[sb] < key { sb += 1; }
                    soft.get(sb) == Some(&key)
                } else { false };
                let cur = paras.len();
                if first_strong_para.is_none() && last_dir.is_some() { first_strong_para = Some(cur); }
                if !rtl && block != Block::Code && last_dir == Some(Direction::Rtl) {
                    rtl = true;
                    let strong_from = first_strong_para.unwrap_or(cur);
                    dirs_rtl.reserve(cur + 1);
                    for (j, (_, blk, _)) in paras.iter().enumerate() {
                        dirs_rtl.push(if *blk == Block::Code || j >= strong_from { DIR_LTR } else { DIR_NONE });
                    }
                }
                if rtl {
                    dirs_rtl.push(match (block, last_dir) {
                        (Block::Code, _) | (_, Some(Direction::Ltr)) => DIR_LTR,
                        (_, Some(Direction::Rtl)) => DIR_RTL,
                        _ => DIR_NONE,
                    });
                }
                paras.push((sub_start..sub_end, block, soft_break));
            }
        }
        if line_end == len { break; }
        line_start = line_end + 1;
        line_idx += 1;
    }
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
    if start == end && edit.blocks.is_empty() { return String::new(); }
    with_html_serialize_scratch(|scratch| {
        let HtmlSerializeScratch { paras, dirs_rtl, open_lists, marks: mark_scratch } = scratch;
        paras.clear();
        dirs_rtl.clear();
        open_lists.clear();
        collect_paragraphs(edit, start, end, paras, dirs_rtl);
        if paras.is_empty() { return String::new(); }
        let mut out = String::with_capacity(end.saturating_sub(start));
        let marks = mark_scratch.reset(edit.marks(), end);
        let mut inline = InlineState { text: &edit.text, marks, export_image, scratch: mark_scratch };
        let mut idx = 0;
        while idx < paras.len() {
            let block = paras[idx].1;
            match block {
                Block::Code => {
                    out.push_str("<pre");
                    out.push_str(dir_attr(dirs_rtl, idx));
                    out.push_str("><code>");
                    let mut first = true;
                    while idx < paras.len() && paras[idx].1 == Block::Code {
                        if !first { out.push('\n'); }
                        first = false;
                        escape_html(&edit.text[paras[idx].0.clone()], &mut out);
                        idx += 1;
                    }
                    out.push_str("</code></pre>");
                }
                Block::Bullet(_) | Block::Numbered(_) => {
                    open_lists.clear();
                    while idx < paras.len() && paras[idx].1.is_list() {
                        let blk = paras[idx].1;
                        let (kind, level) = match blk {
                            Block::Bullet(l) => (ListKind::Bullet, l as usize),
                            Block::Numbered(l) => (ListKind::Numbered, l as usize),
                            _ => unreachable!(),
                        };
                        let target_depth = level + 1;
                        while open_lists.len() > target_depth && let Some(k) = open_lists.pop() { close_list(k, &mut out); }
                        if open_lists.len() == target_depth && open_lists.last() != Some(&kind) && let Some(k) = open_lists.pop() { close_list(k, &mut out); }
                        while open_lists.len() < target_depth {
                            let k = if open_lists.len() + 1 == target_depth { kind } else { *open_lists.last().unwrap_or(&kind) };
                            out.push_str(if k == ListKind::Bullet { "<ul" } else { "<ol" });
                            out.push_str(dir_attr(dirs_rtl, idx));
                            out.push('>');
                            open_lists.push(k);
                        }
                        emit_block(paras, dirs_rtl, &mut idx, "li", blk, &mut inline, &mut out);
                    }
                    while let Some(k) = open_lists.pop() { close_list(k, &mut out); }
                }
                Block::Quote => emit_block(paras, dirs_rtl, &mut idx, "blockquote", Block::Quote, &mut inline, &mut out),
                Block::Heading(l) => {
                    let tag = match l.clamp(1, crate::MAX_HEADING_LEVEL) {
                        1 => "h1",
                        2 => "h2",
                        3 => "h3",
                        4 => "h4",
                        5 => "h5",
                        _ => "h6",
                    };
                    emit_block(paras, dirs_rtl, &mut idx, tag, block, &mut inline, &mut out);
                }
                Block::Rule => {
                    out.push_str("<hr>");
                    idx += 1;
                }
                Block::Paragraph => emit_block(paras, dirs_rtl, &mut idx, "p", Block::Paragraph, &mut inline, &mut out),
            }
        }
        out
    })
}

/// Serializes inline marks within `range` (a single line/paragraph slice) to HTML. A pill
/// wholly inside `range` is exported via `export_image` when provided and safe (wrapped in any
/// non-pill marks covering the entire pill range), or else as one `<span data-pill>` around its
/// label's own marks so marks crossing its edges never split it; a pill cut by `range` is plain text.
fn serialize_inline(inline: &mut InlineState<'_, '_, '_>, range: Range<usize>, out: &mut String) {
    let (text, marks, export_image, scratch) = (inline.text, inline.marks, &mut inline.export_image, &mut *inline.scratch);
    scratch.advance_to(marks, range.start, range.end);
    if !scratch.active_pills.iter().any(|&i| range.start <= marks[i].start && marks[i].end <= range.end) {
        serialize_marks(text, marks, range, &scratch.active_marks, &mut scratch.span, out);
        return;
    }
    scratch.sub.reset();
    let mut at = range.start;
    for &pill_idx in &scratch.active_pills {
        let m = &marks[pill_idx];
        if m.start < range.start || m.end > range.end { continue; }
        let Some(id) = m.mark.pill_id() else { continue };
        if at < m.start {
            let cands = scratch.sub.window(marks, &scratch.active_marks, at, m.start);
            serialize_marks(text, marks, at..m.start, cands, &mut scratch.span, out);
        }
        let exported = export_image
            .as_deref_mut()
            .and_then(|cb| cb(id, &text[m.range()]))
            .filter(|img| is_safe_img_src(img.src()));
        if let Some(img) = exported {
            let mut outer = [None; MARK_TAG_COUNT];
            scratch.span.overflow.clear();
            for &mark_idx in scratch.sub.window(marks, &scratch.active_marks, m.start, m.end) {
                let om = &marks[mark_idx];
                if om.start <= m.start && m.end <= om.end && let Some(tag) = mark_tag(&om.mark) {
                    insert_mark_tag(&mut outer, &mut scratch.span.overflow, mark_idx, tag);
                }
            }
            open_mark_tags(marks, &outer, &scratch.span.overflow, out);
            out.push_str("<img src=\"");
            escape_html_attr(img.src(), out);
            out.push('"');
            if let Some(alt) = img.alt_text() {
                out.push_str(" alt=\"");
                escape_html_attr(alt, out);
                out.push('"');
            }
            out.push('>');
            close_mark_tags(marks, &outer, &scratch.span.overflow, out);
        } else {
            out.push_str("<span data-pill=\"");
            escape_html_attr(id, out);
            out.push_str("\">");
            if m.start < m.end {
                let cands = scratch.sub.window(marks, &scratch.active_marks, m.start, m.end);
                serialize_marks(text, marks, m.range(), cands, &mut scratch.span, out);
            }
            out.push_str("</span>");
        }
        at = m.end;
    }
    if at < range.end {
        let cands = scratch.sub.window(marks, &scratch.active_marks, at, range.end);
        serialize_marks(text, marks, at..range.end, cands, &mut scratch.span, out);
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
        Mark::Link(url) if is_safe_href(url) => (0, "a", Some((" href=\"", url.as_str()))),
        Mark::Link(_) => return None,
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
    overflow: &mut Vec<(u8, usize)>,
    mark_idx: usize,
    tag: MarkTag<'a>,
) {
    let slot = &mut slots[tag.order as usize];
    if slot.is_none() { *slot = Some(tag); } else { overflow.push((tag.order, mark_idx)); }
}

fn open_mark_tags(marks: &[MarkRange], slots: &[Option<MarkTag<'_>>; MARK_TAG_COUNT], overflow: &[(u8, usize)], out: &mut String) {
    for (order, slot) in slots.iter().enumerate() {
        let Some(t) = slot else { continue };
        open_mark_tag(t, out);
        for &(extra_order, mark_idx) in overflow {
            if usize::from(extra_order) == order && let Some(extra) = mark_tag(&marks[mark_idx].mark) {
                open_mark_tag(&extra, out);
            }
        }
    }
}

fn close_mark_tags(marks: &[MarkRange], slots: &[Option<MarkTag<'_>>; MARK_TAG_COUNT], overflow: &[(u8, usize)], out: &mut String) {
    for (order, slot) in slots.iter().enumerate().rev() {
        let Some(t) = slot else { continue };
        for &(extra_order, mark_idx) in overflow.iter().rev() {
            if usize::from(extra_order) == order && let Some(extra) = mark_tag(&marks[mark_idx].mark) {
                close_mark_tag(&extra, out);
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
fn serialize_marks(
    text: &str,
    marks: &[MarkRange],
    range: Range<usize>,
    candidates: &[usize],
    span: &mut SpanScratch,
    out: &mut String,
) {
    if range.is_empty() { return; }
    span.bounds.clear();
    for &i in candidates {
        let m = &marks[i];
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
    span.covering.clear();
    let mut next = 0;
    for w in span.bounds.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a >= b { continue; }
        span.covering.retain(|&i| marks[i].end > a);
        while next < candidates.len() && marks[candidates[next]].start <= a {
            let idx = candidates[next];
            if marks[idx].end > a { span.covering.push(idx); }
            next += 1;
        }
        let mut slots = [None; MARK_TAG_COUNT];
        span.overflow.clear();
        for &mark_idx in &span.covering {
            if let Some(tag) = mark_tag(&marks[mark_idx].mark) {
                insert_mark_tag(&mut slots, &mut span.overflow, mark_idx, tag);
            }
        }
        open_mark_tags(marks, &slots, &span.overflow, out);
        escape_html(&text[a..b], out);
        close_mark_tags(marks, &slots, &span.overflow, out);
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
        let mut scratch = MarkSweepScratch::default();
        let prefix = scratch.reset(&marks, 20);
        assert_eq!(prefix.len(), 3);
        scratch.advance_to(prefix, 0, 5);
        assert_eq!((scratch.cursor, scratch.active_marks.len()), (2, 2));
        scratch.advance_to(prefix, 10, 15);
        assert_eq!((scratch.cursor, scratch.active_marks.len()), (3, 2));
        assert_eq!(prefix[scratch.active_marks[0]].mark, Mark::Bold);
        assert_eq!(prefix[scratch.active_marks[1]].mark, Mark::Code);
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

    #[test]
    fn unsafe_link_schemes_are_dropped_on_export() {
        for bad in ["javascript:void(0)", "java\tscript:alert(1)", "vbscript:msgbox(1)", "data:text/html,x", "file:///etc/passwd", ""] {
            assert!(mark_tag(&Mark::Link(bad.to_owned())).is_none(), "mark_tag kept {bad:?}");
            let mut edit = TextEdit::from_parts(
                "click",
                vec![
                    MarkRange::new(0..5, Mark::Link(bad.to_owned())),
                    MarkRange::new(0..5, Mark::Bold),
                ],
                vec![],
            );
            assert_eq!(edit.to_html(), "<p><strong>click</strong></p>", "to_html kept {bad:?}");
            edit.set_selection(0, 5);
            assert_eq!(edit.selected_html(), "<p><strong>click</strong></p>", "selected_html kept {bad:?}");
            // Defense in depth: even if an unnormalized mark is stored directly, serialization omits `<a>`.
            edit.marks = crate::SharedSlice::from_vec(vec![MarkRange::new(0..5, Mark::Link(bad.to_owned()))]);
            assert_eq!(edit.to_html(), "<p>click</p>", "raw to_html kept {bad:?}");
        }
        for good in ["https://example.com", "http://example.com", "mailto:a@b.test", "tel:+123", "/rel", "#frag"] {
            let edit = TextEdit::from_parts("ok", vec![MarkRange::new(0..2, Mark::Link(good.to_owned()))], vec![]);
            assert_eq!(edit.to_html(), format!(r#"<p><a href="{good}">ok</a></p>"#));
        }
    }
}
#[cfg(test)] #[path = "serialize_fast_tests.rs"] mod serialize_fast_tests;
