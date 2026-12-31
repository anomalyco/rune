//! Per-tile static capture fingerprinting (excluding outer opacity, scale, and blur σ),
//! non-plain child capture (`ChildLayer` / `InlineCutout` / `NestedChild`), and atlas-space
//! plain instance translation for O(pages) Pass 0 capture.

use std::ops::Range;

use super::super::plan::Disposition;
use super::super::*;
use super::{CaptureCmd, CapturedTileRecord};

const OPEN_CLIP_EDGE: f32 = 1e6;

#[inline]
pub(super) fn tiles_overlap(a_pos: [u32; 2], a_size: [u32; 2], b_pos: [u32; 2], b_size: [u32; 2]) -> bool {
    let sep_x = a_pos[0].saturating_add(a_size[0]) <= b_pos[0]
        || b_pos[0].saturating_add(b_size[0]) <= a_pos[0];
    let sep_y = a_pos[1].saturating_add(a_size[1]) <= b_pos[1]
        || b_pos[1].saturating_add(b_size[1]) <= a_pos[1];
    !(sep_x || sep_y)
}

#[inline]
pub(super) fn find_matching_occupied(
    occupied: &[CapturedTileRecord],
    hint_idx: usize,
    atlas_pos: [u32; 2],
    size: [u32; 2],
    captured_rect: [i32; 4],
    capture_sig: (u64, u64),
) -> bool {
    let matches = |rec: &CapturedTileRecord| {
        rec.atlas_pos == atlas_pos
            && rec.size == size
            && rec.captured_rect == captured_rect
            && rec.capture_sig == capture_sig
    };
    if occupied.get(hint_idx).is_some_and(matches) {
        return true;
    }
    let split = hint_idx.min(occupied.len());
    let after = hint_idx.saturating_add(1).min(occupied.len());
    occupied[..split].iter().any(matches) || occupied[after..].iter().any(matches)
}

#[inline]
pub(super) fn atlas_scissor(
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

/// Shifts a nested child's blur-atlas composite quad by `(dx, dy)` without disturbing `fill.xyz`,
/// `border`, `params`, or `uv` (which carry inline tap parameters and source rects).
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

impl LayersBlurAtlasCaptureSuperFxExt for crate::Renderer {
    /// Computes a collision-resistant **static capture** fingerprint for one blurred tile
    /// (`instances[l.begin + 1 .. l.end)` + all descendant layer dispositions/sigs + sampled
    /// image/glyph content gens), deliberately EXCLUDING outer `l.opacity`, `l.turn` (presence
    /// scale), `l.blur` (σ), `l.clip`, `l.fade`, and `l.hole` so pure animation frames reuse the
    /// sharp capture texture with zero Pass 0 work.
    fn compute_tile_capture_sig(
        &self,
        layer_index: usize,
        capture_rect: [i32; 4],
        instances: &[Instance],
        inner_sigs: &[Option<(u64, u64)>],
    ) -> ((u64, u64), u64, bool) {
        use crate::hash_bits::{f32_bits, f32x4_bits, hash_instances, mix_words};
        let fx = self.layers.fx.layers_ref().expect("active layers FX state");
        let l = fx.plan[layer_index];
        let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
        let mut h2: u64 = 0x9e37_79b9_7f4a_7c15;
        let fmt_tag = u32::from(super::super::policy::layer_format_tag(self.layer_format()));
        let fade_stops = [f32_bits(self.fade_stops[0]), f32_bits(self.fade_stops[1])];
        mix_words(
            &mut h1,
            &mut h2,
            &[
                fmt_tag
                    | (u32::from(self.srgb_blend) << 8)
                    | (u32::from(l.blend == Blend::PlusLighter) << 9),
                fade_stops[0],
                fade_stops[1],
                self.layers.bindings as u32,
                (self.layers.bindings >> 32) as u32,
                self.layers.atlas_content_gen as u32,
                (self.layers.atlas_content_gen >> 32) as u32,
                capture_rect[0] as u32,
                capture_rect[1] as u32,
                capture_rect[2] as u32,
                capture_rect[3] as u32,
            ],
        );

        let start = (l.begin as usize + 1).min(instances.len());
        let end = (l.end as usize).min(instances.len());
        let mut image_mask = 0u64;
        if start < end {
            let slice = &instances[start..end];
            let (ih1, ih2) = hash_instances(slice);
            mix_words(
                &mut h1,
                &mut h2,
                &[
                    slice.len() as u32,
                    ih1 as u32,
                    (ih1 >> 32) as u32,
                    ih2 as u32,
                    (ih2 >> 32) as u32,
                ],
            );
            for inst in slice {
                if inst.kind() == Some(Kind::Image) {
                    image_mask |= 1u64 << (inst.params[0] as usize).min(63);
                }
            }
        }

        let mut needs_tile_slot = false;
        let mut c = layer_index + 1;
        while c < fx.plan.len() && fx.plan[c].begin < l.end {
            let cl = fx.plan[c];
            let disp = fx
                .planner
                .dispositions
                .get(c)
                .copied()
                .unwrap_or(Disposition::Skip);
            let (disp_tag, disp_rect) = match disp {
                Disposition::Skip => (0u32, [0.0; 4]),
                Disposition::Inline => (1u32, [0.0; 4]),
                Disposition::InlineErase => (9u32, [0.0; 4]),
                Disposition::Render { rect, cache } => {
                    needs_tile_slot = true;
                    (if cache.is_some() { 2u32 } else { 3u32 }, rect)
                }
                Disposition::Cached { rect, .. } => {
                    needs_tile_slot = true;
                    (2u32, rect)
                }
                Disposition::InlineCutout(slot) => {
                    needs_tile_slot = true;
                    if let Some(draw) = fx.inline_cutouts.get(slot as usize) {
                        if draw.leaf_is_image {
                            image_mask |= 1u64 << (draw.image_page as usize).min(63);
                        }
                        mix_words(
                            &mut h1,
                            &mut h2,
                            &[
                                u32::from(draw.hole_count),
                                draw.leaf_instance,
                                draw.image_page,
                                draw.layer_fade[0],
                                draw.layer_fade[1],
                                draw.layer_fade[2],
                                draw.layer_fade[3],
                            ],
                        );
                    }
                    (5u32, [0.0; 4])
                }
                Disposition::BlurAtlas { rect } => (6u32, rect),
                Disposition::Tiled { rect } => (7u32, rect),
                Disposition::ScrollFadeBlur { rect } => (8u32, rect),
            };
            let rbits = f32x4_bits(disp_rect);
            let cbits = f32x4_bits(cl.clip);
            let hbits = f32x4_bits(cl.hole);
            mix_words(
                &mut h1,
                &mut h2,
                &[
                    disp_tag,
                    rbits[0],
                    rbits[1],
                    rbits[2],
                    rbits[3],
                    cbits[0],
                    cbits[1],
                    cbits[2],
                    cbits[3],
                    cl.fade[0],
                    cl.fade[1],
                    cl.fade[2],
                    cl.fade[3],
                    hbits[0],
                    hbits[1],
                    hbits[2],
                    hbits[3],
                    f32_bits(cl.blur),
                    f32_bits(cl.opacity),
                    u32::from(cl.blend == Blend::PlusLighter)
                        | (u32::from(cl.blend_mode.as_u8()) << 1),
                ],
            );
            if let Some(ds_idx) = cl.drop_shadow
                && let Some(d) = self.layers.pending_drop_shadows.get(ds_idx)
            {
                mix_words(&mut h1, &mut h2, &[d.state_hash as u32, (d.state_hash >> 32) as u32]);
            }
            if let Some(re_idx) = cl.render_effect
                && let Some(d) = self.layers.pending_render_effects.get(re_idx)
            {
                mix_words(&mut h1, &mut h2, &[d.state_hash as u32, (d.state_hash >> 32) as u32]);
            }
            if let Some(m_idx) = cl.mask
                && let Some(d) = self.layers.pending_masks.get(m_idx)
            {
                mix_words(&mut h1, &mut h2, &[d.state_hash as u32, (d.state_hash >> 32) as u32]);
            }
            if let Some(mb_idx) = cl.motion_blur
                && let Some(d) = self.layers.pending_motion_blurs.get(mb_idx)
            {
                mix_words(&mut h1, &mut h2, &[d.state_hash as u32, (d.state_hash >> 32) as u32]);
            }
            if let Some(sh_idx) = cl.shader
                && let Some(d) = self.layers.pending_shaders.get(sh_idx)
            {
                let sh = d.state_hash;
                mix_words(&mut h1, &mut h2, &[sh as u32, (sh >> 32) as u32]);
            }
            if let Some((ch1, ch2)) = inner_sigs.get(c).copied().flatten() {
                mix_words(
                    &mut h1,
                    &mut h2,
                    &[ch1 as u32, (ch1 >> 32) as u32, ch2 as u32, (ch2 >> 32) as u32],
                );
            }
            c += 1;
        }
        let img_hash = self
            .layers
            .page_bindings
            .image_content_hash(image_mask, self.layers.image_content_gen);
        mix_words(&mut h1, &mut h2, &[img_hash as u32, (img_hash >> 32) as u32]);
        ((h1, h2), image_mask, needs_tile_slot)
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_tile_capture_range(
        &self,
        instances: &[Instance],
        range: Range<u32>,
        tile_slot: u32,
        tile_blend: Blend,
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
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        let additive = tile_blend == Blend::PlusLighter;
        let mut cursor = range.start;
        let plan_start = fx.plan.partition_point(|l| l.begin < range.start);
        for (offset, l) in fx.plan[plan_start..].iter().enumerate() {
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
                    additive,
                    cur_bind,
                    out_inst,
                    out_cmds,
                );
            }
            let disp = fx
                .planner
                .dispositions
                .get(child_idx)
                .copied()
                .unwrap_or(Disposition::Skip);
            match disp {
                Disposition::BlurAtlas { .. } => {
                    if let Some((cp_idx, cs_idx)) = fx.blur_atlas.lookup(child_idx)
                        && let Some(cpage) = fx.blur_atlas.pages.get(cp_idx)
                        && let Some(ctile) = cpage.tiles.get(cs_idx)
                    {
                        let nq_idx = out_nested.len() as u32;
                        out_nested.push(shift_composite_quad(ctile.composite_quad, dx, dy));
                        out_cmds.push(CaptureCmd::NestedChild {
                            child_page: cp_idx as u16,
                            nested_quad_idx: nq_idx,
                            source: ctile.source,
                            scissor: cur_scissor,
                        });
                    }
                }
                Disposition::Render { .. } | Disposition::Cached { .. } => {
                    if fx.targets.get(child_idx).is_some_and(Option::is_some) {
                        out_cmds.push(CaptureCmd::ChildLayer {
                            child_index: child_idx as u32,
                            tile_blend,
                            scissor: cur_scissor,
                        });
                    }
                }
                Disposition::InlineCutout(slot) => {
                    out_cmds.push(CaptureCmd::InlineCutout {
                        slot,
                        tile_slot,
                        scissor: cur_scissor,
                    });
                }
                Disposition::Inline => {
                    if l.clip != NO_CLIP {
                        if let Some(next) = atlas_scissor(l.clip, dx, dy, page_size, cur_scissor) {
                            self.collect_tile_capture_range(
                                instances,
                                l.begin + 1..l.end,
                                tile_slot,
                                tile_blend,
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
                            tile_slot,
                            tile_blend,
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
                additive,
                cur_bind,
                out_inst,
                out_cmds,
            );
        }
    }

    /// Marks uncached `Disposition::Render` descendants of a `BlurAtlas` tile whose sharp capture
    /// is skipped this frame with `skip_render = true` so their own offscreen passes skip too.
    fn mark_skipped_tile_descendants(&mut self, tile_layer_index: usize) {
        let Some(fx) = self.layers.fx.layers_mut() else { return };
        let end = fx.plan[tile_layer_index].end;
        let mut c = tile_layer_index + 1;
        while c < fx.plan.len() && fx.plan[c].begin < end {
            if matches!(
                fx.planner.dispositions.get(c),
                Some(Disposition::Render { cache: None, .. })
            ) && let Some(t) = fx.targets.get_mut(c).and_then(Option::as_mut)
            {
                t.skip_render = true;
            }
            c += 1;
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(super) trait LayersBlurAtlasCaptureSuperFxExt {
    fn compute_tile_capture_sig(&self, p0: usize, p1: [i32; 4], p2: &[Instance], p3: &[Option<(u64, u64)>]) -> ((u64, u64), u64, bool);
    fn collect_tile_capture_range(&self, p0: &[Instance], p1: Range<u32>, p2: u32, p3: Blend, p4: f32, p5: f32, p6: [u32; 2], p7: [u32; 4], p8: [u32; 4], p9: &mut BatchBind, p10: &mut Vec<Instance>, p11: &mut Vec<Instance>, p12: &mut Vec<CaptureCmd>);
    fn mark_skipped_tile_descendants(&mut self, p0: usize);
}

impl LayersBlurAtlasCapturePrivFxExt for crate::Renderer {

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
        additive: bool,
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
                    Some(Kind::Glyph) => {
                        let g = raw.params[2] as usize;
                        if g > 0 {
                            *cur_bind = BatchBind::Glyph(g - 1);
                        } else if matches!(*cur_bind, BatchBind::Glyph(_)) {
                            *cur_bind = BatchBind::Image(0);
                        }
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
                    additive: pa,
                }) = out_cmds.last_mut()
                    && *pb == bind
                    && *ps == scissor
                    && *pa == additive
                    && pr.1 == idx
                {
                    pr.1 = idx + 1;
                } else {
                    out_cmds.push(CaptureCmd::Plain {
                        bind,
                        scissor,
                        range: (idx, idx + 1),
                        additive,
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
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersBlurAtlasCapturePrivFxExt {
    fn emit_plain_capture_span(&self, p0: &[Instance], p1: Range<u32>, p2: u32, p3: f32, p4: f32, p5: [u32; 2], p6: [u32; 4], p7: [u32; 4], p8: bool, p9: &mut BatchBind, p10: &mut Vec<Instance>, p11: &mut Vec<CaptureCmd>);
}

#[cfg(test)]
mod tests {
    use super::{CapturedTileRecord, find_matching_occupied};

    fn rec(id: u32) -> CapturedTileRecord {
        CapturedTileRecord {
            atlas_pos: [id * 16, 0], size: [16, 16],
            captured_rect: [id as i32, 0, 16, 16], capture_sig: (u64::from(id), 1), image_mask: 0,
        }
    }

    #[test]
    fn find_matching_occupied_hint_and_fallback() {
        let r = [rec(1), rec(2), rec(3)];
        assert!(find_matching_occupied(&r, 1, r[1].atlas_pos, r[1].size, r[1].captured_rect, r[1].capture_sig));
        assert!(find_matching_occupied(&r, 1, r[0].atlas_pos, r[0].size, r[0].captured_rect, r[0].capture_sig));
        assert!(find_matching_occupied(&r, 1, r[2].atlas_pos, r[2].size, r[2].captured_rect, r[2].capture_sig));
        assert!(find_matching_occupied(&r, 3, r[2].atlas_pos, r[2].size, r[2].captured_rect, r[2].capture_sig));
        assert!(find_matching_occupied(&r, usize::MAX, r[0].atlas_pos, r[0].size, r[0].captured_rect, r[0].capture_sig));
        assert!(!find_matching_occupied(&r, 1, r[1].atlas_pos, r[1].size, r[1].captured_rect, (2, 9)));
        assert!(!find_matching_occupied(&[], 0, r[0].atlas_pos, r[0].size, r[0].captured_rect, r[0].capture_sig));
        assert!(!find_matching_occupied(&[], usize::MAX, r[0].atlas_pos, r[0].size, r[0].captured_rect, r[0].capture_sig));
    }
}
