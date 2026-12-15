//! Compact per-node inherited paint state (`Inh`) and its indexed cold side table (`InhCold`).
//!
//! `Inh` sits in `PaintState::inh_scratch` and `PaintKeep::inh` once per tree node (thousands
//! of entries on large documents), so keeping rarely-populated fields (soft-edge fades, rounded
//! clips, nested-flight outer clips, hover-group rects, press tint, scale anchors, and
//! pixel-snapping parent geometry) in `PaintState::inh_cold` behind a 1-based `u32` handle
//! (`0` = `InhCold::DEFAULT`) shrinks `size_of::<Inh>()` by >5x while descendants share their
//! parent's slot.

use super::*;

pub(in crate::runtime) const DEFAULT_GROUP_RECT: [f32; 4] =
    [f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY];

/// `Inh::clip_id` sentinel for default `(NO_CLIP, NO_CLIP)`.
pub(in crate::runtime) const CLIP_DEFAULT: u16 = 0;
/// `Inh::clip_id` sentinel when a frame exceeds `65,534` occupied table entries (`1..=65,534`)
/// and the clip pair spills into `InhCold::clip_spill`.
pub(in crate::runtime) const CLIP_OVERFLOW: u16 = u16::MAX;

const F_HELD_MOVING: u8 = 1 << 0;
const F_SCALE_TRACKED: u8 = 1 << 1;
const F_IN_CACHE: u8 = 1 << 2;
const F_SKIP_PAINT: u8 = 1 << 3;
const F_ANCHOR_HIDDEN: u8 = 1 << 4;
const F_SNAP_OFF: u8 = 1 << 5;
const F_SNAP_STEPS: u8 = 1 << 6;
const F_SNAP_SHIFTED: u8 = 1 << 7;

/// Non-default inherited paint modifiers interned in `PaintState::inh_mods` /
/// `PaintKeep::inh_mods` behind 1-based `Inh::mod_id` (`0` = `InhMod::DEFAULT`).
#[derive(Clone, Copy)]
pub(in crate::runtime) struct InhMod {
    pub(in crate::runtime) paint_opacity: f32,
    pub(in crate::runtime) hit_opacity: f32,
    pub(in crate::runtime) scale: f32,
    pub(in crate::runtime) group: f32,
    pub(in crate::runtime) mark: u32,
    pub(in crate::runtime) turn: u32,
}

impl InhMod {
    pub(in crate::runtime) const DEFAULT: Self = Self {
        paint_opacity: 1.0, hit_opacity: 1.0, scale: 1.0, group: 0.0, mark: 0, turn: 0,
    };

    #[inline(always)]
    pub(in crate::runtime) fn eq_bits(&self, o: &Self) -> bool {
        self.paint_opacity.to_bits() == o.paint_opacity.to_bits()
            && self.hit_opacity.to_bits() == o.hit_opacity.to_bits()
            && self.scale.to_bits() == o.scale.to_bits()
            && self.group.to_bits() == o.group.to_bits()
            && self.mark == o.mark
            && self.turn == o.turn
    }
}

/// Hot per-node inherited paint state kept in `PaintState::inh_scratch` and `PaintKeep::inh`.
#[derive(Clone, Copy)]
pub(in crate::runtime) struct Inh {
    pub(in crate::runtime) opacity: f32,
    /// Horizontal offset in points: horizontal scroll or a matched flight centring scaled children.
    pub(in crate::runtime) dx: f32,
    /// Vertical offset in points from scroll viewports and growth rows above.
    pub(in crate::runtime) dy: f32,
    /// Rigid translation in points from scrolls, sticky shifts and growth rows above.
    pub(in crate::runtime) rigid: [f32; 2],
    /// Cold inherited fields as an index into `inh_cold` plus one (0: `InhCold::DEFAULT`).
    pub(in crate::runtime) cold: u32,
    /// Non-default modifiers in `inh_mods` plus one (0: `InhMod::DEFAULT`).
    pub(in crate::runtime) mod_id: u32,
    /// Indexed `(clip, paint_clip)` pair in `inh_clips` (0 = `NO_CLIP`, `CLIP_OVERFLOW` = spill).
    pub(in crate::runtime) clip_id: u16,
    /// How `scale` is changing, which decides how text rasterizes under it.
    pub(in crate::runtime) scale_motion: ScaleMotion,
    /// Packed inherited boolean flags.
    pub(in crate::runtime) flags: u8,
}
const _: () = assert!(std::mem::size_of::<Inh>() == 32);

impl Default for Inh {
    #[inline]
    fn default() -> Self {
        Self {
            opacity: 1.0, dx: 0.0, dy: 0.0, rigid: [0.0; 2], cold: 0, mod_id: 0,
            clip_id: CLIP_DEFAULT, scale_motion: ScaleMotion::Still, flags: 0,
        }
    }
}

impl Inh {
    #[inline(always)]
    pub(in crate::runtime) fn held_moving(self) -> bool { self.flags & F_HELD_MOVING != 0 }
    #[inline(always)]
    pub(in crate::runtime) fn set_held_moving(&mut self, on: bool) { self.set_flag(F_HELD_MOVING, on); }
    #[inline(always)]
    pub(in crate::runtime) fn scale_tracked(self) -> bool { self.flags & F_SCALE_TRACKED != 0 }
    #[inline(always)]
    pub(in crate::runtime) fn set_scale_tracked(&mut self, on: bool) { self.set_flag(F_SCALE_TRACKED, on); }
    #[inline(always)]
    pub(in crate::runtime) fn in_cache(self) -> bool { self.flags & F_IN_CACHE != 0 }
    #[inline(always)]
    pub(in crate::runtime) fn set_in_cache(&mut self, on: bool) { self.set_flag(F_IN_CACHE, on); }
    #[inline(always)]
    pub(in crate::runtime) fn skip_paint(self) -> bool { self.flags & F_SKIP_PAINT != 0 }
    #[inline(always)]
    pub(in crate::runtime) fn set_skip_paint(&mut self, on: bool) { self.set_flag(F_SKIP_PAINT, on); }
    #[inline(always)]
    pub(in crate::runtime) fn anchor_hidden(self) -> bool { self.flags & F_ANCHOR_HIDDEN != 0 }
    #[inline(always)]
    pub(in crate::runtime) fn set_anchor_hidden(&mut self, on: bool) { self.set_flag(F_ANCHOR_HIDDEN, on); }
    #[inline(always)]
    pub(in crate::runtime) fn snap_off(self) -> bool { self.flags & F_SNAP_OFF != 0 }
    #[inline(always)]
    pub(in crate::runtime) fn snap_steps(self) -> bool { self.flags & F_SNAP_STEPS != 0 }
    #[inline(always)]
    pub(in crate::runtime) fn snap_shifted(self) -> bool { self.flags & F_SNAP_SHIFTED != 0 }
    #[inline(always)]
    pub(in crate::runtime) fn set_snap_shifted(&mut self, on: bool) { self.set_flag(F_SNAP_SHIFTED, on); }

    #[inline(always)]
    fn set_flag(&mut self, bit: u8, on: bool) {
        if on { self.flags |= bit; } else { self.flags &= !bit; }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn pack_flags(
        held_moving: bool,
        scale_tracked: bool,
        in_cache: bool,
        skip_paint: bool,
        anchor_hidden: bool,
        snap_off: bool,
        snap_steps: bool,
        snap_shifted: bool,
    ) -> u8 {
        (u8::from(held_moving) * F_HELD_MOVING)
            | (u8::from(scale_tracked) * F_SCALE_TRACKED)
            | (u8::from(in_cache) * F_IN_CACHE)
            | (u8::from(skip_paint) * F_SKIP_PAINT)
            | (u8::from(anchor_hidden) * F_ANCHOR_HIDDEN)
            | (u8::from(snap_off) * F_SNAP_OFF)
            | (u8::from(snap_steps) * F_SNAP_STEPS)
            | (u8::from(snap_shifted) * F_SNAP_SHIFTED)
    }

    /// A translation that moves the subtree as a scroll does, `by` points on `axis`.
    #[inline(always)]
    pub(in crate::runtime) fn scroll_rigid(&mut self, axis: usize, by: f32) {
        self.rigid[axis] += by;
    }

    /// A growth offset `dy` added to the subtree's rigid vertical translation.
    #[inline(always)]
    pub(in crate::runtime) fn grow_rigid(&mut self, dy: f32) {
        self.rigid[1] += dy;
    }
}

/// Rarely-populated inherited paint state stored in `PaintState::inh_cold` (and swapped with
/// `PaintKeep::inh_cold`) behind `Inh::cold`.
#[derive(Clone, Copy, PartialEq)]
pub(in crate::runtime) struct InhCold {
    /// `El::stuck_fade`: how much of a stuck header's first child (its title) shows.
    pub(in crate::runtime) first_fade: f32,
    pub(in crate::runtime) fade: [f32; 4],
    pub(in crate::runtime) fade_origin: [f32; 4],
    pub(in crate::runtime) paint_fade: [f32; 4],
    pub(in crate::runtime) paint_fade_origin: [f32; 4],
    pub(in crate::runtime) rounded: Option<([f32; 4], [f32; 4])>,
    /// The clip, fade and fade origin outside the nearest flight above, for a flight nested in it.
    pub(in crate::runtime) outer: Option<[[f32; 4]; 3]>,
    pub(in crate::runtime) anchor: [f32; 2],
    pub(in crate::runtime) anchor_to: [f32; 2],
    pub(in crate::runtime) blur: f32,
    /// Composed `El::brightness` / hover / press brightness multiplier for this subtree (default `1.0`).
    pub(in crate::runtime) brightness: f32,
    /// Composed 5×4 sRGB colour-matrix filter for this subtree (`None` = identity).
    pub(in crate::runtime) color_matrix: Option<crate::color_matrix::ColorMatrix>,
    /// Whether this subtree is currently pre-inverted for Smart Invert exemption.
    pub(in crate::runtime) smart_invert_exempt: bool,
    /// The part of `dx`/`dy` from flights' covers above.
    pub(in crate::runtime) cover: [f32; 2],
    /// The nearest `El::press_color` above or here, and how far a press on it is held (0-1).
    pub(in crate::runtime) pressed: f32,
    pub(in crate::runtime) press_to: Option<Color>,
    /// The nearest hover group's rect in points (x0, y0, x1, y1): where a pointer hovers it.
    pub(in crate::runtime) group_rect: [f32; 4],
    /// True when an ancestor's `El::group_opacity` is below its hovered level, so hits while
    /// `effective_opacity <= 0.001` stay clipped to `group_rect`.
    pub(in crate::runtime) group_hidden: bool,
    /// `(scale, anchor, anchor_to)` of ancestors whose scales hold still from the root down.
    pub(in crate::runtime) still: (f32, [f32; 2], [f32; 2]),
    /// `(scale, anchor, anchor_to)` of ancestors whose scales the app holds or drives.
    pub(in crate::runtime) held: (f32, [f32; 2], [f32; 2]),
    /// Composed resting target scale when a `P_SCALE` track drives this subtree (no live scale).
    pub(in crate::runtime) scale_target: f32,
    /// True while every active scale animation on this subtree settles back to scale `1.0`.
    pub(in crate::runtime) scale_lands_at_one: bool,
    /// Accumulated `(current - target)` residual of any animating `El::press_offset` here or above.
    pub(in crate::runtime) press_off_by: [f32; 2],
    /// Paint containments' origins alone (overlays start it again at zero).
    pub(in crate::runtime) snap_steady: [f32; 2],
    /// Origin in points of the paint containment above (`El::paint_contained`).
    pub(in crate::runtime) snap_contain: [f32; 2],
    /// Accumulated paint-only whole-pixel snap delta (device px) for unscaled `El::offset` /
    /// `El::live_offset` targets above, keeping `Scene` / `Runtime::elements` fractional.
    pub(in crate::runtime) snap_offset: [f32; 2],
    /// Vertical device-pixel phase in `[-0.5, 0.5)` (1/64 px grid) absorbed from reflow above
    /// stationary rows inside an ancestor scroll viewport (`scroll_drawn::SnapPhase`).
    pub(in crate::runtime) snap_phase: f32,
    /// Exact `f64` residual of the rigid vertical phase (`snap_phase + snap_phase_err`) when a
    /// virtual list origin shifts `pinh.rigid[1]` by an off-1/64-px amount.
    pub(in crate::runtime) snap_phase_err: f64,
    /// Exact unquantized vertical layout-reflow device-pixel phase paired with `snap_phase` on
    /// the same integer wrap branch, cancelled before 1/64-px quantization in `paint_exact_rect`.
    pub(in crate::runtime) snap_phase_exact: f64,
    /// Whole device pixels wrapped out of `snap_phase_exact` so scaled snap layers ignore
    /// compensated reflow integer shifts when deciding whether a layer moved.
    pub(in crate::runtime) snap_shift_int: i64,
    /// Compensated `f64` residual of `Inh::dy` across nested scroll viewports / spring `row_dy`.
    pub(in crate::runtime) scroll_dy_err: f64,
    /// Compensated `f64` residual of `Inh::rigid[1]` across nested scroll viewports / spring `row_dy`.
    pub(in crate::runtime) scroll_rigid_err: f64,
    /// Phase-compensated `f64` device-pixel vertical scale anchor for scaled subtrees in scroll.
    pub(in crate::runtime) exact_anchor_y: f64,
    /// Phase-compensated `f64` device-pixel mapped vertical scale anchor matching `exact_anchor_y`.
    pub(in crate::runtime) exact_anchor_to_y: f64,
    /// True when `exact_anchor_y` / `exact_anchor_to_y` hold a scaled ancestor's pivot in scroll.
    pub(in crate::runtime) has_exact_anchor: bool,
    /// True inside an ancestor scroll viewport until reset by a stuck vertical header, anchored
    /// overlay, or `paint_contained_self`. Keeps unreflowed controls on the same `f64` single-round
    /// grid as reflowed subtrees.
    pub(in crate::runtime) in_scroll: bool,
    /// Active continuous rigid-translation correction (device px) inherited from an enclosing
    /// moving/settling scroll viewport or growth stack (`shift = rigid + rigid_corr`).
    pub(in crate::runtime) rigid_corr: [f32; 2],
    /// Per-axis flag: when true, `rigid_corr` applies instead of hard `round(rigid)`.
    pub(in crate::runtime) rigid_gliding: [bool; 2],
    /// Nearest scaled snap layer above or here, as an index plus one (0: none).
    pub(in crate::runtime) snap_layer: u32,
    /// The parent's edges, for centring.
    pub(in crate::runtime) snap_parent: Option<pixel_snap::Parent>,
    /// Presented bottom edge (device px) of an enclosing streaming growth row, so bordered cards
    /// marked with `El::growth_card` keep their rounded bottom border intact while growing.
    pub(in crate::runtime) growth_bottom: Option<f32>,
    /// Inherited screen-unit scaling flags (`El::scale_mode`, `El::live_scale_screen`,
    /// `El::non_scaling_strokes`, `El::screen_text`).
    pub(in crate::runtime) screen_units: crate::el::ScreenScale,
    /// Overflow `(clip, paint_clip)` pair when a frame exceeds 65,534 distinct clip pairs.
    pub(in crate::runtime) clip_spill: Option<([f32; 4], [f32; 4])>,
}

impl InhCold {
    pub(in crate::runtime) const DEFAULT: Self = Self {
        first_fade: 1.0,
        fade: [0.0; 4],
        fade_origin: NO_CLIP,
        paint_fade: [0.0; 4],
        paint_fade_origin: NO_CLIP,
        rounded: None,
        outer: None,
        anchor: [0.0; 2],
        anchor_to: [0.0; 2],
        blur: 0.0,
        brightness: 1.0,
        color_matrix: None,
        smart_invert_exempt: false,
        cover: [0.0; 2],
        pressed: 0.0,
        press_to: None,
        group_rect: DEFAULT_GROUP_RECT,
        group_hidden: false,
        still: (1.0, [0.0; 2], [0.0; 2]),
        held: (1.0, [0.0; 2], [0.0; 2]),
        scale_target: 1.0,
        scale_lands_at_one: true,
        press_off_by: [0.0; 2],
        snap_steady: [0.0; 2],
        snap_contain: [0.0; 2],
        snap_offset: [0.0; 2],
        snap_phase: 0.0,
        snap_phase_err: 0.0,
        snap_phase_exact: 0.0,
        snap_shift_int: 0,
        scroll_dy_err: 0.0,
        scroll_rigid_err: 0.0,
        exact_anchor_y: 0.0,
        exact_anchor_to_y: 0.0,
        has_exact_anchor: false,
        in_scroll: false,
        rigid_corr: [0.0; 2],
        rigid_gliding: [false; 2],
        snap_layer: 0,
        snap_parent: None,
        growth_bottom: None,
        screen_units: crate::el::ScreenScale::NONE,
        clip_spill: None,
    };

    /// `El::paint_contained` at `o` (points): children snap against it, rounded on its own.
    #[inline]
    pub(in crate::runtime) fn contain_at(&mut self, rigid: &mut [f32; 2], o: [f32; 2]) {
        let c = self.snap_contain;
        *rigid = [rigid[0] - c[0] + o[0], rigid[1] - c[1] + o[1]];
        self.snap_steady = [self.snap_steady[0] - c[0] + o[0], self.snap_steady[1] - c[1] + o[1]];
        self.snap_contain = o;
    }

    /// `El::paint_contained_self` at this element's window-point origin `o`: establishes a fresh
    /// containment root for the element itself and its subtree so a nested `El::paint_contained`
    /// cleanly replaces `o` without double-counting it.
    /// Clears inherited vertical scroll-reflow snap phase and compensated residuals.
    #[inline]
    pub(in crate::runtime) fn clear_scroll_snap(&mut self) {
        self.snap_phase = 0.0;
        self.snap_phase_err = 0.0;
        self.snap_phase_exact = 0.0;
        self.snap_shift_int = 0;
        self.scroll_dy_err = 0.0;
        self.scroll_rigid_err = 0.0;
        self.exact_anchor_y = 0.0;
        self.exact_anchor_to_y = 0.0;
        self.has_exact_anchor = false;
        self.in_scroll = false;
        self.rigid_corr = [0.0; 2];
        self.rigid_gliding = [false; 2];
    }

    #[inline]
    pub(in crate::runtime) fn contain_self(&mut self, rigid: &mut [f32; 2], o: [f32; 2]) {
        *rigid = o;
        self.snap_steady = o;
        self.snap_contain = o;
        self.snap_offset = [0.0; 2];
        self.clear_scroll_snap();
        self.snap_parent = None;
    }

    /// Bit-for-bit check that every field hashed into `inh_keys`'s base hash matches
    /// `InhCold::DEFAULT` (ignoring `clip_spill`, `snap_steady[0]`, `snap_contain[0]`,
    /// `group_rect`, `fade_origin`, and `paint_fade_origin`) without copying `self`.
    #[inline]
    pub(in crate::runtime) fn is_base_default_sans_clip_spill(&self) -> bool {
        let f2_zero = |a: [f32; 2]| (a[0].to_bits() | a[1].to_bits()) == 0;
        let f4_zero = |a: [f32; 4]| (a[0].to_bits() | a[1].to_bits() | a[2].to_bits() | a[3].to_bits()) == 0;
        let Self {
            first_fade, fade, fade_origin: _, paint_fade, paint_fade_origin: _, rounded, outer,
            anchor, anchor_to, blur, brightness, color_matrix, smart_invert_exempt, cover,
            pressed, press_to, group_rect: _, group_hidden, still, held, scale_target,
            scale_lands_at_one, press_off_by, snap_steady, snap_contain, snap_offset,
            snap_phase, snap_phase_err, snap_phase_exact, snap_shift_int, scroll_dy_err,
            scroll_rigid_err, exact_anchor_y, exact_anchor_to_y, has_exact_anchor,
            in_scroll, rigid_corr, rigid_gliding, snap_layer, snap_parent, growth_bottom,
            screen_units, clip_spill: _,
        } = self;
        const ONE: u32 = 1.0f32.to_bits();
        *snap_layer == 0
            && *snap_shift_int == 0
            && !*group_hidden
            && *scale_lands_at_one
            && !*has_exact_anchor
            && !*in_scroll
            && !*smart_invert_exempt
            && *rigid_gliding == [false; 2]
            && *screen_units == crate::el::ScreenScale::NONE
            && color_matrix.is_none()
            && rounded.is_none()
            && outer.is_none()
            && press_to.is_none()
            && snap_parent.is_none()
            && growth_bottom.is_none()
            && first_fade.to_bits() == ONE
            && blur.to_bits() == 0
            && brightness.to_bits() == ONE
            && pressed.to_bits() == 0
            && scale_target.to_bits() == ONE
            && snap_phase.to_bits() == 0
            && f2_zero(*anchor)
            && f2_zero(*anchor_to)
            && f2_zero(*cover)
            && f2_zero(*press_off_by)
            && snap_steady[1].to_bits() == 0
            && snap_contain[1].to_bits() == 0
            && f2_zero(*snap_offset)
            && f2_zero(*rigid_corr)
            && f4_zero(*fade)
            && f4_zero(*paint_fade)
            && (snap_phase_err.to_bits() | snap_phase_exact.to_bits() | scroll_dy_err.to_bits()
                | scroll_rigid_err.to_bits() | exact_anchor_y.to_bits() | exact_anchor_to_y.to_bits()) == 0
            && still.0.to_bits() == ONE && f2_zero(still.1) && f2_zero(still.2)
            && held.0.to_bits() == ONE && f2_zero(held.1) && f2_zero(held.2)
    }

    /// True when every field except `clip_spill` matches `InhCold::DEFAULT` (resolved clips are
    /// hashed and compared explicitly so crossing the 65,534 clip spill boundary stays invariant).
    #[inline]
    pub(in crate::runtime) fn is_default_sans_clip_spill(&self) -> bool {
        if self.clip_spill.is_none() {
            *self == Self::DEFAULT
        } else {
            let mut copy = *self;
            copy.clip_spill = None;
            copy == Self::DEFAULT
        }
    }

    /// Bit-for-bit equality ignoring `clip_spill` (rejects `NaN` and distinguishes `-0.0`/`+0.0`)
    /// so equality implies identical `inh_keys` without rehashing.
    #[inline]
    pub(in crate::runtime) fn eq_sans_clip_spill(&self, other: &Self) -> bool {
        let f32_eq = |a: f32, b: f32| a.to_bits() == b.to_bits() && !a.is_nan();
        let f64_eq = |a: f64, b: f64| a.to_bits() == b.to_bits() && !a.is_nan();
        let f2 = |a: [f32; 2], b: [f32; 2]| f32_eq(a[0], b[0]) && f32_eq(a[1], b[1]);
        let f4 = |a: [f32; 4], b: [f32; 4]| f32_eq(a[0], b[0]) && f32_eq(a[1], b[1]) && f32_eq(a[2], b[2]) && f32_eq(a[3], b[3]);
        let Self {
            first_fade, fade, fade_origin, paint_fade, paint_fade_origin, rounded, outer,
            anchor, anchor_to, blur, brightness, color_matrix, smart_invert_exempt, cover,
            pressed, press_to, group_rect, group_hidden, still, held, scale_target,
            scale_lands_at_one, press_off_by, snap_steady, snap_contain, snap_offset,
            snap_phase, snap_phase_err, snap_phase_exact, snap_shift_int, scroll_dy_err,
            scroll_rigid_err, exact_anchor_y, exact_anchor_to_y, has_exact_anchor,
            in_scroll, rigid_corr, rigid_gliding, snap_layer, snap_parent, growth_bottom,
            screen_units, clip_spill: _,
        } = *self;
        snap_layer == other.snap_layer && snap_shift_int == other.snap_shift_int
            && group_hidden == other.group_hidden && scale_lands_at_one == other.scale_lands_at_one
            && has_exact_anchor == other.has_exact_anchor && in_scroll == other.in_scroll
            && smart_invert_exempt == other.smart_invert_exempt && rigid_gliding == other.rigid_gliding
            && screen_units == other.screen_units && color_matrix == other.color_matrix
            && f32_eq(first_fade, other.first_fade) && f32_eq(blur, other.blur)
            && f32_eq(brightness, other.brightness) && f32_eq(pressed, other.pressed)
            && f32_eq(scale_target, other.scale_target) && f32_eq(snap_phase, other.snap_phase)
            && f2(anchor, other.anchor) && f2(anchor_to, other.anchor_to)
            && f2(cover, other.cover) && f2(press_off_by, other.press_off_by)
            && f2(snap_steady, other.snap_steady) && f2(snap_contain, other.snap_contain)
            && f2(snap_offset, other.snap_offset) && f2(rigid_corr, other.rigid_corr)
            && f4(fade, other.fade) && f4(fade_origin, other.fade_origin)
            && f4(paint_fade, other.paint_fade) && f4(paint_fade_origin, other.paint_fade_origin)
            && f4(group_rect, other.group_rect)
            && f64_eq(snap_phase_err, other.snap_phase_err) && f64_eq(snap_phase_exact, other.snap_phase_exact)
            && f64_eq(scroll_dy_err, other.scroll_dy_err) && f64_eq(scroll_rigid_err, other.scroll_rigid_err)
            && f64_eq(exact_anchor_y, other.exact_anchor_y) && f64_eq(exact_anchor_to_y, other.exact_anchor_to_y)
            && f32_eq(still.0, other.still.0) && f2(still.1, other.still.1) && f2(still.2, other.still.2)
            && f32_eq(held.0, other.held.0) && f2(held.1, other.held.1) && f2(held.2, other.held.2)
            && match (rounded, other.rounded) { (Some((a0, a1)), Some((b0, b1))) => f4(a0, b0) && f4(a1, b1), (None, None) => true, _ => false }
            && match (outer, other.outer) { (Some(a), Some(b)) => f4(a[0], b[0]) && f4(a[1], b[1]) && f4(a[2], b[2]), (None, None) => true, _ => false }
            && match (press_to, other.press_to) { (Some(a), Some(b)) => f4([a.r, a.g, a.b, a.a], [b.r, b.g, b.b, b.a]), (None, None) => true, _ => false }
            && match (&snap_parent, &other.snap_parent) { (Some(a), Some(b)) => a.eq_bits(b), (None, None) => true, _ => false }
            && match (growth_bottom, other.growth_bottom) { (Some(a), Some(b)) => f32_eq(a, b), (None, None) => true, _ => false }
    }
}

impl Default for InhCold {
    #[inline]
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// How a subtree's scale is changing. Text under a still scale rasterizes at its scaled size.
/// Under a live zoom gesture it steps through logarithmic $2^{1/4}$ buckets and lands on the
/// exact resting scale once still; under a short spring it samples its rest-size glyphs.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::runtime) enum ScaleMotion {
    #[default]
    Still,
    /// Bound to a live scale that is actively changing: rasterize at $2^{1/4}$ octave buckets.
    Live,
    Moving,
}

impl ScaleMotion {
    /// The scale text under `sc` rasterizes at. It draws at `sc`, filtered, when they differ.
    pub(in crate::runtime) fn raster(self, sc: f32, rest: f32) -> f32 {
        let k = match self {
            ScaleMotion::Still => sc,
            ScaleMotion::Live => 2.0f32.powf((sc.max(1e-4).log2() * 4.0).round() * 0.25),
            ScaleMotion::Moving => rest,
        };
        if self == ScaleMotion::Still {
            if k.is_finite() && k > 0.0 { k.clamp(1.0 / 16.0, 8.0) } else { 1.0 }
        } else if (1.0 / 16.0..=4.0).contains(&k) {
            k
        } else {
            1.0
        }
    }
}

/// Adds `delta` to `dst` while accumulating the exact `f32` rounding residual in `err`.
#[inline]
pub(in crate::runtime::paint) fn add_f32_err(dst: &mut f32, err: &mut f64, delta: f32) {
    let old = *dst;
    let next = old + delta;
    *dst = next;
    *err += (f64::from(old) + f64::from(delta)) - f64::from(next);
}

/// Adds wide `f64` `delta` into the compensated `(*dst, *err)` pair in `f64` first, so
/// opposite-sign large scroll origin and virtual `before_f64` values cancel before casting to `f32`.
#[inline]
pub(in crate::runtime::paint) fn add_f64_err(dst: &mut f32, err: &mut f64, delta: f64) {
    let sum = (f64::from(*dst) + *err) + delta;
    let next = sum as f32;
    *dst = next;
    *err = sum - f64::from(next);
}

/// Rounds `v` device pixels to the 1/64 px grid in `f64` while inside the exact `f32` range.
#[inline]
pub(in crate::runtime::paint) fn quantize_px_f64(v: f64) -> f32 {
    if v.abs() < 131_072.0 { ((v * 64.0).round() / 64.0) as f32 + 0.0 } else { v as f32 }
}

/// Quantizes `(rigid_y + err) * scale + snap_phase + snap_phase_err` onto the 1/64 px grid,
/// keeping the exact legacy `f32` expression when all phase and error terms are zero so
/// `PaintKeep` scroll-shift agrees bit-for-bit.
#[inline]
pub(in crate::runtime::paint) fn quantize_rigid_y(
    rigid_y: f32,
    err: f64,
    snap_phase: f32,
    snap_phase_err: f64,
    scale: f32,
) -> f32 {
    if err == 0.0 && snap_phase == 0.0 && snap_phase_err == 0.0 {
        pixel_snap::quantize_px(rigid_y * scale)
    } else {
        quantize_px_f64(
            (f64::from(rigid_y) + err) * f64::from(scale)
                + f64::from(snap_phase)
                + snap_phase_err,
        )
    }
}

#[inline(always)]
fn hash_f32s(h: &mut rune_motion::Fx, v: &[f32]) {
    use std::hash::Hasher;
    let (pairs, remainder) = v.as_chunks::<2>();
    for p in pairs {
        h.write_u64(u64::from(p[0].to_bits()) | u64::from(p[1].to_bits()) << 32);
    }
    if let [x] = remainder {
        h.write_u32(x.to_bits());
    }
}

#[inline(always)]
fn f32_4_bits_eq(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0].to_bits() == b[0].to_bits()
        && a[1].to_bits() == b[1].to_bits()
        && a[2].to_bits() == b[2].to_bits()
        && a[3].to_bits() == b[3].to_bits()
}

#[inline(always)]
fn clip_pair_bits_eq(a: ([f32; 4], [f32; 4]), b: ([f32; 4], [f32; 4])) -> bool {
    f32_4_bits_eq(a.0, b.0) && f32_4_bits_eq(a.1, b.1)
}

/// Resolves `h.clip_id` to its `(clip, paint_clip)` pair against `clips` (and `cold` on spill).
#[inline(always)]
pub(in crate::runtime) fn resolve_inh_clips(
    h: &Inh,
    clips: &[([f32; 4], [f32; 4])],
    cold: &[InhCold],
) -> ([f32; 4], [f32; 4]) {
    match h.clip_id {
        CLIP_DEFAULT => (NO_CLIP, NO_CLIP),
        CLIP_OVERFLOW => h
            .cold
            .checked_sub(1)
            .and_then(|k| cold.get(k as usize))
            .and_then(|c| c.clip_spill)
            .unwrap_or((NO_CLIP, NO_CLIP)),
        id => clips.get((id - 1) as usize).copied().unwrap_or((NO_CLIP, NO_CLIP)),
    }
}

/// Interns `(clip, paint_clip)` into `clips` without touching `InhCold`, returning `None`
/// only when the frame has already reached the `65,534`-entry inline limit and must spill.
#[inline]
pub(in crate::runtime) fn store_inh_clips_inline(
    clips: &mut Vec<([f32; 4], [f32; 4])>,
    parent_clip_id: u16,
    clip: [f32; 4],
    paint_clip: [f32; 4],
) -> Option<u16> {
    let pair = (clip, paint_clip);
    if clip_pair_bits_eq(pair, (NO_CLIP, NO_CLIP)) {
        return Some(CLIP_DEFAULT);
    }
    if parent_clip_id != CLIP_DEFAULT
        && parent_clip_id != CLIP_OVERFLOW
        && clips
            .get((parent_clip_id - 1) as usize)
            .is_some_and(|&prev| clip_pair_bits_eq(prev, pair))
    {
        return Some(parent_clip_id);
    }
    let max_inline = CLIP_OVERFLOW as usize - 1;
    let scan_from = clips.len().saturating_sub(32);
    for (off, &entry) in clips[scan_from..].iter().enumerate() {
        let idx = scan_from + off;
        if idx < max_inline && clip_pair_bits_eq(entry, pair) {
            return Some((idx + 1) as u16);
        }
    }
    if clips.len() < max_inline {
        clips.push(pair);
        Some(clips.len() as u16)
    } else {
        None
    }
}

/// Interns `(clip, paint_clip)` into `clips`, returning `CLIP_DEFAULT` for `(NO_CLIP, NO_CLIP)`,
/// reusing `parent_clip_id` or recent entries, and spilling cleanly into `cold.clip_spill` if
/// more than `65,534` distinct clip pairs occur in one frame.
#[inline]
pub(in crate::runtime) fn store_inh_clips_into(
    clips: &mut Vec<([f32; 4], [f32; 4])>,
    parent_clip_id: u16,
    clip: [f32; 4],
    paint_clip: [f32; 4],
    cold: &mut InhCold,
) -> u16 {
    cold.clip_spill = None;
    match store_inh_clips_inline(clips, parent_clip_id, clip, paint_clip) {
        Some(cid) => cid,
        None => {
            cold.clip_spill = Some((clip, paint_clip));
            CLIP_OVERFLOW
        }
    }
}

#[inline(always)]
pub(in crate::runtime) fn resolve_inh_mod<'a>(h: &Inh, mods: &'a [InhMod]) -> &'a InhMod {
    match h.mod_id.checked_sub(1).and_then(|k| mods.get(k as usize)) {
        Some(m) => m,
        None => &InhMod::DEFAULT,
    }
}

#[inline]
pub(in crate::runtime) fn store_inh_mod_in(mods: &mut Vec<InhMod>, parent_mod_id: u32, m: InhMod) -> u32 {
    if m.eq_bits(&InhMod::DEFAULT) { return 0; }
    if parent_mod_id != 0 && mods.get(parent_mod_id as usize - 1).is_some_and(|p| p.eq_bits(&m)) {
        return parent_mod_id;
    }
    let start = mods.len().saturating_sub(8);
    if let Some(off) = mods[start..].iter().rposition(|e| e.eq_bits(&m)) {
        return (start + off) as u32 + 1;
    }
    if mods.is_empty() {
        keep::reserve_twin_headroom(mods, 1, 32);
    }
    mods.push(m);
    mods.len() as u32
}

/// The bits of what a node inherits, returning `(full, without_scroll_translation)`.
/// Hashes `cold` and `m` by value (never by handle index) and skips cold hashing when `is_default_cold`.
pub(in crate::runtime) fn inh_keys(
    p: &Inh,
    m: &InhMod,
    c: &InhCold,
    is_default_cold: bool,
    clips: ([f32; 4], [f32; 4]),
) -> (u64, u64) {
    use std::hash::Hasher;
    let mut h = rune_motion::Fx::default();
    hash_f32s(&mut h, &[p.opacity, m.paint_opacity, m.hit_opacity, m.scale, m.group]);
    h.write_u32(m.mark);
    h.write_u32(m.turn);
    h.write_u8(p.scale_motion as u8);
    h.write_u8(p.flags);
    let base_default = is_default_cold || c.is_base_default_sans_clip_spill();
    if base_default {
        h.write_u8(0);
    } else {
        h.write_u8(1);
        hash_f32s(&mut h, &[c.first_fade, c.blur, c.brightness, c.pressed, c.scale_target]);
        for a in [c.fade, c.paint_fade] {
            hash_f32s(&mut h, &a);
        }
        h.write_u8(
            u8::from(c.group_hidden)
                | (u8::from(c.scale_lands_at_one) << 1)
                | (u8::from(c.in_scroll) << 2)
                | (u8::from(c.has_exact_anchor) << 3)
                | (u8::from(c.screen_units.non_scaling_strokes) << 4)
                | (u8::from(c.screen_units.screen_text) << 5)
                | (u8::from(c.rigid_gliding[0]) << 6)
                | (u8::from(c.rigid_gliding[1]) << 7),
        );
        hash_f32s(&mut h, &c.rigid_corr);
        hash_f32s(&mut h, &c.anchor);
        hash_f32s(&mut h, &c.anchor_to);
        hash_f32s(&mut h, &c.cover);
        hash_f32s(&mut h, &c.press_off_by);
        hash_f32s(&mut h, &[c.snap_steady[1], c.snap_contain[1]]);
        hash_f32s(&mut h, &c.snap_offset);
        hash_f32s(&mut h, &[c.snap_phase]);
        // `scroll_dy_err` and `scroll_rigid_err` carry `f32` sum residuals that change on every
        // scroll step inside a virtual list at non-dyadic scales. Below 1/1024 pt (covering all
        // shift-eligible window-relative offsets < 8192 pt), hash only their scroll-invariant
        // non-rigid difference (`scroll_dy_err - scroll_rigid_err`, quantized to 1e-11 pt so
        // `virtual_sub_err` stays stable across `f64` cancellation), keeping `inh_base` a pure
        // function of `InhCold` (required by `keep_scan::InhBaseKey`) while still hashing large
        // residuals verbatim so unshifted `keep_copy` never fires across sub-ULP steps at huge
        // offsets.
        let small_scroll_err =
            c.scroll_dy_err.abs() < 1.0 / 1024.0 && c.scroll_rigid_err.abs() < 1.0 / 1024.0;
        h.write_u8(u8::from(small_scroll_err));
        if small_scroll_err {
            let err_diff = c.scroll_dy_err - c.scroll_rigid_err;
            h.write_i64((err_diff * 1e11).round() as i64);
        } else {
            for v in [c.scroll_dy_err, c.scroll_rigid_err] {
                h.write_u64(if v == 0.0 { 0 } else { v.to_bits() });
            }
        }
        for v in [c.snap_phase_err, c.snap_phase_exact, c.exact_anchor_y, c.exact_anchor_to_y] {
            h.write_u64(if v == 0.0 { 0 } else { v.to_bits() });
        }
        h.write_i64(c.snap_shift_int);
        match c.rounded {
            Some((a, b)) => { h.write_u8(1); hash_f32s(&mut h, &a); hash_f32s(&mut h, &b); }
            None => h.write_u8(0),
        }
        match c.outer {
            Some(o) => { h.write_u8(1); for a in o { hash_f32s(&mut h, &a); } }
            None => h.write_u8(0),
        }
        match c.press_to {
            Some(col) => { h.write_u8(1); hash_f32s(&mut h, &[col.r, col.g, col.b, col.a]); }
            None => h.write_u8(0),
        }
        match c.color_matrix {
            Some(cm) => { h.write_u8(1); std::hash::Hash::hash(&cm, &mut h); }
            None => h.write_u8(0),
        }
        h.write_u8(u8::from(c.smart_invert_exempt));
        hash_f32s(&mut h, &[c.still.0]);
        hash_f32s(&mut h, &c.still.1);
        hash_f32s(&mut h, &c.still.2);
        hash_f32s(&mut h, &[c.held.0]);
        hash_f32s(&mut h, &c.held.1);
        hash_f32s(&mut h, &c.held.2);
        h.write_u32(c.snap_layer);
        match &c.snap_parent {
            Some(sp) => { h.write_u8(1); sp.hash_bits(&mut h); }
            None => h.write_u8(0),
        }
        match c.growth_bottom {
            Some(gb) if gb.is_finite() => { h.write_u8(1); hash_f32s(&mut h, &[gb]); }
            Some(gb) => { h.write_u8(2); hash_f32s(&mut h, &[gb]); }
            None => h.write_u8(0),
        }
    }
    let base = h.finish();
    let full = keep::inh_key_from_base(base, [p.dx, p.dy, p.rigid[0], p.rigid[1]], [c.scroll_dy_err, c.scroll_rigid_err], [c.snap_steady[0], c.snap_contain[0], 0.0, 0.0], c.group_rect, clips.0, clips.1, c.fade_origin, c.paint_fade_origin);
    (full, base)
}

/// The bits of what a node inherits, resolving `p.clip_id` and `p.cold` against their tables.
#[cfg(debug_assertions)]
pub(in crate::runtime) fn inh_key(
    p: &Inh,
    mods_table: &[InhMod],
    clips_table: &[([f32; 4], [f32; 4])],
    cold_table: &[InhCold],
) -> u64 {
    let m = resolve_inh_mod(p, mods_table);
    let clips = resolve_inh_clips(p, clips_table, cold_table);
    match p.cold.checked_sub(1).and_then(|k| cold_table.get(k as usize)) {
        Some(c) => inh_keys(p, m, c, c.is_default_sans_clip_spill(), clips).0,
        None => inh_keys(p, m, &InhCold::DEFAULT, true, clips).0,
    }
}

pub(in crate::runtime) use super::build::StickyFrameTable;



#[cfg(test)]
#[path = "screen_scale_tests.rs"]
mod screen_scale_tests;

#[cfg(test)]
#[path = "screen_box_tests.rs"]
mod screen_box_tests;
