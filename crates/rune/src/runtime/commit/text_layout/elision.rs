//! Text truncation and multi-line clamping (`Elision`, `truncated`, `clamped`).

use super::*;

/// Where truncation cut a text: it draws `content[..head]`, the ellipsis (`ellipsis_len` UTF-8
/// bytes), then `content[tail..]`. Selections and links stay in content bytes and map through this
/// onto the drawn layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Elision {
    pub(crate) head: usize,
    pub(crate) tail: usize,
    pub(crate) ellipsis_len: usize,
}

impl Elision {
    pub(in crate::runtime) const ELLIPSIS: &str = "…";

    /// Creates an elision record for a cut inserting an ellipsis `ellipsis_len` UTF-8 bytes long.
    #[inline]
    pub(in crate::runtime) const fn new(head: usize, tail: usize, ellipsis_len: usize) -> Self {
        Self { head, tail, ellipsis_len }
    }

    /// The drawn byte just past the ellipsis.
    #[inline]
    pub(in crate::runtime) fn after(self) -> usize { self.head + self.ellipsis_len }

    /// The content byte at drawn byte `i`. Past the ellipsis is the end of what it hides.
    pub(crate) fn content(self, i: usize) -> usize {
        if i <= self.head { i } else if i < self.after() { self.tail } else { self.tail + (i - self.after()) }
    }

    /// The drawn byte at content byte `i`. A hidden byte lands before the ellipsis, or after it
    /// for a range's `end`, so a range reaching into the cut covers the ellipsis.
    pub(crate) fn drawn(self, i: usize, end: bool) -> usize {
        if i <= self.head { i } else if i < self.tail { if end { self.after() } else { self.head } } else { self.after() + (i - self.tail) }
    }

    /// Selected content bytes `a..b` as drawn bytes: a selection reaching into the cut
    /// highlights the ellipsis.
    pub(crate) fn range(self, a: usize, b: usize) -> (usize, usize) { (self.drawn(a, false), self.drawn(b, true)) }

    /// A span's or link's content bytes `a..b` as drawn bytes. A range wholly inside the cut
    /// comes back empty and one crossing an edge keeps its visible side. A link takes the
    /// ellipsis only when it shows on both sides of it. A span also takes it when it covers the
    /// first byte the cut hides and shows next to it, so "…" wears the style of the text it
    /// replaces, as AppKit's truncation draws it.
    pub(crate) fn mark(self, a: usize, b: usize, link: bool) -> (usize, usize) {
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
    pub(crate) fn drawn_len(self, len: usize) -> usize { self.drawn(len, true) }

    /// `spans` moved onto the drawn string.
    pub(in crate::runtime) fn spans(self, spans: &[crate::text::Span]) -> Vec<crate::text::Span> {
        let mut out = Vec::with_capacity(spans.len());
        self.spans_into(spans, &mut out);
        out
    }

    pub(in crate::runtime) fn spans_into(self, spans: &[crate::text::Span], out: &mut Vec<crate::text::Span>) {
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
    pub(in crate::runtime) fn rings(self, rings: &[(u32, u32, Color, f32)]) -> Vec<(u32, u32, Color, f32)> {
        rings.iter().filter_map(|&(a, b, c, w)| {
            let (start, end) = self.mark(a as usize, b as usize, false);
            (start < end).then_some((start as u32, end as u32, c, w))
        }).collect()
    }

    /// `strikes` moved onto the drawn string.
    pub(in crate::runtime) fn strikes(self, strikes: &[(u32, u32, Option<Color>)]) -> Vec<(u32, u32, Option<Color>)> {
        strikes.iter().filter_map(|&(a, b, c)| {
            let (start, end) = self.mark(a as usize, b as usize, false);
            (start < end).then_some((start as u32, end as u32, c))
        }).collect()
    }

    /// `double_underlines` moved onto the drawn string.
    pub(in crate::runtime) fn double_underlines(self, underlines: &[(u32, u32, Option<Color>)]) -> Vec<(u32, u32, Option<Color>)> {
        self.strikes(underlines)
    }

    /// `double_strikes` moved onto the drawn string.
    pub(in crate::runtime) fn double_strikes(self, strikes: &[(u32, u32, Option<Color>)]) -> Vec<(u32, u32, Option<Color>)> {
        self.strikes(strikes)
    }

    /// `overlines` moved onto the drawn string.
    pub(in crate::runtime) fn overlines(self, overlines: &[(u32, u32, Option<Color>)]) -> Vec<(u32, u32, Option<Color>)> {
        self.strikes(overlines)
    }

    /// Styled `text_decorations` moved onto the drawn string.
    pub(in crate::runtime) fn text_decorations(
        self,
        decos: &[crate::text::TextDecoration],
    ) -> Vec<crate::text::TextDecoration> {
        decos.iter().filter_map(|&d| {
            let (start, end) = self.mark(d.start as usize, d.end as usize, false);
            (start < end).then_some(d.with_range(start..end))
        }).collect()
    }

    /// `span_boxes` moved onto the drawn string.
    pub(in crate::runtime) fn span_boxes(self, boxes: &[crate::text::SpanBoxRun]) -> Vec<crate::text::SpanBoxRun> {
        let mut out = Vec::with_capacity(boxes.len());
        self.span_boxes_into(boxes, &mut out);
        out
    }

    pub(in crate::runtime) fn span_boxes_into(self, boxes: &[crate::text::SpanBoxRun], out: &mut Vec<crate::text::SpanBoxRun>) {
        out.clear();
        if boxes.is_empty() { return; }
        out.extend(boxes.iter().filter_map(|&b| {
            let (start, end) = self.mark(b.start as usize, b.end as usize, false);
            (start < end).then_some(crate::text::SpanBoxRun { start: start as u32, end: end as u32, style: b.style })
        }));
    }

    /// `no_wrap_ranges` moved onto the drawn string.
    pub(in crate::runtime) fn no_wrap_ranges_into(self, ranges: &[(u32, u32)], out: &mut Vec<(u32, u32)>) {
        out.clear();
        if ranges.is_empty() { return; }
        out.extend(ranges.iter().filter_map(|&(a, b)| {
            let (start, end) = self.mark(a as usize, b as usize, false);
            (start < end).then_some((start as u32, end as u32))
        }));
    }

    /// `span_styles` moved onto the drawn string.
    pub(in crate::runtime) fn span_styles_into(self, styles: &[crate::text::SpanStyle], out: &mut Vec<crate::text::SpanStyle>) {
        out.clear();
        if styles.is_empty() { return; }
        out.extend(styles.iter().filter_map(|s| {
            let (start, end) = self.mark(s.start() as usize, s.end() as usize, false);
            (start < end).then(|| s.with_range(start as u32, end as u32))
        }));
    }

    /// Drawn byte range of a pill covering `start..end` when it lies wholly before or after the
    /// cut; `None` when it falls inside or straddles the cut.
    pub(in crate::runtime) fn pill_range(self, start: usize, end: usize) -> Option<(usize, usize)> {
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
    pub(in crate::runtime) fn pills(self, pills: &[crate::text::PillChip]) -> Vec<crate::text::PillChip> {
        let mut out = Vec::with_capacity(pills.len());
        self.pills_into(pills, &mut out);
        out
    }

    pub(in crate::runtime) fn pills_into(self, pills: &[crate::text::PillChip], out: &mut Vec<crate::text::PillChip>) {
        out.clear();
        for p in pills {
            if let Some((start, end)) = self.pill_range(p.start as usize, p.end as usize) {
                out.push(crate::text::PillChip { start: start as u32, end: end as u32, ..p.clone() });
            }
        }
    }

    /// `inline_boxes` kept and remapped onto the drawn string, dropping boxes inside the cut.
    pub(in crate::runtime) fn inline_boxes(self, boxes: &[crate::text::InlineBoxRun], content_len: usize) -> Vec<crate::text::InlineBoxRun> {
        let mut out = Vec::with_capacity(boxes.len());
        self.inline_boxes_into(boxes, content_len, &mut out);
        out
    }

    pub(in crate::runtime) fn inline_boxes_into(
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

    /// `highlights` moved onto the drawn string.
    pub(in crate::runtime) fn highlights(self, highlights: &[crate::text::TextHighlight]) -> Vec<crate::text::TextHighlight> {
        highlights.iter().filter_map(|h| {
            let (start, end) = self.mark(h.start as usize, h.end as usize, false);
            (start < end).then(|| crate::text::TextHighlight { start: start as u32, end: end as u32, ..h.clone() })
        }).collect()
    }

    /// `line_fills` moved onto the drawn string.
    pub(in crate::runtime) fn line_fills(self, fills: &[crate::el::LineFill]) -> Vec<crate::el::LineFill> {
        fills.iter().filter_map(|&f| {
            let (start, end) = self.mark(f.start as usize, f.end as usize, false);
            (start < end).then_some(crate::el::LineFill { start: start as u32, end: end as u32, ..f })
        }).collect()
    }
}

fn spec_middle_options(spec: &TextSpec) -> Option<&crate::text::MiddleTruncate> {
    (spec.elide() == crate::el::Elide::Middle)
        .then(|| spec.cold.get().and_then(|c| c.middle_truncate.as_ref()))
        .flatten()
}

fn spec_elide_keys(spec: &TextSpec, content: &str, scale: f32, mode: u8, param: usize, max_w: f32, align: parley::Alignment) -> Option<(u64, u64)> {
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
        let mut h = rustc_hash::FxHasher::default();
        std::hash::Hash::hash(&(key, cb.pad_x.map(f32::to_bits), cb.pad_y.map(f32::to_bits), cb.margin_y.to_bits(), cb.line_numbers), &mut h);
        key = std::hash::Hasher::finish(&h);
    }
    if let Some(mt) = spec_middle_options(spec) {
        let mut h = rustc_hash::FxHasher::default();
        std::hash::Hash::hash(&(key, 0x6d69_645f_7472_756eu64, mt.tail_graphemes, mt.ellipsis_str()), &mut h);
        key = std::hash::Hasher::finish(&h);
    }
    Some((shape, key))
}

/// Reusable scratch buffers for laying out candidate elided strings during binary search.
struct CutScratch {
    text: String,
    spans: Vec<crate::text::Span>,
    pills: Vec<crate::text::PillChip>,
    span_boxes: Vec<crate::text::SpanBoxRun>,
    inline_boxes: Vec<crate::text::InlineBoxRun>,
    no_wrap_ranges: Vec<(u32, u32)>,
    span_styles: Vec<crate::text::SpanStyle>,
}

impl CutScratch {
    fn new(spec: &TextSpec, content_len: usize, ellipsis_len: usize) -> Self {
        Self {
            text: if spec.redacted { String::new() } else { String::with_capacity(content_len + ellipsis_len) },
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
        align: parley::Alignment,
    ) -> Rc<Layout<Ink>> {
        let content = input.content;
        e.spans_into(&spec.spans, &mut self.spans);
        if spec.redacted {
            let s = zeroize::Zeroizing::new([&content[..e.head], ellipsis, &content[e.tail..]].concat());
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
            text.layout_cut_rich(input, &self.text, &self.spans, &self.pills, &self.span_boxes, &self.inline_boxes, &self.no_wrap_ranges, &self.span_styles, scale, max_w, align, true)
        }
    }
}

/// Grapheme boundaries in `content[start..end]`, omitting interior offsets of any pill so
/// truncation and clamping keep or drop every pill (including replaced inline images) whole.
pub(super) fn cut_bounds(content: &str, start: usize, end: usize, pills: &[crate::text::PillChip]) -> Vec<usize> {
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
    use unicode_segmentation::UnicodeSegmentation;
    let iter = slice.grapheme_indices(true).map(|(i, _)| start + i).chain([end]);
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

pub(super) fn has_pill_overlap(pills: &[crate::text::PillChip], a: usize, b: usize) -> bool {
    let i = pills.partition_point(|p| (p.end as usize) <= a);
    i < pills.len() && (pills[i].start as usize) < b
}

#[inline]
fn is_blank_slice(s: &str) -> bool {
    if s.is_ascii() {
        s.bytes().all(|b| matches!(b, b' ' | b'\t'..=b'\r'))
    } else {
        s.chars().all(char::is_whitespace)
    }
}

fn pill_start_before(pills: &[crate::text::PillChip], at: usize) -> usize {
    let i = pills.partition_point(|p| (p.end as usize) <= at);
    if i < pills.len() && (pills[i].start as usize) < at { pills[i].start as usize } else { at }
}

fn pill_end_after(pills: &[crate::text::PillChip], at: usize, len: usize) -> usize {
    let i = pills.partition_point(|p| (p.end as usize) <= at);
    if i < pills.len() && (pills[i].start as usize) < at { (pills[i].end as usize).min(len) } else { at }
}

fn first_line_width(l: &Layout<Ink>) -> f32 {
    l.get(0).map_or(l.full_width(), |line| line.metrics().indent + line.metrics().advance)
}

#[allow(clippy::too_many_arguments)]
fn end_truncated<M>(
    text: &mut TextSystem,
    content: &str,
    bounds: &[usize],
    blank: &impl Fn(usize) -> bool,
    ellipsis_len: usize,
    max_w: f32,
    make: &mut M,
) -> Option<(Rc<Layout<Ink>>, Elision)>
where
    M: FnMut(&mut TextSystem, Elision) -> Rc<Layout<Ink>>,
{
    let n = bounds.len() - 1;
    if max_w > 0.0 && n <= 1 {
        return None;
    }
    let cut = |mut head: usize| {
        while head > 0 && blank(head - 1) { head -= 1; }
        Elision::new(bounds[head], content.len(), ellipsis_len)
    };
    let fits = |l: &Layout<Ink>| first_line_width(l) <= max_w + 0.5;
    let (lo, best) = search_elision(text, 0, n.saturating_sub(1), None, &cut, make, &fits);
    let pair = match best {
        Some((k, l, e)) if k == lo => (l, e),
        _ => {
            let e = if lo == 0 && max_w > 0.0 {
                Elision::new(bounds[1], content.len(), ellipsis_len)
            } else {
                cut(lo)
            };
            (make(text, e), e)
        }
    };
    Some(pair)
}

/// `spec`'s content cut to fit `max_w` device px with an ellipsis, keeping as many whole
/// graphemes as fit at the start, the end or both ends (half each, or a fixed trailing grapheme
/// count when configured via `El::truncate_middle_with`) as its `elide` says.
/// Whitespace graphemes beside the ellipsis are dropped whole (except the explicit tail preserved
/// by `MiddleTruncate::tail_graphemes`). For end truncation (including narrow-box fallback from a
/// fixed tail) in a non-zero box, the first grapheme is clipped rather than replaced by an
/// ellipsis (CSS Overflow 3 / Blink), returning `None` for a single-grapheme string so the caller
/// keeps and clips it as-is.
pub(in crate::runtime) fn truncated(text: &mut TextSystem, spec: &TextSpec, content: &str, scale: f32, max_w: f32) -> Option<(Rc<Layout<Ink>>, Elision)> {
    let mt = spec_middle_options(spec);
    let ellipsis = mt.map_or(Elision::ELLIPSIS, crate::text::MiddleTruncate::ellipsis_str);
    let ellipsis_len = ellipsis.len();
    let tail_graphemes = mt.and_then(|m| m.tail_graphemes);
    let keys = spec_elide_keys(spec, content, scale, 0, spec.elide() as usize, max_w, parley::Alignment::Start);
    if let Some((_, key)) = keys
        && let Some(hit) = text.get_elision(key)
    {
        return Some((hit.layout, Elision::new(hit.head, hit.tail, ellipsis_len)));
    }
    let pills = spec.cold.pills.as_slice();
    let bounds = cut_bounds(content, 0, content.len(), pills);
    let n = bounds.len() - 1;
    let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
    let mut scratch = CutScratch::new(spec, content.len(), ellipsis_len);
    let input = spec.as_text_input_for(content, scale, false);
    let mut make = |text: &mut TextSystem, e: Elision| scratch.layout(text, spec, &input, e, ellipsis, scale, None, parley::Alignment::Start);
    let (layout, e) = if spec.elide() == crate::el::Elide::End || tail_graphemes == Some(0) {
        end_truncated(text, content, &bounds, &blank, ellipsis_len, max_w, &mut make)?
    } else if let Some(tail_g) = tail_graphemes {
        if tail_g >= n {
            end_truncated(text, content, &bounds, &blank, ellipsis_len, max_w, &mut make)?
        } else {
            let tail_idx = n - tail_g;
            let tail_b = bounds[tail_idx];
            let e0 = Elision::new(0, tail_b, ellipsis_len);
            let l0 = make(text, e0);
            if first_line_width(&l0) > max_w + 0.5 {
                end_truncated(text, content, &bounds, &blank, ellipsis_len, max_w, &mut make)?
            } else {
                let cut = |mut head: usize| {
                    while head > 0 && blank(head - 1) { head -= 1; }
                    Elision::new(bounds[head], tail_b, ellipsis_len)
                };
                let fits = |l: &Layout<Ink>| first_line_width(l) <= max_w + 0.5;
                let (lo, best) = search_elision(text, 0, tail_idx - 1, Some((0, l0, e0)), &cut, &mut make, &fits);
                match best {
                    Some((k, l, e)) if k == lo => (l, e),
                    _ => {
                        let e = cut(lo);
                        (make(text, e), e)
                    }
                }
            }
        }
    } else {
        let cut = |k: usize| {
            let (mut head, tail) = match spec.elide() {
                crate::el::Elide::Middle => (k - k / 2, k / 2),
                crate::el::Elide::Head => (0, k),
                crate::el::Elide::End => unreachable!(),
            };
            let mut tail = n - tail;
            while head > 0 && blank(head - 1) { head -= 1; }
            while tail < n && blank(tail) { tail += 1; }
            Elision::new(bounds[head], bounds[tail], ellipsis_len)
        };
        let fits = |l: &Layout<Ink>| first_line_width(l) <= max_w + 0.5;
        let (lo, best) = search_elision(text, 0, n, None, &cut, &mut make, &fits);
        match best {
            Some((k, l, e)) if k == lo => (l, e),
            _ => {
                let e = cut(lo);
                (make(text, e), e)
            }
        }
    };
    if let Some((shape, key)) = keys {
        text.insert_elision(
            key,
            shape,
            e.drawn_len(content.len()),
            crate::text::CachedElision { layout: layout.clone(), head: e.head, tail: e.tail },
        );
    }
    Some((layout, e))
}

/// The inline end of the last line `l` shows when clamped to `lines`, in device px
/// (accounting for first-line `text_indent`).
// `Take::next_back` walks backward from `l.len()`, turning `O(lines)` into `O(l.len() - lines)`.
#[allow(clippy::double_ended_iterator_last)]
pub(in crate::runtime) fn last_line_width(l: &Layout<Ink>, lines: usize) -> f32 {
    l.lines().take(lines).last().map_or(0.0, |line| {
        let m = line.metrics();
        m.inline_min_coord + m.indent + m.advance - m.hanging_advance
    })
}

fn all_lines_fit(l: &Layout<Ink>, lines: usize, max_w: f32) -> bool {
    l.len() <= lines
        && l.lines().all(|line| {
            let m = line.metrics();
            let room = (m.inline_max_coord - m.inline_min_coord).min(max_w);
            m.indent + m.advance - m.hanging_advance <= room + 0.5
        })
}

type ElisionBest = (usize, Rc<Layout<Ink>>, Elision);

fn search_elision<C, M, F>(
    text: &mut TextSystem,
    mut lo: usize,
    mut hi: usize,
    mut best: Option<ElisionBest>,
    cut: &C,
    make: &mut M,
    fits: &F,
) -> (usize, Option<ElisionBest>)
where
    C: Fn(usize) -> Elision,
    M: FnMut(&mut TextSystem, Elision) -> Rc<Layout<Ink>>,
    F: Fn(&Layout<Ink>) -> bool,
{
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let e = cut(mid);
        let l = make(text, e);
        if fits(&l) {
            lo = mid;
            best = Some((mid, l, e));
        } else {
            hi = mid - 1;
        }
    }
    (lo, best)
}

#[allow(clippy::too_many_arguments)]
fn clamp_end<M>(
    text: &mut TextSystem,
    content: &str,
    pills: &[crate::text::PillChip],
    full: &Layout<Ink>,
    lines: usize,
    max_w: f32,
    ellipsis_len: usize,
    make: &mut M,
) -> Option<(Rc<Layout<Ink>>, Elision)>
where
    M: FnMut(&mut TextSystem, Elision) -> Rc<Layout<Ink>>,
{
    // The cut falls in the last shown line or the next, whose first word may fill the last.
    let start = pill_start_before(pills, full.lines().nth(lines.min(full.len()).max(1) - 1)?.text_range().start.min(content.len()));
    let end = pill_end_after(pills, full.lines().nth(lines).map_or(content.len(), |l| l.text_range().end.min(content.len())), content.len());
    let bounds = cut_bounds(content, start, end, pills);
    let floor = pills.iter().filter(|p| p.end as usize <= start).map(|p| p.end as usize).max().unwrap_or(0);
    let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
    let cut = |mut k: usize| {
        while k > 0 && blank(k - 1) { k -= 1; }
        let head = if k == 0 { floor + content[floor..start].trim_end().len() } else { bounds[k] };
        Elision::new(head, content.len(), ellipsis_len)
    };
    let fits = |l: &Layout<Ink>| l.len() <= lines && last_line_width(l, lines) <= max_w + 0.5;
    let (lo, best) = search_elision(text, 0, bounds.len() - 1, None, &cut, make, &fits);
    Some(match best {
        Some((k, l, e)) if k == lo => (l, e),
        _ => {
            let e = cut(lo);
            (make(text, e), e)
        }
    })
}

/// `spec`'s content wrapped at `max_w` device px and cut to at most `spec.max_lines` lines,
/// placing the ellipsis at the end, middle or start as `spec.elide()` asks, with as many whole
/// graphemes as fit within `max_w`, a word that wraps or overflows included. None when `full`
/// (the uncut layout) already fits. Whitespace and line breaks beside the ellipsis are dropped
/// (except an explicit tail preserved by `El::elide_middle_with`).
pub(in crate::runtime) fn clamped(text: &mut TextSystem, spec: &TextSpec, content: &str, scale: f32, max_w: f32, full: &Layout<Ink>) -> Option<(Rc<Layout<Ink>>, Elision)> {
    let lines = spec.max_lines as usize;
    let mt = spec_middle_options(spec);
    let ellipsis = mt.map_or(Elision::ELLIPSIS, crate::text::MiddleTruncate::ellipsis_str);
    let ellipsis_len = ellipsis.len();
    let tail_graphemes = mt.and_then(|m| m.tail_graphemes);
    let end_mode = spec.elide() == crate::el::Elide::End || tail_graphemes == Some(0);
    if lines == 0
        || if end_mode {
            full.len() <= lines && last_line_width(full, lines) <= max_w + 0.5
        } else {
            all_lines_fit(full, lines, max_w)
        }
    {
        return None;
    }
    let align = line_alignment(spec);
    let keys = spec_elide_keys(spec, content, scale, 1 + spec.elide() as u8, lines, max_w, align);
    if let Some((_, key)) = keys
        && let Some(hit) = text.get_elision(key)
    {
        return Some((hit.layout, Elision::new(hit.head, hit.tail, ellipsis_len)));
    }
    let pills = spec.cold.pills.as_slice();
    let mut scratch = CutScratch::new(spec, content.len(), ellipsis_len);
    let input = spec.as_text_input_for(content, scale, false);
    let mut make = |text: &mut TextSystem, e: Elision| scratch.layout(text, spec, &input, e, ellipsis, scale, Some(max_w), align);
    let (layout, e) = if end_mode {
        clamp_end(text, content, pills, full, lines, max_w, ellipsis_len, &mut make)?
    } else if let Some(tail_g) = tail_graphemes {
        let bounds = cut_bounds(content, 0, content.len(), pills);
        let n = bounds.len() - 1;
        if tail_g >= n {
            clamp_end(text, content, pills, full, lines, max_w, ellipsis_len, &mut make)?
        } else {
            let tail_idx = n - tail_g;
            let tail_b = bounds[tail_idx];
            let e0 = Elision::new(0, tail_b, ellipsis_len);
            let l0 = make(text, e0);
            let fits = |l: &Layout<Ink>| all_lines_fit(l, lines, max_w);
            if !fits(&l0) {
                clamp_end(text, content, pills, full, lines, max_w, ellipsis_len, &mut make)?
            } else {
                let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
                let cut = |mut head: usize| {
                    while head > 0 && blank(head - 1) { head -= 1; }
                    Elision::new(bounds[head], tail_b, ellipsis_len)
                };
                let hi_max = tail_idx - 1;
                let (mut lo, mut best) = search_elision(text, 0, hi_max, Some((0, l0, e0)), &cut, &mut make, &fits);
                if lines > 1
                    && best.as_ref().is_none_or(|(_, l, _)| l.len() < lines)
                    && let Some(ws) = (1..tail_idx).find(|&g| blank(g) && !blank(g - 1))
                {
                    let k_h = ws + 2;
                    if k_h > lo && k_h <= hi_max {
                        let e = cut(k_h);
                        let l = make(text, e);
                        if fits(&l) {
                            (lo, best) = search_elision(text, k_h, hi_max, Some((k_h, l, e)), &cut, &mut make, &fits);
                        }
                    }
                }
                match best {
                    Some((k, l, e)) if k == lo => (l, e),
                    _ => {
                        let e = cut(lo);
                        (make(text, e), e)
                    }
                }
            }
        }
    } else {
        let bounds = cut_bounds(content, 0, content.len(), pills);
        let n = bounds.len() - 1;
        let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
        let cut = |k: usize| {
            let (mut head, tail_keep) = match spec.elide() {
                crate::el::Elide::Middle => (k - k / 2, k / 2),
                crate::el::Elide::Head => (0, k),
                crate::el::Elide::End => unreachable!(),
            };
            let mut tail = n - tail_keep;
            while head > 0 && blank(head - 1) { head -= 1; }
            while tail < n && blank(tail) { tail += 1; }
            Elision::new(bounds[head], bounds[tail], ellipsis_len)
        };
        let fits = |l: &Layout<Ink>| all_lines_fit(l, lines, max_w);
        let hi_max = n.saturating_sub(1);
        let (mut lo, mut best) = search_elision(text, 0, hi_max, None, &cut, &mut make, &fits);
        // Joining head + ellipsis + tail before reaching a whitespace break can form one
        // unbreakable chunk that overflows `max_w` even though a slightly larger `k` past that
        // break wraps cleanly across `lines` lines. Probe just past the first/last whitespace
        // when stuck below `lines` lines.
        if lines > 1 && best.as_ref().is_none_or(|(_, l, _)| l.len() < lines) {
            let mut probes = [0usize; 2];
            let mut probe_len = 0usize;
            if spec.elide() == crate::el::Elide::Middle
                && let Some(ws) = (1..n).find(|&g| blank(g) && !blank(g - 1))
            {
                let k_h = (ws + 2).saturating_mul(2).saturating_sub(1);
                if k_h > lo && k_h <= hi_max {
                    probes[probe_len] = k_h;
                    probe_len += 1;
                }
            }
            if let Some(ws) = (0..n.saturating_sub(1)).rev().find(|&g| blank(g) && !blank(g + 1)) {
                let tail_need = (n - ws) + 1;
                let k_t = if spec.elide() == crate::el::Elide::Middle { tail_need.saturating_mul(2) } else { tail_need };
                if k_t > lo && k_t <= hi_max {
                    probes[probe_len] = k_t;
                    probe_len += 1;
                }
            }
            for &k_c in &probes[..probe_len] {
                if k_c <= lo { continue; }
                let e = cut(k_c);
                let l = make(text, e);
                if fits(&l) {
                    (lo, best) = search_elision(text, k_c, hi_max, Some((k_c, l, e)), &cut, &mut make, &fits);
                }
            }
        }
        match best {
            Some((k, l, e)) if k == lo => (l, e),
            _ => {
                let e = cut(lo);
                (make(text, e), e)
            }
        }
    };
    if let Some((shape, key)) = keys {
        text.insert_elision(
            key,
            shape,
            e.drawn_len(content.len()),
            crate::text::CachedElision { layout: layout.clone(), head: e.head, tail: e.tail },
        );
    }
    Some((layout, e))
}
