//! `O(dirty)` consumption of [`FrameDamageHints`] inside [`super::super::Damage`].
#![forbid(unsafe_code)]

use crate::pixels::DirtyAtlasRect;
use crate::runtime::paint::damage_emit::{FrameDamageHints, MAX_HINT_RECTS};

use super::super::diff::{add_inline, area_u64, join};
use super::super::{
    Damage, GlyphAtlas, InlineImagePlan, InlinePlan, RECTS, RectList, Shape, exceeds_most_pct,
};

const _: () = assert!(MAX_HINT_RECTS == RECTS);

#[cfg(not(target_arch = "wasm32"))]
const MIN_SPATIAL_BLIT_DIM: u32 = 32;

#[inline]
fn finish_all(
    damage: &mut Damage,
    shape: Shape,
    atlas: GlyphAtlas,
    why: &'static str,
    next_gen: Option<u64>,
) -> InlineImagePlan {
    #[cfg(not(target_arch = "wasm32"))]
    {
        damage.scroll.note_unused();
        damage.scroll_continuity.clear();
        damage.synthetic_present = false;
    }
    damage.seen = None;
    damage.shape = Some(shape);
    damage.atlas_rasterized = atlas.rasterized;
    damage.last_spatial_frame_id = next_gen;
    InlineImagePlan { plan: InlinePlan::All(why), first_dirty_image: None }
}

#[inline]
fn clamp_to_size(r: [u32; 4], size: (u32, u32)) -> Option<[u32; 4]> {
    let out = [r[0].min(size.0), r[1].min(size.1), r[2].min(size.0), r[3].min(size.1)];
    (out[2] > out[0] && out[3] > out[1]).then_some(out)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn plan_from_spatial_hints(
    damage: &mut Damage,
    hints: &FrameDamageHints,
    size: (u32, u32),
    swap: u64,
    shape: Shape,
    atlas: GlyphAtlas,
    prev_rasterized: u64,
    dirty_images: &[DirtyAtlasRect],
    surface_rects: &[[u32; 4]],
    allow_scroll: bool,
    most_pct: u32,
) -> InlineImagePlan {
    #[cfg(target_arch = "wasm32")]
    let _ = (swap, allow_scroll);
    let next_gen = (hints.generation != 0).then_some(hints.generation);
    if hints.generation == 0 {
        return finish_all(damage, shape, atlas, "spatial", None);
    }
    if hints.size != size {
        return finish_all(damage, shape, atlas, "spatial size", next_gen);
    }
    if !dirty_images.is_empty() {
        return finish_all(damage, shape, atlas, "image", next_gen);
    }
    if !surface_rects.is_empty() {
        return finish_all(damage, shape, atlas, "surface rects", next_gen);
    }
    let atlas_touched = atlas.dirty_rows || atlas.pending_fills || atlas.rasterized != prev_rasterized;
    if atlas.dirty_rows && atlas.rasterized == prev_rasterized {
        return finish_all(damage, shape, atlas, "glyph atlas", next_gen);
    }
    let mut draw_xy = RectList::<[u32; 4]>::new();
    let same_frame = damage.last_spatial_frame_id == Some(hints.generation);
    if same_frame {
        if atlas_touched {
            return finish_all(damage, shape, atlas, "glyph atlas", next_gen);
        }
    } else {
        if let Some(why) = hints.full_reason {
            return finish_all(damage, shape, atlas, why, next_gen);
        }
        if hints.prev_generation == 0 || damage.last_spatial_frame_id != Some(hints.prev_generation) {
            return finish_all(damage, shape, atlas, "spatial gap", next_gen);
        }
        for &r in hints.dirty_rects() {
            if let Some(c) = clamp_to_size(r, size) {
                add_inline(&mut draw_xy, c);
            }
        }
        if let Some(sb) = hints.scroll_blit {
            #[cfg(not(target_arch = "wasm32"))]
            if allow_scroll
                && sb.rect[2] <= size.0
                && sb.rect[3] <= size.1
                && let Some((src_rect, dst_rect)) = sb.to_src_dst()
            {
                let blit = crate::render::ScrollBlit {
                    src_x: src_rect[0],
                    src_y: src_rect[1],
                    dst_x: dst_rect[0],
                    dst_y: dst_rect[1],
                    width: dst_rect[2] - dst_rect[0],
                    height: dst_rect[3] - dst_rect[1],
                };
                let dirty_area: u64 = draw_xy.iter().map(|&r| area_u64(r)).sum();
                if blit.is_valid_for(size)
                    && blit.width >= MIN_SPATIAL_BLIT_DIM
                    && blit.height >= MIN_SPATIAL_BLIT_DIM
                    && dirty_area < area_u64(dst_rect)
                    && !exceeds_most_pct(dirty_area, size, most_pct)
                {
                    if draw_xy.is_empty() && atlas_touched {
                        return finish_all(damage, shape, atlas, "glyph atlas", next_gen);
                    }
                    let draw = if draw_xy.is_empty() {
                        RectList::single([0, 0, 1, 1])
                    } else {
                        draw_xy.map(|r| [r[0], r[1], r[2] - r[0], r[3] - r[1]])
                    };
                    let mut present_u = RectList::single(dst_rect);
                    for &r in &draw_xy {
                        add_inline(&mut present_u, r);
                    }
                    let present = present_u.map(|r| r.map(|v| v as i32));
                    damage.seen = present_u.iter().copied().reduce(join);
                    damage.shape = Some(shape);
                    damage.atlas_rasterized = atlas.rasterized;
                    damage.last_spatial_frame_id = next_gen;
                    damage.synthetic_present = false;
                    damage.scroll_continuity.note_scroll(swap, size, blit.delta());
                    return InlineImagePlan {
                        plan: InlinePlan::ScrollBlit { blit, draw, present },
                        first_dirty_image: None,
                    };
                }
            }
            if let Some(c) = clamp_to_size(sb.rect, size) {
                add_inline(&mut draw_xy, c);
            }
        }
    }
    if draw_xy.is_empty() && atlas_touched {
        return finish_all(damage, shape, atlas, "glyph atlas", next_gen);
    }
    let total_area: u64 = draw_xy.iter().map(|&r| area_u64(r)).sum();
    if exceeds_most_pct(total_area, size, most_pct) {
        return finish_all(damage, shape, atlas, "most of it changed", next_gen);
    }
    damage.seen = draw_xy.iter().copied().reduce(join);
    damage.shape = Some(shape);
    damage.atlas_rasterized = atlas.rasterized;
    damage.last_spatial_frame_id = next_gen;
    #[cfg(not(target_arch = "wasm32"))]
    {
        damage.scroll.note_unused();
        if draw_xy.is_empty() {
            damage.scroll_continuity.clear();
        } else {
            damage.scroll_continuity.note_non_scroll(swap, size);
        }
        damage.synthetic_present = draw_xy.is_empty();
    }
    let plan = if draw_xy.is_empty() {
        InlinePlan::Part {
            draw: RectList::single([0, 0, 1, 1]),
            present: RectList::single([0, 0, 1, 1]),
        }
    } else {
        InlinePlan::Part {
            draw: draw_xy.map(|r| [r[0], r[1], r[2] - r[0], r[3] - r[1]]),
            present: draw_xy.map(|r| r.map(|v| v as i32)),
        }
    };
    InlineImagePlan { plan, first_dirty_image: None }
}
