//! Reuse check for provably-offscreen, zero-output `PaintKeep` subtrees across
//! `SpatialTree` `cull_local_rect` shifts (such as fast wheel steps or jump-to-end past overscan).

use crate::runtime::paint::spatial::rect_disjoint_from_cull;
use super::super::{PaintRec, shift};
use crate::runtime::types::TreeState;

/// Extra device-pixel guard matching `shift::offscreen_still_hidden`.
const CULL_SHIFT_PAD_PX: f32 = 3.0;

/// Shift flags that disqualify a previously empty subtree from skipping repaint across a
/// `SpatialKind::Scroll` `cull_local_rect` shift. `INNER_CLIP` and `INNER_ROUND` remain allowed
/// when `SHIFT_OFF` holds because offscreen rounded clips drop `rounded` before inheriting.
const BLOCKED_FLAGS: u16 = shift::ANY_SEEN
    | shift::HAS_HIT
    | shift::CLIP_HIT
    | shift::HAS_LAYER
    | shift::HAS_UNBOXED_SHAPE
    | shift::HAS_NON_UNIFORM_SCROLL_CHILD
    | shift::HAS_ATLAS_GLYPH
    | shift::HAS_OUTLINE_GLYPH;

const BLOCKED_EXTRA: u8 = shift::HAS_CLIPPED_SHADOW | shift::HAS_TRUE_OUTLINE;

/// Returns `true` when clean, keepable `r` (`sr`) emitted zero instances/extras, had `SHIFT_OFF`
/// with no blocked flags, and its finite subtree `bounds` lie strictly outside both `prev_cull`
/// and `cur_cull` by `> 3.0 px` (guarding horizontal-only culling against `line_layouts` overflow).
#[inline(always)]
pub(super) fn offscreen_empty_across_cull_shift(
    tree: &TreeState,
    i: usize,
    end: usize,
    r: PaintRec,
    sr: shift::ShiftRec,
    prev_cull: [f32; 4],
    cur_cull: [f32; 4],
) -> bool {
    if !r.inst_empty()
        || r.range_mask != 0
        || r.capture_slot() != 0
        || (sr.flags & shift::SHIFT_OFF) == 0
        || (sr.flags & BLOCKED_FLAGS) != 0
        || (sr.extra_flags & BLOCKED_EXTRA) != 0
        || sr.contain != 0
    {
        return false;
    }
    let b = sr.bounds;
    if !rect_disjoint_from_cull(b, prev_cull, CULL_SHIFT_PAD_PX)
        || !rect_disjoint_from_cull(b, cur_cull, CULL_SHIFT_PAD_PX)
    {
        return false;
    }
    let y_out_cur =
        b[3] < cur_cull[1] - CULL_SHIFT_PAD_PX || b[1] > cur_cull[3] + CULL_SHIFT_PAD_PX;
    y_out_cur || !shift::has_x_expanding_text(tree, i..end)
}

/// Returns `true` when clean, keepable `r` (`sr`) was visible and lies at least `3.0 px` inside
/// every edge of `prev_cull` and `cur_cull` that changed, so neither pass culls or clips it
/// differently (matching `shift::contain::visible_safe_bounds` for unchanged `r.inh == inh`).
#[inline(always)]
pub(super) fn whole_across_cull_shift(
    tree: &TreeState,
    i: usize,
    end: usize,
    r: PaintRec,
    sr: shift::ShiftRec,
    prev_cull: [f32; 4],
    cur_cull: [f32; 4],
) -> bool {
    const BLOCKED_VIS: u16 =
        shift::HAS_LAYER | shift::HAS_UNBOXED_SHAPE | shift::HAS_NON_UNIFORM_SCROLL_CHILD;
    const NEED_VIS: u16 = shift::ANY_SEEN | shift::SHIFT_VIS;
    if r.capture_slot() != 0
        || (sr.flags & NEED_VIS) != NEED_VIS
        || (sr.flags & BLOCKED_VIS) != 0
        || (sr.extra_flags & BLOCKED_EXTRA) != 0
        || sr.contain != 0
    {
        return false;
    }
    let b = sr.bounds;
    if !(b[2] >= b[0] && b[3] >= b[1]) || !b.iter().all(|v| v.is_finite()) {
        return false;
    }
    let mut x_moved = false;
    for axis in 0..2 {
        if prev_cull[axis].to_bits() != cur_cull[axis].to_bits() {
            x_moved |= axis == 0;
            if b[axis] < prev_cull[axis] + CULL_SHIFT_PAD_PX
                || b[axis] < cur_cull[axis] + CULL_SHIFT_PAD_PX
            {
                return false;
            }
        }
        if prev_cull[axis + 2].to_bits() != cur_cull[axis + 2].to_bits() {
            x_moved |= axis == 0;
            if b[axis + 2] > prev_cull[axis + 2] - CULL_SHIFT_PAD_PX
                || b[axis + 2] > cur_cull[axis + 2] - CULL_SHIFT_PAD_PX
            {
                return false;
            }
        }
    }
    !x_moved || !shift::has_x_expanding_text(tree, i..end)
}

/// Returns `true` when clean, keepable `r` (`sr`) paints identically across a bounded
/// `SpatialKind::Scroll` `cull_local_rect` shift (either wholly inside every moved edge or
/// provably offscreen and empty in both windows).
#[inline(always)]
pub(super) fn reusable_across_cull_shift(
    tree: &TreeState,
    i: usize,
    end: usize,
    r: PaintRec,
    sr: shift::ShiftRec,
    prev_cull: [f32; 4],
    cur_cull: [f32; 4],
) -> bool {
    whole_across_cull_shift(tree, i, end, r, sr, prev_cull, cur_cull)
        || offscreen_empty_across_cull_shift(tree, i, end, r, sr, prev_cull, cur_cull)
}
