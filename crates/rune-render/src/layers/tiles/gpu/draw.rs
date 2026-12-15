//! Tile render-pass instance emission with inline hardware scissor preservation.

use std::ops::Range;

use super::super::super::Target;
use super::super::super::plan::Planned;
use super::super::has_visible_in_range;
use crate::{BatchBind, NO_CLIP, Renderer};

impl Renderer {
    /// Draws an instance range inside a single tiled cache target, preserving inline hardware
    /// scissor clips relative to `tile_origin`/`tile_size` and submitting only `visible_runs`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_tile_range(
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
        if !has_visible_in_range(visible_runs, &range) {
            return;
        }
        let mut cursor = range.start;
        let plan_start = self.layers.plan.partition_point(|l| l.begin < range.start);
        for l in &self.layers.plan[plan_start..] {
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
                    Some(outer_scissor)
                } else {
                    let next = tile_scissor(l.clip, tile_origin, tile_size, outer_scissor);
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
                        tile_size,
                        inner,
                    );
                    if l.clip != NO_CLIP {
                        let [x, y, w, h] =
                            outer_scissor.unwrap_or([0, 0, tile_size[0], tile_size[1]]);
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
                    self.layers.tiled.drawn_instances.fetch_add(
                        u64::from(vis.end - vis.start),
                        std::sync::atomic::Ordering::Relaxed,
                    );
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

/// Device scissor `[x, y, w, h]` for an inline `clip` in the tile at `origin`/`size`, inside `outer`.
fn tile_scissor(
    clip: [f32; 4],
    origin: [f32; 2],
    size: [u32; 2],
    outer: Option<[u32; 4]>,
) -> Option<[u32; 4]> {
    let (cx0, cy0) = (clip[0].max(origin[0]), clip[1].max(origin[1]));
    let cx1 = clip[2].min(origin[0] + size[0] as f32);
    let cy1 = clip[3].min(origin[1] + size[1] as f32);
    if !(cx1 > cx0 && cy1 > cy0) {
        return None;
    }
    let px =
        |v: f32, a: usize, r: fn(f32) -> f32| r(v - origin[a]).clamp(0.0, size[a] as f32) as u32;
    let (mut x0, mut y0) = (px(cx0, 0, f32::floor), px(cy0, 1, f32::floor));
    let (mut x1, mut y1) = (px(cx1, 0, f32::ceil), px(cy1, 1, f32::ceil));
    if let Some([ox, oy, ow, oh]) = outer {
        (x0, y0, x1, y1) = (x0.max(ox), y0.max(oy), x1.min(ox + ow), y1.min(oy + oh));
    }
    (x1 > x0 && y1 > y0).then(|| [x0, y0, x1 - x0, y1 - y0])
}
