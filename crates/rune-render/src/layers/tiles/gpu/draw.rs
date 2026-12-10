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
        pass: &mut wgpu::RenderPass<'_>,
        format: wgpu::TextureFormat,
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
                if l.clip != NO_CLIP {
                    let cx0 = l.clip[0].max(tile_origin[0]);
                    let cy0 = l.clip[1].max(tile_origin[1]);
                    let cx1 = l.clip[2].min(tile_origin[0] + tile_size[0] as f32);
                    let cy1 = l.clip[3].min(tile_origin[1] + tile_size[1] as f32);
                    if cx1 > cx0 && cy1 > cy0 {
                        let mut x0 = ((cx0 - tile_origin[0])
                            .floor()
                            .clamp(0.0, tile_size[0] as f32))
                            as u32;
                        let mut y0 = ((cy0 - tile_origin[1])
                            .floor()
                            .clamp(0.0, tile_size[1] as f32))
                            as u32;
                        let mut x1 = ((cx1 - tile_origin[0])
                            .ceil()
                            .clamp(0.0, tile_size[0] as f32))
                            as u32;
                        let mut y1 = ((cy1 - tile_origin[1])
                            .ceil()
                            .clamp(0.0, tile_size[1] as f32))
                            as u32;
                        if let Some([ox, oy, ow, oh]) = outer_scissor {
                            x0 = x0.max(ox);
                            y0 = y0.max(oy);
                            x1 = x1.min(ox + ow);
                            y1 = y1.min(oy + oh);
                        }
                        if x1 > x0 && y1 > y0 {
                            let next = [x0, y0, x1 - x0, y1 - y0];
                            pass.set_scissor_rect(next[0], next[1], next[2], next[3]);
                            self.draw_tile_range(
                                pass,
                                format,
                                l.begin + 1..l.end,
                                layer_index,
                                target,
                                visible_runs,
                                tile_origin,
                                tile_size,
                                Some(next),
                            );
                            match outer_scissor {
                                Some([ox, oy, ow, oh]) => pass.set_scissor_rect(ox, oy, ow, oh),
                                None => pass.set_scissor_rect(0, 0, tile_size[0], tile_size[1]),
                            }
                        }
                    }
                } else {
                    self.draw_tile_range(
                        pass,
                        format,
                        l.begin + 1..l.end,
                        layer_index,
                        target,
                        visible_runs,
                        tile_origin,
                        tile_size,
                        outer_scissor,
                    );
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
        pass: &mut wgpu::RenderPass<'_>,
        format: wgpu::TextureFormat,
        range: Range<u32>,
        layer_index: usize,
        target: &Target,
        visible_runs: &[Range<u32>],
        cull_end: u32,
    ) {
        if range.is_empty() || visible_runs.is_empty() {
            return;
        }
        let run_start = visible_runs.partition_point(|r| r.end <= range.start);
        if visible_runs
            .get(run_start)
            .is_none_or(|r| r.start >= range.end)
        {
            return;
        }
        let cull_active = !self.uploads.occlusion.is_empty();
        let pipeline = self.draw_pipeline(format, Some(layer_index));
        let mut pipeline_bound = false;
        let mut bound_group: Option<BatchBind> = None;
        let mut vertex_bound = false;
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
                let mut draw_vis = |vis: Range<u32>| {
                    if !pipeline_bound {
                        pass.set_pipeline(pipeline);
                        pipeline_bound = true;
                    }
                    if !vertex_bound {
                        pass.set_vertex_buffer(0, self.instances.slice(..));
                        vertex_bound = true;
                    }
                    if bound_group != Some(*bind_kind) {
                        let bind = match *bind_kind {
                            BatchBind::Image(page) => target
                                .images
                                .get(page)
                                .and_then(Option::as_ref)
                                .unwrap_or(&target.base),
                            BatchBind::Glyph(page) => target
                                .glyphs
                                .get(page)
                                .and_then(Option::as_ref)
                                .unwrap_or(&target.base),
                        };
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
                if batch.end <= run.end {
                    batch_idx += 1;
                } else {
                    break;
                }
            }
        }
    }
}
