//! Visible-run overlap helpers, flat wide-pipeline resolution, and scoped damage-cull state.

use super::runs::{RunKind, RunPipeline, SpanRunPolicy, emit_span_draws};
#[cfg(any(feature = "uber-shaders", test))]
use crate::{Instance, Renderer};
use crate::variant;

/// Vertex count for the 14-vertex core-and-rim triangle strip drawn by `rect_fast.wgsl` and
/// `image_fast.wgsl` (10 rim vertices, 2 degenerate bridge triangles, and 4 core vertices).
pub(crate) const FAST_SHAPE_VERTICES: u32 = 14;

/// Vertex count for the renderer's general (non-pinned) frame pipeline.
#[inline]
pub(crate) const fn frame_vertex_count(uber: &variant::Uber) -> u32 {
    if matches!(uber, variant::Uber::FlatCore) { FAST_SHAPE_VERTICES } else { 4 }
}

/// Vertex count for one wide instance drawn with `pipeline` (`14` for `rect_fast.wgsl` and
/// `image_fast.wgsl`, `4` for every other wide pipeline).
#[cfg(any(feature = "uber-shaders", test))]
#[inline]
pub(crate) fn wide_vertex_count(
    uber: &variant::Uber,
    pinned: Option<&[Option<rune_gpu::RenderPipeline>]>,
    pipeline: &rune_gpu::RenderPipeline,
) -> u32 {
    if matches!(uber, variant::Uber::FlatCore) {
        return FAST_SHAPE_VERTICES;
    }
    if let Some(p) = pinned
        && [
            variant::PINNED_SLOT_RECT,
            variant::PINNED_SLOT_RECT_FAST,
            variant::PINNED_SLOT_IMAGE_FAST,
            variant::PINNED_SLOT_GRADIENT,
        ]
            .iter()
            .any(|&slot| p.get(slot).and_then(Option::as_ref).is_some_and(|q| std::ptr::eq(q, pipeline)))
    {
        return FAST_SHAPE_VERTICES;
    }
    4
}

#[inline]
pub(crate) fn range_overlaps_runs(range: std::ops::Range<u32>, runs: &[std::ops::Range<u32>]) -> bool {
    if range.is_empty() || runs.is_empty() {
        return false;
    }
    let idx = runs.partition_point(|r| r.end <= range.start);
    runs.get(idx).is_some_and(|r| r.start < range.end)
}

#[inline]
pub(super) fn index_in_runs(at: u32, runs: &[std::ops::Range<u32>]) -> bool {
    let idx = runs.partition_point(|r| r.end <= at);
    runs.get(idx).is_some_and(|r| r.start <= at)
}

/// Emits coalesced ascending intersections of `range` with ascending `runs`.
pub(crate) fn for_each_range_overlap(
    range: std::ops::Range<u32>,
    runs: &[std::ops::Range<u32>],
    mut emit: impl FnMut(std::ops::Range<u32>),
) {
    if range.is_empty() || runs.is_empty() {
        return;
    }
    let start_idx = runs.partition_point(|r| r.end <= range.start);
    let mut cur: Option<std::ops::Range<u32>> = None;
    for r in &runs[start_idx..] {
        if r.start >= range.end {
            break;
        }
        let lo = r.start.max(range.start);
        let hi = r.end.min(range.end);
        if lo >= hi {
            continue;
        }
        match &mut cur {
            Some(prev) if lo <= prev.end => prev.end = prev.end.max(hi),
            _ => {
                if let Some(prev) = cur.replace(lo..hi) {
                    emit(prev);
                }
            }
        }
    }
    if let Some(prev) = cur {
        emit(prev);
    }
}

#[cfg(any(feature = "uber-shaders", test))]
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_flat_wide_pipeline<'a>(
    renderer: &'a Renderer,
    base_pipeline: &'a rune_gpu::RenderPipeline,
    frame_pipeline: &'a rune_gpu::RenderPipeline,
    lcd_pipeline: Option<&'a rune_gpu::RenderPipeline>,
    lcd_atlas_pipeline: Option<&'a rune_gpu::RenderPipeline>,
    pinned_slice: Option<&'a [Option<rune_gpu::RenderPipeline>]>,
    shadow_all: Option<&[Instance]>,
    sp_blocks: (bool, bool, bool),
    is_lcd_pass: bool,
    avoid_warp_uber: bool,
    classify: &std::ops::Range<u32>,
    slot: RunPipeline,
) -> &'a rune_gpu::RenderPipeline {
    let slot = renderer.uploads.resolve_spatial_pipeline(
        slot,
        shadow_all,
        classify.clone(),
        sp_blocks,
        pinned_slice,
    );
    let pick = |p: &'a [Option<rune_gpu::RenderPipeline>], idx: usize| {
        p.get(idx).and_then(Option::as_ref).unwrap_or(base_pipeline)
    };
    match (pinned_slice, slot) {
        (None, RunPipeline::General) if is_lcd_pass || avoid_warp_uber => base_pipeline,
        (None | Some(_), RunPipeline::Lcd) => super::chunks::resolve_lcd(
            &renderer.kinds,
            classify,
            lcd_atlas_pipeline,
            lcd_pipeline,
            frame_pipeline,
            pinned_slice,
            base_pipeline,
            avoid_warp_uber,
        ),
        (None, _) => frame_pipeline,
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
        (Some(_), RunPipeline::General) => base_pipeline,
    }
}

/// Runs [`emit_span_draws`] on the full unculled `span` first so run-length and hybrid pipeline
/// heuristics choose the exact same `(full_run, slot)` as an unculled draw, then intersects each
/// emitted `full_run` with ascending `visible_runs`.
///
/// Invokes `resolve(&full_run, slot)` lazily at most once per `full_run` (zero times when no
/// entry in `visible_runs` overlaps `full_run`, and once across all disjoint intersections).
pub(crate) fn emit_culled_wide_runs<P: Copy>(
    kinds: &[RunKind],
    span: std::ops::Range<u32>,
    pinned_ready: Option<[bool; variant::PINNED_SLOTS]>,
    is_lcd_pass: bool,
    force_split: bool,
    policy: SpanRunPolicy,
    visible_runs: Option<&[std::ops::Range<u32>]>,
    mut resolve: impl FnMut(&std::ops::Range<u32>, RunPipeline) -> P,
    mut emit: impl FnMut(std::ops::Range<u32>, RunPipeline, P),
) -> bool {
    emit_span_draws(kinds, span, pinned_ready, is_lcd_pass, force_split, policy, |full_run, slot| match visible_runs {
        None => {
            let resolved = resolve(&full_run, slot);
            emit(full_run, slot, resolved);
        }
        Some(vr) => {
            let mut resolved: Option<P> = None;
            for_each_range_overlap(full_run.clone(), vr, |sub_run| {
                let r = *resolved.get_or_insert_with(|| resolve(&full_run, slot));
                emit(sub_run, slot, r);
            });
        }
    })
}

#[cfg(any(feature = "partial-damage", test))]
pub(super) struct ActiveCulledRuns {
    pub(super) renderer_id: u64,
    pub(super) runs: std::sync::Arc<crate::damaged::Runs>,
    pub(super) rect_idx: usize,
}

#[cfg(any(feature = "partial-damage", test))]
rune_core::tls::thread_local! {
    static ACTIVE_CULLED_RUNS: std::cell::RefCell<Option<ActiveCulledRuns>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(feature = "partial-damage", test))]
pub(super) struct RestoreCulledRuns(pub(super) Option<ActiveCulledRuns>);

#[cfg(any(feature = "partial-damage", test))]
impl Drop for RestoreCulledRuns {
    fn drop(&mut self) {
        let prev = self.0.take();
        ACTIVE_CULLED_RUNS.with(|cell| {
            *cell.borrow_mut() = prev;
        });
    }
}

#[cfg(any(feature = "partial-damage", test))]
pub(super) fn take_matching_culled_runs(renderer_id: u64) -> Option<ActiveCulledRuns> {
    ACTIVE_CULLED_RUNS.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|a| a.renderer_id == renderer_id) {
            slot.take()
        } else {
            None
        }
    })
}

/// Scopes `runs[rect_idx]` for root `draw_plain` calls emitted by `fx::draw_layer_range` while
/// traversing an overlapping top-level layer scope. Cleared while executing `draw_plain_culled`
/// so re-entrant compositor hooks cannot inherit the outer rect's cull runs.
#[cfg(any(feature = "partial-damage", test))]
pub(crate) fn with_culled_runs<R>(
    renderer_id: u64,
    runs: std::sync::Arc<crate::damaged::Runs>,
    rect_idx: usize,
    f: impl FnOnce() -> R,
) -> R {
    let prev = ACTIVE_CULLED_RUNS.with(|cell| {
        cell.borrow_mut().replace(ActiveCulledRuns { renderer_id, runs, rect_idx })
    });
    let _restore = RestoreCulledRuns(prev);
    f()
}
