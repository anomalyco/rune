//! Outlined cold and slow-path helpers for `glyphs::paint_text_glyphs`.

use std::ops::Range;
use std::rc::Rc;

use rune_motion::{NodeId, Scene};

use super::super::opening::{self, Opening};
use crate::el::TextSpec;
use crate::render::Instance;
use crate::runtime::motion::reveal_phase::Fade;
use crate::runtime::motion::tracks::wrap_glide::WrapGlide;
use crate::runtime::paint::blend::premul;
use crate::runtime::paint::paint_ext::{PaintContentTextFieldCoreExt, PaintSlotExt};
use crate::runtime::paint::quads::{self, GlideKey, QuadMeta};
use crate::runtime::paint::state::{PaintState, TextLeaf};
use crate::runtime::selection::links::LinkFx;
use crate::runtime::types::TreeState;
use crate::runtime::{Node, RuntimeCore};
use crate::text::{
    BrokenParagraph, GlyphQuad, LayoutId, MAX_OVERFLOW_PAGES, PaintedDeco, Piece, RunLayout,
    TabularGlyphs, TextFlow, TextSystem,
};

#[cold] #[inline(never)]
pub(super) fn is_growing_edge(
    tree: &TreeState, paint: &PaintState, p: usize, clip_bottom: f32, s: f32,
) -> bool {
    let Some(edge) = paint.inh_cold_of(&paint.inh_scratch[p]).growth_bottom else { return false };
    // The card mask allows one extra pixel for its border. Include
    // the half-pixel tolerance used to clamp the presented edge.
    let clips_at = |bottom: f32| (bottom - clip_bottom).abs() <= 1.5;
    if clips_at(edge) { return true; }
    let mut parent = Some(p);
    while let Some(j) = parent {
        let a = tree.node(j);
        if a.vis.growth_card.is_some() {
            // The outer stream may already be growing past this card.
            // Its own presented bottom includes the scale and inset.
            let [_, y, _, h] = paint.drawn[j];
            if clips_at((y + h) * s) { return true; }
        }
        parent = a.parent();
    }
    false
}

#[cold] #[inline(never)]
pub(super) fn refresh_page_gens(text: &TextSystem, paint: &mut PaintState, stamp: (u64, u64, usize, u64)) {
    paint.cached_page_gens = text.atlas.page_gens();
    paint.cached_page_gens_stamp = stamp;
}

#[cold] #[inline(never)]
pub(super) fn collect_run_advance(
    text: &mut TextSystem, scratch: &mut Vec<GlyphQuad>, run: (&RunLayout, usize, f32),
    r_origin: [f32; 2], raster: f32, place_masks: bool,
) {
    let (r, at, x) = run;
    let cell = [r_origin[0] - x * raster, r_origin[1]];
    text.glyphs_in_scaled(r, at, cell, raster, scratch);
    if place_masks {
        let saved = scratch.len();
        text.set_emit(crate::text::outline::Emit::Atlas);
        text.glyphs_in_scaled(r, at, cell, raster, scratch);
        scratch.truncate(saved);
        text.set_emit(crate::text::outline::Emit::Outline);
    }
}

pub(super) struct SpecialCollect<'a> {
    pub(super) layout: &'a BrokenParagraph, pub(super) tabular: Option<&'a TabularGlyphs>,
    pub(super) wrap: Option<&'a WrapGlide>, pub(super) opening: Option<&'a Opening>,
    pub(super) band: &'a Range<f32>, pub(super) emit_lines: &'a Range<usize>,
    pub(super) x_cull_band: Option<&'a Range<f32>>, pub(super) r_origin: [f32; 2],
    pub(super) raster: f32, pub(super) bytes: bool,
}

#[cold] #[inline(never)]
pub(super) fn collect_special_glyphs(text: &mut TextSystem, scratch: &mut Vec<GlyphQuad>, a: &SpecialCollect<'_>) {
    if let Some(tab) = a.tabular {
        text.glyphs_for_tabular(tab, a.r_origin, a.raster, a.bytes, a.band.clone(), scratch);
    } else if a.wrap.is_some() || a.opening.is_some_and(|o| o.gain[0] != 0.0 || a.layout.is_rtl()) {
        // Resolve one pen before choosing either an outline or a mask.
        // Even a run of outlines can fall back to the atlas mid-word.
        text.glyphs_in_lines_with_offsets(a.layout, a.emit_lines.clone(), a.r_origin, a.raster, true, scratch,
            Some(&|line, byte| {
                let [x, y] = a.wrap.map_or([0.0; 2], |w| w.offset(byte as usize));
                [x + a.opening.map_or(0.0, |o| o.shift(line, a.layout.is_rtl())), y]
            }));
    } else if let Some(xb) = a.x_cull_band {
        text.glyphs_in_lines_in_x(a.layout, a.emit_lines.clone(), a.r_origin, a.raster, a.bytes, xb.clone(), scratch);
    }
}

#[cold] #[inline(never)]
pub(super) fn place_atlas_masks(
    text: &mut TextSystem, scratch: &mut Vec<GlyphQuad>, tabular: Option<&TabularGlyphs>,
    shared: Option<&Rc<BrokenParagraph>>, ranges: (Range<f32>, Range<usize>, Option<Range<f32>>),
    params: ([f32; 2], f32, bool),
) {
    let ((band, emit_lines, x_cull_band), (r_origin, raster, bytes)) = (ranges, params);
    if let Some(tab) = tabular {
        let saved = scratch.len();
        text.set_emit(crate::text::outline::Emit::Atlas);
        text.glyphs_for_tabular(tab, r_origin, raster, bytes, band, scratch);
        scratch.truncate(saved);
        text.set_emit(crate::text::outline::Emit::Outline);
    } else if let Some(shared_layout) = shared {
        let saved = scratch.len();
        text.set_emit(crate::text::outline::Emit::Atlas);
        if let Some(xb) = x_cull_band {
            text.glyphs_in_lines_in_x(shared_layout, emit_lines, r_origin, raster, bytes, xb, scratch);
        } else {
            text.glyphs_in_lines_cached(shared_layout, emit_lines, r_origin, raster, bytes, scratch);
        }
        scratch.truncate(saved);
        text.set_emit(crate::text::outline::Emit::Outline);
    }
}

pub(super) struct FragmentState {
    line_cursor: usize, line_end: usize, pub(super) next: usize, pub(super) clearance: f32,
    line_index: u32, shift: f32, prev_right: f32,
}

impl FragmentState {
    #[inline]
    pub(super) fn new() -> Self {
        Self { line_cursor: 0, line_end: 0, next: 0, clearance: 1.0, line_index: 0, shift: 0.0, prev_right: f32::NEG_INFINITY }
    }
}

pub(super) struct FragmentPiece<'a> {
    pub(super) piece: &'a Piece<'a>, pub(super) flow: TextFlow<'a>, pub(super) text_str: &'a str,
    pub(super) spec: &'a TextSpec, pub(super) glyphs: &'a [GlyphQuad], pub(super) wrap: Option<&'a WrapGlide>,
    pub(super) deco_scratch: &'a [PaintedDeco], pub(super) origin: [f32; 2], pub(super) r_origin: [f32; 2],
    pub(super) zoom: f32, pub(super) growing: bool, pub(super) index: usize,
}

#[cold] #[inline(never)]
pub(super) fn advance_fragment(
    st: &mut FragmentState, leaf: &TextLeaf, fp: &FragmentPiece<'_>, mut opening: Option<&mut Opening>,
) {
    // One fade per moving line fragment, including its deepest
    // descender. Never reveal individual letters at different times.
    let layout = fp.piece.layout;
    let byte = fp.glyphs[fp.index].byte;
    while st.line_end <= byte as usize {
        let Some(line) = layout.get(st.line_cursor) else { st.line_end = usize::MAX; break; };
        let li = st.line_cursor;
        st.line_cursor += 1;
        st.line_end = line.text_range().end;
        if let Some(open) = &opening {
            st.line_index = (li + fp.flow.piece_line_offset(fp.piece)) as u32;
            st.shift = open.shift(&line, layout.is_rtl());
            st.prev_right = f32::NEG_INFINITY;
        }
    }
    let dy = |at: u32| fp.wrap.map_or(0.0, |w| w.offset(at as usize)[1]);
    let (mut left, mut right, mut bottom) = (f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    let mut prev = byte;
    for g in &fp.glyphs[fp.index..] {
        if g.byte as usize >= st.line_end || dy(g.byte) != dy(byte) { break; }
        if opening.is_some() {
            // Masks omit spaces. Check between adjacent cluster
            // starts in either reading direction so an appended
            // word cannot hide an already visible prefix.
            let a = fp.piece.content(prev.min(g.byte) as usize);
            let b = fp.piece.content(prev.max(g.byte) as usize);
            if fp.wrap.is_some_and(|w| w.separates(prev, g.byte))
                || fp.text_str.get(a..b).is_some_and(|s| s.contains(opening::breakable_space)) { break; }
            prev = g.byte;
            left = left.min(g.rect[0]);
            right = right.max(g.rect[0] + g.rect[2]);
        }
        bottom = bottom.max(g.rect[1] + g.rect[3]);
        st.next += 1;
    }
    let edge = fp.origin[1] + (bottom - fp.r_origin[1]) * fp.zoom;
    let fade_px = leaf.s * leaf.tk * 4.0;
    st.clearance = if fp.growing { ((leaf.clip[3] - edge) / fade_px).clamp(0.0, 1.0) } else { 1.0 };
    if let Some(open) = &mut opening {
        let x = |p: f32| fp.origin[0] + (p - fp.r_origin[0]) * fp.zoom;
        let next_left = fp.glyphs.get(st.next).filter(|g| (g.byte as usize) < st.line_end)
            .map_or(f32::INFINITY, |g| x(g.rect[0]));
        let bytes = [byte.min(prev), byte.max(prev)].map(|at| fp.piece.content(at as usize) as u32);
        let rich = !fp.deco_scratch.is_empty() || !fp.spec.cold.pills.is_empty();
        st.clearance = open.word(leaf, st.line_index, st.shift, [st.prev_right, next_left],
            [x(left), x(right), edge], st.clearance, bytes, fp.deco_scratch, rich);
        st.prev_right = x(right);
    }
}

pub(super) struct ByteGlyphCtx<'a> {
    pub(super) node: &'a Node, pub(super) spec: &'a TextSpec, pub(super) piece: &'a Piece<'a>,
    pub(super) link_fx: &'a LinkFx, pub(super) scene: &'a Scene, pub(super) piece_reveal: Option<Fade<'a>>,
    pub(super) selected_ink: Option<(usize, usize, [f32; 4])>, pub(super) has_hl_fg: bool,
    pub(super) o: f32, pub(super) srgb: bool,
}

#[cold] #[inline(never)]
pub(super) fn resolve_byte_glyph(
    q_byte: u32, ctx: &ByteGlyphCtx<'_>, override_color: &mut Option<[f32; 4]>, custom_override: &mut bool,
) -> Option<f32> {
    let cbyte = ctx.piece.content(q_byte as usize);
    if let Some((a, b, c)) = ctx.selected_ink && RuntimeCore::byte_in_selected_ink(ctx.node, (a, b), cbyte) {
        *override_color = Some(c);
        *custom_override = true;
    }
    if ctx.has_hl_fg && let Some(c) = ctx.spec.cold.highlights.iter().rev().find_map(|h| {
        let (a, b) = ctx.node.elided.map_or((h.start as usize, h.end as usize), |e| e.mark(h.start as usize, h.end as usize, false));
        (a..b).contains(&cbyte).then_some(h.fg).flatten()
    }) {
        *override_color = Some(premul(c, ctx.o, ctx.srgb));
        *custom_override = true;
    }
    if !ctx.link_fx.is_empty() && let Some(c) = ctx.link_fx.glyph_color(cbyte as u32) {
        *override_color = Some(premul(c, ctx.o, ctx.srgb));
        *custom_override = true;
    }
    if let Some(fade_rev) = ctx.piece_reveal {
        let a = fade_rev.alpha(cbyte as u32, ctx.scene.store().node_time(ctx.node.id));
        if a <= 0.0 { return None; }
        Some(a)
    } else {
        Some(1.0)
    }
}

pub(super) struct PendingQuads {
    pub(super) node: NodeId, pub(super) piece_index: usize, pub(super) glide_key: GlideKey,
    pub(super) layout_id: LayoutId, pub(super) key: u64, pub(super) band_key: (usize, usize),
    pub(super) margin: f32, pub(super) ltr_unindented: bool, pub(super) em: f32, pub(super) emit_key: u64,
    pub(super) page_gens_before: [u64; MAX_OVERFLOW_PAGES], pub(super) missed_before: u64, pub(super) start: usize,
}

pub(super) struct FinishQuadsOpts<'a> {
    pub(super) cacheable: bool, pub(super) whole_piece: bool, pub(super) all_alpha_atlas: bool,
    pub(super) any_culled: bool, pub(super) max_em_px: f32, pub(super) s: f32, pub(super) tk: f32,
    pub(super) raster: f32, pub(super) origin: [f32; 2], pub(super) cull: [f32; 4],
    pub(super) bounds: [f32; 4], pub(super) cull_clip: [f32; 4], pub(super) x_cull_band: Option<&'a Range<f32>>,
}

#[cold] #[inline(never)]
pub(super) fn finish_quads_cache(
    p: PendingQuads, layout: &BrokenParagraph, text: &mut TextSystem,
    paint: &mut PaintState, instances: &[Instance], opts: &FinishQuadsOpts<'_>,
) {
    if opts.cacheable {
        let after_stamp = (text.atlas.clock(), text.atlas.resets(), text.atlas.page_count(), text.atlas.page_epoch(0));
        if paint.cached_page_gens_stamp != after_stamp { refresh_page_gens(text, paint, after_stamp); }
        let page_gens_after = &paint.cached_page_gens;
        let pages_intact = paint.pages_scratch.iter().all(|&(pg, _)| {
            let idx = usize::from(pg);
            idx < MAX_OVERFLOW_PAGES && page_gens_after[idx] != 0
                && (p.page_gens_before[idx] == 0 || page_gens_after[idx] == p.page_gens_before[idx])
        });
        let complete = text.atlas.page_count() < MAX_OVERFLOW_PAGES
            && text.atlas.missed() == p.missed_before
            && p.em * opts.s * opts.raster <= opts.max_em_px
            && text.emit_key_alpha_atlas() == p.emit_key
            && pages_intact;
        if opts.whole_piece && !complete { paint.text_quads.or_insert().mark_whole_uncacheable(p.layout_id); }
        let quarter_pens = quads::quarter_pens_mode(text);
        let (lead, min_half_dist, dyadic_pens) = quads::band_pen_metrics_in_x(
            layout, p.band_key, opts.origin, opts.tk, opts.raster, quarter_pens, opts.x_cull_band,
        );
        let meta = QuadMeta {
            key: p.key, origin: opts.origin, cull: opts.cull, bounds: opts.bounds,
            margin: p.margin, lead, min_half_dist, dyadic_pens, ltr_unindented: p.ltr_unindented,
        };
        let window = if opts.x_cull_band.is_some() { opts.cull_clip } else { quads::UNWINDOWED_CLIP };
        let src = if opts.any_culled { &paint.quad_inst_scratch[..] } else { &instances[p.start..] };
        paint.text_quads.or_insert().insert_glided_with_pages(
            p.node, p.piece_index, p.glide_key, p.layout_id,
            meta, window, complete, src, &paint.pages_scratch, page_gens_after,
        );
    } else {
        if opts.whole_piece { paint.text_quads.or_insert().mark_whole_uncacheable(p.layout_id); }
        if let Some(text_quads) = paint.text_quads.get_mut() {
            if opts.all_alpha_atlas { text_quads.remove_glided(p.node, p.piece_index, p.glide_key); }
            else { text_quads.remove(p.node, p.piece_index); }
        }
    }
}
