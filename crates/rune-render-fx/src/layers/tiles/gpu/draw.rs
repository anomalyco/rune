//! Tile render-pass instance emission with inline hardware scissor preservation.

use std::ops::Range;

use super::super::super::{LayersFxSlotExt as _, Target};
use super::super::super::plan::Planned;
use super::super::has_visible_in_range;
use crate::{BatchBind, NO_CLIP};

impl LayersTilesGpuDrawFxExt for crate::Renderer {
    /// Draws an instance range inside a single tiled cache target, preserving inline hardware
    /// scissor clips relative to `tile_origin`/`tile_size` and submitting only `visible_runs`.
    #[allow(clippy::too_many_arguments)]
    fn draw_tile_range(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        range: Range<u32>,
        layer_index: usize,
        target: &Target,
        visible_runs: &[Range<u32>],
        tile_origin: [f32; 2],
        tile_size: [u32; 2],
        outer_scissor: Option<[u32; 4]>,
    ) {
        let target_size = [target.texture.width(), target.texture.height()];
        let bounds = [tile_size[0].min(target_size[0]), tile_size[1].min(target_size[1])];
        if bounds[0] == 0 || bounds[1] == 0 || !has_visible_in_range(visible_runs, &range) {
            return;
        }
        let clamped_outer = match outer_scissor {
            Some(rect) => {
                let Some(clamped) = saturate_tile_scissor(rect, bounds) else {
                    return;
                };
                Some(clamped)
            }
            None => None,
        };
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        let mut cursor = range.start;
        let plan_start = fx.plan.partition_point(|l| l.begin < range.start);
        for l in &fx.plan[plan_start..] {
            if l.begin >= range.end {
                break;
            }
            if l.begin < cursor {
                continue;
            }
            self.draw_tile_instances(
                pass,
                format,
                cursor..l.begin,
                layer_index,
                target,
                visible_runs,
                range.end,
            );
            if l.planned == Planned::Inline
                && has_visible_in_range(visible_runs, &(l.begin + 1..l.end))
            {
                let inner = if l.clip == NO_CLIP {
                    Some(clamped_outer)
                } else {
                    let next = tile_scissor(l.clip, tile_origin, bounds, clamped_outer);
                    if let Some([x, y, w, h]) = next {
                        pass.set_scissor_rect(x, y, w, h);
                    }
                    next.map(Some)
                };
                if let Some(inner) = inner {
                    self.draw_tile_range(
                        pass,
                        format,
                        l.begin + 1..l.end,
                        layer_index,
                        target,
                        visible_runs,
                        tile_origin,
                        bounds,
                        inner,
                    );
                    if l.clip != NO_CLIP
                        && let Some([x, y, w, h]) = saturate_tile_scissor(
                            clamped_outer.unwrap_or([0, 0, bounds[0], bounds[1]]),
                            bounds,
                        )
                    {
                        pass.set_scissor_rect(x, y, w, h);
                    }
                }
            }
            cursor = l.end + 1;
        }
        self.draw_tile_instances(
            pass,
            format,
            cursor..range.end,
            layer_index,
            target,
            visible_runs,
            range.end,
        );
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersTilesGpuDrawFxExt {
    fn draw_tile_range(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: Range<u32>, p3: usize, p4: &Target, p5: &[Range<u32>], p6: [f32; 2], p7: [u32; 2], p8: Option<[u32; 4]>);
}

impl LayersTilesGpuDrawPrivFxExt for crate::Renderer {

    #[allow(clippy::too_many_arguments)]
    fn draw_tile_instances(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        range: Range<u32>,
        layer_index: usize,
        target: &Target,
        visible_runs: &[Range<u32>],
        cull_end: u32,
    ) {
        let run_start = visible_runs.partition_point(|r| r.end <= range.start);
        let first_run = visible_runs.get(run_start);
        if range.is_empty() || first_run.is_none_or(|r| r.start >= range.end) {
            return;
        }
        let cull_active = !self.uploads.occlusion.is_empty();
        let pipeline = self.draw_pipeline(format, Some(layer_index));
        let mut bound_group: Option<BatchBind> = None;
        let first_start = visible_runs[run_start].start.max(range.start);
        let mut batch_idx = self
            .image_batches
            .partition_point(|(batch, _)| batch.end <= first_start);
        for raw_run in &visible_runs[run_start..] {
            if raw_run.start >= range.end {
                break;
            }
            let run = raw_run.start.max(range.start)..raw_run.end.min(range.end);
            if self
                .image_batches
                .get(batch_idx)
                .is_some_and(|(batch, _)| batch.end <= run.start)
            {
                batch_idx += self.image_batches[batch_idx..]
                    .partition_point(|(batch, _)| batch.end <= run.start);
            }
            while batch_idx < self.image_batches.len() {
                let (batch, bind_kind) = &self.image_batches[batch_idx];
                if batch.start >= run.end {
                    break;
                }
                let span = batch.start.max(run.start)..batch.end.min(run.end);
                let bind = match *bind_kind {
                    BatchBind::Image(page) => {
                        target.images.get(page).and_then(Option::as_ref).unwrap_or(&target.base)
                    }
                    BatchBind::Glyph(page) => {
                        let Some(b) = crate::draw::runs::resolve_glyph_bind(
                            target.glyphs.get(page).and_then(Option::as_ref),
                            &target.base,
                            crate::draw::runs::span_has_glyph(&self.kinds, span.clone()),
                            page,
                        ) else {
                            if batch.end > run.end {
                                break;
                            }
                            batch_idx += 1;
                            continue;
                        };
                        b
                    }
                };
                let mut draw_vis = |vis: Range<u32>| {
                    // The first draw binds the pipeline, instances, and a bind group together.
                    if bound_group.is_none() {
                        pass.set_pipeline(pipeline);
                        pass.set_vertex_buffer(0, self.instances.slice(..));
                    }
                    if bound_group != Some(*bind_kind) {
                        pass.set_bind_group(0, bind, &[]);
                        bound_group = Some(*bind_kind);
                    }
                    #[cfg(any(test, feature = "test-hooks"))]
                    if let Some(fx) = self.layers.fx.layers_ref() {
                        fx.tiled.drawn_instances.fetch_add(
                        u64::from(vis.end - vis.start),
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    }
                    pass.draw(0..4, vis);
                };
                if cull_active {
                    self.uploads
                        .occlusion
                        .for_each_visible(span, cull_end, draw_vis);
                } else {
                    draw_vis(span);
                }
                if batch.end > run.end {
                    break;
                }
                batch_idx += 1;
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersTilesGpuDrawPrivFxExt {
    fn draw_tile_instances(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: Range<u32>, p3: usize, p4: &Target, p5: &[Range<u32>], p6: u32);
}

/// Clamps a scissor rect `[x, y, width, height]` against `target_size` using saturating
/// arithmetic, returning `None` when empty or outside the attachment.
#[inline]
pub(in super::super) fn saturate_tile_scissor(rect: [u32; 4], target_size: [u32; 2]) -> Option<[u32; 4]> {
    let [x, y, w, h] = rect;
    let [tw, th] = target_size;
    if x >= tw || y >= th || w == 0 || h == 0 {
        return None;
    }
    let cw = w.min(tw.saturating_sub(x));
    let ch = h.min(th.saturating_sub(y));
    (cw > 0 && ch > 0).then_some([x, y, cw, ch])
}

/// Device scissor `[x, y, w, h]` for an inline `clip` in the tile at `origin`/`size`, inside `outer`.
/// Rejects non-finite coordinates, zero/empty rects, and rects completely outside `size` or `outer`.
pub(in super::super) fn tile_scissor(
    clip: [f32; 4],
    origin: [f32; 2],
    size: [u32; 2],
    outer: Option<[u32; 4]>,
) -> Option<[u32; 4]> {
    if size[0] == 0
        || size[1] == 0
        || !clip.iter().all(|v| v.is_finite())
        || !origin.iter().all(|v| v.is_finite())
        || !(clip[2] > clip[0] && clip[3] > clip[1])
    {
        return None;
    }
    let (ox, oy) = (f64::from(origin[0]), f64::from(origin[1]));
    let (tw, th) = (f64::from(size[0]), f64::from(size[1]));
    let (cx0, cy0) = (f64::from(clip[0]).max(ox), f64::from(clip[1]).max(oy));
    let (cx1, cy1) = (f64::from(clip[2]).min(ox + tw), f64::from(clip[3]).min(oy + th));
    if !(cx1 > cx0 && cy1 > cy0) {
        return None;
    }
    let px = |v: f64, o: f64, max: u32, round: fn(f64) -> f64| -> u32 {
        let rel = round(v - o);
        if !rel.is_finite() || rel <= 0.0 {
            0
        } else if rel >= f64::from(max) {
            max
        } else {
            (rel as u32).min(max)
        }
    };
    let (mut x0, mut y0) = (px(cx0, ox, size[0], f64::floor), px(cy0, oy, size[1], f64::floor));
    let (mut x1, mut y1) = (px(cx1, ox, size[0], f64::ceil), px(cy1, oy, size[1], f64::ceil));
    if let Some(outer_rect) = outer {
        let [sx, sy, sw, sh] = saturate_tile_scissor(outer_rect, size)?;
        x0 = x0.max(sx);
        y0 = y0.max(sy);
        x1 = x1.min(sx.saturating_add(sw));
        y1 = y1.min(sy.saturating_add(sh));
    }
    saturate_tile_scissor([x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)], size)
}
