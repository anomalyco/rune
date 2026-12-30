//! Compact per-node inherited paint state (`Inh`) and its indexed cold side table (`InhCold`).
//!
//! `Inh` sits in `PaintState::inh_scratch` and `PaintKeep::inh` once per tree node (thousands
//! of entries on large documents), so keeping rarely-populated fields (soft-edge fades, rounded
//! clips, nested-flight outer clips, hover-group rects, press tint, scale anchors, and
//! pixel-snapping parent geometry) in `PaintState::inh_cold` behind a 1-based `u32` handle
//! (`0` = `InhCold::DEFAULT`) shrinks `size_of::<Inh>()` by >5x while descendants share their
//! parent's slot.

use super::*;

#[doc(hidden)] pub const DEFAULT_GROUP_RECT: [f32; 4] =
    [f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY];

/// `Inh::clip_id` sentinel for default `(NO_CLIP, NO_CLIP)`.
#[doc(hidden)] pub const CLIP_DEFAULT: u16 = 0;
/// `Inh::clip_id` sentinel when a frame exceeds `65,534` occupied table entries (`1..=65,534`)
/// and the clip pair spills into `InhCold::clip_spill`.
#[doc(hidden)] pub const CLIP_OVERFLOW: u16 = u16::MAX;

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
#[doc(hidden)] pub struct InhMod {
    #[doc(hidden)] pub paint_opacity: f32,
    #[doc(hidden)] pub hit_opacity: f32,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub group: f32,
    #[doc(hidden)] pub mark: u32,
    #[doc(hidden)] pub turn: u32,
}

impl InhMod {
    #[doc(hidden)] pub const DEFAULT: Self = Self {
        paint_opacity: 1.0, hit_opacity: 1.0, scale: 1.0, group: 0.0, mark: 0, turn: 0,
    };

    #[inline(always)]
    #[doc(hidden)] pub fn eq_bits(&self, o: &Self) -> bool {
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
#[doc(hidden)] pub struct Inh {
    #[doc(hidden)] pub opacity: f32,
    /// Horizontal offset in points: horizontal scroll or a matched flight centring scaled children.
    #[doc(hidden)] pub dx: f32,
    /// Vertical offset in points from scroll viewports and growth rows above.
    #[doc(hidden)] pub dy: f32,
    /// Rigid translation in points from scrolls, sticky shifts and growth rows above.
    #[doc(hidden)] pub rigid: [f32; 2],
    /// Cold inherited fields as an index into `inh_cold` plus one (0: `InhCold::DEFAULT`).
    #[doc(hidden)] pub cold: u32,
    /// Non-default modifiers in `inh_mods` plus one (0: `InhMod::DEFAULT`).
    #[doc(hidden)] pub mod_id: u32,
    /// Indexed `(clip, paint_clip)` pair in `inh_clips` (0 = `NO_CLIP`, `CLIP_OVERFLOW` = spill).
    #[doc(hidden)] pub clip_id: u16,
    /// How `scale` is changing, which decides how text rasterizes under it.
    #[doc(hidden)] pub scale_motion: ScaleMotion,
    /// Packed inherited boolean flags.
    #[doc(hidden)] pub flags: u8,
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
    #[doc(hidden)] pub fn held_moving(self) -> bool { self.flags & F_HELD_MOVING != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn set_held_moving(&mut self, on: bool) { self.set_flag(F_HELD_MOVING, on); }
    #[inline(always)]
    #[doc(hidden)] pub fn scale_tracked(self) -> bool { self.flags & F_SCALE_TRACKED != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn set_scale_tracked(&mut self, on: bool) { self.set_flag(F_SCALE_TRACKED, on); }
    #[inline(always)]
    #[doc(hidden)] pub fn in_cache(self) -> bool { self.flags & F_IN_CACHE != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn set_in_cache(&mut self, on: bool) { self.set_flag(F_IN_CACHE, on); }
    #[inline(always)]
    #[doc(hidden)] pub fn skip_paint(self) -> bool { self.flags & F_SKIP_PAINT != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn set_skip_paint(&mut self, on: bool) { self.set_flag(F_SKIP_PAINT, on); }
    #[inline(always)]
    #[doc(hidden)] pub fn anchor_hidden(self) -> bool { self.flags & F_ANCHOR_HIDDEN != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn set_anchor_hidden(&mut self, on: bool) { self.set_flag(F_ANCHOR_HIDDEN, on); }
    #[inline(always)]
    #[doc(hidden)] pub fn snap_off(self) -> bool { self.flags & F_SNAP_OFF != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn snap_steps(self) -> bool { self.flags & F_SNAP_STEPS != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn snap_shifted(self) -> bool { self.flags & F_SNAP_SHIFTED != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn set_snap_shifted(&mut self, on: bool) { self.set_flag(F_SNAP_SHIFTED, on); }

    #[inline(always)]
    fn set_flag(&mut self, bit: u8, on: bool) {
        if on { self.flags |= bit; } else { self.flags &= !bit; }
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn pack_flags(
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
    #[doc(hidden)] pub fn scroll_rigid(&mut self, axis: usize, by: f32) {
        self.rigid[axis] += by;
    }

    /// A growth offset `dy` added to the subtree's rigid vertical translation.
    #[inline(always)]
    #[doc(hidden)] pub fn grow_rigid(&mut self, dy: f32) {
        self.rigid[1] += dy;
    }
}

/// Rarely-populated inherited paint state stored in `PaintState::inh_cold` (and swapped with
/// `PaintKeep::inh_cold`) behind `Inh::cold`.
#[derive(Clone, Copy, PartialEq)]
#[doc(hidden)] pub struct InhCold {
    /// The nearest hover group's rect in points (x0, y0, x1, y1): where a pointer hovers it.
    /// Placed first alongside `snap_parent` / `group_hidden` / `in_scroll` so derived `PartialEq`
    /// short-circuits before scanning rarer default fields (e.g. `color_matrix`).
    #[doc(hidden)] pub group_rect: [f32; 4],
    /// The parent's edges, for centring.
    #[doc(hidden)] pub snap_parent: Option<state::pixel_snap::Parent>,
    /// True when an ancestor's `El::group_opacity` is below its hovered level, so hits while
    /// `effective_opacity <= 0.001` stay clipped to `group_rect`.
    #[doc(hidden)] pub group_hidden: bool,
    /// True when an ancestor with children has target `opacity` or `layer_opacity <= 0.001` while
    /// still above the `0.001` hit threshold, so `PaintKeep` invalidates text hits that read
    /// `is_text_hidden` on fade-out start and early reversal without blocking visible-fade reuse.
    #[doc(hidden)] pub target_opacity_hidden: bool,
    /// True inside an ancestor scroll viewport until reset by a stuck vertical header, anchored
    /// overlay, or `paint_contained_self`. Keeps unreflowed controls on the same `f64` single-round
    /// grid as reflowed subtrees.
    #[doc(hidden)] pub in_scroll: bool,
    /// `El::stuck_fade`: how much of a stuck header's first child (its title) shows.
    #[doc(hidden)] pub first_fade: f32,
    #[doc(hidden)] pub fade: [f32; 4],
    #[doc(hidden)] pub fade_origin: [f32; 4],
    #[doc(hidden)] pub paint_fade: [f32; 4],
    #[doc(hidden)] pub paint_fade_origin: [f32; 4],
    #[doc(hidden)] pub rounded: Option<([f32; 4], [f32; 4])>,
    /// The clip, fade and fade origin outside the nearest flight above, for a flight nested in it.
    #[doc(hidden)] pub outer: Option<[[f32; 4]; 3]>,
    #[doc(hidden)] pub anchor: [f32; 2],
    #[doc(hidden)] pub anchor_to: [f32; 2],
    #[doc(hidden)] pub blur: f32,
    /// Composed `El::brightness` / hover / press brightness multiplier for this subtree (default `1.0`).
    #[doc(hidden)] pub brightness: f32,
    /// Composed 5×4 sRGB colour-matrix filter for this subtree (`None` = identity).
    #[doc(hidden)] pub color_matrix: Option<crate::color_matrix::ColorMatrix>,
    /// Whether this subtree is currently pre-inverted for Smart Invert exemption.
    #[doc(hidden)] pub smart_invert_exempt: bool,
    /// Inherited per-subtree font-smoothing override (`El::font_smoothing`; `None` = window mode).
    #[doc(hidden)] pub font_smoothing: Option<crate::text::FontSmoothing>,
    /// The part of `dx`/`dy` from flights' covers above.
    #[doc(hidden)] pub cover: [f32; 2],
    /// The nearest `El::press_color` above or here, and how far a press on it is held (0-1).
    #[doc(hidden)] pub pressed: f32,
    #[doc(hidden)] pub press_to: Option<Color>,
    /// `(scale, anchor, anchor_to)` of ancestors whose scales hold still from the root down.
    #[doc(hidden)] pub still: (f32, [f32; 2], [f32; 2]),
    /// `(scale, anchor, anchor_to)` of ancestors whose scales the app holds or drives.
    #[doc(hidden)] pub held: (f32, [f32; 2], [f32; 2]),
    /// Composed resting target scale when a `P_SCALE` track drives this subtree (no live scale).
    #[doc(hidden)] pub scale_target: f32,
    /// True while every active scale animation on this subtree settles back to scale `1.0`.
    #[doc(hidden)] pub scale_lands_at_one: bool,
    /// Accumulated `(current - target)` residual of any animating `El::press_offset` here or above.
    #[doc(hidden)] pub press_off_by: [f32; 2],
    /// Paint containments' origins alone (overlays start it again at zero).
    #[doc(hidden)] pub snap_steady: [f32; 2],
    /// Origin in points of the paint containment above (`El::paint_contained`).
    #[doc(hidden)] pub snap_contain: [f32; 2],
    /// Accumulated paint-only whole-pixel snap delta (device px) for unscaled `El::offset` /
    /// `El::live_offset` targets above, keeping `Scene` / `Runtime::elements` fractional.
    #[doc(hidden)] pub snap_offset: [f32; 2],
    /// Vertical device-pixel phase in `[-0.5, 0.5)` (1/64 px grid) absorbed from reflow above
    /// stationary rows inside an ancestor scroll viewport (`scroll_drawn::SnapPhase`).
    #[doc(hidden)] pub snap_phase: f32,
    /// Exact `f64` residual of the rigid vertical phase (`snap_phase + snap_phase_err`) when a
    /// virtual list origin shifts `pinh.rigid[1]` by an off-1/64-px amount.
    #[doc(hidden)] pub snap_phase_err: f64,
    /// Exact unquantized vertical layout-reflow device-pixel phase paired with `snap_phase` on
    /// the same integer wrap branch, cancelled before 1/64-px quantization in `paint_exact_rect`.
    #[doc(hidden)] pub snap_phase_exact: f64,
    /// Whole device pixels wrapped out of `snap_phase_exact` so scaled snap layers ignore
    /// compensated reflow integer shifts when deciding whether a layer moved.
    #[doc(hidden)] pub snap_shift_int: i64,
    /// Compensated `f64` residual of `Inh::dy` across nested scroll viewports / spring `row_dy`.
    #[doc(hidden)] pub scroll_dy_err: f64,
    /// Compensated `f64` residual of `Inh::rigid[1]` across nested scroll viewports / spring `row_dy`.
    #[doc(hidden)] pub scroll_rigid_err: f64,
    /// Phase-compensated `f64` device-pixel vertical scale anchor for scaled subtrees in scroll.
    #[doc(hidden)] pub exact_anchor_y: f64,
    /// Phase-compensated `f64` device-pixel mapped vertical scale anchor matching `exact_anchor_y`.
    #[doc(hidden)] pub exact_anchor_to_y: f64,
    /// True when `exact_anchor_y` / `exact_anchor_to_y` hold a scaled ancestor's pivot in scroll.
    #[doc(hidden)] pub has_exact_anchor: bool,
    /// Active continuous rigid-translation correction (device px) inherited from an enclosing
    /// moving/settling scroll viewport or growth stack (`shift = rigid + rigid_corr`).
    #[doc(hidden)] pub rigid_corr: [f32; 2],
    /// Per-axis flag: when true, `rigid_corr` applies instead of hard `round(rigid)`.
    #[doc(hidden)] pub rigid_gliding: [bool; 2],
    /// Nearest scaled snap layer above or here, as an index plus one (0: none).
    #[doc(hidden)] pub snap_layer: u32,
    /// Presented bottom edge (device px) of an enclosing streaming growth row, so bordered cards
    /// marked with `El::growth_card` keep their rounded bottom border intact while growing.
    #[doc(hidden)] pub growth_bottom: Option<f32>,
    /// Inherited screen-unit scaling flags (`El::scale_mode`, `El::live_scale_screen`,
    /// `El::non_scaling_strokes`, `El::screen_text`).
    #[doc(hidden)] pub screen_units: crate::el::ScreenScale,
    /// Overflow `(clip, paint_clip)` pair when a frame exceeds 65,534 distinct clip pairs.
    #[doc(hidden)] pub clip_spill: Option<([f32; 4], [f32; 4])>,
}

impl InhCold {
    #[doc(hidden)] pub const DEFAULT: Self = Self {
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
        font_smoothing: None,
        cover: [0.0; 2],
        pressed: 0.0,
        press_to: None,
        group_rect: DEFAULT_GROUP_RECT,
        group_hidden: false,
        target_opacity_hidden: false,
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

    /// Fast inline pre-filter for `PartialEq`: `false` guarantees `*self != *other` (using `==`
    /// so `-0.0` and `NaN` match IEEE semantics). Checks `y0`/`x0` of `group_rect`, scroll/hover
    /// flags, and `snap_parent` presence and resting origin before calling full `PartialEq`.
    #[inline(always)]
    #[doc(hidden)] pub fn may_eq(&self, other: &Self) -> bool {
        self.group_rect[1] == other.group_rect[1]
            && self.group_rect[0] == other.group_rect[0]
            && self.in_scroll == other.in_scroll
            && self.group_hidden == other.group_hidden
            && match (&self.snap_parent, &other.snap_parent) {
                (Some(a), Some(b)) => {
                    a.rest.exact[1] == b.rest.exact[1] && a.rest.exact[0] == b.rest.exact[0]
                }
                (None, None) => true,
                _ => false,
            }
    }

    /// `El::paint_contained` at `o` (points): children snap against it, rounded on its own.
    #[inline]
    #[doc(hidden)] pub fn contain_at(&mut self, rigid: &mut [f32; 2], o: [f32; 2]) {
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
    #[doc(hidden)] pub fn clear_scroll_snap(&mut self) {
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
    #[doc(hidden)] pub fn contain_self(&mut self, rigid: &mut [f32; 2], o: [f32; 2]) {
        *rigid = o;
        self.snap_steady = o;
        self.snap_contain = o;
        self.snap_offset = [0.0; 2];
        self.clear_scroll_snap();
        self.snap_parent = None;
    }

    /// Bit-for-bit check that every field hashed into `inh_keys`'s base hash matches
    /// `InhCold::DEFAULT` (ignoring `clip_spill`, `snap_steady[0]`, `snap_contain[0]`,
    /// `group_rect`, `fade_origin`, `paint_fade_origin`, `growth_bottom`, `rigid_corr`,
    /// and `rigid_gliding`) without copying `self`.
    #[inline]
    #[doc(hidden)] pub fn is_base_default_sans_clip_spill(&self) -> bool {
        let f2_zero = |a: [f32; 2]| (a[0].to_bits() | a[1].to_bits()) == 0;
        let f4_zero = |a: [f32; 4]| (a[0].to_bits() | a[1].to_bits() | a[2].to_bits() | a[3].to_bits()) == 0;
        let Self {
            first_fade, fade, fade_origin: _, paint_fade, paint_fade_origin: _, rounded: _, outer,
            anchor: _, anchor_to: _, blur, brightness, color_matrix, smart_invert_exempt, font_smoothing, cover,
            pressed, press_to, group_rect: _, group_hidden, target_opacity_hidden, still, held, scale_target,
            scale_lands_at_one, press_off_by, snap_steady, snap_contain, snap_offset,
            snap_phase, snap_phase_err, snap_phase_exact, snap_shift_int: _, scroll_dy_err,
            scroll_rigid_err, exact_anchor_y: _, exact_anchor_to_y: _, has_exact_anchor,
            in_scroll, rigid_corr: _, rigid_gliding: _, snap_layer, snap_parent, growth_bottom: _,
            screen_units, clip_spill: _,
        } = self;
        const ONE: u32 = 1.0f32.to_bits();
        *snap_layer == 0
            && !*group_hidden
            && !*target_opacity_hidden
            && *scale_lands_at_one
            && !*has_exact_anchor
            && !*in_scroll
            && !*smart_invert_exempt
            && font_smoothing.is_none()
            && *screen_units == crate::el::ScreenScale::NONE
            && color_matrix.is_none()
            && outer.is_none()
            && press_to.is_none()
            && snap_parent.is_none()
            && first_fade.to_bits() == ONE
            && blur.to_bits() == 0
            && brightness.to_bits() == ONE
            && pressed.to_bits() == 0
            && scale_target.to_bits() == ONE
            && snap_phase.to_bits() == 0
            && f2_zero(*cover)
            && f2_zero(*press_off_by)
            && snap_steady[1].to_bits() == 0
            && snap_contain[1].to_bits() == 0
            && f2_zero(*snap_offset)
            && f4_zero(*fade)
            && f4_zero(*paint_fade)
            && (snap_phase_err.to_bits() | snap_phase_exact.to_bits() | scroll_dy_err.to_bits()
                | scroll_rigid_err.to_bits()) == 0
            && still.0.to_bits() == ONE
            && held.0.to_bits() == ONE
    }

    /// True when every field except `clip_spill` matches `InhCold::DEFAULT` (resolved clips are
    /// hashed and compared explicitly so crossing the 65,534 clip spill boundary stays invariant).
    #[inline]
    #[doc(hidden)] pub fn is_default_sans_clip_spill(&self) -> bool {
        if self.clip_spill.is_none() {
            *self == Self::DEFAULT
        } else {
            let mut copy = *self;
            copy.clip_spill = None;
            copy == Self::DEFAULT
        }
    }

    #[inline(always)]
    fn eq_shared(&self, other: &Self) -> bool {
        let f32_eq = |a: f32, b: f32| a.to_bits() == b.to_bits() && !a.is_nan();
        let f64_eq = |a: f64, b: f64| a.to_bits() == b.to_bits() && !a.is_nan();
        let f2 = |a: [f32; 2], b: [f32; 2]| f32_eq(a[0], b[0]) && f32_eq(a[1], b[1]);
        let f4 = |a: [f32; 4], b: [f32; 4]| f32_eq(a[0], b[0]) && f32_eq(a[1], b[1]) && f32_eq(a[2], b[2]) && f32_eq(a[3], b[3]);
        self.snap_layer == other.snap_layer && self.snap_shift_int == other.snap_shift_int
            && self.group_hidden == other.group_hidden && self.target_opacity_hidden == other.target_opacity_hidden && self.scale_lands_at_one == other.scale_lands_at_one
            && self.has_exact_anchor == other.has_exact_anchor && self.in_scroll == other.in_scroll
            && self.smart_invert_exempt == other.smart_invert_exempt && self.font_smoothing == other.font_smoothing && self.rigid_gliding == other.rigid_gliding
            && self.screen_units == other.screen_units && self.color_matrix == other.color_matrix
            && f32_eq(self.first_fade, other.first_fade) && f32_eq(self.blur, other.blur)
            && f32_eq(self.brightness, other.brightness) && f32_eq(self.pressed, other.pressed)
            && f32_eq(self.scale_target, other.scale_target) && f32_eq(self.snap_phase, other.snap_phase)
            && f2(self.anchor, other.anchor) && f2(self.anchor_to, other.anchor_to)
            && f2(self.cover, other.cover) && f2(self.press_off_by, other.press_off_by)
            && f32_eq(self.snap_steady[1], other.snap_steady[1]) && f32_eq(self.snap_contain[1], other.snap_contain[1])
            && f2(self.snap_offset, other.snap_offset) && f2(self.rigid_corr, other.rigid_corr)
            && f4(self.fade, other.fade) && f4(self.paint_fade, other.paint_fade)
            && f64_eq(self.snap_phase_err, other.snap_phase_err) && f64_eq(self.snap_phase_exact, other.snap_phase_exact)
            && f64_eq(self.scroll_dy_err, other.scroll_dy_err) && f64_eq(self.scroll_rigid_err, other.scroll_rigid_err)
            && f64_eq(self.exact_anchor_y, other.exact_anchor_y) && f64_eq(self.exact_anchor_to_y, other.exact_anchor_to_y)
            && f32_eq(self.still.0, other.still.0) && f2(self.still.1, other.still.1) && f2(self.still.2, other.still.2)
            && f32_eq(self.held.0, other.held.0) && f2(self.held.1, other.held.1) && f2(self.held.2, other.held.2)
            && match (self.rounded, other.rounded) { (Some((a0, a1)), Some((b0, b1))) => f4(a0, b0) && f4(a1, b1), (None, None) => true, _ => false }
            && match (self.outer, other.outer) { (Some(a), Some(b)) => f4(a[0], b[0]) && f4(a[1], b[1]) && f4(a[2], b[2]), (None, None) => true, _ => false }
            && match (self.press_to, other.press_to) { (Some(a), Some(b)) => f4([a.r, a.g, a.b, a.a], [b.r, b.g, b.b, b.a]), (None, None) => true, _ => false }
            && match (self.growth_bottom, other.growth_bottom) { (Some(a), Some(b)) => f32_eq(a, b), (None, None) => true, _ => false }
    }

    /// Bit-for-bit equality ignoring `clip_spill` (rejects `NaN` and distinguishes `-0.0`/`+0.0`)
    /// so equality implies identical `inh_keys` without rehashing.
    #[inline]
    #[doc(hidden)] pub fn eq_sans_clip_spill(&self, other: &Self) -> bool {
        let f32_eq = |a: f32, b: f32| a.to_bits() == b.to_bits() && !a.is_nan();
        let f4 = |a: [f32; 4], b: [f32; 4]| f32_eq(a[0], b[0]) && f32_eq(a[1], b[1]) && f32_eq(a[2], b[2]) && f32_eq(a[3], b[3]);
        self.eq_shared(other)
            && f32_eq(self.snap_steady[0], other.snap_steady[0]) && f32_eq(self.snap_contain[0], other.snap_contain[0])
            && f4(self.fade_origin, other.fade_origin) && f4(self.paint_fade_origin, other.paint_fade_origin)
            && f4(self.group_rect, other.group_rect)
            && match (&self.snap_parent, &other.snap_parent) { (Some(a), Some(b)) => a.eq_bits(b), (None, None) => true, _ => false }
    }

    /// Bit-for-bit equality matching `eq_sans_clip_spill` while ignoring fields re-checked
    /// separately by rigid layout-shift planning (`snap_parent`, `group_rect`, `fade_origin`,
    /// `paint_fade_origin`, `snap_steady[0]`, `snap_contain[0]`), avoiding copying `Self`.
    #[inline]
    #[doc(hidden)] pub fn eq_modulo_layout(&self, other: &Self) -> bool {
        self.eq_shared(other)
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
#[doc(hidden)] pub enum ScaleMotion {
    #[default]
    Still,
    /// Bound to a live scale that is actively changing: rasterize at $2^{1/4}$ octave buckets.
    Live,
    Moving,
}

impl ScaleMotion {
    /// The scale text under `sc` rasterizes at. It draws at `sc`, filtered, when they differ.
    #[doc(hidden)] pub fn raster(self, sc: f32, rest: f32) -> f32 {
        match self {
            ScaleMotion::Still => {
                if sc.is_finite() && sc > 0.0 { sc.clamp(1.0 / 16.0, 8.0) } else { 1.0 }
            }
            ScaleMotion::Live => {
                if sc.is_finite() && sc > 0.0 {
                    2.0f32.powf((sc.clamp(1.0 / 16.0, 4.0).log2() * 4.0).round() * 0.25)
                        .clamp(1.0 / 16.0, 4.0)
                } else {
                    1.0
                }
            }
            ScaleMotion::Moving => {
                if rest.is_finite() && rest > 0.0 { rest.clamp(1.0 / 16.0, 8.0) } else { 1.0 }
            }
        }
    }
}

/// Adds `delta` to `dst` while accumulating the exact `f32` rounding residual in `err`.
#[inline]
#[doc(hidden)] pub fn add_f32_err(dst: &mut f32, err: &mut f64, delta: f32) {
    let old = *dst;
    let next = old + delta;
    *dst = next;
    *err += (f64::from(old) + f64::from(delta)) - f64::from(next);
}

/// Adds wide `f64` `delta` into the compensated `(*dst, *err)` pair in `f64` first, so
/// opposite-sign large scroll origin and virtual `before_f64` values cancel before casting to `f32`.
#[inline]
#[doc(hidden)] pub fn add_f64_err(dst: &mut f32, err: &mut f64, delta: f64) {
    let sum = (f64::from(*dst) + *err) + delta;
    let next = sum as f32;
    *dst = next;
    *err = sum - f64::from(next);
}

/// Rounds `v` device pixels to the 1/64 px grid in `f64` while inside the exact `f32` range.
#[inline]
#[doc(hidden)] pub fn quantize_px_f64(v: f64) -> f32 {
    if v.abs() < 131_072.0 { ((v * 64.0).round() / 64.0) as f32 + 0.0 } else { v as f32 }
}

/// Quantizes `(rigid_y + err) * scale + snap_phase + snap_phase_err` onto the 1/64 px grid,
/// keeping the exact legacy `f32` expression when all phase and error terms are zero so
/// `PaintKeep` scroll-shift agrees bit-for-bit.
#[inline]
#[doc(hidden)] pub fn quantize_rigid_y(
    rigid_y: f32,
    err: f64,
    snap_phase: f32,
    snap_phase_err: f64,
    scale: f32,
) -> f32 {
    if err == 0.0 && snap_phase == 0.0 && snap_phase_err == 0.0 {
        state::pixel_snap::quantize_px(rigid_y * scale)
    } else {
        quantize_px_f64(
            (f64::from(rigid_y) + err) * f64::from(scale)
                + f64::from(snap_phase)
                + snap_phase_err,
        )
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
#[doc(hidden)] pub fn resolve_inh_clips(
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
#[doc(hidden)] pub fn store_inh_clips_inline(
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
#[doc(hidden)] pub fn store_inh_clips_into(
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
#[doc(hidden)] pub fn resolve_inh_mod<'a>(h: &Inh, mods: &'a [InhMod]) -> &'a InhMod {
    match h.mod_id.checked_sub(1).and_then(|k| mods.get(k as usize)) {
        Some(m) => m,
        None => &InhMod::DEFAULT,
    }
}

#[inline]
#[doc(hidden)] pub fn store_inh_mod_in(mods: &mut Vec<InhMod>, parent_mod_id: u32, m: InhMod) -> u32 {
    if m.eq_bits(&InhMod::DEFAULT) { return 0; }
    if parent_mod_id != 0 && mods.get(parent_mod_id as usize - 1).is_some_and(|p| p.eq_bits(&m)) {
        return parent_mod_id;
    }
    let start = mods.len().saturating_sub(8);
    if let Some(off) = mods[start..].iter().rposition(|e| e.eq_bits(&m)) {
        return (start + off) as u32 + 1;
    }
    if mods.is_empty() {
        state::reserve_twin_headroom(mods, 1, 32);
    }
    mods.push(m);
    mods.len() as u32
}

/// Interns `cold` into `inh_cold` (1-based), returning `0` for `InhCold::DEFAULT` when
/// `check_default` is true and reusing `parent_cold` or a matching slot in the 8-entry tail
/// window. Takes `&InhCold` so the struct is copied only when pushing a new slot.
#[inline(always)]
#[doc(hidden)] pub fn store_inh_cold_in(
    inh_cold: &mut Vec<InhCold>,
    parent_cold: u32,
    cold: &InhCold,
    check_default: bool,
) -> u32 {
    if check_default {
        if cold.may_eq(&InhCold::DEFAULT) && *cold == InhCold::DEFAULT {
            return 0;
        }
    } else {
        debug_assert!(*cold != InhCold::DEFAULT, "caller guaranteed non-default InhCold");
    }
    if parent_cold != 0
        && inh_cold.get(parent_cold as usize - 1).is_some_and(|p| cold.may_eq(p) && p == cold)
    {
        return parent_cold;
    }
    let start = inh_cold.len().saturating_sub(8);
    for (off, entry) in inh_cold[start..].iter().enumerate().rev() {
        let id = (start + off) as u32 + 1;
        if id != parent_cold && cold.may_eq(entry) && entry == cold {
            return id;
        }
    }
    inh_cold.push(*cold);
    inh_cold.len() as u32
}

#[path = "inh/keys.rs"]
mod keys;

#[cfg(debug_assertions)]
#[doc(hidden)] pub use keys::inh_key;
#[doc(hidden)] pub use keys::{
    inh_base_key, inh_key_from_base, inh_keys, mix_eff_opacity, mix_growth_bottom,
    mix_rigid_glide, mix_round_mask, mix_scale_anchors, rigid_glide_mask,
};
#[doc(hidden)] pub use super::state::StickyFrameTable;

#[cfg(test)]
mod tests {
    use super::*;

    fn snap_parent(x: f32, y: f32) -> state::pixel_snap::Parent {
        let rest = state::pixel_snap::Rest { exact: [x, y, x + 10.0, y + 10.0], at: [0.0; 4] };
        state::pixel_snap::Parent { rest, now: rest, left: [0.0; 4] }
    }

    #[test]
    fn may_eq_matches_partial_eq_semantics_including_signed_zero_and_nan() {
        let base = InhCold {
            group_rect: [0.0, 0.0, 100.0, 20.0],
            snap_parent: Some(snap_parent(0.0, 0.0)),
            ..InhCold::DEFAULT
        };
        let neg_zero = InhCold {
            group_rect: [-0.0, -0.0, 100.0, 20.0],
            snap_parent: Some(snap_parent(-0.0, -0.0)),
            ..InhCold::DEFAULT
        };
        assert!(base == neg_zero && base.may_eq(&neg_zero));

        for other in [
            InhCold { group_rect: [0.0, 1.0, 100.0, 20.0], ..base },
            InhCold { group_rect: [1.0, 0.0, 100.0, 20.0], ..base },
            InhCold { in_scroll: true, ..base },
            InhCold { group_hidden: true, ..base },
            InhCold { snap_parent: None, ..base },
            InhCold { snap_parent: Some(snap_parent(0.0, 1.0)), ..base },
            InhCold { snap_parent: Some(snap_parent(1.0, 0.0)), ..base },
        ] {
            assert!(!base.may_eq(&other) && base != other);
        }

        for other in [
            InhCold { group_rect: [0.0, 0.0, 101.0, 20.0], ..base },
            InhCold { blur: 2.0, ..base },
            InhCold { blur: f32::NAN, ..base },
        ] {
            assert!(base.may_eq(&other) && base != other);
        }

        let nan_gr = InhCold { group_rect: [0.0, f32::NAN, 100.0, 20.0], ..base };
        let nan_gr_copy = nan_gr;
        let nan_sp = InhCold { snap_parent: Some(snap_parent(f32::NAN, 0.0)), ..base };
        let nan_sp_copy = nan_sp;
        assert!(!nan_gr.may_eq(&nan_gr_copy) && nan_gr != nan_gr_copy);
        assert!(!nan_sp.may_eq(&nan_sp_copy) && nan_sp != nan_sp_copy);
    }

    #[test]
    fn store_inh_cold_in_dedups_default_parent_and_tail_window() {
        let mut table = Vec::new();
        assert_eq!(store_inh_cold_in(&mut table, 0, &InhCold::DEFAULT, true), 0);
        let neg_default = InhCold { blur: -0.0, ..InhCold::DEFAULT };
        assert_eq!(store_inh_cold_in(&mut table, 0, &neg_default, true), 0);
        assert!(table.is_empty());

        let first = InhCold { group_rect: [0.0, 10.0, 100.0, 20.0], ..InhCold::DEFAULT };
        assert_eq!(store_inh_cold_in(&mut table, 0, &first, true), 1);
        assert_eq!(store_inh_cold_in(&mut table, 1, &first, false), 1);
        assert_eq!(store_inh_cold_in(&mut table, 0, &first, false), 1);

        for row in 1u32..=8 {
            let entry = InhCold {
                group_rect: [0.0, row as f32 * 20.0, 100.0, 20.0],
                ..InhCold::DEFAULT
            };
            assert_eq!(store_inh_cold_in(&mut table, 0, &entry, false), row + 1);
        }
        assert_eq!(store_inh_cold_in(&mut table, 1, &first, false), 1);
        let last = InhCold { group_rect: [0.0, 160.0, 100.0, 20.0], ..InhCold::DEFAULT };
        assert_eq!(store_inh_cold_in(&mut table, 8, &last, false), 9);
        assert_eq!(store_inh_cold_in(&mut table, 99, &last, false), 9);
        assert_eq!(store_inh_cold_in(&mut table, 0, &first, false), 10);
        assert_eq!(table.len(), 10);
    }

    #[test]
    fn scale_motion_raster_clamps_live_and_moving_and_guards_invalid_inputs() {
        for sc in [0.06, 0.058, 0.057, 0.01, 1e-6, f32::MIN_POSITIVE] {
            assert_eq!(ScaleMotion::Live.raster(sc, 1.0), 1.0 / 16.0, "live low sc={sc}");
        }
        for sc in [4.0, 4.3, 4.4, 8.0, 100.0, f32::MAX] {
            assert_eq!(ScaleMotion::Live.raster(sc, 1.0), 4.0, "live high sc={sc}");
        }
        assert_eq!(ScaleMotion::Live.raster(0.057, 6.0), 1.0 / 16.0);
        assert_eq!(ScaleMotion::Live.raster(0.5, 1.0), 0.5);
        assert_eq!(ScaleMotion::Live.raster(1.0, 1.0), 1.0);
        assert_eq!(ScaleMotion::Live.raster(2.0, 1.0), 2.0);

        for (rest, expected) in [
            (f32::MIN_POSITIVE, 1.0 / 16.0),
            (0.01, 1.0 / 16.0),
            (0.05, 1.0 / 16.0),
            (1.0 / 16.0, 1.0 / 16.0),
            (0.75, 0.75),
            (1.0, 1.0),
            (4.0, 4.0),
            (6.0, 6.0),
            (8.0, 8.0),
            (12.0, 8.0),
            (f32::MAX, 8.0),
        ] {
            assert_eq!(ScaleMotion::Moving.raster(f32::NAN, rest), expected, "moving rest={rest}");
            assert_eq!(ScaleMotion::Still.raster(rest, f32::NAN), expected, "still sc={rest}");
        }

        for bad in [0.0, -0.0, -0.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(ScaleMotion::Still.raster(bad, 2.0), 1.0, "still bad={bad}");
            assert_eq!(ScaleMotion::Live.raster(bad, 2.0), 1.0, "live bad={bad}");
            assert_eq!(ScaleMotion::Moving.raster(2.0, bad), 1.0, "moving bad={bad}");
        }
    }
}
