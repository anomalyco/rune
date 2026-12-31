//! Persistent chunk-arena draw dispatch for [`Renderer::draw_instances_inner`].
//!
//! Draws the ordered `ChunkArena::active_chunks` intersecting a logical `range: Range<u32>`
//! directly from `ChunkArena::buffer` using each chunk's cached [`RunKind`], [`BatchBind`], and
//! content-local bounds tables while reusing [`crate::pass::PassRenderState`] deduplication and
//! pinned pipelines. Whole chunks and 64-instance sub-blocks whose [`SpatialNode`]-projected bounds
//! miss the pass's clamped scissor are skipped (failing closed to unculled on mixed, unknown, or
//! non-finite inputs), while contiguous visible sub-blocks stay merged into one span per batch.

#![forbid(unsafe_code)]

use std::ops::Range;

use super::compact_glyph::chunks::{
    ChunkDrawOp, for_each_chunk_draw_op, resolve_chunk_compact_unfaded,
};
use super::runs::{
    self, RunKind, RunPipeline, SpanRunPolicy, can_use_pinned, emit_span_draws, has_draw_pinned,
    pinned_mask,
};
use super::set_pipeline_preserving_style_block;
use crate::pass::clamp_scissor;
#[cfg(feature = "frame-profile")]
use crate::pinned_forced;
use crate::upload::chunks::{CHUNK_BOUNDS_BLOCK, LocalBounds, shader_f32_finite};
use crate::{ActivePass, BatchBind, Blend, MAX_SPATIAL_NODES, Renderer, SpatialNode, variant};

/// Relative margin covering `f32` rounding divergence between CPU `f64` addition and GPU `f32`
/// vertex evaluation (`> 8` ULPs of IEEE-754 `f32`, where `1 ULP <= 2^-23`).
const F32_ROUND_REL: f64 = 1.0e-6;

/// Effective window-space cull region for a single [`Renderer::draw_chunks_inner`] call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CullRect {
    /// Cannot establish a valid cull region (non-finite origin, precision loss, or empty viewport).
    Disabled,
    /// Clamped scissor is empty; nothing in this pass can rasterize.
    Empty,
    /// Half-open window device-pixel box `[x0, y0, x1, y1)` in `f64` (`x0 < x1 && y0 < y1`).
    Rect([f64; 4]),
}

/// [`SpatialNode`] evaluation result matching WGSL `base_vs` and `eval_spatial` (up to 4 hops).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ResolvedSpatial {
    /// Hidden (`opacity <= 0.0` or `NaN`), inverted clip, or clip chain misses the cull rect.
    Empty,
    /// Non-finite or `>= 2^99` offset/clip on this node or a visited `fade_parent`; fail closed.
    Unbounded,
    /// Active translation and non-empty intersection of the pass cull rect with the padded
    /// `1..=4`-hop clip chain.
    Active { offset: [f64; 2], cull: [f64; 4] },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoundsTest {
    Culled,
    Partial,
    Contained,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ChunkCull {
    /// Entire chunk (or its spatial clip chain) misses the cull rect; skip all batches.
    Skip,
    /// Draw every batch span in `lo..hi` without sub-block testing.
    DrawAll,
    /// Test cached 64-instance sub-blocks and emit merged contiguous visible spans.
    /// `single` is `Some((offset, eff_cull))` when the whole chunk shares one active spatial node.
    Blocks {
        single: Option<([f64; 2], [f64; 4])>,
        cull: [f64; 4],
    },
}

/// Computes the window-space cull rect `[x0, y0, x1, y1)` from `target_frame(None)` and the pass's
/// scissor/bound. Disables culling completely whenever `!unscaled_viewport` (framebuffer pixels
/// may not map 1:1 to shader `g.viewport` coordinates, so a rotated glyph whose vertex clip is
/// skipped in WGSL can still rasterize inside a framebuffer-space clip), or when `origin` is
/// non-finite/loses `f64` precision or `frame_size` is empty.
#[inline]
fn effective_cull_rect(
    origin: [f32; 2],
    frame_size: [u32; 2],
    scissor: Option<[u32; 4]>,
    bound: Option<[u32; 4]>,
    unscaled_viewport: bool,
) -> CullRect {
    if !unscaled_viewport
        || !shader_f32_finite(origin[0])
        || !shader_f32_finite(origin[1])
        || frame_size[0] == 0
        || frame_size[1] == 0
    {
        return CullRect::Disabled;
    }
    let vp = [0, 0, frame_size[0], frame_size[1]];
    let clamped = clamp_scissor(clamp_scissor(scissor.unwrap_or(vp), bound), Some(vp));
    if clamped[2] == 0 || clamped[3] == 0 {
        return CullRect::Empty;
    }
    let x0 = f64::from(origin[0]) + f64::from(clamped[0]);
    let y0 = f64::from(origin[1]) + f64::from(clamped[1]);
    let x1 = x0 + f64::from(clamped[2]);
    let y1 = y0 + f64::from(clamped[3]);
    if !(x1 > x0 && y1 > y0) {
        return CullRect::Disabled;
    }
    CullRect::Rect([x0, y0, x1, y1])
}

/// Resolves `raw_sid` against `nodes` and `cull`, mirroring WGSL `base_vs` (`sid >= 256` maps to
/// slot `0` `IDENTITY`) and `eval_spatial` (cumulative `opacity` checked on `sn0` only; clip
/// intersected across up to 4 `fade_parent` hops stopping at `0`; fail closed on non-finite or
/// exponent `>= 0x7100_0000` `offset`/`clip`).
fn resolve_spatial(nodes: &[SpatialNode], raw_sid: u16, cull: [f64; 4]) -> ResolvedSpatial {
    if raw_sid == 0 || usize::from(raw_sid) >= MAX_SPATIAL_NODES {
        return ResolvedSpatial::Active {
            offset: [0.0, 0.0],
            cull,
        };
    }
    let sid = usize::from(raw_sid);
    let Some(&sn0) = nodes.get(sid) else {
        return ResolvedSpatial::Active {
            offset: [0.0, 0.0],
            cull,
        };
    };
    // Mirrors WGSL `!(sn.opacity > 0.0)` while keeping `NaN` handling explicit.
    if sn0.opacity.is_nan() || sn0.opacity <= 0.0 {
        return ResolvedSpatial::Empty;
    }
    if !shader_f32_finite(sn0.offset[0]) || !shader_f32_finite(sn0.offset[1]) {
        return ResolvedSpatial::Unbounded;
    }
    let offset = [f64::from(sn0.offset[0]), f64::from(sn0.offset[1])];
    let mut eff = cull;
    let mut cur = sid;
    for _ in 0..4 {
        let sn = nodes.get(cur).copied().unwrap_or(SpatialNode::IDENTITY);
        if !sn.clip.iter().all(|&v| shader_f32_finite(v)) {
            return ResolvedSpatial::Unbounded;
        }
        if sn.clip[2] <= sn.clip[0] || sn.clip[3] <= sn.clip[1] {
            return ResolvedSpatial::Empty;
        }
        eff = [
            eff[0].max(f64::from(sn.clip[0]) - 1.0),
            eff[1].max(f64::from(sn.clip[1]) - 1.0),
            eff[2].min(f64::from(sn.clip[2]) + 1.0),
            eff[3].min(f64::from(sn.clip[3]) + 1.0),
        ];
        if !(eff[2] > eff[0] && eff[3] > eff[1]) {
            return ResolvedSpatial::Empty;
        }
        let parent = ((sn.meta >> 8) & 0xFF) as usize;
        if parent == 0 {
            break;
        }
        cur = parent;
    }
    ResolvedSpatial::Active { offset, cull: eff }
}

#[inline]
fn resolve_spatial_cached(
    nodes: &[SpatialNode],
    raw_sid: u16,
    cull: [f64; 4],
    cache: &mut Option<(u16, ResolvedSpatial)>,
) -> ResolvedSpatial {
    if let Some((cached_sid, resolved)) = *cache
        && cached_sid == raw_sid
    {
        return resolved;
    }
    let resolved = resolve_spatial(nodes, raw_sid, cull);
    *cache = Some((raw_sid, resolved));
    resolved
}

#[inline]
fn test_local_rect(rect: [f32; 4], offset: [f64; 2], cull: [f64; 4]) -> BoundsTest {
    let (lx0, ly0, lx1, ly1) = (
        f64::from(rect[0]),
        f64::from(rect[1]),
        f64::from(rect[2]),
        f64::from(rect[3]),
    );
    let (ox, oy) = (offset[0], offset[1]);
    let mx = 1.0 + lx0.abs().max(lx1.abs()).max(ox.abs()) * F32_ROUND_REL;
    let my = 1.0 + ly0.abs().max(ly1.abs()).max(oy.abs()) * F32_ROUND_REL;
    let wx0 = lx0 + ox - mx;
    let wy0 = ly0 + oy - my;
    let wx1 = lx1 + ox + mx;
    let wy1 = ly1 + oy + my;
    if wx1 <= cull[0] || wx0 >= cull[2] || wy1 <= cull[1] || wy0 >= cull[3] {
        return BoundsTest::Culled;
    }
    if wx0 >= cull[0] && wy0 >= cull[1] && wx1 <= cull[2] && wy1 <= cull[3] {
        return BoundsTest::Contained;
    }
    BoundsTest::Partial
}

pub(crate) fn plan_chunk_cull(
    chunk_len: u32,
    slot_len: u32,
    bounds: LocalBounds,
    block_bounds: &[LocalBounds],
    nodes: &[SpatialNode],
    cull_rect: CullRect,
    cache: &mut Option<(u16, ResolvedSpatial)>,
) -> ChunkCull {
    let cull = match cull_rect {
        CullRect::Empty => return ChunkCull::Skip,
        CullRect::Disabled => return ChunkCull::DrawAll,
        CullRect::Rect(c) => c,
    };
    if chunk_len != slot_len {
        return ChunkCull::DrawAll;
    }
    let len_usize = slot_len as usize;
    let has_blocks = len_usize > CHUNK_BOUNDS_BLOCK
        && block_bounds.len() == len_usize.div_ceil(CHUNK_BOUNDS_BLOCK);
    match bounds {
        LocalBounds::Empty => ChunkCull::Skip,
        LocalBounds::Unbounded => {
            if has_blocks {
                ChunkCull::Blocks { single: None, cull }
            } else {
                ChunkCull::DrawAll
            }
        }
        LocalBounds::Bounded { spatial_id, rect } => {
            match resolve_spatial_cached(nodes, spatial_id, cull, cache) {
                ResolvedSpatial::Empty => ChunkCull::Skip,
                ResolvedSpatial::Unbounded => ChunkCull::DrawAll,
                ResolvedSpatial::Active { offset, cull: eff } => {
                    match test_local_rect(rect, offset, eff) {
                        BoundsTest::Culled => ChunkCull::Skip,
                        BoundsTest::Contained => ChunkCull::DrawAll,
                        BoundsTest::Partial => {
                            if has_blocks {
                                ChunkCull::Blocks {
                                    single: Some((offset, eff)),
                                    cull,
                                }
                            } else {
                                ChunkCull::DrawAll
                            }
                        }
                    }
                }
            }
        }
    }
}

#[inline]
fn block_visible(
    block: LocalBounds,
    single: Option<([f64; 2], [f64; 4])>,
    nodes: &[SpatialNode],
    cull: [f64; 4],
    cache: &mut Option<(u16, ResolvedSpatial)>,
) -> bool {
    match block {
        LocalBounds::Empty => false,
        LocalBounds::Unbounded => true,
        LocalBounds::Bounded { spatial_id, rect } => {
            if let Some((offset, eff)) = single {
                return test_local_rect(rect, offset, eff) != BoundsTest::Culled;
            }
            match resolve_spatial_cached(nodes, spatial_id, cull, cache) {
                ResolvedSpatial::Empty => false,
                ResolvedSpatial::Unbounded => true,
                ResolvedSpatial::Active { offset, cull: eff } => {
                    test_local_rect(rect, offset, eff) != BoundsTest::Culled
                }
            }
        }
    }
}

/// Emits maximal contiguous sub-ranges of `span` whose 64-instance sub-blocks intersect the active
/// cull rect (failing closed to visible for any `Unbounded` or missing entry).
pub(crate) fn for_each_visible_span(
    span: Range<u32>,
    block_bounds: &[LocalBounds],
    single: Option<([f64; 2], [f64; 4])>,
    nodes: &[SpatialNode],
    cull: [f64; 4],
    cache: &mut Option<(u16, ResolvedSpatial)>,
    mut emit: impl FnMut(Range<u32>),
) {
    if span.is_empty() {
        return;
    }
    let start = span.start as usize;
    let end = span.end as usize;
    let first_blk = start / CHUNK_BOUNDS_BLOCK;
    let last_blk = (end - 1) / CHUNK_BOUNDS_BLOCK;
    let mut run_start: Option<u32> = None;
    let mut run_end = 0u32;
    for b in first_blk..=last_blk {
        let blk_lo = b.saturating_mul(CHUNK_BOUNDS_BLOCK).max(start) as u32;
        let blk_hi = b
            .saturating_add(1)
            .saturating_mul(CHUNK_BOUNDS_BLOCK)
            .min(end) as u32;
        let visible = block_bounds
            .get(b)
            .copied()
            .is_none_or(|bb| block_visible(bb, single, nodes, cull, cache));
        if visible {
            if run_start.is_none() {
                run_start = Some(blk_lo);
            }
            run_end = blk_hi;
        } else if let Some(s) = run_start.take() {
            emit(s..run_end);
        }
    }
    if let Some(s) = run_start {
        emit(s..run_end);
    }
}

#[inline]
fn span_has_any_visible_block(
    span: &Range<u32>,
    block_bounds: &[LocalBounds],
    single: Option<([f64; 2], [f64; 4])>,
    nodes: &[SpatialNode],
    cull: [f64; 4],
    cache: &mut Option<(u16, ResolvedSpatial)>,
) -> bool {
    if span.is_empty() {
        return false;
    }
    let first_blk = (span.start as usize) / CHUNK_BOUNDS_BLOCK;
    let last_blk = (span.end as usize - 1) / CHUNK_BOUNDS_BLOCK;
    (first_blk..=last_blk).any(|b| {
        block_bounds
            .get(b)
            .copied()
            .is_none_or(|bb| block_visible(bb, single, nodes, cull, cache))
    })
}

/// Runs [`emit_span_draws`] on the full unculled `span` first so run-length and hybrid pipeline
/// heuristics select the exact same `(full_run, pipe_slot)` as an unculled draw, then intersects
/// each emitted `full_run` with visible 64-instance sub-blocks (merging contiguous visible blocks).
pub(crate) fn emit_culled_batch_runs(
    kinds: &[RunKind],
    span: Range<u32>,
    pinned_ready: Option<[bool; variant::PINNED_SLOTS]>,
    is_lcd_pass: bool,
    force_split: bool,
    policy: SpanRunPolicy,
    chunk_cull: ChunkCull,
    block_bounds: &[LocalBounds],
    nodes: &[SpatialNode],
    cache: &mut Option<(u16, ResolvedSpatial)>,
    mut emit: impl FnMut(Range<u32>, &Range<u32>, RunPipeline),
) {
    match chunk_cull {
        ChunkCull::Skip => {}
        ChunkCull::DrawAll => {
            emit_span_draws(
                kinds,
                span,
                pinned_ready,
                is_lcd_pass,
                force_split,
                policy,
                |run, pipe_slot| {
                    let full = run.clone();
                    emit(run, &full, pipe_slot);
                },
            );
        }
        ChunkCull::Blocks { single, cull } => {
            emit_span_draws(
                kinds,
                span,
                pinned_ready,
                is_lcd_pass,
                force_split,
                policy,
                |run, pipe_slot| {
                    for_each_visible_span(
                        run.clone(),
                        block_bounds,
                        single,
                        nodes,
                        cull,
                        cache,
                        |sub_run| emit(sub_run, &run, pipe_slot),
                    );
                },
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn resolve_lcd<'a>(
    kinds: &[RunKind],
    run: &Range<u32>,
    lcd_atlas: Option<&'a rune_gpu::RenderPipeline>,
    lcd: Option<&'a rune_gpu::RenderPipeline>,
    frame: &'a rune_gpu::RenderPipeline,
    pinned: Option<&'a [Option<rune_gpu::RenderPipeline>]>,
    base: &'a rune_gpu::RenderPipeline,
    avoid_dual_uber: bool,
) -> &'a rune_gpu::RenderPipeline {
    let slice = kinds.get(run.start as usize..run.end as usize);
    if let Some(atlas_pipe) = lcd_atlas
        && slice.is_some_and(|ks| !ks.is_empty() && ks.iter().all(|&k| k == RunKind::LcdGlyph))
    {
        atlas_pipe
    } else if avoid_dual_uber {
        if slice.is_some_and(|ks| !ks.is_empty() && ks.iter().all(|k| matches!(k, RunKind::LcdGlyph | RunKind::LcdOutlineGlyph))) {
            pinned
                .and_then(|p| p.get(variant::PINNED_SLOT_GLYPH))
                .and_then(Option::as_ref)
                .unwrap_or(base)
        } else {
            base
        }
    } else {
        lcd.unwrap_or(frame)
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn resolve_wide_pipeline<'a>(
    base: &'a rune_gpu::RenderPipeline,
    frame: &'a rune_gpu::RenderPipeline,
    pinned: Option<&'a [Option<rune_gpu::RenderPipeline>]>,
    slot: RunPipeline,
    is_lcd_pass: bool,
    avoid_warp_uber: bool,
    lcd: Option<&'a rune_gpu::RenderPipeline>,
    lcd_atlas: Option<&'a rune_gpu::RenderPipeline>,
    kinds: &[RunKind],
    run: &Range<u32>,
) -> &'a rune_gpu::RenderPipeline {
    let pick = |p: &'a [Option<rune_gpu::RenderPipeline>], idx: usize| {
        p.get(idx).and_then(Option::as_ref).unwrap_or(base)
    };
    match (pinned, slot) {
        (None, RunPipeline::General) if is_lcd_pass || avoid_warp_uber => base,
        (None | Some(_), RunPipeline::Lcd) => {
            resolve_lcd(kinds, run, lcd_atlas, lcd, frame, pinned, base, avoid_warp_uber)
        }
        (None, _) => frame,
        (Some(p), RunPipeline::PinnedRect) => pick(p, variant::PINNED_SLOT_RECT),
        (Some(p), RunPipeline::PinnedRectFast) => pick(p, variant::PINNED_SLOT_RECT_FAST),
        (Some(p), RunPipeline::PinnedRectOpaque) => pick(p, variant::PINNED_SLOT_RECT_OPAQUE),
        (Some(p), RunPipeline::PinnedShadow) => pick(p, variant::PINNED_SLOT_SHADOW),
        (Some(p), RunPipeline::PinnedGlyph) => pick(p, variant::PINNED_SLOT_GLYPH),
        (Some(p), RunPipeline::PinnedGlyphAtlas) => pick(p, variant::PINNED_SLOT_GLYPH_ATLAS),
        (Some(p), RunPipeline::PinnedImage) => pick(p, variant::PINNED_SLOT_IMAGE),
        (Some(p), RunPipeline::PinnedImageFast) => pick(p, variant::PINNED_SLOT_IMAGE_FAST),
        (Some(p), RunPipeline::PinnedTriangle) => pick(p, variant::PINNED_SLOT_TRIANGLE),
        (Some(p), RunPipeline::PinnedGradient) => pick(p, variant::PINNED_SLOT_GRADIENT),
        (Some(_), RunPipeline::General) => base,
    }
}

impl Renderer {
    pub(super) fn draw_chunks_inner(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        range: Range<u32>,
        unscaled_viewport: bool,
    ) {
        let Some(arena) = self.uploads.chunks.as_deref() else {
            return;
        };
        if !arena.is_active() {
            return;
        }
        let chunk_buf = arena.buffer.as_ref();
        let (origin, frame_size) = self.target_frame(None);
        let cull_rect = effective_cull_rect(
            origin,
            frame_size,
            pass.scissor(),
            pass.bound(),
            unscaled_viewport,
        );
        if matches!(cull_rect, CullRect::Empty) {
            return;
        }
        let spatial_nodes = self.uploads.active_spatial_nodes();
        let sp_blocks = self.uploads.spatial_fast_path_blocks();
        let frame_pipeline = self.draw_pipeline(format, None);
        let lcd_pipeline = self.lcd.uber();
        let lcd_atlas_pipeline = self.lcd.atlas();
        #[cfg(feature = "frame-profile")]
        let lcd_atlas_pipeline = lcd_atlas_pipeline.filter(|_| pinned_forced() != Some(false));
        let is_lcd_pass = lcd_pipeline.is_some_and(|lcd| std::ptr::eq(frame_pipeline, lcd));
        let pinned_enabled = can_use_pinned(
            std::ptr::eq(frame_pipeline, &self.pipeline),
            is_lcd_pass,
            true,
            format == self.format,
        );
        let opaque_safe = unscaled_viewport
            && origin[0].is_finite()
            && origin[1].is_finite()
            && origin[0].fract() == 0.0
            && origin[1].fract() == 0.0;
        let pinned = self.pinned.as_deref().and_then(|p| {
            let mut ready = pinned_mask(p);
            if !opaque_safe || sp_blocks.0 {
                ready[variant::PINNED_SLOT_RECT_OPAQUE] = false;
            }
            // Core-and-rim fast shaders place their interior core in prepared `g.viewport` pixels,
            // so mask them off whenever the hardware viewport is scaled or offset.
            if !unscaled_viewport {
                ready[variant::PINNED_SLOT_RECT] = false;
                ready[variant::PINNED_SLOT_GRADIENT] = false;
            }
            if !unscaled_viewport || sp_blocks.1 {
                ready[variant::PINNED_SLOT_RECT_FAST] = false;
            }
            if !unscaled_viewport || sp_blocks.2 {
                ready[variant::PINNED_SLOT_IMAGE_FAST] = false;
            }
            (pinned_enabled && has_draw_pinned(ready)).then_some((p, ready))
        });
        #[cfg(feature = "frame-profile")]
        let pinned = pinned.filter(|_| pinned_forced() != Some(false));
        let pinned_slice = pinned.map(|(p, _)| p);
        let pinned_ready = pinned.map(|(_, ready)| ready);
        let prefer_warp_pinned = pinned_enabled && self.avoid_warp_uber_for_spatial();
        let avoid_warp_uber = prefer_warp_pinned && self.warp_frame_has_spatial();
        let base_pipeline = if avoid_warp_uber {
            self.warp_classic_general_for(format).unwrap_or(&self.pipeline)
        } else {
            &self.pipeline
        };
        let warp_force_split = variant::lcd::should_force_split_warp(
            prefer_warp_pinned,
            avoid_warp_uber,
            pinned_ready.is_some(),
        );
        #[cfg(not(feature = "frame-profile"))]
        let force_split = warp_force_split;
        #[cfg(feature = "frame-profile")]
        let force_split = pinned_forced() == Some(true) || warp_force_split;
        let compact_gpu_gen = arena.compact_gpu_generation();
        let compact_gpu = self.compact_glyphs.active().filter(|cg| {
            self.vertex_entry == "vs"
                && self.layer_blend(None) != Blend::PlusLighter
                && cg.buffer_generation() == compact_gpu_gen
                && cg.pipeline_for(format).is_some()
        });
        let renderer_id = self.layers.descriptor_commit.renderer_id();
        let wide_buf_addr = chunk_buf.map(|b| std::ptr::from_ref(b.buffer()).addr());
        let (raw_pass, state) = pass.pass_and_state();
        let mut local_draws: u32 = 0;
        let mut last_spatial: Option<(u16, ResolvedSpatial)> = None;
        let first_chunk = arena
            .active_chunks
            .partition_point(|ac| ac.logical_start.saturating_add(ac.len) <= range.start);
        for ac in &arena.active_chunks[first_chunk..] {
            if ac.logical_start >= range.end {
                break;
            }
            let Some(slot) = arena.slots.get(&ac.chunk_id) else {
                continue;
            };
            let lo = range.start.max(ac.logical_start) - ac.logical_start;
            let hi = range.end.min(ac.logical_start + ac.len) - ac.logical_start;
            if lo >= hi {
                continue;
            }
            let chunk_cull = plan_chunk_cull(
                ac.len,
                slot.len,
                slot.bounds,
                &slot.block_bounds,
                spatial_nodes,
                cull_rect,
                &mut last_spatial,
            );
            if matches!(chunk_cull, ChunkCull::Skip) {
                continue;
            }
            let first_batch = slot.batches.partition_point(|(b, _)| b.end <= lo);
            for (batch, bind_kind) in &slot.batches[first_batch..] {
                if batch.start >= hi {
                    break;
                }
                let span = batch.start.max(lo)..batch.end.min(hi);
                if let ChunkCull::Blocks { single, cull } = chunk_cull
                    && !span_has_any_visible_block(
                        &span,
                        &slot.block_bounds,
                        single,
                        spatial_nodes,
                        cull,
                        &mut last_spatial,
                    )
                {
                    continue;
                }
                let bind = match *bind_kind {
                    BatchBind::Image(page) => self
                        .images
                        .get(page)
                        .and_then(Option::as_ref)
                        .map_or(&self.bind_group, |(_, b)| b),
                    BatchBind::Glyph(page) => {
                        let Some(b) = runs::resolve_glyph_bind(
                            self.atlas_pages.get(page).map(|(_, b)| b),
                            &self.bind_group,
                            runs::span_has_glyph(&slot.kinds, span.clone()),
                            page,
                        ) else {
                            continue;
                        };
                        b
                    }
                };
                if state.set_group0(renderer_id, std::ptr::from_ref(bind).addr()) {
                    raw_pass.set_bind_group(0, bind, &[]);
                }
                let slot_compact = slot.compact.as_deref();
                let compact_runs = slot_compact.map_or(&[][..], |c| c.runs.as_slice());
                for_each_chunk_draw_op(
                    &slot.kinds,
                    span,
                    compact_runs,
                    pinned_ready,
                    is_lcd_pass,
                    force_split,
                    self.span_run_policy,
                    chunk_cull,
                    &slot.block_bounds,
                    spatial_nodes,
                    &mut last_spatial,
                    |op| match op {
                        ChunkDrawOp::Wide {
                            wide_range,
                            full_run,
                            pipe_slot,
                            ..
                        } => {
                            let (Some(cb), Some(addr)) = (chunk_buf, wide_buf_addr) else {
                                return;
                            };
                            if state.set_vertex(renderer_id, addr) {
                                raw_pass.set_vertex_buffer(0, cb.slice(..));
                            }
                            let pipeline = resolve_wide_pipeline(
                                base_pipeline,
                                frame_pipeline,
                                pinned_slice,
                                pipe_slot,
                                is_lcd_pass,
                                avoid_warp_uber,
                                lcd_pipeline,
                                lcd_atlas_pipeline,
                                &slot.kinds,
                                &full_run,
                            );
                            if set_pipeline_preserving_style_block(
                                state,
                                renderer_id,
                                std::ptr::from_ref(pipeline).addr(),
                            ) {
                                raw_pass.set_pipeline(pipeline);
                            }
                            local_draws = local_draws.saturating_add(1);
                            raw_pass.draw(
                                0..super::culled::wide_vertex_count(&self.uber, pinned_slice, pipeline),
                                (ac.offset + wide_range.start)..(ac.offset + wide_range.end),
                            );
                        }
                        ChunkDrawOp::Compact {
                            run_idx,
                            compact_range,
                            ..
                        } => {
                            let (Some(cslot), Some(cg)) = (slot_compact, compact_gpu) else {
                                debug_assert!(
                                    false,
                                    "compact glyph pipeline unavailable for chunk format {format:?} while wide instances are compacted",
                                );
                                return;
                            };
                            let run = cslot.runs[run_idx];
                            let unfaded = resolve_chunk_compact_unfaded(
                                run.unfaded,
                                sp_blocks.1,
                                cslot.run_spatial_id(run_idx),
                                &self.uploads,
                            );
                            let compact_pipe = if run.is_lcd {
                                if is_lcd_pass {
                                    cg.lcd_pipeline_for_run(format, unfaded)
                                } else {
                                    cg.lcd_gray_pipeline_for(format)
                                }
                            } else {
                                cg.pipeline_for_run(format, unfaded)
                            };
                            let Some(compact_pipe) = compact_pipe else {
                                debug_assert!(
                                    false,
                                    "compact glyph variant pipeline unavailable for chunk format {format:?} (lcd={}, unfaded={})",
                                    run.is_lcd,
                                    unfaded,
                                );
                                return;
                            };
                            if set_pipeline_preserving_style_block(
                                state,
                                renderer_id,
                                std::ptr::from_ref(compact_pipe).addr(),
                            ) {
                                raw_pass.set_pipeline(compact_pipe);
                            }
                            let compact_buf_addr =
                                std::ptr::from_ref(cg.vertex_buffer.buffer()).addr();
                            if state.set_vertex(renderer_id, compact_buf_addr) {
                                raw_pass.set_vertex_buffer(0, cg.vertex_buffer.slice(..));
                            }
                            let style_bg_addr = std::ptr::from_ref(&cg.style_bind_group).addr();
                            let style_block = cslot.style_offset + run.style_block;
                            if state.set_style_block(renderer_id, style_bg_addr, style_block) {
                                raw_pass.set_bind_group(
                                    1,
                                    &cg.style_bind_group,
                                    &[cg.dynamic_offset(style_block)],
                                );
                            }
                            local_draws = local_draws.saturating_add(1);
                            raw_pass.draw(
                                0..4,
                                (cslot.glyph_offset + compact_range.start)
                                    ..(cslot.glyph_offset + compact_range.end),
                            );
                        }
                    },
                );
            }
        }
        self.frame_draw_counters.add_draws(local_draws);
    }
}

#[cfg(test)]
#[path = "chunks_tests.rs"]
mod tests;
