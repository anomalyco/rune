//! Rich text block/line fills, span decorations, pills, inline icons/images and highlights.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::{IconPaint, *};

/// Destination rect (device px) for an inline or pill image of native size `size` fitted inside
/// `[at[0], at[1], drawn[0], drawn[1]]`, where `at` is the unglided resting origin before adding
/// sub-pixel translation `glide`. At rest and under 1:1 rigid translation, near-1:1 sizes snap
/// to exact native texels and the unglided origin snaps onto the 1/64-quantised device grid
/// (against `0.0` because `base_rest` comes from the integer-rounded box origin `r.round()`);
/// adding `glide` afterwards keeps stationary axes bit-identical to rest while gliding axes
/// translate continuously sub-pixel in lockstep with surrounding glyphs.
fn inline_image_rect(at: [f32; 2], glide: [f32; 2], drawn: [f32; 2], size: [f32; 2], resting: bool) -> [f32; 4] {
    let [w, h] = size;
    let k = (drawn[0] / w).min(drawn[1] / h);
    let (dw, dh) = if resting && (w * k - w).abs() < 0.05 && (h * k - h).abs() < 0.05 {
        (w, h)
    } else {
        (w * k, h * k)
    };
    let (x, y) = (at[0] + (drawn[0] - dw) * 0.5, at[1] + (drawn[1] - dh) * 0.5);
    if resting {
        [on_grid(x, 0.0, 0.0) + glide[0], on_grid(y, 0.0, 0.0) + glide[1], dw, dh]
    } else {
        [x + glide[0], y + glide[1], dw, dh]
    }
}

#[allow(clippy::too_many_arguments)]
fn place_inline_image(
    images: &mut crate::pixels::ImageAtlas, paint: &mut paint_state::PaintState, instances: &mut Vec<Instance>,
    pixels: &crate::pixels::Pixels, rect: [f32; 4], radii: [f32; 4], o: f32, now: f64,
    clip: [f32; 4], fade: [f32; 4], shown: [f32; 2], shown_x: [f32; 2], inline_image_wake: &mut Option<f64>,
    invert: bool,
) {
    if o <= 0.0 {
        return;
    }
    let visible = shown_x[1] > shown_x[0] && shown[1] > shown[0]
        && rect[2] > 0.0 && rect[3] > 0.0
        && rect[0] + rect[2] > shown_x[0] && rect[0] < shown_x[1]
        && rect[1] + rect[3] > shown[0] && rect[1] < shown[1];
    if visible {
        if let Some((image, next)) = images.place_at(pixels, [rect[2], rect[3]], Some(now)) {
            if let Some(at) = next {
                paint.fast.or_insert().had_unkeepable_image = true;
                *inline_image_wake = Some(inline_image_wake.map_or(at, |prev| prev.min(at)));
            }
            let mut flags = placed_image_flags(&image);
            if invert {
                flags |= crate::render::shader_consts::IMAGE_FLAG_INVERT;
            }
            instances.push(Instance {
                rect,
                radii,
                fill: [0.0, 0.0, 0.0, o],
                border: [0.0; 4],
                params: [image.page as f32, KIND_IMAGE, flags as f32, 1.0],
                uv: image.rect.map(|v| v as f32),
                clip,
                fade: crate::render::pack_fade(fade, clip, clip),
            });
            return;
        }
        paint.fast.or_insert().had_unkeepable_image = true;
    }
}

#[doc(hidden)] pub fn instance(leaf: &TextLeaf, d: &PaintedDeco, rect: [f32; 4], alpha: f32) -> Instance {
    let opacity = leaf.o * alpha;
    let c = premul(d.color, opacity, leaf.srgb);
    if let Some(pat) = d.pattern {
        return deco_line_inst(rect, c, pat, leaf.clip, leaf.fade);
    }
    let mut inst = rect_inst(rect, c, d.radius, leaf.clip, leaf.fade);
    if let Some(corners) = d.corners {
        let half = rect[2].min(rect[3]) * 0.5;
        inst.radii = corners.map(|r| r.min(half));
    }
    if let Some((rc, rw)) = d.ring {
        inst.border = premul(rc, opacity, leaf.srgb);
        inst.params[0] = rw;
        // The ring hides the chip's fill by its own alpha.
        inst.params[3] = opacity;
        if let Some(sides) = d.ring_sides {
            inst.uv = sides;
        }
    }
    inst
}

type DecoOverride = (u32, u32, Option<crate::text::TextDecoration>);

#[inline]
fn deco_line_role(line: crate::text::DecorationLine) -> &'static str {
    match line {
        crate::text::DecorationLine::Underline => "underline",
        crate::text::DecorationLine::Strikethrough => "strikethrough",
        crate::text::DecorationLine::Overline => "overline",
    }
}

fn clip_overrides_to_piece(
    overrides: &[DecoOverride],
    piece: &crate::text::Piece<'_>,
    drawn_len: usize,
) -> Vec<DecoOverride> {
    if overrides.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(overrides.len());
    for &(a, b, rep) in overrides {
        let (a, b) = ((a as usize).min(drawn_len), (b as usize).min(drawn_len));
        if a >= b { continue; }
        if piece.is_whole() {
            out.push((a as u32, b as u32, rep));
        } else if let Some((sa, sb)) = piece.clip(a, b) && sa < sb {
            out.push((sa as u32, sb as u32, rep));
        }
    }
    out
}

fn for_each_uncovered(start: u32, end: u32, overrides: &[DecoOverride], mut emit: impl FnMut(u32, u32)) {
    if start >= end { return; }
    let mut segs = vec![(start, end)];
    for &(oa, ob, _) in overrides {
        if oa >= ob || ob <= start || oa >= end { continue; }
        let mut next = Vec::with_capacity(segs.len() + 1);
        for (sa, sb) in segs {
            if ob <= sa || oa >= sb {
                next.push((sa, sb));
            } else {
                if sa < oa { next.push((sa, oa)); }
                if ob < sb { next.push((ob, sb)); }
            }
        }
        segs = next;
        if segs.is_empty() { return; }
    }
    for (sa, sb) in segs {
        emit(sa, sb);
    }
}

fn subtract_colored_ranges(
    ranges: &[(u32, u32, Option<Color>)],
    overrides: &[DecoOverride],
) -> Vec<(u32, u32, Option<Color>)> {
    let mut out = Vec::with_capacity(ranges.len());
    for &(s, e, c) in ranges {
        for_each_uncovered(s, e, overrides, |a, b| out.push((a, b, c)));
    }
    out
}

fn subtract_text_decorations(
    decos: &[crate::text::TextDecoration],
    overrides: &[DecoOverride],
) -> Vec<crate::text::TextDecoration> {
    let mut out = Vec::with_capacity(decos.len());
    for &d in decos {
        for_each_uncovered(d.start, d.end, overrides, |a, b| {
            out.push(d.with_range(a as usize..b as usize));
        });
    }
    out
}

fn strip_span_underlines(spans: &[crate::text::Span], overrides: &[DecoOverride]) -> Vec<crate::text::Span> {
    let mut out = Vec::with_capacity(spans.len());
    let mut cuts = Vec::new();
    for sp in spans {
        if sp.underline.is_none()
            || sp.start >= sp.end
            || !overrides.iter().any(|&(oa, ob, _)| oa < sp.end && sp.start < ob)
        {
            out.push(sp.clone());
            continue;
        }
        cuts.clear();
        cuts.push(sp.start);
        cuts.push(sp.end);
        for &(oa, ob, _) in overrides {
            if oa > sp.start && oa < sp.end { cuts.push(oa); }
            if ob > sp.start && ob < sp.end { cuts.push(ob); }
        }
        cuts.sort_unstable();
        cuts.dedup();
        for pair in cuts.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if a >= b { continue; }
            let mut sub = sp.clone();
            sub.start = a;
            sub.end = b;
            if overrides.iter().any(|&(oa, ob, _)| oa <= a && b <= ob) {
                sub.underline = None;
            }
            out.push(sub);
        }
    }
    out
}

impl PaintContentTextDecoCoreExt for RuntimeCore {
    #[inline]
    fn deco_needs_sort(spec: &crate::el::TextSpec) -> bool {
        !spec.cold.rings.is_empty()
            || spec.cold.highlights.iter().any(|h| h.ring.is_some())
            || spec.cold.pills.iter().any(|p| p.ring.is_some())
            || spec.cold.span_boxes.iter().any(|b| b.style.border_ring().is_some())
    }

    #[inline]
    fn deco_sort_key(d: &PaintedDeco) -> u8 {
        if d.is_line() { 2 } else { u8::from(d.ring.is_some()) }
    }

    /// Populates `deco_scratch`, `pill_icons_scratch`, `pill_images_scratch`, and
    /// `bare_all_scratch` for node `i`'s visible `rows`. When `meta` is `Some` (snapshot mode),
    /// records a parallel `(role, decoration_style)` pair per `deco_scratch` entry; passing `None`
    /// on live paint incurs zero allocations. Returns `false` when node `i` has no laid-out text.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::type_complexity)]
    fn collect_text_decorations(
        &mut self, i: usize, s: f32, color: Color, base_d_origin: [f32; 2],
        rows: &std::ops::Range<f32>, link_fx: &links::LinkFx,
        mut meta: Option<&mut Vec<(&'static str, Option<crate::DecorationStyle>)>>,
    ) -> bool {
        let n = self.tree.node(i);
        let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) else { return false };
        let flow = laid.view();
        let clen = spec.display_str(n.input.as_deref()).len();
        let drawn_len = n.elided.map_or(clen, |e| e.drawn_len(clen));
        self.paint.deco_scratch.clear();
        self.paint.pill_icons_scratch.clear();
        self.paint.pill_images_scratch.clear();
        self.paint.bare_all_scratch.clear();
        let mut overrides = Vec::new();
        if link_fx.has_decoration_override() {
            link_fx.collect_decoration_overrides(&mut overrides);
        }
        let has_pills = !spec.cold.pills.is_empty();
        let has_span_boxes = !spec.cold.span_boxes.is_empty();
        let has_rings = !spec.cold.rings.is_empty();
        let needs_span_decos = !spec.spans.is_empty()
            && !spec.spans.proof().is_paint_only()
            && !flow.span_proof().is_some_and(crate::text::SpanProof::is_paint_only);
        if has_pills || has_span_boxes || has_rings || needs_span_decos {
            let pill_bg = spec.cold.pill_colors.map_or(spec.rich_style().link.alpha(0.2), |(bg, _)| bg);
            for piece in flow.pieces_in(rows.start, rows.end) {
                let layout = piece.layout;
                let lines = piece.line_range();
                let d_origin = [base_d_origin[0] + piece.x, base_d_origin[1] + piece.y];
                let from = self.paint.deco_scratch.len();
                let icons_from = self.paint.pill_icons_scratch.len();
                let images_from = self.paint.pill_images_scratch.len();
                // Elided text draws its decorations and pills over the drawn string's offsets.
                let pills_here = if has_pills {
                    piece.pills_into(&spec.cold.pills, &mut self.paint.piece_pills_scratch)
                } else {
                    &[]
                };
                let drawn_pills = (!pills_here.is_empty()).then_some(pills_here).and_then(|ph| n.elided.map(|e| e.pills(ph)));
                let pills = drawn_pills.as_deref().unwrap_or(pills_here);
                if !pills.is_empty() {
                    crate::text::pill_chips_with_images_in_lines(
                        layout, lines.clone(), pills, spec.style.size, s, d_origin, pill_bg,
                        &mut self.paint.deco_scratch, &mut self.paint.pill_icons_scratch, &mut self.paint.pill_images_scratch,
                    );
                    if let Some(m) = meta.as_mut() { m.resize(self.paint.deco_scratch.len(), ("span_background", None)); }
                }
                if has_span_boxes {
                    let span_boxes_here = piece.span_boxes_into(&spec.cold.span_boxes, &mut self.paint.piece_span_boxes_scratch);
                    let drawn_boxes = (!span_boxes_here.is_empty()).then_some(span_boxes_here).and_then(|sb| n.elided.map(|e| e.span_boxes(sb)));
                    crate::text::span_box_decorations_in_lines(
                        layout, lines.clone(), drawn_boxes.as_deref().unwrap_or(span_boxes_here),
                        spec.style.size, s, d_origin, &mut self.paint.deco_scratch,
                    );
                    if let Some(m) = meta.as_mut() { m.resize(self.paint.deco_scratch.len(), ("span_background", None)); }
                }
                if needs_span_decos || has_rings {
                    let before_spans = self.paint.deco_scratch.len();
                    let spans_here = piece.spans_into(&spec.spans, &mut self.paint.piece_spans_scratch);
                    let drawn_spans = n.elided.map(|e| e.spans(spans_here));
                    let raw_spans = drawn_spans.as_deref().unwrap_or(spans_here);
                    let stripped_spans = if !overrides.is_empty() && raw_spans.iter().any(|sp| sp.underline.is_some()) {
                        let po = clip_overrides_to_piece(&overrides, &piece, drawn_len);
                        (!po.is_empty()).then(|| strip_span_underlines(raw_spans, &po))
                    } else {
                        None
                    };
                    let spans = stripped_spans.as_deref().unwrap_or(raw_spans);
                    let drawn_rings = n.elided.map(|e| e.rings(&spec.cold.rings));
                    self.text.decorations_with_rings_in_lines(
                        layout, lines.clone(), spans, drawn_rings.as_deref().unwrap_or(&spec.cold.rings),
                        spec.cold.span_radius, s, d_origin, &mut self.paint.deco_scratch,
                    );
                    if let Some(m) = meta.as_mut() {
                        for d in &self.paint.deco_scratch[before_spans..] {
                            m.push(if d.is_line() { ("underline", Some(crate::DecorationStyle::Solid)) } else { ("span_background", None) });
                        }
                    }
                }
                if !piece.is_whole() {
                    let base_line = flow.piece_line_offset(&piece) as u32;
                    for d in &mut self.paint.deco_scratch[from..] {
                        d.byte = piece.content(d.byte as usize) as u32;
                        d.start_byte = piece.content(d.start_byte as usize) as u32;
                        d.end_byte = piece.content(d.end_byte as usize) as u32;
                        d.line_index += base_line;
                    }
                    for pi in &mut self.paint.pill_icons_scratch[icons_from..] {
                        pi.start = piece.content(pi.start as usize) as u32;
                    }
                    for img in &mut self.paint.pill_images_scratch[images_from..] {
                        img.3 = piece.content(img.3 as usize) as u32;
                    }
                }
                if !pills.is_empty() {
                    if n.elided.is_none() && piece.is_whole() {
                        crate::text::bare_icons_in_lines(layout, lines.clone(), pills, s, d_origin, &mut self.paint.bare_all_scratch);
                    } else {
                        self.paint.bare_scratch.clear();
                        crate::text::bare_icons_in_lines(layout, lines.clone(), pills, s, d_origin, &mut self.paint.bare_scratch);
                        for &(k, at, px) in &self.paint.bare_scratch {
                            if let Some((orig_idx, _)) = spec.cold.pills.iter().enumerate().filter(|(_, p)| {
                                if let Some(e) = n.elided {
                                    e.pill_range(p.start as usize, p.end as usize).is_some()
                                } else {
                                    piece.start <= p.start as usize && p.end as usize <= piece.end && p.start < p.end
                                }
                            }).nth(k) {
                                self.paint.bare_all_scratch.push((orig_idx, at, px));
                            }
                        }
                    }
                }
            }
            self.paint.piece_pills_scratch.clear();
            self.paint.piece_span_boxes_scratch.clear();
        }
        if !spec.cold.highlights.is_empty() {
            let drawn = n.elided.map(|e| e.highlights(&spec.cold.highlights));
            self.text.highlight_decorations_flow(
                flow, drawn.as_deref().unwrap_or(&spec.cold.highlights), drawn_len, s,
                base_d_origin, rows.clone(), &mut self.paint.deco_scratch,
            );
            if let Some(m) = meta.as_mut() { m.resize(self.paint.deco_scratch.len(), ("highlight", None)); }
        }
        if !link_fx.is_empty()
            || !spec.cold.strikes.is_empty()
            || !spec.cold.double_strikes.is_empty()
            || !spec.cold.double_underlines.is_empty()
            || !spec.cold.overlines.is_empty()
            || !spec.cold.text_decorations.is_empty()
        {
            if let crate::text::TextFlow::Custom(custom) = flow {
                let max_lines = spec.max_lines as usize;
                let range_sets = [
                    (&spec.cold.double_underlines, crate::text::DecorationLine::Underline, crate::DecorationStyle::Double, "underline"),
                    (&spec.cold.strikes, crate::text::DecorationLine::Strikethrough, crate::DecorationStyle::Solid, "strikethrough"),
                    (&spec.cold.double_strikes, crate::text::DecorationLine::Strikethrough, crate::DecorationStyle::Double, "strikethrough"),
                    (&spec.cold.overlines, crate::text::DecorationLine::Overline, crate::DecorationStyle::Solid, "overline"),
                ];
                for (ranges, line_kind, style, role) in range_sets {
                    if ranges.is_empty() {
                        continue;
                    }
                    let drawn = n.elided.map(|e| e.strikes(ranges));
                    let base = drawn.as_deref().unwrap_or(ranges);
                    let filtered = (!overrides.is_empty()).then(|| subtract_colored_ranges(base, &overrides));
                    for &(start, end, opt_color) in filtered.as_deref().unwrap_or(base) {
                        let mut deco = crate::text::TextDecoration::new(start as usize..end as usize, line_kind).style(style);
                        if let Some(c) = opt_color {
                            deco = deco.color(c);
                        }
                        self.text.styled_decorations_custom(
                            custom,
                            max_lines,
                            std::slice::from_ref(&deco),
                            color,
                            s,
                            base_d_origin,
                            rows.clone(),
                            &mut self.paint.deco_scratch,
                        );
                    }
                    if let Some(m) = meta.as_mut() {
                        m.resize(self.paint.deco_scratch.len(), (role, Some(style)));
                    }
                }
                if !spec.cold.text_decorations.is_empty() {
                    let drawn = n.elided.map(|e| e.text_decorations(&spec.cold.text_decorations));
                    let base = drawn.as_deref().unwrap_or(&spec.cold.text_decorations);
                    let filtered = (!overrides.is_empty()).then(|| subtract_text_decorations(base, &overrides));
                    let slice = filtered.as_deref().unwrap_or(base);
                    if let Some(m) = meta.as_mut() {
                        for d in slice {
                            self.text.styled_decorations_custom(
                                custom, max_lines, std::slice::from_ref(d), color, s,
                                base_d_origin, rows.clone(), &mut self.paint.deco_scratch,
                            );
                            m.resize(self.paint.deco_scratch.len(), (deco_line_role(d.decoration_line()), Some(d.decoration_style())));
                        }
                    } else if !slice.is_empty() {
                        self.text.styled_decorations_custom(
                            custom, max_lines, slice, color, s,
                            base_d_origin, rows.clone(), &mut self.paint.deco_scratch,
                        );
                    }
                }
                for &(oa, ob, rep) in &overrides {
                    let Some(d) = rep else { continue };
                    let (a, b) = ((oa as usize).min(drawn_len), (ob as usize).min(drawn_len));
                    if a >= b { continue; }
                    let d = d.with_range(a..b);
                    self.text.styled_decorations_custom(
                        custom, max_lines, std::slice::from_ref(&d), color, s,
                        base_d_origin, rows.clone(), &mut self.paint.deco_scratch,
                    );
                    if let Some(m) = meta.as_mut() {
                        m.resize(self.paint.deco_scratch.len(), (deco_line_role(d.decoration_line()), Some(d.decoration_style())));
                    }
                }
            } else {
                for piece in flow.pieces_in(rows.start, rows.end) {
                    let lines = piece.line_range();
                    let d_origin = [base_d_origin[0] + piece.x, base_d_origin[1] + piece.y];
                    let strikes = piece.strikes(&spec.cold.strikes);
                    let double_strikes = piece.double_strikes(&spec.cold.double_strikes);
                    let double_underlines = piece.double_underlines(&spec.cold.double_underlines);
                    let overlines = piece.overlines(&spec.cold.overlines);
                    let styled_decos = piece.text_decorations(&spec.cold.text_decorations);
                    let from = self.paint.deco_scratch.len();
                    // Run link hover/focus/press updates before range line decorations so a hovered link
                    // only recolors resting `Span::underline` rects and never one half of a double line.
                    link_fx.decos_piece(&piece, drawn_len, s, d_origin, &mut self.paint.deco_scratch);
                    if let Some(m) = meta.as_mut() {
                        for d in &self.paint.deco_scratch[from..] {
                            m.push(if d.is_line() { ("underline", Some(crate::DecorationStyle::Solid)) } else { ("span_background", None) });
                        }
                    }
                    let piece_overrides = clip_overrides_to_piece(&overrides, &piece, drawn_len);
                    let has_piece_rep = piece_overrides.iter().any(|(_, _, r)| r.is_some());
                    if !strikes.is_empty()
                        || !double_strikes.is_empty()
                        || !double_underlines.is_empty()
                        || !overlines.is_empty()
                        || !styled_decos.is_empty()
                        || has_piece_rep
                    {
                        let spans_here: &[crate::text::Span] = if let Some(cspans) = spec.spans.as_color_spans() {
                            self.paint.piece_spans_scratch.clear();
                            if piece.is_whole() {
                                self.paint.piece_spans_scratch.extend(cspans.iter().copied().map(crate::text::ColorSpan::to_span));
                            } else {
                                let (a, b) = (piece.start, piece.end);
                                let first = cspans.partition_point(|s| (s.end as usize) <= a);
                                for &s in &cspans[first..] {
                                    if (s.start as usize) >= b {
                                        break;
                                    }
                                    if a < s.end as usize {
                                        let start = piece.shaped((s.start as usize).max(a)) as u32;
                                        let end = piece.shaped((s.end as usize).min(b)) as u32;
                                        self.paint.piece_spans_scratch.push(crate::text::ColorSpan::new(start, end, s.color).to_span());
                                    }
                                }
                            }
                            self.paint.piece_spans_scratch.as_slice()
                        } else {
                            piece.spans_into(&spec.spans, &mut self.paint.piece_spans_scratch)
                        };
                        let drawn_spans = n.elided.map(|e| e.spans(spans_here));
                        let spans = drawn_spans.as_deref().unwrap_or(spans_here);
                        if !double_underlines.is_empty() {
                            let drawn = n.elided.map(|e| e.double_underlines(&double_underlines));
                            let base = drawn.as_deref().unwrap_or(&double_underlines);
                            let cut = (!piece_overrides.is_empty()).then(|| subtract_colored_ranges(base, &piece_overrides));
                            let slice = cut.as_deref().unwrap_or(base);
                            if !slice.is_empty() {
                                self.text.double_underline_decorations_in_lines(piece.layout, lines.clone(), spans, slice, color, s, d_origin, &mut self.paint.deco_scratch);
                                if let Some(m) = meta.as_mut() { m.resize(self.paint.deco_scratch.len(), ("underline", Some(crate::DecorationStyle::Double))); }
                            }
                        }
                        if !strikes.is_empty() {
                            let drawn = n.elided.map(|e| e.strikes(&strikes));
                            let base = drawn.as_deref().unwrap_or(&strikes);
                            let cut = (!piece_overrides.is_empty()).then(|| subtract_colored_ranges(base, &piece_overrides));
                            let slice = cut.as_deref().unwrap_or(base);
                            if !slice.is_empty() {
                                self.text.strike_decorations_in_lines(piece.layout, lines.clone(), spans, slice, color, s, d_origin, &mut self.paint.deco_scratch);
                                if let Some(m) = meta.as_mut() { m.resize(self.paint.deco_scratch.len(), ("strikethrough", Some(crate::DecorationStyle::Solid))); }
                            }
                        }
                        if !double_strikes.is_empty() {
                            let drawn = n.elided.map(|e| e.double_strikes(&double_strikes));
                            let base = drawn.as_deref().unwrap_or(&double_strikes);
                            let cut = (!piece_overrides.is_empty()).then(|| subtract_colored_ranges(base, &piece_overrides));
                            let slice = cut.as_deref().unwrap_or(base);
                            if !slice.is_empty() {
                                self.text.double_strike_decorations_in_lines(piece.layout, lines.clone(), spans, slice, color, s, d_origin, &mut self.paint.deco_scratch);
                                if let Some(m) = meta.as_mut() { m.resize(self.paint.deco_scratch.len(), ("strikethrough", Some(crate::DecorationStyle::Double))); }
                            }
                        }
                        if !overlines.is_empty() {
                            let drawn = n.elided.map(|e| e.overlines(&overlines));
                            let base = drawn.as_deref().unwrap_or(&overlines);
                            let cut = (!piece_overrides.is_empty()).then(|| subtract_colored_ranges(base, &piece_overrides));
                            let slice = cut.as_deref().unwrap_or(base);
                            if !slice.is_empty() {
                                self.text.overline_decorations_in_lines(piece.layout, lines.clone(), spans, slice, color, s, d_origin, &mut self.paint.deco_scratch);
                                if let Some(m) = meta.as_mut() { m.resize(self.paint.deco_scratch.len(), ("overline", Some(crate::DecorationStyle::Solid))); }
                            }
                        }
                        if !styled_decos.is_empty() {
                            let drawn = n.elided.map(|e| e.text_decorations(&styled_decos));
                            let base = drawn.as_deref().unwrap_or(&styled_decos);
                            let cut = (!piece_overrides.is_empty()).then(|| subtract_text_decorations(base, &piece_overrides));
                            let slice = cut.as_deref().unwrap_or(base);
                            if let Some(m) = meta.as_mut() {
                                for d in slice {
                                    self.text.styled_decorations_in_lines(piece.layout, lines.clone(), spans, std::slice::from_ref(d), color, s, d_origin, &mut self.paint.deco_scratch);
                                    m.resize(self.paint.deco_scratch.len(), (deco_line_role(d.decoration_line()), Some(d.decoration_style())));
                                }
                            } else if !slice.is_empty() {
                                self.text.styled_decorations_in_lines(piece.layout, lines.clone(), spans, slice, color, s, d_origin, &mut self.paint.deco_scratch);
                            }
                        }
                        if has_piece_rep {
                            for &(sa, sb, rep) in &piece_overrides {
                                let Some(d) = rep else { continue };
                                let d = d.with_range(sa as usize..sb as usize);
                                self.text.styled_decorations_in_lines(piece.layout, lines.clone(), spans, std::slice::from_ref(&d), color, s, d_origin, &mut self.paint.deco_scratch);
                                if let Some(m) = meta.as_mut() {
                                    m.resize(self.paint.deco_scratch.len(), (deco_line_role(d.decoration_line()), Some(d.decoration_style())));
                                }
                            }
                        }
                    }
                    if !piece.is_whole() {
                        let base_line = flow.piece_line_offset(&piece) as u32;
                        for d in &mut self.paint.deco_scratch[from..] {
                            d.byte = piece.content(d.byte as usize) as u32;
                            d.start_byte = piece.content(d.start_byte as usize) as u32;
                            d.end_byte = piece.content(d.end_byte as usize) as u32;
                            d.line_index += base_line;
                        }
                    }
                }
            }
        }
        true
    }
    fn paint_block_and_line_fills(&mut self, leaf: &TextLeaf) {
        let &TextLeaf {
            i, s, srgb, o, color, tk, raster, scale_motion, x0, x1, rest_origin, still_origin, glide, clip, fade, ..
        } = leaf;
        let (Some(spec), Some(laid)) = (&self.tree.node(i).text(), &self.tree.node(i).text_layout()) else { return };
        let flow = laid.view();
        let blocks = spec.cold.blocks.iter().any(|&b| b != crate::edit::Block::Paragraph);
        let line_fills = !spec.cold.line_fills.is_empty();
        if !blocks && !line_fills {
            return;
        }
        let text_paint = TextPaint {
            spec, layout: flow, origin: rest_origin, still_origin, x: (x0 - glide[0], x1 - glide[0]), s, tk, raster,
            scale_motion, glide, color, o, srgb, clip, fade,
        };
        if blocks {
            emit_block_decorations(&mut self.instances, &mut self.text, &mut self.images, &mut self.paint.glyph_scratch, &text_paint);
        }
        if line_fills {
            let drawn = self.tree.node(i).elided.map(|e| e.line_fills(&spec.cold.line_fills));
            emit_line_fills(&mut self.instances, drawn.as_deref().unwrap_or(&spec.cold.line_fills), &text_paint);
        }
    }

    fn prepare_text_decorations(&mut self, leaf: &TextLeaf, link_fx: &links::LinkFx, opening: bool) -> Option<[f32; 2]> {
        let TextLeaf { i, s, color, tk, raster, scale_motion, rest_origin: base_rest, glide, .. } = *leaf;
        // Decorations at `raster != 1.0` (inside a still zoomed ancestor) scale from `[0, 0]`
        // as before; at `raster == 1.0`, `still_origin` matches `Still && tk == 1.0` on landing.
        let base_d_origin = if scale_motion == ScaleMotion::Still && tk == 1.0 {
            base_rest
        } else if let Some(so) = leaf.still_origin && scale_motion == ScaleMotion::Moving && (raster - 1.0).abs() <= 1e-5 {
            so
        } else {
            [0.0, 0.0]
        };
        if !self.collect_text_decorations(i, s, color, base_d_origin, &leaf.rows, link_fx, None) {
            return None;
        }
        if self.paint.deco_scratch.is_empty()
            && self.paint.pill_icons_scratch.is_empty()
            && self.paint.pill_images_scratch.is_empty()
            && self.paint.bare_all_scratch.is_empty()
        {
            return None;
        }
        let spec = self.tree.node(i).text()?;
        if opening {
            rune_core::sort::sort_by_u64_key_stable(&mut self.paint.deco_scratch, |d| {
                (u64::from(d.line_index) << 8) | u64::from(Self::deco_sort_key(d))
            });
        } else if Self::deco_needs_sort(spec) {
            // Adjacent backgrounds overlap by bg_pad. Paint ringed chips after
            // plain fills so a neighboring fill cannot erase an inset edge;
            // keep underlines/strikes/overlines above both. No sorting on the ringless path.
            rune_core::sort::sort_by_u64_key_stable(&mut self.paint.deco_scratch, |d| {
                u64::from(Self::deco_sort_key(d))
            });
        }
        if base_d_origin != base_rest || tk != 1.0 {
            for d in &mut self.paint.deco_scratch {
                d.rect = scale_about(d.rect, base_rest, base_d_origin, tk);
                d.radius *= tk;
                if let Some(corners) = &mut d.corners { *corners = corners.map(|r| r * tk); }
                if let Some((_, rw)) = &mut d.ring { *rw *= tk; }
                if let Some(sides) = &mut d.ring_sides { *sides = sides.map(|w| w * tk); }
                if let Some(pat) = &mut d.pattern {
                    pat.thickness *= tk;
                    pat.period *= tk;
                    pat.aux *= tk;
                    pat.phase *= tk;
                }
            }
        }
        if glide != [0.0; 2] {
            for d in &mut self.paint.deco_scratch {
                d.rect[0] += glide[0];
                d.rect[1] += glide[1];
            }
        }
        Some(base_d_origin)
    }

    fn paint_text_decorations(&mut self, leaf: &mut TextLeaf, base_d_origin: [f32; 2], opening: Option<&Opening>) {
        let TextLeaf {
            i, s, srgb, now, o, color, tk, raster, resting_image, rest_origin: base_rest, glide, clip, fade, shown, shown_x, ..
        } = *leaf;
        let n = self.tree.node(i);
        let (Some(spec), Some(laid)) = (n.text(), n.text_layout()) else { return };
        let reveal = if spec.cold.advance_in.is_none() { self.motion.reveal_fade(n.id) } else { None };
        let deco_time = self.scene.store().node_time(n.id);
        let alpha = |byte| reveal.map_or(1.0, |f| f.alpha(byte, deco_time));
        for d in &self.paint.deco_scratch {
            if let Some(open) = opening {
                open.decoration(leaf, d, alpha, &mut self.instances);
            } else {
                self.instances.push(instance(leaf, d, d.rect, alpha(d.byte)));
            }
        }
        let inline = |byte, rect: &mut [f32; 4]| {
            let mut opacity = o * alpha(byte);
            if let Some(open) = opening {
                let (dx, clearance) = open.inline(leaf, laid.view(), byte, *rect);
                rect[0] += dx;
                opacity *= clearance;
            }
            opacity
        };
        let pill_fg_default = spec.cold.pill_colors.and_then(|(_, fg)| fg).unwrap_or(color);
        let el_icon_anim_rate = n.vis.icon_anim_rate;
        let node_id = n.id;
        let el_icon_playback = self
            .scene_get(node_id, P_ICON_PROGRESS)
            .map(crate::AnimPlayback::progress)
            .unwrap_or(n.vis.icon_playback);
        for idx in 0..self.paint.pill_icons_scratch.len() {
            let pi = self.paint.pill_icons_scratch[idx];
            let pill_fg = pi.fg.unwrap_or(pill_fg_default);
            let rate = pi.rate.unwrap_or(el_icon_anim_rate);
            let playback = pi.playback.unwrap_or(el_icon_playback);
            let scope_id = super::icon::pill_icon_scope(node_id, pi.start);
            let at = [
                base_rest[0] + (pi.at[0] - base_d_origin[0]) * tk + glide[0],
                base_rest[1] + (pi.at[1] - base_d_origin[1]) * tk + glide[1],
            ];
            let drawn = pi.px as f32 * tk;
            let px_r = (pi.px as f32 * raster).round().max(1.0) as u32;
            let mut rect = [at[0], at[1], drawn, drawn];
            let icon_o = inline(pi.start, &mut rect);
            crate::runtime::paint::hooks::paint_inline_icon(
                IconPaint {
                    text: &mut self.text, paint: &mut self.paint, instances: &mut self.instances,
                    reduced_motion: self.reduced_motion, live_visible: self.frame.live.visible(),
                    t: self.t, time_scale: self.time_scale, node_id, o: icon_o, srgb, clip, fade,
                },
                pi.icon, px_r, drawn, [rect[0], rect[1]], pill_fg, rate, playback, scope_id,
            );
        }
        self.paint.pill_icons_scratch.clear();
        let invert_inline = self.host.system_invert_colors
            && self.tree.node(i).vis.cold.get().and_then(|c| c.ignores_invert_colors).unwrap_or(true);
        let mut inline_image_wake: Option<f64> = None;
        let mut pill_images = std::mem::take(&mut self.paint.pill_images_scratch);
        for (pixels, px, at, img_byte) in pill_images.drain(..) {
            let at = [
                base_rest[0] + (at[0] - base_d_origin[0]) * tk,
                base_rest[1] + (at[1] - base_d_origin[1]) * tk,
            ];
            let drawn = px * tk;
            let (w, h) = pixels.size();
            if w == 0 || h == 0 {
                self.paint.fast.or_insert().had_unkeepable_image = true;
                continue;
            }
            let mut rect = inline_image_rect(at, glide, [drawn, drawn], [w as f32, h as f32], resting_image);
            let img_o = inline(img_byte, &mut rect);
            place_inline_image(&mut self.images, &mut self.paint, &mut self.instances, &pixels, rect, [0.0; 4], img_o, now, clip, fade, shown, shown_x, &mut inline_image_wake, invert_inline);
        }
        self.paint.pill_images_scratch = pill_images;
        for idx in 0..self.paint.bare_all_scratch.len() {
            let (pill_idx, at, px) = self.paint.bare_all_scratch[idx];
            let Some(pill) = self.tree.node(i).text().and_then(|sp| sp.cold.pills.get(pill_idx)) else { continue };
            let Some(b) = pill.bare.as_deref() else { continue };
            let mut at = [
                base_rest[0] + (at[0] - base_d_origin[0]) * tk,
                base_rest[1] + (at[1] - base_d_origin[1]) * tk,
            ];
            let mut drawn = [px[0] * tk, px[1] * tk];
            // A replacing image's clear margins draw past its box.
            if let Some(bleed) = b.replace.map(|r| r.bleed * s * tk).filter(|&v| v > 0.0) {
                at = [at[0] - bleed, at[1] - bleed];
                drawn = [drawn[0] + 2.0 * bleed, drawn[1] + 2.0 * bleed];
            }
            // An image fits its box, keeping its shape; a glyph takes the text's colour.
            if let Some(pixels) = &b.image {
                let (w, h) = pixels.size();
                if w > 0 && h > 0 {
                    let mut rect = inline_image_rect(at, glide, drawn, [w as f32, h as f32], resting_image);
                    let radii = [(b.radius * s * tk).min(rect[2].min(rect[3]) * 0.5); 4];
                    let bare_o = inline(pill.start, &mut rect);
                    place_inline_image(&mut self.images, &mut self.paint, &mut self.instances, pixels, rect, radii, bare_o, now, clip, fade, shown, shown_x, &mut inline_image_wake, invert_inline);
                    continue;
                }
                self.paint.fast.or_insert().had_unkeepable_image = true;
            }
            let Some(icon) = pill.icon else { continue };
            let pill_fg = pill.fg.unwrap_or(color);
            let rate = pill.icon_anim_rate.unwrap_or(el_icon_anim_rate);
            let playback = pill.icon_playback.unwrap_or(el_icon_playback);
            let scope_id = super::icon::pill_icon_scope(node_id, pill.start);
            let px_r = (px[0] * raster).round().max(1.0) as u32;
            let mut rect = [at[0] + glide[0], at[1] + glide[1], drawn[0], drawn[1]];
            let icon_o = inline(pill.start, &mut rect);
            crate::runtime::paint::hooks::paint_inline_icon(
                IconPaint {
                    text: &mut self.text, paint: &mut self.paint, instances: &mut self.instances,
                    reduced_motion: self.reduced_motion, live_visible: self.frame.live.visible(),
                    t: self.t, time_scale: self.time_scale, node_id, o: icon_o, srgb, clip, fade,
                },
                icon, px_r, drawn[0], [rect[0], rect[1]], pill_fg, rate, playback, scope_id,
            );
        }
        self.paint.bare_all_scratch.clear();
        leaf.inline_image_wake = inline_image_wake;
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintContentTextDecoCoreExt {
    fn deco_needs_sort(spec: &crate::el::TextSpec) -> bool;
    fn deco_sort_key(d: &PaintedDeco) -> u8;
    fn collect_text_decorations(&mut self, i: usize, s: f32, color: Color, base_d_origin: [f32; 2], rows: &std::ops::Range<f32>, link_fx: &links::LinkFx, meta: Option<&mut Vec<(&'static str, Option<crate::DecorationStyle>)>>) -> bool;
    fn paint_block_and_line_fills(&mut self, leaf: &TextLeaf);
    fn prepare_text_decorations(&mut self, leaf: &TextLeaf, link_fx: &links::LinkFx, opening: bool) -> Option<[f32; 2]>;
    fn paint_text_decorations(&mut self, leaf: &mut TextLeaf, base_d_origin: [f32; 2], opening: Option<&Opening>);
}
