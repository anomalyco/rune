//! Text truncation and multi-line clamping (`Elision`, `truncated`, `clamped`).

#[doc(hidden)] pub mod bounded;
#[doc(hidden)] pub mod fitting;

#[doc(hidden)] pub use bounded::{
    layout_clamped_columns_for_measure, layout_clamped_final, layout_clamped_for_measure,
};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use bounded::{clamp_probe_stats, reset_clamp_probe_stats};
#[doc(hidden)] pub use fitting::{clamped, truncated};
#[doc(hidden)] pub use fitting::is_blank_slice;

use super::*;

/// Where truncation cut a text: it draws `content[..head]`, the ellipsis (`ellipsis_len` UTF-8
/// bytes), then `content[tail..]`. Selections and links stay in content bytes and map through this
/// onto the drawn layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct Elision {
    #[doc(hidden)] pub head: usize,
    #[doc(hidden)] pub tail: usize,
    #[doc(hidden)] pub ellipsis_len: usize,
    /// Set when a custom `TextMeasurer` declined the primary ellipsis and fell back to `"..."`.
    #[doc(hidden)] pub ascii_ellipsis: bool,
}

impl Elision {
    #[doc(hidden)] pub const ELLIPSIS: &str = "…";
    #[doc(hidden)] pub const ASCII_ELLIPSIS: &str = "...";

    /// Creates an elision record for a cut inserting an ellipsis `ellipsis_len` UTF-8 bytes long.
    #[inline]
    #[doc(hidden)] pub const fn new(head: usize, tail: usize, ellipsis_len: usize) -> Self {
        Self { head, tail, ellipsis_len, ascii_ellipsis: false }
    }

    /// Marks whether this cut used the ASCII `"..."` ellipsis fallback.
    #[inline]
    #[doc(hidden)] pub const fn with_ascii_ellipsis(mut self, ascii_ellipsis: bool) -> Self {
        self.ascii_ellipsis = ascii_ellipsis;
        self
    }

    /// The drawn byte just past the ellipsis.
    #[inline]
    #[doc(hidden)] pub fn after(self) -> usize { self.head + self.ellipsis_len }

    /// The content byte at drawn byte `i`. Past the ellipsis is the end of what it hides.
    #[doc(hidden)] pub fn content(self, i: usize) -> usize {
        if i <= self.head { i } else if i < self.after() { self.tail } else { self.tail.saturating_add(i - self.after()) }
    }

    /// The drawn byte at content byte `i`. A hidden byte lands before the ellipsis, or after it
    /// for a range's `end`, so a range reaching into the cut covers the ellipsis.
    #[doc(hidden)] pub fn drawn(self, i: usize, end: bool) -> usize {
        if i <= self.head { i } else if i < self.tail { if end { self.after() } else { self.head } } else { self.after() + (i - self.tail) }
    }

    /// Selected content bytes `a..b` as drawn bytes: a selection reaching into the cut
    /// highlights the ellipsis.
    #[doc(hidden)] pub fn range(self, a: usize, b: usize) -> (usize, usize) { (self.drawn(a, false), self.drawn(b, true)) }

    /// A span's or link's content bytes `a..b` as drawn bytes. A range wholly inside the cut
    /// comes back empty and one crossing an edge keeps its visible side. A link takes the
    /// ellipsis only when it shows on both sides of it. A span also takes it when it covers the
    /// first byte the cut hides and shows next to it, so "…" wears the style of the text it
    /// replaces, as AppKit's truncation draws it.
    #[doc(hidden)] pub fn mark(self, a: usize, b: usize, link: bool) -> (usize, usize) {
        let (h, t, after) = (self.head, self.tail, self.after());
        if b <= h { return (a, b) }
        if a >= t { return (after + a - t, after + b - t) }
        let (before, beyond) = (a < h, b > t);
        let ellipsis = if link { before && beyond } else { a <= h && (before || beyond) };
        let start = if before { a } else if ellipsis { h } else { after };
        let end = if beyond { after + b - t } else if ellipsis { after } else { h };
        if start < end { (start, end) } else { (start, start) }
    }

    /// The drawn string's length for content `len` bytes long.
    #[doc(hidden)] pub fn drawn_len(self, len: usize) -> usize { self.drawn(len, true) }

    /// Reconstructs the drawn string (`content[..head] + ellipsis + content[tail..]`) for `spec`.
    #[doc(hidden)] pub fn drawn_text(self, spec: &TextSpec, content: &str) -> String {
        let ellipsis = self.ellipsis_str(spec);
        let (head, tail, _, total) = self.drawn_anchors(content, ellipsis);
        let mut out = String::with_capacity(total);
        out.push_str(&content[..head]);
        out.push_str(ellipsis);
        out.push_str(&content[tail..]);
        out
    }

    /// The visible sub-ranges of display byte range `a..b` in drawn (elided) coordinates,
    /// omitting the ellipsis itself so spellcheck underlines and accessible spelling segments
    /// stay strictly on visible text and never cover hidden bytes.
    #[doc(hidden)] pub fn visible_parts(self, a: usize, b: usize) -> [Option<(usize, usize)>; 2] {
        let (h, t, after) = (self.head, self.tail, self.after());
        let (a0, b0) = (a.min(h), b.min(h));
        let head_part = (a0 < b0).then_some((a0, b0));
        let (a1, b1) = (a.max(t), b.max(t));
        let tail_part = (a1 < b1).then_some((after + (a1 - t), after + (b1 - t)));
        [head_part, tail_part]
    }

    /// Maps a drawn (elided) byte span `start..end` back to unelided content bytes.
    #[doc(hidden)] pub fn content_span(self, start: usize, end: usize) -> (usize, usize) {
        let after = self.after();
        let a = if start < self.head {
            start
        } else if start < after {
            self.head
        } else {
            self.tail.saturating_add(start - after)
        };
        let b = if end <= self.head {
            end
        } else if end <= after {
            self.tail
        } else {
            self.tail.saturating_add(end - after)
        };
        (a, b.max(a))
    }

    /// The ellipsis string inserted between `content[..head]` and `content[tail..]`.
    #[doc(hidden)] pub fn ellipsis_str(self, spec: &TextSpec) -> &str {
        if self.ellipsis_len == 0 {
            ""
        } else if self.ascii_ellipsis {
            Self::ASCII_ELLIPSIS
        } else {
            spec_ellipsis_str(spec)
        }
    }

    /// Normalized `(head, tail, after, total)` UTF-8 byte anchors for `content` + `ellipsis`.
    fn drawn_anchors(self, content: &str, ellipsis: &str) -> (usize, usize, usize, usize) {
        let head = content.floor_char_boundary(self.head.min(content.len()));
        let tail = content.ceil_char_boundary(self.tail.min(content.len())).max(head);
        let after = head + ellipsis.len();
        let total = after + (content.len() - tail);
        (head, tail, after, total)
    }

    /// Byte length of the virtual elided string for `content` + `ellipsis`, in O(1).
    #[doc(hidden)] pub fn drawn_total_len(self, content: &str, ellipsis: &str) -> usize {
        self.drawn_anchors(content, ellipsis).3
    }

    /// Clamps drawn (elided) byte index `i` down to a UTF-8 character boundary in O(1) without
    /// materializing the full elided string.
    #[doc(hidden)] pub fn drawn_floor_char_boundary(self, content: &str, ellipsis: &str, i: usize) -> usize {
        let (head, tail, after, total) = self.drawn_anchors(content, ellipsis);
        let i = i.min(total);
        if i <= head {
            content.floor_char_boundary(i)
        } else if i < after {
            head + ellipsis.floor_char_boundary(i - head)
        } else {
            after + (content.floor_char_boundary(tail + (i - after)) - tail)
        }
    }

    /// Returns the UTF-8 byte at drawn (elided) index `i`, in O(1) without allocating.
    #[doc(hidden)] pub fn drawn_byte_at(self, content: &str, ellipsis: &str, i: usize) -> Option<u8> {
        let (head, tail, after, total) = self.drawn_anchors(content, ellipsis);
        if i >= total {
            return None;
        }
        if i < head {
            content.as_bytes().get(i).copied()
        } else if i < after {
            ellipsis.as_bytes().get(i - head).copied()
        } else {
            content.as_bytes().get(tail + (i - after)).copied()
        }
    }

    /// Returns drawn (elided) byte slice `range` from `content` + `ellipsis`, borrowing when the
    /// slice stays inside one segment and allocating only when it crosses the ellipsis.
    #[doc(hidden)] pub fn drawn_slice<'a>(
        self,
        content: &'a str,
        ellipsis: &'a str,
        range: std::ops::Range<usize>,
    ) -> Option<std::borrow::Cow<'a, str>> {
        let (head, tail, after, total) = self.drawn_anchors(content, ellipsis);
        if range.start > range.end || range.end > total {
            return None;
        }
        if range.end <= head {
            return content.get(range).map(std::borrow::Cow::Borrowed);
        }
        if range.start >= head && range.end <= after {
            return ellipsis
                .get((range.start - head)..(range.end - head))
                .map(std::borrow::Cow::Borrowed);
        }
        if range.start >= after {
            let s = tail + (range.start - after);
            let e = tail + (range.end - after);
            return content.get(s..e).map(std::borrow::Cow::Borrowed);
        }
        let mut out = String::with_capacity(range.end - range.start);
        if range.start < head {
            out.push_str(content.get(range.start..head)?);
        }
        let es = range.start.max(head) - head;
        let ee = range.end.min(after) - head;
        if es < ee {
            out.push_str(ellipsis.get(es..ee)?);
        }
        if range.end > after {
            let ts = tail + range.start.saturating_sub(after);
            let te = tail + (range.end - after);
            out.push_str(content.get(ts..te)?);
        }
        Some(std::borrow::Cow::Owned(out))
    }

    /// `spans` moved onto the drawn string.
    #[doc(hidden)] pub fn spans(self, spans: &[crate::text::Span]) -> Vec<crate::text::Span> {
        let mut out = Vec::with_capacity(spans.len());
        self.spans_into(spans, &mut out);
        out
    }

    #[doc(hidden)] pub fn spans_into(self, spans: &[crate::text::Span], out: &mut Vec<crate::text::Span>) {
        out.clear();
        if spans.is_empty() {
            return;
        }
        out.extend(spans.iter().map(|sp| {
            let (start, end) = self.mark(sp.start as usize, sp.end as usize, false);
            crate::text::Span { start: start as u32, end: end as u32, ..sp.clone() }
        }));
    }

    /// `rings` moved onto the drawn string.
    #[doc(hidden)] pub fn rings(self, rings: &[(u32, u32, Color, f32)]) -> Vec<(u32, u32, Color, f32)> {
        rings.iter().filter_map(|&(a, b, c, w)| {
            let (start, end) = self.mark(a as usize, b as usize, false);
            (start < end).then_some((start as u32, end as u32, c, w))
        }).collect()
    }

    /// `strikes` moved onto the drawn string.
    #[doc(hidden)] pub fn strikes(self, strikes: &[(u32, u32, Option<Color>)]) -> Vec<(u32, u32, Option<Color>)> {
        strikes.iter().filter_map(|&(a, b, c)| {
            let (start, end) = self.mark(a as usize, b as usize, false);
            (start < end).then_some((start as u32, end as u32, c))
        }).collect()
    }

    /// `double_underlines` moved onto the drawn string.
    #[doc(hidden)] pub fn double_underlines(self, underlines: &[(u32, u32, Option<Color>)]) -> Vec<(u32, u32, Option<Color>)> {
        self.strikes(underlines)
    }

    /// `double_strikes` moved onto the drawn string.
    #[doc(hidden)] pub fn double_strikes(self, strikes: &[(u32, u32, Option<Color>)]) -> Vec<(u32, u32, Option<Color>)> {
        self.strikes(strikes)
    }

    /// `overlines` moved onto the drawn string.
    #[doc(hidden)] pub fn overlines(self, overlines: &[(u32, u32, Option<Color>)]) -> Vec<(u32, u32, Option<Color>)> {
        self.strikes(overlines)
    }

    /// Styled `text_decorations` moved onto the drawn string.
    #[doc(hidden)] pub fn text_decorations(
        self,
        decos: &[crate::text::TextDecoration],
    ) -> Vec<crate::text::TextDecoration> {
        decos.iter().filter_map(|&d| {
            let (start, end) = self.mark(d.start as usize, d.end as usize, false);
            (start < end).then_some(d.with_range(start..end))
        }).collect()
    }

    /// `span_boxes` moved onto the drawn string.
    #[doc(hidden)] pub fn span_boxes(self, boxes: &[crate::text::SpanBoxRun]) -> Vec<crate::text::SpanBoxRun> {
        let mut out = Vec::with_capacity(boxes.len());
        self.span_boxes_into(boxes, &mut out);
        out
    }

    #[doc(hidden)] pub fn span_boxes_into(self, boxes: &[crate::text::SpanBoxRun], out: &mut Vec<crate::text::SpanBoxRun>) {
        out.clear();
        if boxes.is_empty() { return; }
        out.extend(boxes.iter().filter_map(|&b| {
            let (start, end) = self.mark(b.start as usize, b.end as usize, false);
            (start < end).then_some(crate::text::SpanBoxRun { start: start as u32, end: end as u32, style: b.style })
        }));
    }

    /// `no_wrap_ranges` moved onto the drawn string.
    #[doc(hidden)] pub fn no_wrap_ranges_into(self, ranges: &[(u32, u32)], out: &mut Vec<(u32, u32)>) {
        out.clear();
        if ranges.is_empty() { return; }
        out.extend(ranges.iter().filter_map(|&(a, b)| {
            let (start, end) = self.mark(a as usize, b as usize, false);
            (start < end).then_some((start as u32, end as u32))
        }));
    }

    /// `span_styles` moved onto the drawn string.
    #[doc(hidden)] pub fn span_styles_into(self, styles: &[crate::text::SpanStyle], out: &mut Vec<crate::text::SpanStyle>) {
        out.clear();
        if styles.is_empty() { return; }
        out.extend(styles.iter().filter_map(|s| {
            let (start, end) = self.mark(s.start() as usize, s.end() as usize, false);
            (start < end).then(|| s.with_range(start as u32, end as u32))
        }));
    }

    /// Drawn byte range of a pill covering `start..end` when it lies wholly before or after the
    /// cut; `None` when it falls inside or straddles the cut.
    #[doc(hidden)] pub fn pill_range(self, start: usize, end: usize) -> Option<(usize, usize)> {
        if start >= end {
            None
        } else if end <= self.head {
            Some((start, end))
        } else if start >= self.tail {
            Some((self.after() + start - self.tail, self.after() + end - self.tail))
        } else {
            None
        }
    }

    /// `pills` kept and remapped onto the drawn string, dropping pills inside or crossing the cut.
    #[doc(hidden)] pub fn pills(self, pills: &[crate::text::PillChip]) -> Vec<crate::text::PillChip> {
        let mut out = Vec::with_capacity(pills.len());
        self.pills_into(pills, &mut out);
        out
    }

    #[doc(hidden)] pub fn pills_into(self, pills: &[crate::text::PillChip], out: &mut Vec<crate::text::PillChip>) {
        out.clear();
        for p in pills {
            if let Some((start, end)) = self.pill_range(p.start as usize, p.end as usize) {
                out.push(crate::text::PillChip { start: start as u32, end: end as u32, ..p.clone() });
            }
        }
    }

    /// `inline_boxes` kept and remapped onto the drawn string, dropping boxes inside the cut.
    #[doc(hidden)] pub fn inline_boxes(self, boxes: &[crate::text::InlineBoxRun], content_len: usize) -> Vec<crate::text::InlineBoxRun> {
        let mut out = Vec::with_capacity(boxes.len());
        self.inline_boxes_into(boxes, content_len, &mut out);
        out
    }

    #[doc(hidden)] pub fn inline_boxes_into(
        self,
        boxes: &[crate::text::InlineBoxRun],
        content_len: usize,
        out: &mut Vec<crate::text::InlineBoxRun>,
    ) {
        out.clear();
        if boxes.is_empty() {
            return;
        }
        for &b in boxes {
            let at = b.at as usize;
            let mapped = if at < self.head {
                Some(at)
            } else if at > self.tail {
                Some(self.after() + (at - self.tail))
            } else if at == self.tail && self.tail < content_len {
                Some(self.after())
            } else if self.head == self.tail && at == content_len {
                Some(at)
            } else {
                None
            };
            if let Some(m) = mapped {
                out.push(crate::text::InlineBoxRun { at: m as u32, ..b });
            }
        }
    }

    /// Maps a collapsed caret byte offset onto the drawn (elided) string, returning `None` when
    /// the caret lies inside the hidden elided cut.
    #[doc(hidden)] pub fn caret_byte(self, at: usize, content_len: usize) -> Option<usize> {
        if self.head == self.tail {
            return Some(at.min(content_len));
        }
        if self.head > 0 && at <= self.head {
            Some(at)
        } else if self.tail < content_len && at >= self.tail {
            Some(self.after() + (at - self.tail))
        } else {
            None
        }
    }

    /// `highlights` moved onto the drawn string.
    #[doc(hidden)] pub fn highlights(self, highlights: &[crate::text::TextHighlight]) -> Vec<crate::text::TextHighlight> {
        highlights.iter().filter_map(|h| {
            let (start, end) = self.mark(h.start as usize, h.end as usize, false);
            (start < end).then(|| crate::text::TextHighlight { start: start as u32, end: end as u32, ..h.clone() })
        }).collect()
    }

    /// `line_fills` moved onto the drawn string.
    #[doc(hidden)] pub fn line_fills(self, fills: &[crate::el::LineFill]) -> Vec<crate::el::LineFill> {
        fills.iter().filter_map(|&f| {
            let (start, end) = self.mark(f.start as usize, f.end as usize, false);
            (start < end).then_some(crate::el::LineFill { start: start as u32, end: end as u32, ..f })
        }).collect()
    }
}

/// Primary ellipsis string configured on `spec` before any custom-measurer ASCII fallback.
#[inline]
#[doc(hidden)] pub fn spec_ellipsis_str(spec: &TextSpec) -> &str {
    if let Some(ex) = spec.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.extra.get()) {
        if let Some(s) = ex.ellipsis.as_deref() {
            return s;
        }
        if ex.ellipsis_el.is_some() && spec.elide() == crate::el::Elide::End {
            return "";
        }
    }
    if let Some(mt) = spec_middle_truncate(spec) {
        return mt.ellipsis_str();
    }
    if spec.elide() == crate::el::Elide::Middle
        && let Some(opts) = spec.cold.get().and_then(|c| c.middle_truncate_options.as_deref())
    {
        return opts.ellipsis_str();
    }
    Elision::ELLIPSIS
}

#[doc(hidden)] pub fn spec_middle_truncate(spec: &TextSpec) -> Option<&crate::text::MiddleTruncate> {
    (spec.elide() == crate::el::Elide::Middle)
        .then(|| spec.cold.get().and_then(|c| c.middle_truncate.as_ref()))
        .flatten()
}

#[doc(hidden)] pub fn spec_middle_options(spec: &TextSpec) -> Option<crate::text::MiddleTruncateOptions> {
    if spec.elide() != crate::el::Elide::Middle {
        return None;
    }
    let cold = spec.cold.get()?;
    if let Some(opts) = cold.middle_truncate_options.as_deref() {
        Some(opts.clone())
    } else {
        cold.middle_truncate.as_ref().cloned().map(crate::text::MiddleTruncateOptions::from_truncate)
    }
}

#[doc(hidden)] pub fn spec_elide_keys(spec: &TextSpec, content: &str, scale: f32, mode: u8, param: usize, max_w: f32, align: crate::text::Alignment) -> Option<(u64, u64)> {
    if spec.redacted || spec.cold.live.is_some() {
        return None;
    }
    let shape = spec.shape_key_for(content, scale).unwrap_or_else(|| spec.fresh_shape_key_for(content, scale));
    let blocks = spec.cold.blocks.iter().any(|&b| b != crate::edit::Block::Paragraph).then_some(spec.cold.blocks.as_slice());
    let mut key = crate::text::elide_key(shape, mode, param, max_w, align, blocks);
    if spec.cold.text_indent != 0.0 {
        key ^= u64::from(spec.cold.text_indent.to_bits()).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    let (htag, hbits) = spec.cold.hanging_indent.hash_bits();
    if htag != 0 {
        key ^= (u64::from(hbits) | (u64::from(htag) << 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    key = crate::text::mix_line_layouts(key, &spec.cold.line_layouts);
    let cb = spec.cold.code_block_style.layout();
    if !cb.is_default() && blocks.is_some_and(|b| b.contains(&crate::edit::Block::Code)) {
        let mut h = rune_core::fx::FxHasher::default();
        std::hash::Hash::hash(&(key, cb.pad_x.map(f32::to_bits), cb.pad_y.map(f32::to_bits), cb.margin_y.to_bits(), cb.line_numbers), &mut h);
        key = std::hash::Hasher::finish(&h);
    }
    if let Some(mt) = spec_middle_options(spec) {
        let mut h = rune_core::fx::FxHasher::default();
        std::hash::Hash::hash(&(key, 0x6d69_645f_7472_756eu64, mt), &mut h);
        key = std::hash::Hasher::finish(&h);
    }
    if let Some(ex) = spec.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.extra.get()) {
        if let Some(ell) = ex.ellipsis.as_deref() {
            let mut h = rune_core::fx::FxHasher::default();
            std::hash::Hash::hash(&(key, 0x656c_6c69_7073_6973u64, ell), &mut h);
            key = std::hash::Hasher::finish(&h);
        } else if ex.ellipsis_el.is_some() && spec.elide() == crate::el::Elide::End {
            key ^= 0x656c_6c5f_656c_0001u64;
        }
    }
    Some((shape, key))
}

/// Reusable scratch buffers for laying out candidate elided strings during binary search.
struct CutScratch {
    #[doc(hidden)] pub text: String,
    spans: Vec<crate::text::Span>,
    pills: Vec<crate::text::PillChip>,
    span_boxes: Vec<crate::text::SpanBoxRun>,
    inline_boxes: Vec<crate::text::InlineBoxRun>,
    #[doc(hidden)] pub no_wrap_ranges: Vec<(u32, u32)>,
    span_styles: Vec<crate::text::SpanStyle>,
}

impl CutScratch {
    #[doc(hidden)] pub fn new(spec: &TextSpec, cap_hint: usize, ellipsis_len: usize) -> Self {
        Self {
            text: if spec.redacted { String::new() } else { String::with_capacity(cap_hint.min(4096) + ellipsis_len) },
            spans: Vec::new(),
            pills: Vec::new(),
            span_boxes: Vec::new(),
            inline_boxes: Vec::new(),
            no_wrap_ranges: Vec::new(),
            span_styles: Vec::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn layout(
        &mut self,
        text: &mut TextSystem,
        spec: &TextSpec,
        input: &crate::text::TextInput<'_>,
        e: Elision,
        ellipsis: &str,
        scale: f32,
        max_w: Option<f32>,
        align: crate::text::Alignment,
    ) -> Rc<BrokenParagraph> {
        let content = input.content;
        bounded::record_clamp_layout_bytes(e.head + ellipsis.len() + (content.len() - e.tail));
        e.spans_into(&spec.spans, &mut self.spans);
        if spec.redacted || input.redacted {
            let s = rune_core::zeroize::Zeroizing::new([&content[..e.head], ellipsis, &content[e.tail..]].concat());
            return text.layout_cut(input, &s, &self.spans, scale, max_w, align, false);
        }
        e.pills_into(&spec.cold.pills, &mut self.pills);
        e.span_boxes_into(&spec.cold.span_boxes, &mut self.span_boxes);
        e.inline_boxes_into(&spec.cold.inline_boxes, content.len(), &mut self.inline_boxes);
        e.no_wrap_ranges_into(&spec.cold.no_wrap_ranges, &mut self.no_wrap_ranges);
        e.span_styles_into(&spec.cold.span_styles, &mut self.span_styles);
        self.text.clear();
        self.text.push_str(&content[..e.head]);
        self.text.push_str(ellipsis);
        self.text.push_str(&content[e.tail..]);
        if spec.cold.live.is_some() {
            text.layout_cut_live_rich(input, &self.text, &self.spans, &self.pills, &self.span_boxes, &self.inline_boxes, &self.no_wrap_ranges, &self.span_styles, scale, max_w, align)
        } else {
            text.layout_cut_probe_rich(input, &self.text, &self.spans, &self.pills, &self.span_boxes, &self.inline_boxes, &self.no_wrap_ranges, &self.span_styles, scale, max_w, align)
        }
    }
}

/// Grapheme boundaries in `content[start..end]`, omitting interior offsets of any pill so
/// truncation and clamping keep or drop every pill (including replaced inline images) whole.
#[doc(hidden)] pub fn cut_bounds(content: &str, start: usize, end: usize, pills: &[crate::text::PillChip]) -> Vec<usize> {
    bounded::record_cut_bounds_bytes(end - start);
    let slice = &content[start..end];
    if slice.is_ascii() {
        let bytes = slice.as_bytes();
        let mut out = Vec::with_capacity(bytes.len() + 1);
        let mut prev = 0u8;
        if pills.is_empty() {
            for (i, &byte) in bytes.iter().enumerate() {
                let skip = prev == b'\r' && byte == b'\n';
                prev = byte;
                if !skip {
                    out.push(start + i);
                }
            }
            out.push(end);
            return out;
        }
        let mut pi = pills.partition_point(|p| (p.end as usize) <= start);
        let mut push_checked = |b: usize| {
            while pi < pills.len() && (pills[pi].end as usize) <= b {
                pi += 1;
            }
            if !(pi < pills.len() && (pills[pi].start as usize) < b && b < (pills[pi].end as usize)) {
                out.push(b);
            }
        };
        for (i, &byte) in bytes.iter().enumerate() {
            let skip = prev == b'\r' && byte == b'\n';
            prev = byte;
            if !skip {
                push_checked(start + i);
            }
        }
        push_checked(end);
        return out;
    }
    let iter = rune_text::segmenter::grapheme_indices(slice).map(|(i, _)| start + i).chain([end]);
    let mut out = Vec::with_capacity(slice.len() / 2 + 1);
    if pills.is_empty() {
        out.extend(iter);
        return out;
    }
    let mut pi = pills.partition_point(|p| (p.end as usize) <= start);
    for b in iter {
        while pi < pills.len() && (pills[pi].end as usize) <= b {
            pi += 1;
        }
        if !(pi < pills.len() && (pills[pi].start as usize) < b && b < (pills[pi].end as usize)) {
            out.push(b);
        }
    }
    out
}

#[doc(hidden)] pub fn has_pill_overlap(pills: &[crate::text::PillChip], a: usize, b: usize) -> bool {
    let i = pills.partition_point(|p| (p.end as usize) <= a);
    i < pills.len() && (pills[i].start as usize) < b
}

/// The inline end of the last line `l` shows when clamped to `lines`, in device px
/// (accounting for first-line `text_indent`).
// `Take::next_back` walks backward from `l.len()`, turning `O(lines)` into `O(l.len() - lines)`.
#[allow(clippy::double_ended_iterator_last)]
#[doc(hidden)] pub fn last_line_width(l: &BrokenParagraph, lines: usize) -> f32 {
    l.lines().take(lines).last().map_or(0.0, |line| {
        let m = line.metrics();
        m.inline_min_coord + m.indent + m.advance - m.hanging_advance
    })
}

/// Returns `true` when `content` contains strictly fewer than `min_graphemes` extended grapheme
/// clusters, stopping after `min_graphemes` clusters so large strings stay bounded.
#[inline]
pub(super) fn has_fewer_graphemes(content: &str, min_graphemes: usize) -> bool {
    if min_graphemes == 0 {
        return false;
    }
    if content.is_ascii() && !content.as_bytes().contains(&b'\r') {
        return content.len() < min_graphemes;
    }
    rune_text::segmenter::grapheme_indices(content).take(min_graphemes).count() < min_graphemes
}

/// Resolves the trailing grapheme index in `bounds` for a middle-truncation pass, returning `None`
/// when falling back to even split (or when `tail_graphemes` is `0` / `>= n`).
#[inline]
pub(super) fn resolve_middle_tail_idx(
    mt: Option<&crate::text::MiddleTruncateOptions>,
    content: &str,
    bounds: &[usize],
) -> Option<usize> {
    let n = bounds.len() - 1;
    match mt.and_then(|m| m.base.tail_graphemes) {
        Some(g) if g > 0 && g < n => Some(n - g),
        Some(_) => None,
        None => mt.and_then(|m| m.last_segment_separator(content, bounds)),
    }
}

/// Returns `true` when the prefix `(head_g, head_b)` meets `mt`'s `min_head_graphemes` and
/// `min_head_width` guards (measuring in device px only when `min_head_width > 0.0`).
#[inline]
pub(super) fn head_meets_min_px(
    mt: &crate::text::MiddleTruncateOptions,
    head_g: usize,
    head_b: usize,
    scale: f32,
    measure_head: impl FnOnce(usize) -> f32,
) -> bool {
    if head_g < mt.min_head_graphemes {
        return false;
    }
    let min_px = mt.min_head_width_points() * scale.max(0.0);
    min_px <= 0.0 || (head_b > 0 && measure_head(head_b) >= min_px)
}

/// Like [`head_meets_min_px`] when only the prefix byte offset `head_b` into `content` is known.
#[inline]
pub(super) fn head_prefix_meets_min_px(
    mt: &crate::text::MiddleTruncateOptions,
    content: &str,
    head_b: usize,
    scale: f32,
    measure_head: impl FnOnce(usize) -> f32,
) -> bool {
    let prefix = content.get(..head_b).unwrap_or("");
    if has_fewer_graphemes(prefix, mt.min_head_graphemes) {
        return false;
    }
    let min_px = mt.min_head_width_points() * scale.max(0.0);
    min_px <= 0.0 || (head_b > 0 && measure_head(head_b) >= min_px)
}

/// Snaps `e.head` down to an earlier separator boundary when configured and enforces `mt`'s head
/// guards. Returns `Err(())` if `make` declines a candidate (custom measurer), `Ok(None)` if the
/// guard fails and the caller should fall back to end truncation, or `Ok(Some((layout, e)))`.
#[allow(clippy::too_many_arguments)]
pub(super) fn refine_middle_tail<C, L>(
    ctx: &mut C,
    mt: Option<&crate::text::MiddleTruncateOptions>,
    content: &str,
    bounds: &[usize],
    scale: f32,
    mut layout: L,
    mut e: Elision,
    mut make: impl FnMut(&mut C, Elision) -> Option<L>,
    fits: impl Fn(&L) -> bool,
    mut measure_head: impl FnMut(&mut C, usize) -> f32,
) -> Result<Option<(L, Elision)>, ()> {
    let Some(mt) = mt else {
        return Ok(Some((layout, e)));
    };
    let mut hg = bounds.binary_search(&e.head).unwrap_or(0);
    if let Some(sg) = mt.snap_head_separator(content, bounds, hg)
        && head_meets_min_px(mt, sg, bounds[sg], scale, |hb| measure_head(ctx, hb))
    {
        let se = Elision { head: bounds[sg], ..e };
        let Some(sl) = make(ctx, se) else {
            return Err(());
        };
        if fits(&sl) {
            (layout, e, hg) = (sl, se, sg);
        }
    }
    if head_meets_min_px(mt, hg, e.head, scale, |hb| measure_head(ctx, hb)) {
        Ok(Some((layout, e)))
    } else {
        Ok(None)
    }
}
