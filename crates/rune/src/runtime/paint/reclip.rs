//! Outer-clip edge checks and patching for `PaintKeep` subtree reuse when an enclosing clipped
//! or scrollable container resizes without moving an interior subtree's own geometry.

use crate::render::Instance;
use crate::runtime::rect::intersect;

/// Bitmask of axes whose outer logical or paint clip edge changed: bit 0 = X, bit 1 = Y.
#[inline(always)]
pub(super) fn changed_axes(old_c: [f32; 4], new_c: [f32; 4], old_pc: [f32; 4], new_pc: [f32; 4]) -> u8 {
    let x = old_c[0].to_bits() != new_c[0].to_bits()
        || old_c[2].to_bits() != new_c[2].to_bits()
        || old_pc[0].to_bits() != new_pc[0].to_bits()
        || old_pc[2].to_bits() != new_pc[2].to_bits();
    let y = old_c[1].to_bits() != new_c[1].to_bits()
        || old_c[3].to_bits() != new_c[3].to_bits()
        || old_pc[1].to_bits() != new_pc[1].to_bits()
        || old_pc[3].to_bits() != new_pc[3].to_bits();
    u8::from(x) | (u8::from(y) << 1)
}

/// Shrinks `safe` to also stay inside the previous outer clips when any outer clip edge moved.
#[inline(always)]
pub(super) fn safe_with_old(safe: [f32; 4], old_c: [f32; 4], old_pc: [f32; 4]) -> [f32; 4] {
    intersect(safe, intersect(old_c, old_pc))
}

/// Updates an instance's clip edges when the outer paint clip changed (and shifts any inner clip
/// edges when also translating).
#[inline(always)]
pub(super) fn patch_instance_clip(
    q: &mut Instance,
    old_pc: [f32; 4],
    new_pc: [f32; 4],
    has_inner: bool,
    shift_x: f32,
    shift_y: f32,
) {
    for e in 0..4 {
        if q.clip[e].to_bits() == old_pc[e].to_bits() {
            q.clip[e] = new_pc[e];
        } else if has_inner {
            q.clip[e] += if e % 2 == 0 { shift_x } else { shift_y };
        }
    }
}

/// Updates a visible descendant's stored `clip` / `paint_clip` edges when the outer clip changed.
#[inline(always)]
pub(super) fn patch_inh_clips(
    clip: &mut [f32; 4],
    paint_clip: &mut [f32; 4],
    old_c: [f32; 4],
    new_c: [f32; 4],
    old_pc: [f32; 4],
    new_pc: [f32; 4],
    has_inner: bool,
    shift_x: f32,
    shift_y: f32,
) {
    for e in 0..4 {
        let delta = if e % 2 == 0 { shift_x } else { shift_y };
        if clip[e].to_bits() == old_c[e].to_bits() {
            clip[e] = new_c[e];
        } else if has_inner {
            clip[e] += delta;
        }
        if paint_clip[e].to_bits() == old_pc[e].to_bits() {
            paint_clip[e] = new_pc[e];
        } else if has_inner {
            paint_clip[e] += delta;
        }
    }
}

/// Fractional-scale rounding tolerance for `check_shifted`: preserves the `1e-4` pt floor near
/// the origin and scales by 4 `f32` ULPs of the dominant coordinate magnitude so ordinary rounding
/// on large coordinates does not false-trip while real subpixel shifts remain rejected.
#[inline(always)]
pub(super) fn near_coord(a: f32, b: f32, ref_mag: f32) -> bool {
    if !a.is_finite() || !b.is_finite() { return false; }
    let mag = a.abs().max(b.abs()).max(if ref_mag.is_finite() { ref_mag.abs() } else { 0.0 });
    let ulp = if mag < f32::MAX { mag.next_up() - mag } else { mag - mag.next_down() };
    (a - b).abs() <= 1e-4_f32.max(4.0 * ulp)
}

#[inline(always)]
pub(super) fn near_rect(a: [f32; 4], b: [f32; 4], ref_r: [f32; 4], pow2: bool) -> bool {
    if pow2 { (0..4).all(|e| a[e].is_finite() && a[e] == b[e]) } else { (0..4).all(|e| near_coord(a[e], b[e], ref_r[e])) }
}
