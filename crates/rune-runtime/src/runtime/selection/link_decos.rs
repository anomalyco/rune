//! Link hover, press and focus decorations: indexed background, ring, line-metric and
//! underline updates over the frame's `PaintedDeco` scratch buffer.

#[doc(hidden)] pub mod deco_index;
#[doc(hidden)] pub mod line_metrics;

use super::*;
use crate::text::LinkPaint;
use deco_index::{BgIndex, UnderlineIndex, apply_bg_single};
use line_metrics::{LineMetricsCache, collect_shifted_baselines, dominant_baseline, scan_line_metrics};

/// Line boxes of bytes `start..end` in layout device px, with each box's line index.
#[doc(hidden)] pub fn boxes(layout: &BrokenParagraph, len: usize, start: u32, end: u32) -> Vec<(crate::text::BoundingBox, usize)> {
    let (a, b) = ((start as usize).min(len), (end as usize).min(len));
    crate::text::range_boxes(layout, a, b, false)
}

const INLINE_LINK_FX: usize = 8;
const INLINE_UL_LINES: usize = 8;
const INLINE_REGULAR_SPANS: usize = 16;
const INLINE_PILL_SPANS: usize = 8;

type LinkFxItem = (u32, u32, LinkPaint, f32, bool);
type LinkBoxRow = (u32, u32, LinkPaint, f32, bool, Vec<(crate::text::BoundingBox, usize)>);

struct UnderlineLineEntry {
    line: usize,
    end: f32,
    shifted: Vec<(f32, f32, f32)>,
}

/// Per-line underline cache combining `line_end` and shifted-baseline runs: stores up to
/// `INLINE_UL_LINES` distinct lines inline on the stack before spilling once to a single `HashMap`.
enum UnderlineLineCache {
    Inline { buf: [Option<UnderlineLineEntry>; INLINE_UL_LINES], len: usize },
    Heap(HashMap<usize, (f32, Vec<(f32, f32, f32)>)>),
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
    ) -> (f32, f32) {
        match self {
            Self::Inline { buf, len } => {
                for entry in buf[..*len].iter().flatten() {
                    if entry.line == line {
                        return (dominant_baseline(&entry.shifted, line_base, bx.0, bx.1), entry.end);
                    }
                }
                let (end, shifted) = compute_underline_line(l, line_base);
                let run_base = dominant_baseline(&shifted, line_base, bx.0, bx.1);
                if *len < INLINE_UL_LINES {
                    buf[*len] = Some(UnderlineLineEntry { line, end, shifted });
                    *len += 1;
                } else {
                    self.spill_insert(line, end, shifted);
                }
                (run_base, end)
            }
            Self::Heap(map) => {
                let (end, shifted) = map.entry(line).or_insert_with(|| compute_underline_line(l, line_base));
                (dominant_baseline(shifted, line_base, bx.0, bx.1), *end)
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn spill_insert(&mut self, line: usize, end: f32, shifted: Vec<(f32, f32, f32)>) {
        let mut map = HashMap::default();
        if let Self::Inline { buf, len } = self {
            map.reserve(INLINE_UL_LINES * 2);
            for entry in buf[..*len].iter_mut().filter_map(Option::take) {
                map.insert(entry.line, (entry.end, entry.shifted));
            }
        }
        map.insert(line, (end, shifted));
        *self = Self::Heap(map);
    }
}

fn compute_underline_line(l: &crate::text::LineView<'_>, line_base: f32) -> (f32, Vec<(f32, f32, f32)>) {
    let shifted = collect_shifted_baselines(l, line_base);
    #[cfg(any(test, feature = "test-helpers"))]
    count_link_line_end_visits(l);
    (crate::text::line_end(l), shifted)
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
        self.0.iter().any(|(a, b, p, _, _)| byte >= *a && byte < *b && p.underline.is_some_and(|c| c.a > 0.0))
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
                    let (run_base, end) = ul_lines
                        .get_or_insert_with(UnderlineLineCache::new)
                        .line_underline_geom(line, l, line_base, (bx0, bx1));
                    let y = (origin[1] + run_base + 2.0 * s).round();
                    let (x0, x1) = crate::text::underline_edges_with_end(end, origin[0], bb.x0, bb.x1);
                    let w = x1 - x0;
                    let found = match ul_index.as_ref() {
                        Some(index) => index.find(out, x0, y, w),
                        None => out.iter().position(|d| {
                            #[cfg(any(test, feature = "test-helpers"))]
                            count_link_ul_out_visit();
                            d.is_line()
                                && (d.rect[0] - x0).abs() < 1.5
                                && (d.rect[2] - w).abs() < 1.5
                                && (d.rect[1] - y).abs() < 1.5
                        }),
                    };
                    if let Some(idx) = found {
                        out[idx].color = c;
                    } else {
                        let idx = out.len();
                        out.push(PaintedDeco { deco: Deco { rect: [x0, y, w, s.max(1.0)], color: c, radius: 0.0 }, ring: None, ring_sides: None, corners: None, pattern: None, byte: bytes.0, start_byte: bytes.1, end_byte: bytes.2, line_index: line as u32, kind: crate::text::PaintedDecoKind::Line });
                        if let Some(index) = ul_index.as_mut() {
                            index.insert(idx, &out[idx]);
                        }
                    }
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
        let mut regular: rune_core::SmallVec<(usize, u32, u32), INLINE_REGULAR_SPANS> = rune_core::SmallVec::new();
        let mut pill_spans: rune_core::SmallVec<(usize, usize), INLINE_PILL_SPANS> = rune_core::SmallVec::new();
        for (k, start, end) in spans {
            if let Some(orig_pi) = spec.cold.pills.iter().position(|p| p.bare.is_none() && p.start == start && p.end == end) {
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
            let mut found = Vec::new();
            let mut piece_pills = Vec::new();
            let mut drawn_pills = Vec::new();
            for piece in flow.pieces() {
                let pills_here = piece.pills_into(&spec.cold.pills, &mut piece_pills);
                if pills_here.iter().all(|p| p.bare.is_some()) {
                    continue;
                }
                let pills = if let Some(e) = n.elided {
                    e.pills_into(pills_here, &mut drawn_pills);
                    if drawn_pills.iter().all(|p| p.bare.is_some()) {
                        continue;
                    }
                    drawn_pills.as_slice()
                } else {
                    pills_here
                };
                found.clear();
                crate::text::pill_chip_boxes(piece.layout, piece.line_range(), pills, spec.style.size, s, [piece.x, piece.y], &mut found);
                for &(local_pi, r) in &found {
                    let orig_pi = if let Some(e) = n.elided {
                        let Some((idx, _)) = spec.cold.pills.iter().enumerate()
                            .filter(|(_, p)| e.pill_range(p.start as usize, p.end as usize).is_some())
                            .nth(local_pi)
                        else { continue };
                        idx
                    } else if piece.is_whole() {
                        local_pi
                    } else {
                        let Some((idx, _)) = spec.cold.pills.iter().enumerate()
                            .filter(|(_, p)| piece.start <= p.start as usize && p.end as usize <= piece.end && p.start < p.end)
                            .nth(local_pi)
                        else { continue };
                        idx
                    };
                    for &(k, want_pi) in &pill_spans {
                        if want_pi == orig_pi {
                            out.push((k, [ox + r[0] / px, oy + r[1] / px, ox + r[2] / px, oy + r[3] / px]));
                        }
                    }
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
        if !spec.cold.pills.iter().any(said) { return Vec::new(); }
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
        for piece in flow.pieces() {
            let pills_here = piece.pills_into(&spec.cold.pills, &mut piece_pills);
            if !pills_here.iter().any(said) { continue; }
            let pills = if let Some(e) = n.elided {
                e.pills_into(pills_here, &mut drawn_pills);
                if !drawn_pills.iter().any(said) { continue; }
                drawn_pills.as_slice()
            } else {
                pills_here
            };
            found.clear();
            crate::text::bare_icons_in_lines(piece.layout, piece.line_range(), pills, s, [piece.x, piece.y], &mut found);
            for &(k, at, size) in &found {
                if !said(&pills[k]) { continue; }
                // Elided and per-paragraph layouts index their own pill slice; map back to spec.
                let k = if let Some(e) = n.elided {
                    let Some((orig, _)) = spec.cold.pills.iter().enumerate()
                        .filter(|(_, p)| e.pill_range(p.start as usize, p.end as usize).is_some())
                        .nth(k)
                    else { continue };
                    orig
                } else if piece.is_whole() {
                    k
                } else {
                    let start = piece.content(pills[k].start as usize) as u32;
                    let Some(k) = spec.cold.pills.iter().position(|p| p.start == start && said(p)) else { continue };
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
        }
        out
    }

    /// Index of the replaced pill (`El::pill_inline_image`) in text field `i` whose inline image
    /// box contains window point `(x, y)` (shifted left by `scroll_x` window points), if any.
    #[doc(hidden)] pub fn replaced_pill_at(&self, i: usize, x: f32, y: f32, scroll_x: f32) -> Option<usize> {
        let n = self.tree.node(i);
        let spec = n.text_spec()?;
        let is_replaced = |p: &crate::text::PillChip| p.bare.as_deref().is_some_and(|b| b.replace.is_some());
        if !spec.cold.pills.iter().any(is_replaced) { return None; }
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
        for piece in flow.pieces_in(py - margin, py + margin) {
            let pills_here = piece.pills_into(&spec.cold.pills, &mut piece_pills);
            if !pills_here.iter().any(is_replaced) { continue; }
            let pills = if let Some(e) = n.elided {
                e.pills_into(pills_here, &mut drawn_pills);
                if !drawn_pills.iter().any(is_replaced) { continue; }
                drawn_pills.as_slice()
            } else {
                pills_here
            };
            found.clear();
            crate::text::bare_icons_in_lines(piece.layout, piece.line_range(), pills, s, [piece.x, piece.y], &mut found);
            for &(k, at, size) in &found {
                if !is_replaced(&pills[k]) { continue; }
                let r = [ox + at[0] / px - scroll_x, oy + at[1] / px, ox + (at[0] + size[0]) / px - scroll_x, oy + (at[1] + size[1]) / px];
                if contains(r, ux, uy) {
                    if let Some(e) = n.elided {
                        return spec.cold.pills.iter().enumerate()
                            .filter(|(_, p)| e.pill_range(p.start as usize, p.end as usize).is_some())
                            .nth(k)
                            .map(|(orig, _)| orig);
                    }
                    if piece.is_whole() { return Some(k); }
                    let start = piece.content(pills[k].start as usize) as u32;
                    return spec.cold.pills.iter().position(|p| p.start == start && is_replaced(p));
                }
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
