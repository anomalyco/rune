//! Link hover, press and focus decorations: indexed background, ring, line-metric and
//! underline updates over the frame's `PaintedDeco` scratch buffer.

#[doc(hidden)] pub mod deco_index;
#[doc(hidden)] pub mod line_metrics;

use super::*;
use crate::text::LinkPaint;
use deco_index::{BgIndex, UnderlineIndex, apply_bg_single};
use line_metrics::{LineMetricsCache, collect_underline_runs, dominant_underline_run, scan_line_metrics};

/// Line boxes of bytes `start..end` in layout device px, with each box's line index.
#[doc(hidden)] pub fn boxes(layout: &BrokenParagraph, len: usize, start: u32, end: u32) -> Vec<(crate::text::BoundingBox, usize)> {
    let (a, b) = ((start as usize).min(len), (end as usize).min(len));
    crate::text::range_boxes(layout, a, b, false)
}

const INLINE_LINK_FX: usize = 8;
const INLINE_UL_LINES: usize = 8;
const INLINE_REGULAR_SPANS: usize = 16;
const INLINE_PILL_SPANS: usize = 8;
const INLINE_ORIG_PILLS: usize = 16;
// Matches `rune_core::SmallBuf::with_slice`'s zero-allocation inline dispatch ceiling.
const INLINE_DRAWN_PILLS: usize = 12;
const PILL_LOOKUP_LINEAR_MAX: usize = 8;

type LinkFxItem = (u32, u32, LinkPaint, f32, bool);
type LinkBoxRow = (u32, u32, LinkPaint, f32, bool, Vec<(crate::text::BoundingBox, usize)>);

type UnderlineLineData = (crate::text::UnderlineBounds, f32, Vec<(f32, f32, f32, f32)>);

struct UnderlineLineEntry {
    line: usize,
    data: UnderlineLineData,
}

/// Per-line underline cache combining `underline_bounds`, default font size, and variant runs: stores
/// up to `INLINE_UL_LINES` distinct lines inline on the stack before spilling once to a `HashMap`.
enum UnderlineLineCache {
    Inline { buf: [Option<UnderlineLineEntry>; INLINE_UL_LINES], len: usize },
    Heap(HashMap<usize, UnderlineLineData>),
}

impl UnderlineLineCache {
    const fn new() -> Self {
        Self::Inline { buf: [const { None }; INLINE_UL_LINES], len: 0 }
    }

    fn line_underline_geom(
        &mut self,
        line: usize,
        l: &crate::text::LineView<'_>,
        line_base: f32,
        bx: (f32, f32),
    ) -> (f32, f32, crate::text::UnderlineBounds) {
        match self {
            Self::Inline { buf, len } => {
                for entry in buf[..*len].iter().flatten() {
                    if entry.line == line {
                        let (bounds, def_sz, ref runs) = entry.data;
                        let (base, sz) = dominant_underline_run(runs, line_base, def_sz, bx.0, bx.1);
                        return (base, sz, bounds);
                    }
                }
                let data = compute_underline_line(l, line_base);
                let (base, sz) = dominant_underline_run(&data.2, line_base, data.1, bx.0, bx.1);
                let bounds = data.0;
                if *len < INLINE_UL_LINES {
                    buf[*len] = Some(UnderlineLineEntry { line, data });
                    *len += 1;
                } else {
                    self.spill_insert(line, data);
                }
                (base, sz, bounds)
            }
            Self::Heap(map) => {
                let (bounds, def_sz, runs) = map.entry(line).or_insert_with(|| compute_underline_line(l, line_base));
                let (base, sz) = dominant_underline_run(runs, line_base, *def_sz, bx.0, bx.1);
                (base, sz, *bounds)
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn spill_insert(&mut self, line: usize, data: UnderlineLineData) {
        let mut map = HashMap::default();
        if let Self::Inline { buf, len } = self {
            map.reserve(INLINE_UL_LINES * 2);
            for entry in buf[..*len].iter_mut().filter_map(Option::take) {
                map.insert(entry.line, entry.data);
            }
        }
        map.insert(line, data);
        *self = Self::Heap(map);
    }
}

fn compute_underline_line(l: &crate::text::LineView<'_>, line_base: f32) -> UnderlineLineData {
    let (def_sz, runs) = collect_underline_runs(l, line_base);
    #[cfg(any(test, feature = "test-helpers"))]
    count_link_line_end_visits(l);
    (crate::text::underline_bounds(l), def_sz, runs)
}

/// The link paints to draw this frame, by byte range, with the resting span's `bg_pad`.
#[doc(hidden)] pub struct LinkFx(#[doc(hidden)] pub Vec<(u32, u32, LinkPaint, f32, bool)>);

impl LinkFx {
    #[doc(hidden)] pub fn is_empty(&self) -> bool { self.0.is_empty() }

    #[doc(hidden)] pub fn glyph_color(&self, byte: u32) -> Option<Color> {
        self.0.iter().find(|(a, b, p, _, _)| byte >= *a && byte < *b && p.color.is_some()).and_then(|(_, _, p, _, _)| p.color)
    }

    #[cfg_attr(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn has_underline(&self, byte: u32) -> bool {
        self.0.iter().any(|(a, b, p, _, _)| {
            byte >= *a
                && byte < *b
                && (p.underline.is_some_and(|c| c.a > 0.0)
                    || p.replacement_decoration().is_some_and(|d| {
                        d.decoration_line() == crate::text::DecorationLine::Underline
                            && d.decoration_color().is_none_or(|c| c.a > 0.0)
                    }))
        })
    }

    /// Whether any active paint in this frame replaces or clears resting line decorations.
    #[inline]
    #[doc(hidden)] pub fn has_decoration_override(&self) -> bool {
        self.0.iter().any(|(_, _, p, _, _)| p.replaces_decorations())
    }

    /// Appends `(start, end, replacement)` in drawn-byte coordinates for every active paint that
    /// replaces (`Some`) or clears (`None`) resting line decorations.
    #[doc(hidden)] pub fn collect_decoration_overrides(
        &self,
        out: &mut Vec<(u32, u32, Option<crate::text::TextDecoration>)>,
    ) {
        for &(a, b, p, _, _) in &self.0 {
            if a >= b || !p.replaces_decorations() {
                continue;
            }
            let rep = p.replacement_decoration().map(|d| {
                if d.decoration_color().is_none() { p.color.map_or(d, |c| d.color(c)) } else { d }
            });
            out.push((a, b, rep));
        }
    }

    #[doc(hidden)] pub fn decos_piece(&self, piece: &crate::text::Piece<'_>, len: usize, s: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>) {
        if self.is_empty() { return; }
        let lines = piece.line_range();
        if piece.is_whole() { return Self::decos_in_lines(&self.0, piece.layout, lines, len, s, origin, out); }
        let mut clipped: rune_core::SmallVec<LinkFxItem, INLINE_LINK_FX> = rune_core::SmallVec::new();
        for &(a, b, p, pad, rings) in &self.0 {
            if let Some((sa, sb)) = piece.clip((a as usize).min(len), (b as usize).min(len)) {
                clipped.push((sa as u32, sb as u32, p, pad, rings));
            }
        }
        if !clipped.is_empty() {
            Self::decos_in_lines(&clipped, piece.layout, lines, piece.shaped(piece.end), s, origin, out);
        }
    }

    /// Backgrounds and underlines (device px, layout top-left at `origin`).
    #[allow(dead_code)]
    #[doc(hidden)] pub fn decos(&self, layout: &BrokenParagraph, len: usize, s: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>) {
        Self::decos_in_lines(&self.0, layout, 0..layout.len(), len, s, origin, out);
    }

    #[inline(never)]
    fn decos_in_lines(items: &[LinkFxItem], layout: &BrokenParagraph, lines: std::ops::Range<usize>, len: usize, s: f32, origin: [f32; 2], out: &mut Vec<PaintedDeco>) {
        if lines.is_empty() || items.is_empty() {
            return;
        }
        let mut total_bg = 0usize;
        let mut total_ul = 0usize;
        let filter_lines = lines.start > 0 || lines.end < layout.len();
        let mut link_boxes: rune_core::SmallBuf<LinkBoxRow, INLINE_LINK_FX> = rune_core::SmallBuf::new();
        for &(a, b, p, bg_pad, has_rings) in items {
            let has_bg = p.bg.is_some() || p.ring.is_some();
            if !has_bg && p.underline.is_none() {
                continue;
            }
            let mut bs = boxes(layout, len, a, b);
            if filter_lines {
                bs.retain(|&(_, li)| lines.contains(&li));
            }
            if bs.is_empty() {
                continue;
            }
            if has_bg { total_bg += bs.len(); }
            if p.underline.is_some() { total_ul += bs.len(); }
            link_boxes.push((a, b, p, bg_pad, has_rings, bs));
        }
        if total_bg == 0 && total_ul == 0 {
            return;
        }
        let mut ul_lines: Option<UnderlineLineCache> = None;
        let mut line_metrics = (total_bg > 1).then(LineMetricsCache::default);
        let mut bg_index: Option<BgIndex> = None;
        let mut ul_index = (total_ul > 1).then(|| UnderlineIndex::build(out));

        for (a, b, p, bg_pad, has_rings, bs) in link_boxes {
            for (bi, &(bb, line)) in bs.iter().enumerate() {
                let (bx0, bx1) = (bb.x0, bb.x1);
                let (x0, w) = (origin[0] + bx0, bb.x1 - bb.x0);
                let l = layout.get(line);
                let byte = l.as_ref().map_or(b, |l| (l.text_range().end as u32).min(b)).saturating_sub(1);
                let multi_frag = (bi > 0 && bs[bi - 1].1 == line) || (bi + 1 < bs.len() && bs[bi + 1].1 == line);
                let (fs, fe) = match l.as_ref() {
                    Some(l) if multi_frag => crate::text::line_fragment_byte_range(layout, l, a as usize, b as usize, bx0, bx1)
                        .map_or_else(|| { let lr = l.text_range(); let s = (lr.start as u32).max(a).min(b); (s, (lr.end as u32).min(b).max(s)) }, |r| (r.start as u32, r.end as u32)),
                    Some(l) => {
                        let lr = l.text_range();
                        let start = (lr.start as u32).max(a).min(b);
                        (start, (lr.end as u32).min(b).max(start))
                    }
                    None => (a, b.max(a)),
                };
                let bytes = (byte, fs, fe);
                if p.bg.is_some() || p.ring.is_some() {
                    let (mut y0, mut y1) = ((origin[1] + bb.y0).round(), (origin[1] + bb.y1).round());
                    if let Some(l) = &l {
                        let span_y = match line_metrics.as_mut() {
                            Some(cache) => cache.metrics(l, line, a, b, (bx0, bx1)),
                            None => scan_line_metrics(l, a, b, (bx0, bx1)),
                        };
                        if let Some((ry0, ry1)) = span_y {
                            y0 = (origin[1] + ry0 - 1.0 * s).round();
                            y1 = (origin[1] + ry1 + 1.0 * s).round();
                        }
                    }
                    let ring = p.ring.map(|(c, rw)| (c, rw * s));
                    if bg_pad < 0.0 {
                        // Pill link: recolor its existing pill chip rect in place so its leading
                        // image/icon room and capsule radius stay intact.
                        if let Some(d) = out.iter_mut().find(|d| {
                            d.is_span_bg()
                                && d.rect[0] <= x0 + 1.5
                                && d.rect[0] + d.rect[2] >= x0 + w - 1.5
                                && d.rect[1] < y1
                                && y0 < d.rect[1] + d.rect[3]
                                && d.rect[3] > 2.0 * s
                        }) {
                            if let Some(c) = p.bg { d.color = c; }
                            if ring.is_some() { d.ring = ring; }
                        }
                    } else {
                        let pad = bg_pad * s;
                        let (pad_l, pad_r) = match l.as_ref() {
                            Some(l) if pad > 0.0 => crate::text::wrapped_edge_pads(
                                l,
                                (a as usize).min(len),
                                (b as usize).min(len),
                                layout.is_rtl(),
                                pad,
                            ),
                            _ => (pad, pad),
                        };
                        let rect = [x0 - pad_l, y0, w + pad_l + pad_r, y1 - y0];
                        if total_bg > 1 {
                            let idx = bg_index.get_or_insert_with(|| BgIndex::build(out, (y1 - y0).max(24.0 * s)));
                            idx.apply(out, rect, p, ring, has_rings, s, bytes, line as u32);
                        } else {
                            apply_bg_single(out, rect, p, ring, has_rings, s, bytes, line as u32);
                        }
                    }
                }
                if let (Some(c), Some(l)) = (p.underline, &l) {
                    let line_base = l.metrics().baseline;
                    let (run_base, font_size, bounds) = ul_lines
                        .get_or_insert_with(UnderlineLineCache::new)
                        .line_underline_geom(line, l, line_base, (bx0, bx1));
                    let Some((x0, x1)) = bounds.edges(origin[0], bb.x0, bb.x1) else { continue };
                    let (off, h) = crate::text::underline_metrics(font_size, s, p.underline_thickness, p.underline_offset);
                    let y = (origin[1] + run_base + off).round();
                    let mut apply_seg = |sx0: f32, sx1: f32| {
                        let sw = sx1 - sx0;
                        let found = match ul_index.as_ref() {
                            Some(index) => index.find(out, sx0, y, sw),
                            None => out.iter().position(|d| {
                                #[cfg(any(test, feature = "test-helpers"))]
                                count_link_ul_out_visit();
                                d.is_line()
                                    && (d.rect[0] - sx0).abs() < 1.5
                                    && (d.rect[2] - sw).abs() < 1.5
                                    && (d.rect[1] - y).abs() < 1.5
                            }),
                        };
                        if let Some(idx) = found {
                            out[idx].color = c;
                            out[idx].rect[3] = h;
                        } else {
                            let idx = out.len();
                            out.push(PaintedDeco { deco: Deco { rect: [sx0, y, sw, h], color: c, radius: 0.0 }, ring: None, ring_sides: None, corners: None, pattern: None, byte: bytes.0, start_byte: bytes.1, end_byte: bytes.2, line_index: line as u32, kind: crate::text::PaintedDecoKind::Line });
                            if let Some(index) = ul_index.as_mut() {
                                index.insert(idx, &out[idx]);
                            }
                        }
                    };
                    if p.underline_skip_ink.unwrap_or(true) {
                        crate::text::for_each_skip_ink_segment(l, origin, x0, x1, y, h, h, s, apply_seg);
                    } else {
                        apply_seg(x0, x1);
                    }
                }
            }
        }
    }
}

/// First non-bare pill index matching `(start, end)`, preserving `.position(...)` ordering when
/// multiple pills share the same `start` offset.
#[inline]
fn find_non_bare_pill(pills: &[crate::text::PillChip], sorted: bool, start: u32, end: u32) -> Option<usize> {
    if !sorted {
        return pills.iter().position(|p| p.bare.is_none() && p.start == start && p.end == end);
    }
    let first = pills.partition_point(|p| p.start < start);
    for (offset, p) in pills[first..].iter().enumerate() {
        if p.start != start {
            break;
        }
        if p.bare.is_none() && p.end == end {
            return Some(first + offset);
        }
    }
    None
}

/// Subslice index range of `pills` that can contain a non-empty pill wholly inside `start..end`.
#[inline]
fn piece_pill_range(pills: &[crate::text::PillChip], sorted: bool, start: usize, end: usize) -> std::ops::Range<usize> {
    if !sorted {
        return 0..pills.len();
    }
    let lo = pills.partition_point(|p| (p.start as usize) < start);
    let hi = pills[lo..].partition_point(|p| (p.start as usize) < end);
    lo..lo + hi
}

/// Candidate subslice of `spec_pills` covering `piece`, paired with its base index in `spec_pills`.
#[inline]
fn piece_pill_candidates<'a>(
    spec_pills: &'a [crate::text::PillChip],
    pills_sorted: bool,
    piece: &crate::text::Piece<'_>,
) -> (usize, &'a [crate::text::PillChip]) {
    if piece.is_whole() {
        return (0, spec_pills);
    }
    let range = piece_pill_range(spec_pills, pills_sorted, piece.start, piece.end);
    (range.start, &spec_pills[range])
}

/// Fills `orig_pill_indices` mapping piece-local (or elided) pill indices back to `spec_pills`,
/// returning `true` when indirection is needed (`elided` is `Some` or `!piece.is_whole()`).
fn fill_orig_pill_indices(
    spec_pills: &[crate::text::PillChip],
    (piece_offset, candidates): (usize, &[crate::text::PillChip]),
    piece: &crate::text::Piece<'_>,
    elided: Option<crate::runtime::Elision>,
    elided_orig_ready: &mut bool,
    orig_pill_indices: &mut rune_core::SmallVec<usize, INLINE_ORIG_PILLS>,
) -> bool {
    if let Some(e) = elided {
        if !*elided_orig_ready {
            orig_pill_indices.clear();
            for (idx, p) in spec_pills.iter().enumerate() {
                if e.pill_range(p.start as usize, p.end as usize).is_some() {
                    orig_pill_indices.push(idx);
                }
            }
            *elided_orig_ready = true;
        }
        return true;
    }
    if piece.is_whole() {
        return false;
    }
    orig_pill_indices.clear();
    for (offset, p) in candidates.iter().enumerate() {
        if piece.start <= p.start as usize && p.end as usize <= piece.end && p.start < p.end {
            orig_pill_indices.push(piece_offset + offset);
        }
    }
    true
}

/// Remaps `pills_here` through `e` onto the drawn string using an inline `SmallBuf` (zero heap
/// allocation for `pills_here.len() <= INLINE_DRAWN_PILLS`) and yields a contiguous slice to `f`.
#[inline(never)]
fn with_elided_pills_inline(
    e: crate::runtime::Elision,
    pills_here: &[crate::text::PillChip],
    f: impl FnOnce(&[crate::text::PillChip]),
) {
    let mut inline: rune_core::SmallBuf<crate::text::PillChip, INLINE_DRAWN_PILLS> = rune_core::SmallBuf::new();
    for p in pills_here {
        if let Some((start, end)) = e.pill_range(p.start as usize, p.end as usize) {
            let mut mapped = p.clone();
            mapped.start = start as u32;
            mapped.end = end as u32;
            inline.push(mapped);
        }
    }
    inline.with_slice(f);
}

/// Lookup strategy over `pill_spans` (`(span_key, orig_pill_idx)`), preserving original
/// `pill_spans` order when multiple spans match the same `orig_pill_idx`.
enum PillSpanLookup {
    Linear,
    Sorted,
    Indexed(rune_core::SmallVec<(usize, usize), INLINE_ORIG_PILLS>),
}

impl PillSpanLookup {
    fn new(pill_spans: &[(usize, usize)]) -> Self {
        if pill_spans.len() <= PILL_LOOKUP_LINEAR_MAX {
            return Self::Linear;
        }
        if pill_spans.is_sorted_by_key(|&(_, want_pi)| want_pi) {
            return Self::Sorted;
        }
        let mut order: rune_core::SmallVec<(usize, usize), INLINE_ORIG_PILLS> =
            rune_core::SmallVec::with_capacity(pill_spans.len());
        for (pos, &(_, want_pi)) in pill_spans.iter().enumerate() {
            order.push((want_pi, pos));
        }
        rune_core::sort::small_sort_unstable_by(order.as_mut_slice(), |&a, &b| a < b);
        Self::Indexed(order)
    }

    #[inline]
    fn for_each_match(&self, pill_spans: &[(usize, usize)], orig_pi: usize, mut f: impl FnMut(usize)) {
        match self {
            Self::Linear => {
                for &(k, want_pi) in pill_spans {
                    if want_pi == orig_pi {
                        f(k);
                    }
                }
            }
            Self::Sorted => {
                let first = pill_spans.partition_point(|&(_, want_pi)| want_pi < orig_pi);
                for &(k, want_pi) in &pill_spans[first..] {
                    if want_pi != orig_pi {
                        break;
                    }
                    f(k);
                }
            }
            Self::Indexed(order) => {
                let slice = order.as_slice();
                let first = slice.partition_point(|&(want_pi, _)| want_pi < orig_pi);
                for &(want_pi, pos) in &slice[first..] {
                    if want_pi != orig_pi {
                        break;
                    }
                    f(pill_spans[pos].0);
                }
            }
        }
    }
}

impl RuntimeCore {
    /// Like [`Self::span_boxes_indexed`], substituting the drawn pill chip rect(s) (including
    /// leading image/icon and horizontal padding, excluding outer margin) for any span whose
    /// `(start, end)` matches a non-bare [`PillChip`](crate::text::PillChip) on `n`.
    #[inline]
    #[doc(hidden)] pub fn link_boxes_with_pills(
        &self,
        n: &Node,
        rect: [f32; 4],
        z: f32,
        spans: impl IntoIterator<Item = (usize, u32, u32)>,
    ) -> Vec<(usize, [f32; 4])> {
        self.link_boxes_with_pills_dyn(n, rect, z, &mut spans.into_iter())
    }

    #[inline(never)]
    pub(super) fn link_boxes_with_pills_dyn(
        &self,
        n: &Node,
        rect: [f32; 4],
        z: f32,
        spans: &mut dyn Iterator<Item = (usize, u32, u32)>,
    ) -> Vec<(usize, [f32; 4])> {
        let Some(spec) = n.text_spec() else { return Vec::new() };
        if spec.positioned().is_some() {
            return self.span_boxes_indexed_dyn(n, rect, z, false, spans);
        }
        let Some(laid) = n.text_layout() else { return Vec::new() };
        let flow = laid.view();
        let s = self.env.scale;
        let [ox, oy] = super::links::origin(self.node_inset(n), spec, flow, rect, s, z);
        let px = s / z.max(1e-4);
        let spec_pills = spec.cold.pills.as_slice();
        let pills_sorted = spec_pills.len() > PILL_LOOKUP_LINEAR_MAX
            && spec_pills.is_sorted_by_key(|p| p.start);
        let mut regular: rune_core::SmallVec<(usize, u32, u32), INLINE_REGULAR_SPANS> = rune_core::SmallVec::new();
        let mut pill_spans: rune_core::SmallVec<(usize, usize), INLINE_PILL_SPANS> = rune_core::SmallVec::new();
        for (k, start, end) in spans {
            if let Some(orig_pi) = find_non_bare_pill(spec_pills, pills_sorted, start, end) {
                pill_spans.push((k, orig_pi));
            } else {
                regular.push((k, start, end));
            }
        }
        let had_regular = !regular.is_empty();
        let mut out = if had_regular {
            self.span_boxes_indexed_dyn(n, rect, z, false, &mut regular.iter().copied())
        } else {
            Vec::new()
        };
        if !pill_spans.is_empty() {
            // `pill_chip_boxes` and `Piece::pills_into` take `&mut Vec<...>` in `rune-text` (and
            // `PillChip` is neither `Copy` nor `Default`), so `found` and `piece_pills` remain
            // loop-reused `Vec`s (`piece_pills` stays unallocated on whole pieces and `lite-api`).
            // `drawn_pills` uses `SmallBuf::with_slice` inline up to `INLINE_DRAWN_PILLS` and
            // falls back to this loop-reused `Vec` above that threshold.
            let mut found = Vec::new();
            let mut piece_pills = Vec::new();
            let mut drawn_pills = Vec::new();
            let mut orig_pill_indices: rune_core::SmallVec<usize, INLINE_ORIG_PILLS> = rune_core::SmallVec::new();
            let mut elided_orig_ready = false;
            let mut pill_lookup: Option<PillSpanLookup> = None;
            for piece in flow.pieces() {
                let whole = piece.is_whole();
                let (piece_offset, candidates) = piece_pill_candidates(spec_pills, pills_sorted, &piece);
                if candidates.iter().all(|p| p.bare.is_some()) {
                    continue;
                }
                let pills_here = piece.pills_into(candidates, &mut piece_pills);
                if !whole && pills_here.iter().all(|p| p.bare.is_some()) {
                    continue;
                }
                let mut emit = |pills: &[crate::text::PillChip]| {
                    found.clear();
                    crate::text::pill_chip_boxes(piece.layout, piece.line_range(), pills, spec.style.size, s, [piece.x, piece.y], &mut found);
                    if found.is_empty() {
                        return;
                    }
                    let use_orig_map = fill_orig_pill_indices(
                        spec_pills,
                        (piece_offset, candidates),
                        &piece,
                        n.elided,
                        &mut elided_orig_ready,
                        &mut orig_pill_indices,
                    );
                    let lookup = pill_lookup.get_or_insert_with(|| PillSpanLookup::new(&pill_spans));
                    for &(local_pi, r) in &found {
                        let orig_pi = if use_orig_map {
                            let Some(&idx) = orig_pill_indices.get(local_pi) else { continue };
                            idx
                        } else {
                            local_pi
                        };
                        lookup.for_each_match(&pill_spans, orig_pi, |k| {
                            out.push((k, [ox + r[0] / px, oy + r[1] / px, ox + r[2] / px, oy + r[3] / px]));
                        });
                    }
                };
                if let Some(e) = n.elided {
                    if !pills_here.iter().any(|p| p.bare.is_none() && e.pill_range(p.start as usize, p.end as usize).is_some()) {
                        continue;
                    }
                    if pills_here.len() <= INLINE_DRAWN_PILLS {
                        with_elided_pills_inline(e, pills_here, emit);
                    } else {
                        e.pills_into(pills_here, &mut drawn_pills);
                        emit(drawn_pills.as_slice());
                    }
                } else {
                    emit(pills_here);
                }
            }
        }
        if had_regular && !pill_spans.is_empty() {
            rune_core::sort::sort_by_u64_key_stable(&mut out, |&(k, _)| k as u64);
        }
        out
    }

    /// Each inline icon of node `i` with a name or tooltip (`InlineIcon::label`,
    /// `InlineIcon::help`) or inline image with a tooltip (`InlineImage::help`): its pill's index
    /// and its box in window points (x0, y0, x1, y1), for border box `rect`.
    #[doc(hidden)] pub fn inline_icon_boxes(&self, i: usize, rect: [f32; 4]) -> Vec<(usize, [f32; 4])> {
        let n = self.tree.node(i);
        let (Some(spec), Some(laid)) = (n.text_spec(), n.text_layout()) else { return Vec::new() };
        let said = |p: &crate::text::PillChip| p.bare.as_deref().is_some_and(|b| b.help.is_some() || (b.replace.is_none() && b.label.is_some()));
        let spec_pills = spec.cold.pills.as_slice();
        if !spec_pills.iter().any(said) { return Vec::new(); }
        let pills_sorted = spec_pills.len() > PILL_LOOKUP_LINEAR_MAX
            && spec_pills.is_sorted_by_key(|p| p.start);
        let flow = laid.view();
        let s = self.env.scale;
        let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
        let ins = self.node_inset(n);
        let [ox, oy] = super::links::origin(ins, spec, flow, rect, s, z);
        let single_line = n.input.as_deref().is_some_and(|input| input.single_line);
        let scroll_x = if single_line {
            self.edit.input_scroll.get(n.path.as_str()).copied().unwrap_or(0.0) * z
        } else {
            0.0
        };
        let field_x = single_line.then(|| {
            let x0 = rect[0] + ins[0] * z;
            (x0, (rect[2] - ins[2] * z).max(x0))
        });
        let px = s / z.max(1e-4);
        let (mut out, mut found, mut piece_pills, mut drawn_pills) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut orig_pill_indices: rune_core::SmallVec<usize, INLINE_ORIG_PILLS> = rune_core::SmallVec::new();
        let mut elided_orig_ready = false;
        for piece in flow.pieces() {
            let whole = piece.is_whole();
            let (piece_offset, candidates) = piece_pill_candidates(spec_pills, pills_sorted, &piece);
            if !candidates.iter().any(said) { continue; }
            let pills_here = piece.pills_into(candidates, &mut piece_pills);
            if !whole && !pills_here.iter().any(said) { continue; }
            let mut emit = |pills: &[crate::text::PillChip]| {
                found.clear();
                crate::text::bare_icons_in_lines(piece.layout, piece.line_range(), pills, s, [piece.x, piece.y], &mut found);
                if found.is_empty() { return; }
                let use_orig_map = fill_orig_pill_indices(
                    spec_pills,
                    (piece_offset, candidates),
                    &piece,
                    n.elided,
                    &mut elided_orig_ready,
                    &mut orig_pill_indices,
                );
                for &(k, at, size) in &found {
                    if !said(&pills[k]) { continue; }
                    let k = if use_orig_map {
                        let Some(&orig) = orig_pill_indices.get(k) else { continue };
                        orig
                    } else {
                        k
                    };
                    let mut r = [
                        ox + at[0] / px - scroll_x,
                        oy + at[1] / px,
                        ox + (at[0] + size[0]) / px - scroll_x,
                        oy + (at[1] + size[1]) / px,
                    ];
                    if let Some((cx0, cx1)) = field_x {
                        r = [r[0].max(cx0), r[1].max(rect[1]), r[2].min(cx1), r[3].min(rect[3])];
                        if !(r[2] > r[0] && r[3] > r[1]) { continue; }
                    }
                    out.push((k, r));
                }
            };
            if let Some(e) = n.elided {
                if !pills_here.iter().any(|p| said(p) && e.pill_range(p.start as usize, p.end as usize).is_some()) {
                    continue;
                }
                if pills_here.len() <= INLINE_DRAWN_PILLS {
                    with_elided_pills_inline(e, pills_here, emit);
                } else {
                    e.pills_into(pills_here, &mut drawn_pills);
                    emit(drawn_pills.as_slice());
                }
            } else {
                emit(pills_here);
            }
        }
        out
    }

    /// Index of the replaced pill (`El::pill_inline_image`) in text field `i` whose inline image
    /// box contains window point `(x, y)` (shifted left by `scroll_x` window points), if any.
    #[doc(hidden)] pub fn replaced_pill_at(&self, i: usize, x: f32, y: f32, scroll_x: f32) -> Option<usize> {
        let n = self.tree.node(i);
        let spec = n.text_spec()?;
        let is_replaced = |p: &crate::text::PillChip| p.bare.as_deref().is_some_and(|b| b.replace.is_some());
        let spec_pills = spec.cold.pills.as_slice();
        if !spec_pills.iter().any(is_replaced) { return None; }
        let pills_sorted = spec_pills.len() > PILL_LOOKUP_LINEAR_MAX
            && spec_pills.is_sorted_by_key(|p| p.start);
        let laid = n.text_layout()?;
        let (rect, ux, uy) = self.unturned_box_and_point(i, x, y);
        if !ux.is_finite() || !uy.is_finite() { return None; }
        let flow = laid.view();
        let s = self.env.scale;
        let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
        let [ox, oy] = super::links::origin(self.node_inset(n), spec, flow, rect, s, z);
        let px = s / z.max(1e-4);
        if !(px > 0.0 && px.is_finite() && ox.is_finite() && oy.is_finite()) { return None; }
        let py = (uy - oy) * px;
        let margin = (spec.style.line_px() * s * 4.0).max(128.0);
        let (mut found, mut piece_pills, mut drawn_pills) = (Vec::new(), Vec::new(), Vec::new());
        let mut orig_pill_indices: rune_core::SmallVec<usize, INLINE_ORIG_PILLS> = rune_core::SmallVec::new();
        let mut elided_orig_ready = false;
        for piece in flow.pieces_in(py - margin, py + margin) {
            let whole = piece.is_whole();
            let (piece_offset, candidates) = piece_pill_candidates(spec_pills, pills_sorted, &piece);
            if !candidates.iter().any(is_replaced) { continue; }
            let pills_here = piece.pills_into(candidates, &mut piece_pills);
            if !whole && !pills_here.iter().any(is_replaced) { continue; }
            let mut hit: Option<Option<usize>> = None;
            let mut probe = |pills: &[crate::text::PillChip]| {
                found.clear();
                crate::text::bare_icons_in_lines(piece.layout, piece.line_range(), pills, s, [piece.x, piece.y], &mut found);
                for &(k, at, size) in &found {
                    if !is_replaced(&pills[k]) { continue; }
                    let r = [ox + at[0] / px - scroll_x, oy + at[1] / px, ox + (at[0] + size[0]) / px - scroll_x, oy + (at[1] + size[1]) / px];
                    if contains(r, ux, uy) {
                        hit = Some(if fill_orig_pill_indices(
                            spec_pills,
                            (piece_offset, candidates),
                            &piece,
                            n.elided,
                            &mut elided_orig_ready,
                            &mut orig_pill_indices,
                        ) {
                            orig_pill_indices.get(k).copied()
                        } else {
                            Some(k)
                        });
                        break;
                    }
                }
            };
            if let Some(e) = n.elided {
                if !pills_here.iter().any(|p| is_replaced(p) && e.pill_range(p.start as usize, p.end as usize).is_some()) {
                    continue;
                }
                if pills_here.len() <= INLINE_DRAWN_PILLS {
                    with_elided_pills_inline(e, pills_here, probe);
                } else {
                    e.pills_into(pills_here, &mut drawn_pills);
                    probe(drawn_pills.as_slice());
                }
            } else {
                probe(pills_here);
            }
            if let Some(res) = hit {
                return res;
            }
        }
        None
    }
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static LINK_LINE_END_ITEM_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LINK_BG_RUN_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LINK_BG_OUT_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LINK_UL_OUT_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
fn count_link_line_end_visits(line: &crate::text::LineView<'_>) {
    let runs = line.items().filter(|it| matches!(it, crate::text::PositionedItem::GlyphRun(_))).count();
    LINK_LINE_END_ITEM_VISITS.with(|c| c.set(c.get() + runs));
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn take_link_line_end_visits() -> usize {
    LINK_LINE_END_ITEM_VISITS.with(|c| c.replace(0))
}

#[cfg(any(test, feature = "test-helpers"))]
fn count_link_bg_run_visit() {
    LINK_BG_RUN_VISITS.with(|c| c.set(c.get() + 1));
}

#[cfg(any(test, feature = "test-helpers"))]
fn count_link_bg_out_visit() {
    LINK_BG_OUT_VISITS.with(|c| c.set(c.get() + 1));
}

#[cfg(any(test, feature = "test-helpers"))]
fn count_link_ul_out_visit() {
    LINK_UL_OUT_VISITS.with(|c| c.set(c.get() + 1));
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn take_link_deco_visits() -> (usize, usize, usize) {
    (
        LINK_BG_RUN_VISITS.with(|c| c.replace(0)),
        LINK_BG_OUT_VISITS.with(|c| c.replace(0)),
        LINK_UL_OUT_VISITS.with(|c| c.replace(0)),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        INLINE_DRAWN_PILLS, PillSpanLookup, find_non_bare_pill, piece_pill_range,
        with_elided_pills_inline,
    };
    use crate::runtime::Elision;

    fn chip(start: u32, end: u32, bare: bool) -> crate::text::PillChip {
        crate::text::PillChip {
            start,
            end,
            icon: None,
            icon_anim_rate: None,
            icon_playback: None,
            image: None,
            bg: None,
            fg: None,
            ring: None,
            radius: None,
            pad_x: None,
            margin_x: None,
            bare: bare.then(|| {
                Box::new(crate::text::BareIcon {
                    size: 12.0,
                    gap: 2.0,
                    radius: 0.0,
                    image: None,
                    replace: None,
                    label: None,
                    help: None,
                })
            }),
        }
    }

    #[test]
    fn find_non_bare_pill_matches_position_for_sorted_and_unsorted() {
        let sorted_pills = [
            chip(2, 4, true),
            chip(4, 6, true),
            chip(4, 7, false),
            chip(4, 6, false),
            chip(4, 6, false),
            chip(8, 10, false),
            chip(10, 10, false),
            chip(12, 15, true),
            chip(12, 15, false),
            chip(18, 20, false),
        ];
        assert!(sorted_pills.is_sorted_by_key(|p| p.start));
        for start in 0..=22 {
            for end in 0..=22 {
                let want = sorted_pills
                    .iter()
                    .position(|p| p.bare.is_none() && p.start == start && p.end == end);
                assert_eq!(find_non_bare_pill(&sorted_pills, true, start, end), want);
                assert_eq!(find_non_bare_pill(&sorted_pills, false, start, end), want);
            }
        }
        assert_eq!(find_non_bare_pill(&[], true, 0, 1), None);

        let mut unsorted = sorted_pills.to_vec();
        unsorted.reverse();
        assert!(!unsorted.is_sorted_by_key(|p| p.start));
        for start in 0..=22 {
            for end in 0..=22 {
                let want = unsorted
                    .iter()
                    .position(|p| p.bare.is_none() && p.start == start && p.end == end);
                assert_eq!(find_non_bare_pill(&unsorted, false, start, end), want);
            }
        }
    }

    #[test]
    fn piece_pill_range_matches_full_slice_filter() {
        let pills = [
            chip(0, 3, false),
            chip(5, 5, false),
            chip(5, 8, false),
            chip(5, 12, false),
            chip(8, 10, true),
            chip(10, 14, false),
            chip(12, 10, false),
            chip(14, 18, false),
            chip(18, 20, false),
        ];
        for ps in 0..=22 {
            for pe in 0..=22 {
                let range = piece_pill_range(&pills, true, ps, pe);
                let base = range.start;
                let got: Vec<usize> = pills[range]
                    .iter()
                    .enumerate()
                    .filter_map(|(off, p)| {
                        (ps <= p.start as usize && p.end as usize <= pe && p.start < p.end)
                            .then_some(base + off)
                    })
                    .collect();
                let want: Vec<usize> = pills
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, p)| {
                        (ps <= p.start as usize && p.end as usize <= pe && p.start < p.end)
                            .then_some(idx)
                    })
                    .collect();
                assert_eq!(got, want, "piece {ps}..{pe}");
            }
        }
    }

    #[test]
    fn pill_span_lookup_preserves_order_across_modes() {
        let cases: &[&[(usize, usize)]] = &[
            &[(9, 3), (2, 1), (4, 3)],
            &[
                (10, 0), (1, 2), (99, 2), (3, 2), (4, 5), (5, 7),
                (6, 7), (7, 9), (8, 11), (9, 12),
            ],
            &[
                (50, 5), (10, 2), (40, 5), (20, 1), (30, 5), (60, 2),
                (70, 9), (80, 0), (90, 4), (100, 2),
            ],
            &[
                (0, 7), (1, 2), (2, 7), (3, 0), (4, 15), (5, 2),
                (6, 7), (7, 11), (8, 4), (9, 2), (10, 9), (11, 1),
                (12, 15), (13, 3), (14, 7), (15, 6), (16, 12), (17, 2),
                (18, 14), (19, 8), (20, 5), (21, 10), (22, 13), (23, 0),
            ],
        ];
        for (ci, spans) in cases.iter().enumerate() {
            let lookup = PillSpanLookup::new(spans);
            match ci {
                0 => assert!(matches!(lookup, PillSpanLookup::Linear)),
                1 => assert!(matches!(lookup, PillSpanLookup::Sorted)),
                _ => assert!(matches!(lookup, PillSpanLookup::Indexed(_))),
            }
            for orig_pi in 0..=18 {
                let mut got = Vec::new();
                lookup.for_each_match(spans, orig_pi, |k| got.push(k));
                let want: Vec<usize> = spans
                    .iter()
                    .filter_map(|&(k, w)| (w == orig_pi).then_some(k))
                    .collect();
                assert_eq!(got, want, "case {ci} orig_pi {orig_pi}");
            }
        }
    }

    #[test]
    fn with_elided_pills_inline_matches_elision_pills_into() {
        let e = Elision::new(10, 20, 3);
        let all: Vec<_> = (0..INLINE_DRAWN_PILLS)
            .map(|i| {
                let s = (i as u32) * 3;
                chip(s, s + 2, i % 3 == 0)
            })
            .collect();
        for count in [0, 1, 6, INLINE_DRAWN_PILLS] {
            let slice = &all[..count];
            let mut expected = Vec::new();
            e.pills_into(slice, &mut expected);
            let want: Vec<_> = expected
                .iter()
                .map(|p| (p.start, p.end, p.bare.is_some()))
                .collect();
            let mut got = Vec::new();
            with_elided_pills_inline(e, slice, |drawn| {
                got.extend(drawn.iter().map(|p| (p.start, p.end, p.bare.is_some())));
            });
            assert_eq!(got, want, "count {count}");
        }
    }
}
