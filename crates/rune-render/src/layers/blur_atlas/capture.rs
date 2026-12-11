//! Atlas-space instance translation and command coalescing for O(pages) Pass 0 capture.

use std::ops::Range;

use super::super::plan::Disposition;
use super::super::*;
use super::CaptureCmd;

const OPEN_CLIP_EDGE: f32 = 1e6;

#[inline]
fn atlas_scissor(
    clip: [f32; 4],
    dx: f32,
    dy: f32,
    page_size: [u32; 2],
    outer: [u32; 4],
) -> Option<[u32; 4]> {
    let px = |v: f32, d: f32, max: u32, r: fn(f32) -> f32| r(v + d).clamp(0.0, max as f32) as u32;
    let x0 = px(clip[0], dx, page_size[0], f32::floor).max(outer[0]);
    let y0 = px(clip[1], dy, page_size[1], f32::floor).max(outer[1]);
    let x1 = px(clip[2], dx, page_size[0], f32::ceil).min(outer[0] + outer[2]);
    let y1 = px(clip[3], dy, page_size[1], f32::ceil).min(outer[1] + outer[3]);
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

/// Shifts a nested child's blur-atlas composite quad by `(dx, dy)` without disturbing `border`
/// (which carries Small-σ tap offsets/weights rather than a turn pivot).
#[inline]
fn shift_composite_quad(mut quad: Instance, dx: f32, dy: f32) -> Instance {
    quad.rect[0] += dx;
    quad.rect[1] += dy;
    for (k, edge) in quad.clip.iter_mut().enumerate() {
        if edge.abs() < OPEN_CLIP_EDGE {
            *edge += if k & 1 == 0 { dx } else { dy };
        }
    }
    if quad.radii[3] > 0.0 {
        quad.radii[0] += dx;
        quad.radii[1] += dy;
    }
    quad
}

impl Renderer {
    #[allow(clippy::too_many_arguments)]
    fn emit_plain_capture_span(
        &self,
        instances: &[Instance],
        span: Range<u32>,
        cull_end: u32,
        dx: f32,
        dy: f32,
        page_size: [u32; 2],
        tile_scissor: [u32; 4],
        cur_scissor: [u32; 4],
        cur_bind: &mut BatchBind,
        out_inst: &mut Vec<Instance>,
        out_cmds: &mut Vec<CaptureCmd>,
    ) {
        let full_scissor = [0, 0, page_size[0], page_size[1]];
        let mut push_vis = |vis: Range<u32>| {
            for raw_idx in vis {
                let Some(raw) = instances.get(raw_idx as usize) else { continue };
                let mut shifted = *raw;
                shifted.translate(dx, dy);
                let bind = match raw.kind() {
                    Some(Kind::Image) => {
                        *cur_bind = BatchBind::Image(raw.params[0] as usize);
                        *cur_bind
                    }
                    Some(Kind::Glyph) if (raw.params[2] as usize) > 0 => {
                        *cur_bind = BatchBind::Glyph(raw.params[2] as usize - 1);
                        *cur_bind
                    }
                    _ => *cur_bind,
                };
                let (x0, y0, x1, y1) = shifted.layer_bounds_non_scope();
                let fits_tile = cur_scissor == tile_scissor
                    && x0 >= tile_scissor[0] as f32
                    && y0 >= tile_scissor[1] as f32
                    && x1 <= (tile_scissor[0] + tile_scissor[2]) as f32
                    && y1 <= (tile_scissor[1] + tile_scissor[3]) as f32;
                let scissor = if fits_tile { full_scissor } else { cur_scissor };
                let idx = out_inst.len() as u32;
                out_inst.push(shifted);
                if let Some(CaptureCmd::Plain {
                    bind: pb,
                    scissor: ps,
                    range: pr,
                }) = out_cmds.last_mut()
                    && *pb == bind
                    && *ps == scissor
                    && pr.1 == idx
                {
                    pr.1 = idx + 1;
                } else {
                    out_cmds.push(CaptureCmd::Plain {
                        bind,
                        scissor,
                        range: (idx, idx + 1),
                    });
                }
            }
        };
        if !self.uploads.occlusion.is_empty() {
            self.uploads.occlusion.for_each_visible(span, cull_end, push_vis);
        } else {
            push_vis(span);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn collect_tile_capture_range(
        &self,
        instances: &[Instance],
        range: Range<u32>,
        dx: f32,
        dy: f32,
        page_size: [u32; 2],
        tile_scissor: [u32; 4],
        cur_scissor: [u32; 4],
        cur_bind: &mut BatchBind,
        out_inst: &mut Vec<Instance>,
        out_nested: &mut Vec<Instance>,
        out_cmds: &mut Vec<CaptureCmd>,
    ) {
        let mut cursor = range.start;
        let plan_start = self.layers.plan.partition_point(|l| l.begin < range.start);
        for (offset, l) in self.layers.plan[plan_start..].iter().enumerate() {
            let child_idx = plan_start + offset;
            if l.begin >= range.end {
                break;
            }
            if l.begin < cursor {
                continue;
            }
            if cursor < l.begin {
                self.emit_plain_capture_span(
                    instances,
                    cursor..l.begin,
                    range.end,
                    dx,
                    dy,
                    page_size,
                    tile_scissor,
                    cur_scissor,
                    cur_bind,
                    out_inst,
                    out_cmds,
                );
            }
            let disp = self
                .layers
                .planner
                .dispositions
                .get(child_idx)
                .copied()
                .unwrap_or(Disposition::Skip);
            match disp {
                Disposition::BlurAtlas { .. } => {
                    if let Some((cp_idx, cs_idx)) = self.layers.blur_atlas.lookup(child_idx)
                        && let Some(cpage) = self.layers.blur_atlas.pages.get(cp_idx)
                        && let Some(ctile) = cpage.tiles.get(cs_idx)
                    {
                        let nq_idx = out_nested.len() as u32;
                        out_nested.push(shift_composite_quad(ctile.composite_quad, dx, dy));
                        out_cmds.push(CaptureCmd::NestedChild {
                            child_page: cp_idx as u16,
                            nested_quad_idx: nq_idx,
                            scissor: cur_scissor,
                        });
                    }
                }
                Disposition::Inline => {
                    if l.clip != NO_CLIP {
                        if let Some(next) = atlas_scissor(l.clip, dx, dy, page_size, cur_scissor) {
                            self.collect_tile_capture_range(
                                instances,
                                l.begin + 1..l.end,
                                dx,
                                dy,
                                page_size,
                                tile_scissor,
                                next,
                                cur_bind,
                                out_inst,
                                out_nested,
                                out_cmds,
                            );
                        }
                    } else {
                        self.collect_tile_capture_range(
                            instances,
                            l.begin + 1..l.end,
                            dx,
                            dy,
                            page_size,
                            tile_scissor,
                            cur_scissor,
                            cur_bind,
                            out_inst,
                            out_nested,
                            out_cmds,
                        );
                    }
                }
                _ => {}
            }
            cursor = l.end + 1;
        }
        if cursor < range.end {
            self.emit_plain_capture_span(
                instances,
                cursor..range.end,
                range.end,
                dx,
                dy,
                page_size,
                tile_scissor,
                cur_scissor,
                cur_bind,
                out_inst,
                out_cmds,
            );
        }
    }
}
