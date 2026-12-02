use super::*;

pub(in crate::runtime) trait CeilTo {
    fn ceil_to(self, scale: f32) -> f32;
}

impl CeilTo for f32 {
    /// Rounds up to whole device pixels.
    fn ceil_to(self, scale: f32) -> f32 {
        (self * scale - 1e-3).ceil() / scale
    }
}

pub(crate) use crate::text::text_width;

/// Device px a text may run past the width it wraps at and still fit: [`text_width`] can round
/// a box up to 1e-3 px under its text, and points to device px and back loses a little more, so
/// a text laid out again in its own shrink-to-fit box would otherwise wrap its last word. Blink
/// compares both in the same `LayoutUnit`s, where they're equal.
pub(crate) const FIT_SLACK: f32 = 1.0 / 256.0;

/// How far a single-line field's text shifts left (device px) so its caret stays inside
/// `visible` device px. Unfocused fields rest at their start, like a native text field.
pub(in crate::runtime) fn single_line_scroll(scrolls: &mut HashMap<String, f32>, path: &str, inp: &crate::el::InputSpec, content: &str, layout: &Layout<Ink>, s: f32, visible: f32) -> f32 {
    if !inp.edit.focused {
        scrolls.remove(path);
        return 0.0;
    }
    let scroll = single_line_offset(scrolls.get(path).copied().unwrap_or(0.0), inp, content, layout, s, visible);
    match scrolls.get_mut(path) {
        Some(v) => *v = scroll / s,
        None => {
            scrolls.insert(path.to_owned(), scroll / s);
        }
    }
    scroll
}

/// [`single_line_scroll`] for a focused field, from its previous shift `prev` in points.
pub(in crate::runtime) fn single_line_offset(prev: f32, inp: &crate::el::InputSpec, content: &str, layout: &Layout<Ink>, s: f32, visible: f32) -> f32 {
    let caret_w = (1.5 * s).round();
    let caret = Cursor::from_byte_index(layout, caret_index(&inp.edit, content), Affinity::Downstream);
    let cx = crate::text::cursor_geometry(&caret, layout, 1.5 * s).x0 as f32;
    // A right-to-left field runs from its right edge: measure from there and shift rightward.
    let (cx, sign) = match crate::el::Flow::of_layout(layout) {
        crate::el::Flow::Ltr => (cx, 1.0),
        crate::el::Flow::Rtl => (layout.full_width() - cx, -1.0),
    };
    let mut scroll = prev * s * sign;
    if cx - scroll > visible - caret_w {
        scroll = cx - visible + caret_w;
    }
    sign * scroll.min(cx).clamp(0.0, (layout.full_width() + caret_w - visible).max(0.0))
}

/// The display byte index the caret sits at, inside any IME preedit.
pub(crate) fn caret_index(e: &crate::edit::TextEdit, content: &str) -> usize {
    match e.preedit() {
        Some((p, Some((_, c)))) => (e.display_preedit_start() + c.min(p.len())).min(content.len()),
        Some((p, None)) => (e.display_preedit_start() + p.len()).min(content.len()),
        None => e.display_index(e.focus).min(content.len()),
    }
}

/// Parley line alignment for a text node: only wrapped text aligns per line.
pub(in crate::runtime) fn line_alignment(spec: &TextSpec) -> parley::Alignment {
    match spec.align {
        _ if spec.wrap && spec.justify => parley::Alignment::Justify,
        Align::Center if spec.wrap => parley::Alignment::Center,
        Align::End if spec.wrap => parley::Alignment::End,
        _ => parley::Alignment::Start,
    }
}

/// The rectangle a text node's laid-out lines cover inside its drawn box `r` (logical points),
/// and the layout origin its glyphs are placed from. Lines aligned inside a wrap width count
/// from their own offsets, so the rect hugs the text rather than the box.
pub(in crate::runtime) fn text_extent(n: &Node, spec: &TextSpec, layout: TextFlow<'_>, r: [f32; 4], scale: f32) -> (MRect, [f32; 2]) {
    let (x0, x1) = (r[0] + n.inset[0], r[0] + r[2] - n.inset[2]);
    let (y0, y1) = (r[1] + n.inset[1], r[1] + r[3] - n.inset[3]);
    let (lo, hi) = layout.extent().unwrap_or((0.0, layout.full_width()));
    let th = text_height(spec, layout, scale) / scale;
    let origin = [text_x(spec, x0, x1, layout.full_width() / scale, layout.flow()), text_y(spec, y0, y1, th)];
    let x = origin[0] + lo / scale;
    (MRect::new(x, origin[1], ((hi - lo) / scale).min(x1 - x).max(0.0),
        th.min((y1 - y0).max(0.0))), origin)
}

/// Where a `width`-wide text line starts between `x0` and `x1`. Wrapped text aligns each line
/// inside the wrap width itself, so it starts at `x0`. A right-to-left paragraph (`flow`, its
/// layout's base level) starts at its right edge; wrapped, its lines already end there.
pub(in crate::runtime) fn text_x(spec: &TextSpec, x0: f32, x1: f32, width: f32, flow: crate::el::Flow) -> f32 {
    use crate::el::Flow;
    if line_alignment(spec) != parley::Alignment::Start || (flow == Flow::Rtl && spec.wrap) {
        return x0;
    }
    match (spec.align, flow) {
        (Align::Start, Flow::Ltr) | (Align::End, Flow::Rtl) => x0,
        (Align::Center, _) => x0 + (x1 - x0 - width) * 0.5,
        (Align::End, Flow::Ltr) | (Align::Start, Flow::Rtl) => x1 - width,
    }
}

/// Laid-out height of `flow` in layout device px, matching [`compute_layout`]'s intrinsic height.
pub(in crate::runtime) fn text_height(spec: &TextSpec, flow: TextFlow<'_>, scale: f32) -> f32 {
    match flow {
        TextFlow::Single(l) => clamped_height(l, spec, scale),
        TextFlow::Paragraphs(_) => flow.spec_height(spec.style, scale, spec.exact_lines),
    }
}

/// Where a `height`-tall text layout starts vertically between content edges `y0` and `y1`.
/// Defaults to `y0` (`Align::Start`); clamps to `y0` when `height >= y1 - y0`.
pub(in crate::runtime) fn text_y(spec: &TextSpec, y0: f32, y1: f32, height: f32) -> f32 {
    let extra = (y1 - y0 - height).max(0.0);
    match spec.cold.align_y {
        Align::Start => y0,
        Align::Center => y0 + extra * 0.5,
        Align::End => y0 + extra,
    }
}

impl Node {
    /// Whether the text shows less than its whole content: cut by `El::truncate` or a line
    /// clamp, or running past its box under `El::truncate_fade`. A fade keeps the whole
    /// content in its layout, so it has no [`Elision`]; it only reads as cut.
    pub(crate) fn text_cut(&self, scale: f32) -> bool {
        self.elided.is_some()
            || self.text.as_ref().is_some_and(|t| t.truncate || t.truncate_fade) && self.run_layout.is_none()
                && self.text_layout.as_ref().is_some_and(|l| l.view().full_width() > (self.local.w - self.inset[0] - self.inset[2]).max(0.0) * scale + 0.5)
    }
}

/// Where truncation cut a text: it draws `content[..head]`, "…", then `content[tail..]`.
/// Selections and links stay in content bytes and map through this onto the drawn layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Elision {
    pub(crate) head: usize,
    pub(crate) tail: usize,
}

impl Elision {
    pub(in crate::runtime) const ELLIPSIS: &str = "…";

    /// The drawn byte just past the ellipsis.
    pub(in crate::runtime) fn after(self) -> usize { self.head + Self::ELLIPSIS.len() }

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

    /// `overlines` moved onto the drawn string.
    pub(in crate::runtime) fn overlines(self, overlines: &[(u32, u32, Option<Color>)]) -> Vec<(u32, u32, Option<Color>)> {
        self.strikes(overlines)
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

fn spec_elide_keys(spec: &TextSpec, scale: f32, mode: u8, param: usize, max_w: f32, align: parley::Alignment) -> Option<(u64, u64)> {
    if spec.redacted || spec.cold.live.is_some() {
        return None;
    }
    let shape = spec.shape_key(scale).unwrap_or_else(|| spec.fresh_shape_key(scale));
    let blocks = spec.cold.blocks.iter().any(|&b| b != crate::edit::Block::Paragraph).then_some(spec.cold.blocks.as_slice());
    let mut key = crate::text::elide_key(shape, mode, param, max_w, align, blocks);
    if spec.cold.text_indent != 0.0 {
        key ^= u64::from(spec.cold.text_indent.to_bits()).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    let cb = spec.cold.code_block_style.layout();
    if !cb.is_default() && blocks.is_some_and(|b| b.contains(&crate::edit::Block::Code)) {
        let mut h = rustc_hash::FxHasher::default();
        std::hash::Hash::hash(&(key, cb.pad_x.map(f32::to_bits), cb.pad_y.map(f32::to_bits), cb.margin_y.to_bits(), cb.line_numbers), &mut h);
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
    fn new(spec: &TextSpec) -> Self {
        Self {
            text: if spec.redacted { String::new() } else { String::with_capacity(spec.content.len() + Elision::ELLIPSIS.len()) },
            spans: Vec::new(),
            pills: Vec::new(),
            span_boxes: Vec::new(),
            inline_boxes: Vec::new(),
            no_wrap_ranges: Vec::new(),
            span_styles: Vec::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn layout(&mut self, text: &mut TextSystem, spec: &TextSpec, input: &crate::text::TextInput<'_>, e: Elision, scale: f32, max_w: Option<f32>, align: parley::Alignment) -> Rc<Layout<Ink>> {
        let content = spec.content.as_str();
        e.spans_into(&spec.spans, &mut self.spans);
        if spec.redacted {
            let s = zeroize::Zeroizing::new([&content[..e.head], Elision::ELLIPSIS, &content[e.tail..]].concat());
            return text.layout_cut(input, &s, &self.spans, scale, max_w, align, false);
        }
        e.pills_into(&spec.cold.pills, &mut self.pills);
        e.span_boxes_into(&spec.cold.span_boxes, &mut self.span_boxes);
        e.inline_boxes_into(&spec.cold.inline_boxes, content.len(), &mut self.inline_boxes);
        e.no_wrap_ranges_into(&spec.cold.no_wrap_ranges, &mut self.no_wrap_ranges);
        e.span_styles_into(&spec.cold.span_styles, &mut self.span_styles);
        self.text.clear();
        self.text.push_str(&content[..e.head]);
        self.text.push_str(Elision::ELLIPSIS);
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
fn cut_bounds(content: &str, start: usize, end: usize, pills: &[crate::text::PillChip]) -> Vec<usize> {
    use unicode_segmentation::UnicodeSegmentation;
    let iter = content[start..end].grapheme_indices(true).map(|(i, _)| start + i).chain([end]);
    if pills.is_empty() { return iter.collect(); }
    let mut pi = 0usize;
    iter.filter(|&b| {
        while pi < pills.len() && (pills[pi].end as usize) <= b { pi += 1; }
        !(pi < pills.len() && (pills[pi].start as usize) < b && b < (pills[pi].end as usize))
    }).collect()
}

fn has_pill_overlap(pills: &[crate::text::PillChip], a: usize, b: usize) -> bool {
    let i = pills.partition_point(|p| (p.end as usize) <= a);
    i < pills.len() && (pills[i].start as usize) < b
}

fn pill_start_before(pills: &[crate::text::PillChip], at: usize) -> usize {
    let i = pills.partition_point(|p| (p.end as usize) <= at);
    if i < pills.len() && (pills[i].start as usize) < at { pills[i].start as usize } else { at }
}

fn pill_end_after(pills: &[crate::text::PillChip], at: usize, len: usize) -> usize {
    let i = pills.partition_point(|p| (p.end as usize) <= at);
    if i < pills.len() && (pills[i].start as usize) < at { (pills[i].end as usize).min(len) } else { at }
}

/// `spec`'s content cut to fit `max_w` device px with an ellipsis, keeping as many whole
/// graphemes as fit at the start, the end or both ends (half each) as its `elide` says.
/// Whitespace graphemes beside the ellipsis are dropped whole. For end truncation in a non-zero
/// box, the first grapheme is clipped rather than replaced by an ellipsis (CSS Overflow 3 / Blink),
/// returning `None` for a single-grapheme string so the caller keeps and clips it as-is.
pub(in crate::runtime) fn truncated(text: &mut TextSystem, spec: &TextSpec, scale: f32, max_w: f32) -> Option<(Rc<Layout<Ink>>, Elision)> {
    let keys = spec_elide_keys(spec, scale, 0, spec.elide as usize, max_w, parley::Alignment::Start);
    if let Some((_, key)) = keys
        && let Some(hit) = text.get_elision(key)
    {
        return Some((hit.layout, Elision { head: hit.head, tail: hit.tail }));
    }
    let content = spec.content.as_str();
    let pills = spec.cold.pills.as_slice();
    let bounds = cut_bounds(content, 0, content.len(), pills);
    let n = bounds.len() - 1;
    if spec.elide == crate::el::Elide::End && max_w > 0.0 && n <= 1 {
        return None;
    }
    let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && content[bounds[g]..bounds[g + 1]].chars().all(char::is_whitespace);
    let cut = |k: usize| {
        let (mut head, tail) = match spec.elide {
            crate::el::Elide::End => (k, 0),
            crate::el::Elide::Middle => (k - k / 2, k / 2),
            crate::el::Elide::Head => (0, k),
        };
        let mut tail = n - tail;
        while head > 0 && blank(head - 1) { head -= 1; }
        while tail < n && blank(tail) { tail += 1; }
        Elision { head: bounds[head], tail: bounds[tail] }
    };
    let mut scratch = CutScratch::new(spec);
    let input = spec.as_text_input(scale, false);
    let mut make = |text: &mut TextSystem, e: Elision| scratch.layout(text, spec, &input, e, scale, None, parley::Alignment::Start);
    let (mut lo, mut hi) = (0usize, n);
    let mut best: Option<(usize, Rc<Layout<Ink>>, Elision)> = None;
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let e = cut(mid);
        let l = make(text, e);
        let lw = l.get(0).map_or(l.full_width(), |line| line.metrics().indent + line.metrics().advance);
        if lw <= max_w + 0.5 {
            lo = mid;
            best = Some((mid, l, e));
        } else {
            hi = mid - 1;
        }
    }
    let (layout, e) = match best {
        Some((k, l, e)) if k == lo => (l, e),
        _ => {
            let e = if lo == 0 && spec.elide == crate::el::Elide::End && max_w > 0.0 {
                Elision { head: bounds[1], tail: content.len() }
            } else {
                cut(lo)
            };
            (make(text, e), e)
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

/// Drops the text layouts of the last commit's nodes this pass flattened again (`nodes`, laid
/// out in `taffy`), before measuring, so the layout cache holds the only reference to each and a
/// width change re-breaks it in place rather than copying it. Nodes that leave keep theirs to
/// draw their exit. A text that was edited (typed into, streamed onto) tells the cache its old
/// version's layouts are done; one replaced by unrelated text may be shown again.
pub(in crate::runtime) fn release_kept_layouts(
    old: &mut [Node],
    nodes: &mut [Node],
    taffy: &LayoutEngine,
    text: &mut TextSystem,
    reused: &[memo_reuse::ReusedSpan],
) {
    let mut sorted_buf: Vec<(usize, usize)> = Vec::new();
    let ordered = reused.windows(2).all(|w| w[0].old_start <= w[1].old_start);
    if !ordered {
        sorted_buf.extend(reused.iter().map(|s| (s.old_start, s.len)));
        sorted_buf.sort_unstable_by_key(|s| s.0);
    }
    let span_len = if ordered { reused.len() } else { sorted_buf.len() };
    let span_at = |k: usize| if ordered { (reused[k].old_start, reused[k].len) } else { sorted_buf[k] };
    let mut ri = 0usize;
    let mut oi = 0usize;
    while oi < old.len() {
        while ri < span_len && { let (s, l) = span_at(ri); s + l <= oi } {
            ri += 1;
        }
        if ri < span_len && { let (s, l) = span_at(ri); oi >= s && oi < s + l } {
            let (start, len) = span_at(ri);
            let end = (start + len).min(old.len());
            for o in &mut old[oi..end] {
                o.text_layout = None;
            }
            oi = end;
            continue;
        }
        let o = &mut old[oi];
        oi += 1;
        let (Some(was), Some(now_idx)) = (o.text.as_deref(), taffy.mounted_node_index(o.id.0)) else { continue };
        let laid = o.text_layout.take();
        let Some(next) = nodes.get_mut(now_idx).filter(|n| n.id == o.id) else { continue };
        // A by-paragraph field lays its next text out from this one, keeping the paragraphs
        // they share; measuring reads it there, and laying the text out replaces it.
        if next.text_layout.is_none()
            && (next.input.is_some() || next.text.as_ref().is_some_and(|t| t.by_paragraph(false)))
            && let Some(l @ TextLayout::Paragraphs(_)) = laid
        {
            next.text_layout = Some(l);
        }
        if let (Some((_, shape)), Some(now)) = (was.shape, next.text.as_deref()) && now.shape != was.shape && edited(&was.content, &now.content) {
            text.supersede(shape);
        }
    }
}

/// Whether `now` reads as an edit of `was`: what they share at the start and end is at least
/// half the longer one.
pub(in crate::runtime) fn edited(was: &str, now: &str) -> bool {
    let (a, b) = (was.as_bytes(), now.as_bytes());
    // Compared in blocks: a long draft's keystroke compares it in a few dozen memcmps.
    let prefix = crate::text::common_start(a, b);
    let suffix = crate::text::common_end(a, b).min(a.len().min(b.len()) - prefix);
    prefix + suffix < a.len().max(b.len()) && 2 * (prefix + suffix) >= a.len().max(b.len())
}

/// Lays out the flattened tree in `room`, measuring text leaves. Not generic over the app state,
/// so Taffy's layout code is instantiated once, not once per `Runtime<S>`.
pub(in crate::runtime) fn compute_layout(taffy: &mut LayoutEngine, root: SlotId, room: Size<AvailableSpace>, nodes: &[Node], text: &mut TextSystem, scale: f32) {
    compute_layout_with_trailing(taffy, root, room, nodes, text, scale, &[]);
}

/// Like [`compute_layout`], using pre-measured `trailing_sizes` for text leaves with
/// [`El::trailing_on_last_line`](crate::El::trailing_on_last_line).
pub(in crate::runtime) fn compute_layout_with_trailing(
    taffy: &mut LayoutEngine,
    root: SlotId,
    room: Size<AvailableSpace>,
    nodes: &[Node],
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
) {
    text.forget_diff();
    taffy.compute_layout(root, room, |inputs, ctx, style| {
        rune_taffy::compute_leaf_layout(inputs, style, |known, avail| {
            let Some(i) = ctx else { return Size::ZERO };
            let Some(spec) = nodes[i].text.as_ref() else {
                return picture_size(known, avail, nodes[i].cold.get().and_then(|c| c.pixel_aspect).unwrap_or(0.0));
            };
            if let Some(pt) = spec.positioned() {
                let [iw, ih] = pt.view_box_size().unwrap_or_else(|| {
                    let [bx, by, bw, bh] = pt.bounds();
                    [(bx + bw).max(0.0), (by + bh).max(0.0)]
                });
                return Size { width: known.width.unwrap_or(iw), height: known.height.unwrap_or(ih) };
            }
            // `known` is the border box; `avail` is already the content box (known or styled
            // size, clamped, less padding and border), which is what `lay_out_text` wraps at.
            let w = if spec.wrap {
                match avail.width {
                    AvailableSpace::Definite(w) => Some(w.max(0.0)),
                    AvailableSpace::MinContent => Some(0.0),
                    AvailableSpace::MaxContent => None,
                }
            } else {
                None
            };
            if let Some((run, at)) = &spec.cold.advance_in {
                let r = text.run_layout(run, spec.style, scale);
                if let Some(w) = r.advance(*at, scale) {
                    return Size {
                        width: known.width.unwrap_or(w),
                        height: known.height.unwrap_or(crate::text::spec_height(&r.layout, spec.style, scale, spec.exact_lines) / scale),
                    };
                }
            }
            let live_ph = if spec.cold.live.is_some() {
                nodes[i].cold.get().and_then(|c| c.live_placeholder.as_deref())
            } else {
                None
            };
            if let Some(ph) = live_ph
                && !spec.wrap
                && let Some((sb, mut lw, lh)) = ph.single_line_size
                && sb == scale.to_bits()
            {
                if (spec.truncate || spec.truncate_fade || spec.max_lines > 0)
                    && let AvailableSpace::Definite(a) = avail.width
                {
                    lw = lw.min(a);
                }
                return Size {
                    width: known.width.unwrap_or(lw),
                    height: known.height.unwrap_or(lh),
                };
            }
            let is_input = nodes[i].input.is_some();
            let laid = if let Some(ph) = live_ph {
                let mut input = spec.as_text_input(scale, false);
                input.content = &ph.content;
                input.inline_boxes = &ph.inline_boxes;
                input.shape_key = ph.shape.filter(|s| s.0 == scale.to_bits()).map(|s| s.1);
                TextLayout::Single(text.layout_live_spec(&input, scale, w.map(|w| w * scale + FIT_SLACK), parley::Alignment::Start))
            } else if spec.cold.live.is_some()
                && !spec.wrap
                && nodes[i].elided.is_none()
                && let Some(existing) = nodes[i].text_layout.as_ref()
            {
                existing.clone()
            } else if spec.cold.live.is_some()
                && nodes[i].cold.get().is_some_and(|c| c.live_text_seen.is_some())
            {
                TextLayout::Single(text.layout_live_spec(&spec.as_text_input(scale, false), scale, w.map(|w| w * scale + FIT_SLACK), parley::Alignment::Start))
            } else {
                text.layout_text(&spec.as_text_input(scale, is_input), is_input, scale, w.map(|w| w * scale + FIT_SLACK), parley::Alignment::Start, nodes[i].text_layout.as_ref())
            };
            let l = laid.view();
            // Spaces hanging past a wrapped line's end take no room, as in CSS.
            let mut lw = text_width(if w.is_some() { l.width() } else { l.full_width() }) / scale;
            let mut lh = match laid.single() {
                Some(l) => clamped_height(l, spec, scale),
                None => l.spec_height(spec.style, scale, spec.exact_lines),
            } / scale;
            if let Some(trailing) = spec.cold.trailing_last_line
                && let Some(single) = laid.single()
                && let Some([child_w, child_h]) = inline::trailing_size(trailing_sizes, i)
            {
                let cw = match avail.width {
                    AvailableSpace::Definite(a) => Some(a.max(0.0)),
                    AvailableSpace::MinContent => Some(0.0),
                    AvailableSpace::MaxContent => None,
                };
                let tp = inline::trailing_layout(
                    single,
                    spec,
                    nodes[i].flow,
                    Some(&spec.content),
                    trailing.gap,
                    child_w,
                    child_h,
                    cw,
                    scale,
                );
                lw = lw.max(tp.min_width);
                lh = tp.total_height;
            }
            if (spec.truncate || spec.truncate_fade || spec.max_lines > 0)
                && let AvailableSpace::Definite(a) = avail.width
            {
                lw = lw.min(a);
            }
            Size {
                width: known.width.unwrap_or(lw),
                height: known.height.unwrap_or(lh),
            }
        })
    });
}

/// A measured picture's size (`flatten::Picture::Measured`): the side it's given, and the other
/// from its image's `ratio`; with neither given, as wide as its room.
fn picture_size(known: Size<Option<f32>>, avail: Size<AvailableSpace>, ratio: f32) -> Size<f32> {
    if ratio <= 0.0 { return Size { width: known.width.unwrap_or(0.0), height: known.height.unwrap_or(0.0) }; }
    let room = match avail.width {
        AvailableSpace::Definite(w) => Some(w.max(0.0)),
        _ => None,
    };
    let width = known.width.or(known.height.map(|h| h * ratio)).or(room).unwrap_or(0.0);
    Size { width, height: known.height.unwrap_or(width / ratio) }
}

/// The height (device px) of `l` as `spec` shows it: its first `max_lines` lines when set.
pub(in crate::runtime) fn clamped_height(l: &Layout<Ink>, spec: &TextSpec, scale: f32) -> f32 {
    let full = crate::text::spec_height(l, spec.style, scale, spec.exact_lines);
    match spec.max_lines.checked_sub(1).and_then(|last| l.lines().nth(last)).filter(|_| l.len() > spec.max_lines) {
        Some(line) => line.metrics().block_max_coord.ceil().min(full),
        None => full,
    }
}

/// The inline end of the last line `l` shows when clamped to `lines`, in device px
/// (accounting for first-line `text_indent`).
// `Take::next_back` walks backward from `l.len()`, turning `O(lines)` into `O(l.len() - lines)`.
#[allow(clippy::double_ended_iterator_last)]
pub(in crate::runtime) fn last_line_width(l: &Layout<Ink>, lines: usize) -> f32 {
    l.lines().take(lines).last().map_or(0.0, |line| {
        let m = line.metrics();
        m.indent + m.advance - m.hanging_advance
    })
}

fn all_lines_fit(l: &Layout<Ink>, lines: usize, max_w: f32) -> bool {
    l.len() <= lines
        && l.lines().all(|line| {
            let m = line.metrics();
            m.indent + m.advance - m.hanging_advance <= max_w + 0.5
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

/// `spec`'s content wrapped at `max_w` device px and cut to at most `spec.max_lines` lines,
/// placing "…" at the end, middle or start as `spec.elide` asks, with as many whole graphemes
/// as fit within `max_w`, a word that wraps or overflows included. None when `full` (the uncut
/// layout) already fits. Whitespace and line breaks beside the ellipsis are dropped.
pub(in crate::runtime) fn clamped(text: &mut TextSystem, spec: &TextSpec, scale: f32, max_w: f32, full: &Layout<Ink>) -> Option<(Rc<Layout<Ink>>, Elision)> {
    let lines = spec.max_lines;
    let end_mode = spec.elide == crate::el::Elide::End;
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
    let keys = spec_elide_keys(spec, scale, 1 + spec.elide as u8, lines, max_w, align);
    if let Some((_, key)) = keys
        && let Some(hit) = text.get_elision(key)
    {
        return Some((hit.layout, Elision { head: hit.head, tail: hit.tail }));
    }
    let content = spec.content.as_str();
    let pills = spec.cold.pills.as_slice();
    let mut scratch = CutScratch::new(spec);
    let input = spec.as_text_input(scale, false);
    let mut make = |text: &mut TextSystem, e: Elision| scratch.layout(text, spec, &input, e, scale, Some(max_w), align);
    let (layout, e) = if end_mode {
        // The cut falls in the last shown line or the next, whose first word may fill the last.
        let start = pill_start_before(pills, full.lines().nth(lines.min(full.len()).max(1) - 1)?.text_range().start.min(content.len()));
        let end = pill_end_after(pills, full.lines().nth(lines).map_or(content.len(), |l| l.text_range().end.min(content.len())), content.len());
        let bounds = cut_bounds(content, start, end, pills);
        let floor = pills.iter().filter(|p| p.end as usize <= start).map(|p| p.end as usize).max().unwrap_or(0);
        let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && content[bounds[g]..bounds[g + 1]].chars().all(char::is_whitespace);
        let cut = |mut k: usize| {
            while k > 0 && blank(k - 1) { k -= 1; }
            let head = if k == 0 { floor + content[floor..start].trim_end().len() } else { bounds[k] };
            Elision { head, tail: content.len() }
        };
        let fits = |l: &Layout<Ink>| l.len() <= lines && last_line_width(l, lines) <= max_w + 0.5;
        let (lo, best) = search_elision(text, 0, bounds.len() - 1, None, &cut, &mut make, &fits);
        match best {
            Some((k, l, e)) if k == lo => (l, e),
            _ => {
                let e = cut(lo);
                (make(text, e), e)
            }
        }
    } else {
        let bounds = cut_bounds(content, 0, content.len(), pills);
        let n = bounds.len() - 1;
        let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && content[bounds[g]..bounds[g + 1]].chars().all(char::is_whitespace);
        let cut = |k: usize| {
            let (mut head, tail_keep) = match spec.elide {
                crate::el::Elide::Middle => (k - k / 2, k / 2),
                crate::el::Elide::Head => (0, k),
                crate::el::Elide::End => unreachable!(),
            };
            let mut tail = n - tail_keep;
            while head > 0 && blank(head - 1) { head -= 1; }
            while tail < n && blank(tail) { tail += 1; }
            Elision { head: bounds[head], tail: bounds[tail] }
        };
        let fits = |l: &Layout<Ink>| all_lines_fit(l, lines, max_w);
        let hi_max = n.saturating_sub(1);
        let (mut lo, mut best) = search_elision(text, 0, hi_max, None, &cut, &mut make, &fits);
        // Joining head + "…" + tail before reaching a whitespace break can form one unbreakable
        // chunk that overflows `max_w` even though a slightly larger `k` past that break wraps
        // cleanly across `lines` lines. Probe just past the first/last whitespace when stuck
        // below `lines` lines.
        if lines > 1 && best.as_ref().is_none_or(|(_, l, _)| l.len() < lines) {
            let mut probes = [0usize; 2];
            let mut probe_len = 0usize;
            if spec.elide == crate::el::Elide::Middle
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
                let k_t = if spec.elide == crate::el::Elide::Middle { tail_need.saturating_mul(2) } else { tail_need };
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

#[cfg(test)]
#[path = "text_layout_tests.rs"]
mod tests;
