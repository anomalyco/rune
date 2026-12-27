//! Motion builders: springs, offsets, raises, leads, layout animation and transitions.

use super::*;
use crate::el::layout::el_cold_setters;

/// How the destination's laid-out children fit inside a moving matched frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FlightFit {
    Cover,
    CropLeading,
    CropCentered,
}

/// Authored motion traits for [`El::motion_intent`], inherited by descendants. Motion checks
/// (`rune::motion_gate` and `--trace`) read these marks so deliberate overshoots, kicks, shakes
/// and discrete typing cuts pass without broad allowlist rules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MotionIntent(u16);

impl MotionIntent {
    pub const NONE: Self = Self(0);
    /// Deliberately passes its rest value and settles back (a bouncy spring or elastic curve).
    pub const OVERSHOOT: Self = Self(1 << 0);
    /// Deliberate wind-up, anticipation or out-and-back bump (`reversal`).
    pub const RECOIL: Self = Self(1 << 1);
    /// Deliberate shake or oscillation (`jiggle`, `reversal`).
    pub const JIGGLE: Self = Self(1 << 2);
    /// Deliberate sudden launch velocity or multi-rate lead (`jerk`).
    pub const IMPULSE: Self = Self(1 << 3);
    /// Deliberate discrete step without transition (`jump`, `appear-then-jump`, `snap`).
    pub const STEP: Self = Self(1 << 4);
    /// Deliberate instant mount, unmount or swap (`pop-in`, `pop-out`, `cut-exit`, `fade-snap`, `text-swap`, `snap`).
    pub const CUT: Self = Self(1 << 5);
    /// Deliberate brief flash or dip-and-recover (`flicker`, `flash`).
    pub const PULSE: Self = Self(1 << 6);
    /// Deliberate layered composition of one visual (`ink-overlap`): mark the container holding
    /// layers of one visual (such as a sharp glyph layer over blurred glow or motion-trail copies)
    /// so leaves sharing that marked ancestor do not report `ink-overlap` against each other,
    /// while still checking against elements outside it.
    pub const COMPOSITE: Self = Self(1 << 7);

    /// A bouncy or elastic element (`OVERSHOOT | RECOIL | JIGGLE`).
    pub const BOUNCE: Self = Self(Self::OVERSHOOT.0 | Self::RECOIL.0 | Self::JIGGLE.0);
    /// A ballistic launch or impact (`BOUNCE | IMPULSE`).
    pub const KICK: Self = Self(Self::BOUNCE.0 | Self::IMPULSE.0);
    /// Discrete typing: keycaps, typed runs, carets and placeholders (`STEP | CUT`).
    pub const TYPING: Self = Self(Self::STEP.0 | Self::CUT.0);

    #[inline]
    pub const fn bits(self) -> u16 {
        self.0
    }

    #[inline]
    pub const fn from_bits(bits: u16) -> Self {
        Self(bits)
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl std::ops::BitOr for MotionIntent {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for MotionIntent {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Maximum motion-blur smear vector length in device pixels (`MAX_MOTION_BLUR_RADIUS`).
pub use rune_paint::MAX_MOTION_BLUR_RADIUS;

/// Default maximum motion-blur smear reach in logical points (`64.0`).
const DEFAULT_MOTION_BLUR_MAX_RADIUS: f32 = 64.0;

/// Default frame interval used by [`MotionBlur::velocity`] and [`MotionBlur::auto`] (60 Hz).
const DEFAULT_MOTION_BLUR_FRAME_DT: f32 = 1.0 / 60.0;

#[inline]
fn clean_motion_f32(v: f32) -> f32 {
    if v.is_finite() && v != 0.0 { v } else { 0.0 }
}

#[inline]
fn clean_motion_nonneg(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

/// Shutter motion-blur settings for an element and its subtree ([`El::motion_blur`],
/// [`El::live_motion_blur`], [`El::live_motion_blur_affine`]).
///
/// Describes how an element moves while the camera shutter is open so its isolated layer smears
/// along its screen-space affine velocity field `v(p) = linear · (p - pivot) + offset`.
/// Disabled cleanly under Reduce Motion (`Cx::reduced_motion` / system Reduce Motion) and skips
/// offscreen isolation completely whenever the resolved smear is below a quarter pixel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionBlur {
    velocity: [f32; 2],
    angular_velocity: f32,
    scale_rate: f32,
    frame_dt: f32,
    shutter_angle: f32,
    max_radius: f32,
    smooth_shutter: bool,
    auto_tracks: bool,
}

impl Default for MotionBlur {
    #[inline]
    fn default() -> Self {
        Self::NONE
    }
}

macro_rules! motion_blur_methods {
    (
        with { $( $(#[$wm:meta])* $wf:ident ($($a:ident : $T:ty),*) => $field:ident = $val:expr; )* }
        get { $( $(#[$gm:meta])* $gf:ident : $G:ty => $gfield:ident; )* }
    ) => {
        $(
            $(#[$wm])*
            #[inline]
            pub fn $wf(mut self, $($a: $T),*) -> Self {
                self.$field = $val;
                self
            }
        )*
        $(
            $(#[$gm])*
            #[inline]
            pub const fn $gf(&self) -> $G {
                self.$gfield
            }
        )*
    };
}

impl MotionBlur {
    /// Disabled / stationary motion blur (no-op, allocates no cold element storage or GPU layer).
    pub const NONE: Self = Self {
        velocity: [0.0, 0.0],
        angular_velocity: 0.0,
        scale_rate: 0.0,
        frame_dt: 1.0,
        shutter_angle: 360.0,
        max_radius: DEFAULT_MOTION_BLUR_MAX_RADIUS,
        smooth_shutter: false,
        auto_tracks: false,
    };

    /// Direct directional smear of `(dx, dy)` logical points over the open shutter interval
    /// (`frame_dt = 1.0`, `shutter_angle = 360.0`). Non-finite inputs normalize to `0.0`.
    #[inline]
    pub fn shutter(dx: f32, dy: f32) -> Self {
        Self {
            velocity: [clean_motion_f32(dx), clean_motion_f32(dy)],
            ..Self::NONE
        }
    }

    /// Directional velocity `(vx, vy)` in logical points per second, evaluated over a 180° shutter
    /// at 60 Hz by default (`exposure = frame_dt * (shutter_angle / 360.0)`). Chain
    /// [`Self::with_frame_dt`] and [`Self::with_shutter_angle`] to match a host clock (such as
    /// `1.0 / 25.0` for 25p broadcast video).
    #[inline]
    pub fn velocity(vx: f32, vy: f32) -> Self {
        Self {
            velocity: [clean_motion_f32(vx), clean_motion_f32(vy)],
            frame_dt: DEFAULT_MOTION_BLUR_FRAME_DT,
            shutter_angle: 180.0,
            ..Self::NONE
        }
    }

    /// Full per-shutter affine motion about [`El::origin`](crate::El::origin): translation
    /// `(dx, dy)` in logical points, clockwise rotation delta `d_angle` in radians, and
    /// fractional scale change `d_scale` (`Δs / s`).
    #[inline]
    pub fn affine(dx: f32, dy: f32, d_angle: f32, d_scale: f32) -> Self {
        Self {
            velocity: [clean_motion_f32(dx), clean_motion_f32(dy)],
            angular_velocity: clean_motion_f32(d_angle),
            scale_rate: clean_motion_f32(d_scale),
            ..Self::NONE
        }
    }

    /// Automatic shutter motion blur driven by this element's own analytic motion tracks
    /// (layout frame, `offset`, `rotate`, and `scale` velocities), with a 180° shutter at 60 Hz
    /// by default. Skips isolation automatically whenever the tracks are at rest.
    #[inline]
    pub fn auto() -> Self {
        Self {
            frame_dt: DEFAULT_MOTION_BLUR_FRAME_DT,
            shutter_angle: 180.0,
            auto_tracks: true,
            ..Self::NONE
        }
    }

    motion_blur_methods! {
        with {
            /// Sets linear velocity or per-shutter displacement `(vx, vy)` in logical points.
            with_velocity(vx: f32, vy: f32) => velocity = [clean_motion_f32(vx), clean_motion_f32(vy)];
            /// Sets clockwise angular velocity (rad/s) or per-shutter rotation delta (rad) about
            /// [`El::origin`](crate::El::origin).
            with_angular_velocity(radians: f32) => angular_velocity = clean_motion_f32(radians);
            /// Sets fractional scale rate (`1/s`) or per-shutter fractional scale change (`Δs / s`)
            /// about [`El::origin`](crate::El::origin).
            with_scale_rate(rate: f32) => scale_rate = clean_motion_f32(rate);
            /// Sets the frame interval in seconds used to convert per-second velocities into per-shutter
            /// displacements. Non-finite or negative values clamp to `0.0`.
            with_frame_dt(dt_secs: f32) => frame_dt = clean_motion_nonneg(dt_secs);
            /// Sets the camera shutter opening in degrees, clamped to `0.0..=360.0` (`180.0` = classic
            /// half-frame shutter; `0.0` disables blur). Non-finite values clamp to `0.0`.
            with_shutter_angle(degrees: f32) => shutter_angle = if degrees.is_finite() {
                clean_motion_f32(degrees.clamp(0.0, 360.0))
            } else {
                0.0
            };
            /// Sets the maximum smear length in logical points (also capped internally at
            /// [`MAX_MOTION_BLUR_RADIUS`] device pixels). Non-finite or negative values clamp to `0.0`.
            with_max_radius(pt: f32) => max_radius = clean_motion_nonneg(pt).min(MAX_MOTION_BLUR_RADIUS);
            /// Uses a raised-cosine shutter window (`true`) for softer trail ends instead of the default
            /// physical box shutter (`false`).
            with_smooth_shutter(smooth: bool) => smooth_shutter = smooth;
            /// Enables or disables sampling this element's own analytic motion tracks (frame, offset,
            /// rotation, scale) into the shutter velocity field.
            with_auto_tracks(auto: bool) => auto_tracks = auto;
        }
        get {
            /// Configured shutter opening in degrees (`0.0..=360.0`).
            shutter_angle: f32 => shutter_angle;
            /// Configured frame interval in seconds.
            frame_dt: f32 => frame_dt;
            /// Configured maximum smear reach in logical points.
            max_radius: f32 => max_radius;
            /// Whether the raised-cosine shutter window is enabled.
            smooth_shutter: bool => smooth_shutter;
            /// Whether automatic sampling of this element's analytic motion tracks is enabled.
            tracks_auto: bool => auto_tracks;
        }
    }

    /// Shutter exposure duration `frame_dt * (shutter_angle / 360.0)` (`0.0` when closed).
    #[inline]
    pub fn exposure(&self) -> f32 {
        clean_motion_nonneg(self.frame_dt * (self.shutter_angle / 360.0))
    }

    /// Resolved translational displacement `[dx, dy]` in logical points over the open shutter.
    #[inline]
    pub fn displacement(&self) -> [f32; 2] {
        let e = self.exposure();
        [
            clean_motion_f32(self.velocity[0] * e),
            clean_motion_f32(self.velocity[1] * e),
        ]
    }

    /// Resolved clockwise rotation delta in radians over the open shutter.
    #[inline]
    pub fn angular_displacement(&self) -> f32 {
        clean_motion_f32(self.angular_velocity * self.exposure())
    }

    /// Resolved fractional scale change (`Δs / s`) over the open shutter.
    #[inline]
    pub fn scale_displacement(&self) -> f32 {
        clean_motion_f32(self.scale_rate * self.exposure())
    }

    /// True when this configuration produces zero smear on its own (closed shutter, zero max
    /// radius, or zero explicit velocity with `auto_tracks == false`).
    #[inline]
    pub fn is_stationary(&self) -> bool {
        self.exposure() == 0.0
            || self.max_radius == 0.0
            || (!self.auto_tracks
                && self.velocity == [0.0, 0.0]
                && self.angular_velocity == 0.0
                && self.scale_rate == 0.0)
    }
}

impl El {
    /// Spring this element's full frame inside a growth row. Wrapped text follows
    /// the presented width while its enclosing clip changes height.
    #[doc(hidden)]
    pub fn reflow_motion(mut self, anim: impl Into<Anim>) -> Self {
        self.vis.cold_mut().reflow_motion = true;
        self.animate_layout().frame_motion(anim)
    }

    /// When these axis pairs change, use them for the next reflow of the frame
    /// and offset respectively. Ordinary updates keep the fitted spring.
    #[doc(hidden)]
    pub fn reflow_turn(mut self, frame: [Spring; 2], offset: [Spring; 2]) -> Self {
        self.vis.cold_mut().reflow_turn = Some(Box::new([frame, offset]));
        self
    }

    fn set_motion(&mut self, s: Spring, authored_instant: bool) {
        self.cold_mut().motion = Some(s);
        if authored_instant || self.vis.instant_motion {
            self.vis.cold_mut().instant_motion = authored_instant;
        }
    }

    el_cold_setters! {
        /// Marks deliberate motion traits (`OVERSHOOT`, `KICK`, `JIGGLE`, `STEP`, `CUT`, `PULSE`,
        /// `COMPOSITE`) on this element and its subtree so motion checks treat them as authored rather
        /// than bugs.
        [el(e)] motion_intent(intent: MotionIntent) => if intent != MotionIntent::NONE {
            e.vis.cold_mut().motion_intent |= intent;
        };
        /// The spring for this subtree's layout and colour changes (inherited).
        /// Presence uses the transition's own enter/exit springs.
        ///
        /// [`Spring::NONE`] written here lands this element's changes at once, and motion checks
        /// (`rune::motion_gate`) take that as the design for the properties it governs on this
        /// element: its fill, border, shadow, gradient and outline colours, corners, shadow and
        /// blur. Not for its children, which inherit the spring but not the mark. A spring from a
        /// theme or token goes through [`token_motion`](Self::token_motion) instead.
        [el(e)] motion(s: Spring) => e.set_motion(s, s == Spring::NONE);
        /// [`motion`](Self::motion) with a spring a theme or token chose rather than this element:
        /// a [`Spring::NONE`] here still lands at once, but motion checks still report what snaps.
        [el(e)] token_motion(s: Spring) => e.set_motion(s, false);
        /// Shift this element and its subtree by `(x, y)` points without moving it in layout:
        /// siblings keep their places, and hit tests follow the shift. A change springs on the
        /// element's layout spring (or [`Self::offset_motion`]); under Reduce Motion, and in an
        /// instant transaction, it lands at once. A reordered row slides aside this way while a
        /// dragged one passes it. When a commit both changes the offset and moves the element in a
        /// growth or virtual list (whose rows lay out at once), the offset starts from where the
        /// element was drawn, so a dropped row that clears its offset slides into its new place.
        /// Not for an element with a `live_offset` or a sliding loop, which own the same shift.
        [vis_cold_default(offset, [0.0; 2])] offset(x: f32, y: f32) =>
            [if x.is_finite() { x } else { 0.0 }, if y.is_finite() { y } else { 0.0 }];
        /// The curve [`Self::offset`] changes on.
        [vis_cold(offset_motion)] offset_motion(anim: impl Into<Anim>) => Some(Box::new(anim.into()));
        /// Paint this element and its subtree above everything else in the window, and give it
        /// pointer input first, as if it came last in the tree. Its layout, focus order and
        /// accessibility order stay where it is, and its ancestors' clips, offsets and opacity
        /// still apply, though an ancestor that composites its children as a group (a partial
        /// opacity, a blur) no longer groups it. Raised elements stack in tree order. A floating
        /// sidebar sliding over the content beside it, or a dragged row over its neighbours.
        [vis_flag(RAISE)] raise();
        /// Where this element paints among its siblings, as CSS `z-index` orders positioned
        /// siblings: a higher order paints over siblings with a lower one, wherever they come in
        /// the tree, and takes the pointer first where they overlap; equal orders paint in tree
        /// order. 0 by default. Its focus order and accessibility order stay where it is in the
        /// tree, and unlike [`Self::raise`] it stays inside its parent's layers. A floating button
        /// placed before the page in the tree, for its Tab order, still paints over the page.
        [vis_cold_default(paint_order, 0)] paint_order(order: i16) => order;
        /// Override the curve this element's own layout frame changes on, accepting any [`Anim`]
        /// (a spring, a timed [`Curve::tween`](crate::Curve::tween), or [`Anim::INSTANT`]).
        ///
        /// Not inherited: descendants keep the commit's [`Tx::motion`](crate::Tx::motion) /
        /// [`Tx::motion_curve`](crate::Tx::motion_curve) or their own [`motion`](Self::motion).
        /// Overrides commit motion and skips [`lead`](Self::lead) / [`width_leads`](Self::width_leads)
        /// on this element. Explicit instant/settle commits, [`instant_changes`](Self::instant_changes),
        /// window resize steps and Reduce Motion still land immediately.
        ///
        /// ```
        /// use rune::{Anim, Curve, Easing, el};
        ///
        /// let eased = el().key("bar").w(120.0).frame_motion(Curve::tween(0.24, Easing::EASE_OUT));
        /// let snapped = el().key("label").frame_motion(Anim::INSTANT);
        /// # let _ = (eased, snapped);
        /// ```
        [el(e)] frame_motion(anim: impl Into<Anim>) => { e.cold.set_frame_motion(anim.into()); };
        /// Override the curve this element's own opacity changes on, with an optional delay
        /// ([`AnimExt::delay`](crate::AnimExt::delay)). The first paint, unprompted commits, and
        /// explicit instant/settle transactions still land immediately; pair with
        /// [`opacity_in_unprompted`](Self::opacity_in_unprompted) to let this element fade on an
        /// unprompted commit (such as a background worker result). A new element's entrance runs on
        /// its [`transition`](Self::transition) and multiplies this opacity; hold all of it with
        /// [`enter_delay`](Self::enter_delay).
        [el(e)] opacity_motion(anim: impl Into<Anim>) => { rune_core::render_used::mark_layer_isolation(); e.cold.set_opacity_motion(anim.into()); };
        /// Allow this element's own [`opacity_motion`](Self::opacity_motion) to animate during an
        /// unprompted commit (for example a `poll` applying a background worker's result) without
        /// calling `Tx::animated()` on the whole commit, so sibling layout shifts and newly mounted
        /// or unmounted elements in the same commit still land immediately.
        ///
        /// First frames, explicit [`Tx::instant`](crate::Tx::instant) and
        /// [`Tx::settle`](crate::Tx::settle) commits, concealing commits, ancestor
        /// [`instant_changes`](Self::instant_changes), hidden transitions, and off-screen elements
        /// still land immediately.
        [cold(opacity_in_unprompted)] opacity_in_unprompted() => {
            rune_core::render_used::mark_layer_isolation();
            true
        };
        /// When this element travels, its leading edge moves on `lead` and its trailing edge on `trail`
        /// (width leads).
        [cold(lead)] lead(lead: Spring, trail: Spring) => Some((lead, trail));
        /// The X axis springs faster (`0.78×` duration) when this element resizes or travels.
        [cold(width_leads)] width_leads() => true;
        /// Spring this subtree's horizontal layout (x and width) inside a growth-stack row, and
        /// fade in children it gains while the row is in place. A row's contents otherwise snap
        /// while the row's height carries the motion, so a label that changes width in place jumps
        /// its neighbours. Vertical place stays with the row's growth.
        [el(e)] animate_layout() => {
            rune_core::render_used::mark_layer_isolation();
            e.flags.set(ElFlags::ANIMATE_LAYOUT, true);
        };
        /// Land every change inside this element at once, as a [`Tx::instant`] commit would, even
        /// in a commit that animates the rest of the window: its own and its subtree's layout,
        /// opacity and transforms, the elements it gains or loses, and growth rows. Its own entrance
        /// and exit keep their transition, and colours (a hover highlight) keep their springs. A
        /// popup of search results under a field whose edits animate the layout around it.
        [el_flag(INSTANT_CHANGES)] instant_changes();
        /// Stop an ancestor's [`Self::instant_changes`] at this element: it and what it holds enter,
        /// exit and change on their own motion again. A favicon that fades in as it loads, inside a
        /// panel whose contents land at once.
        [cold(animated_changes)] animated_changes() => {
            rune_core::render_used::mark_layer_isolation();
            true
        };
        /// Mount what this element and its subtree gain whole, as on a first frame, in any commit:
        /// no entrance effect, whatever their transitions. Exits keep their transition (a closing
        /// popover still fades), and layout, matched flights and colours keep their motion, unlike
        /// [`Self::instant_changes`]. An app whose rule is that nothing fades in sets it once on its
        /// root and on each overlay.
        [cold(instant_entrances)] instant_entrances() => true;
        /// Mount this element and its entire subtree whole on the commit that mounts (or revives
        /// from an exit) this element, while keeping later entrances inside the subtree animated.
        ///
        /// On that mounting commit, this element, its descendants, and any relocated
        /// [`El::portal`]s owned by this subtree land immediately — suppressing default fades,
        /// explicit child [`Transition`](Self::transition)s, [`Self::enter_delay`], and initial
        /// [`Self::reveal`] / [`Self::reveal_graphemes`] streaming — while exits, layout springs,
        /// matched flights, and colour transitions keep their normal motion. Once mounted,
        /// elements added inside it on later commits (and portals opened later) play their own
        /// entrances as usual, unlike [`Self::instant_entrances`]. Ideal for route, tab, or view
        /// roots whose initial page should appear whole without silencing in-page entrances later.
        [cold(mount_whole)] mount_whole() => true;
        /// How this element enters and exits when mounted or removed after the first frame
        /// (default: [`Transition::opacity()`] — `SETTLE`: a 0.3 s enter and 0.24 s exit fade, or the view's [`Cx::default_transition`](crate::Cx::default_transition)). Because
        /// every element has this default fade, removing an element in an animated commit
        /// (`AppSpec::on_key`, `El::on_key`, `on_submit`, `on_press`) fades it out over 0.24 s,
        /// whereas commits that set [`Tx::instant`] or [`Tx::settle`] (such as typing in a
        /// focused input or clicking into a text field) unmount removed elements in the same
        /// frame. Call `tx.instant()` or `tx.settle()` in the handler when a key or button
        /// action should unmount elements at once. Rows inserted into a growth stack only grow
        /// open unless they set one, so `.transition(Transition::offset(0.0, 8.0).combined(Transition::opacity()))`
        /// on a row also slides and fades it in. Rows a virtual list remounts on scroll never replay it.
        /// [`enter_delay`](Self::enter_delay) holds the whole entrance, as a staggered list does.
        /// Plain default fades ride an entering ancestor so nested fades do not multiply; an element
        /// with its own entrance (scale, offset, blur, reveal, draw, or [`enter_delay`](Self::enter_delay))
        /// plays it even when its parent mounts in the same commit, merging its fade into an entering
        /// ancestor that is already fading.
        ///
        /// Motion has a cause, in every window an app opens: an entrance or exit plays only in a commit an input in this window
        /// caused (a click, a key, a drag, a hover, a scroll). A commit nothing in the window's input
        /// asked for (a poll, a wake, data a server brought, a launch's frames after the first)
        /// applies as an instant one does: it mounts and unmounts at once, its layout lands (a
        /// container that grows to fit what arrived doesn't ease), rows new to a growth stack land at
        /// their height, and text it mounts shows whole. Motion already running keeps running, and
        /// streaming growth and loops keep moving. A handler that means the motion anyway calls
        /// [`Tx::animated`](crate::Tx::animated).
        [el(e)] transition(t: Transition) => { if t.insertion.blur > 0.0 || t.removal.blur > 0.0 || t.insertion.scale != 1.0 || t.removal.scale != 1.0 { rune_core::render_used::mark_layer_effects(); } else if t != Transition::none() { rune_core::render_used::mark_layer_isolation(); } e.cold.set_transition(t); };
        /// Override the enter and exit curves for this element's presence [`transition`](Self::transition),
        /// accepting any [`Anim`] (including timed [`Curve::tween`](crate::Curve::tween) curves and
        /// [`Anim::INSTANT`]) in place of `Transition::springs`.
        ///
        /// Instant/settle commits still mount and unmount at once, and Reduce Motion applies to
        /// presence tracks as usual (timed curves reduce to a short crossfade; [`Anim::INSTANT`]
        /// stays instant).
        ///
        /// ```
        /// use rune::{Curve, Easing, Transition, el};
        ///
        /// let menu = el()
        ///     .key("menu")
        ///     .transition(Transition::opacity())
        ///     .transition_motion(
        ///         Curve::tween(0.16, Easing::EASE_OUT),
        ///         Curve::tween(0.11, Easing::EASE_IN),
        ///     );
        /// # let _ = menu;
        /// ```
        [cold(transition_motion)] transition_motion(enter: impl Into<Anim>, exit: impl Into<Anim>) => {
            rune_core::render_used::mark_layer_isolation();
            Some(Box::new((enter.into(), exit.into())))
        };
        /// Override the enter and exit curves for the non-spatial effects lanes of this element's
        /// presence [`transition`](Self::transition) — `opacity` (including
        /// [`Effect::opacity_window`](rune_motion::Effect::opacity_window) /
        /// [`Transition::fade_last`](crate::Transition::fade_last)) and `blur` — accepting any
        /// [`Anim`] (typically a short non-overshooting timed [`Curve::tween`](crate::Curve::tween)
        /// or [`Anim::INSTANT`]).
        ///
        /// Spatial transition lanes (`scale`, `offset`, `offset_fraction`, `reveal`, and `draw`)
        /// stay on `Transition::springs` or [`transition_motion`](Self::transition_motion), so a
        /// dialog or popover can overshoot spatially while fading and deblurring on a crisp effects
        /// curve without nesting two elements. Unlike [`opacity_motion`](Self::opacity_motion), which
        /// animates [`opacity`](Self::opacity) changes on a mounted element, this governs mount and
        /// unmount transitions.
        ///
        /// Entrances remain in `Phase::Entering` until both spatial and effects tracks settle; exits
        /// retire once opacity drops below `1 / 255` (sampled from the effects track) or once both
        /// tracks settle. Instant/settle commits still mount and unmount at once, and Reduce Motion
        /// applies to the effects track as usual.
        ///
        /// ```
        /// use rune::{Curve, Easing, Transition, el};
        ///
        /// let dialog = el()
        ///     .key("dialog")
        ///     .transition(Transition::scale(0.9))
        ///     .transition_opacity_motion(
        ///         Curve::tween(0.14, Easing::EASE_OUT),
        ///         Curve::tween(0.10, Easing::EASE_IN),
        ///     );
        /// # drop(dialog);
        /// ```
        [cold(transition_opacity_motion)] transition_opacity_motion(enter: impl Into<Anim>, exit: impl Into<Anim>) => {
            rune_core::render_used::mark_layer_isolation();
            Some(Box::new((enter.into(), exit.into())))
        };
        /// Play this element's entrance [`transition`](Self::transition) even in a
        /// [`Tx::instant`](crate::Tx::instant) commit, while its layout still snaps immediately and
        /// removals in an instant commit still unmount at once.
        ///
        /// First frames, [`Tx::settle`](crate::Tx::settle), concealing commits, unprompted commits,
        /// ancestor [`instant_changes`](Self::instant_changes), virtual-list remounts and off-screen
        /// mounts still land immediately; Reduce Motion applies to the entrance transition as usual.
        ///
        /// ```
        /// use rune::{Transition, el};
        ///
        /// let dialog = el()
        ///     .key("dialog")
        ///     .transition(Transition::scale(0.95).combined(Transition::opacity()))
        ///     .enter_in_instant();
        /// # let _ = dialog;
        /// ```
        [cold(enter_in_instant)] enter_in_instant() => {
            rune_core::render_used::mark_layer_isolation();
            true
        };
        /// Shared-element motion (SwiftUI `matchedGeometryEffect`, Motion `layoutId`). When an
        /// element with `id` leaves the tree in the same commit that another with `id` mounts
        /// somewhere else, the new one starts exactly where the old one was seen, with its
        /// velocity, corner radius, fill and opacity, and springs to its own layout on one straight
        /// path. The old one disappears at once; neither plays its transition.
        ///
        /// Ids are per window. While it flies the element draws above the whole window at its own
        /// opacity, blending from the clips it left to its destination's (a scroll viewport included), and its children
        /// keep their final layout, scaled uniformly to cover the moving frame and clipped to it,
        /// so a `pixels_fit(.., SurfaceFit::Fill)` picture zooms without distorting. Text moves
        /// with its box but keeps its size, as it does under any scale. The spring is
        /// `tok::motion::REFLOW` unless the commit's `Tx::motion` or this element's
        /// [`motion`](Self::motion) sets one. Under Reduce Motion nothing is matched: the old one
        /// exits and the new one enters by their own transitions, in place.
        /// When two elements share an id in one tree, the last one in tree order is matched.
        [cold(matched)] matched(id: impl Into<String>) => { rune_core::render_used::mark_layer_isolation(); Some(Rc::from(id.into())) };
        /// Override the curve this [`matched`](Self::matched) element flies on, accepting any
        /// [`Anim`] (a spring, a timed [`Curve::tween`](crate::Curve::tween), or [`Anim::INSTANT`]).
        ///
        /// Drives the flight's geometry, corner radius, fill and opacity interpolation, overriding
        /// [`Tx::motion`](crate::Tx::motion), [`Tx::motion_curve`](crate::Tx::motion_curve) and
        /// [`motion`](Self::motion). Under Reduce Motion or instant/settle commits, nothing is
        /// matched as usual.
        ///
        /// ```
        /// use rune::{Curve, Easing, el};
        ///
        /// let pill = el()
        ///     .key("active-pill")
        ///     .matched("active-pill")
        ///     .matched_motion(Curve::tween(0.18, Easing::EASE_OUT));
        /// # let _ = pill;
        /// ```
        [cold(matched_motion)] matched_motion(anim: impl Into<Anim>) => Some(Box::new(anim.into()));
        /// While this [`matched`](Self::matched) element flies, its children keep their final
        /// layout at their own size, from the moving frame's leading edge and centred on its
        /// height, cropped to it, rather than scaled to cover it: for a row whose width changes as
        /// it flies, as a tab moving between a titlebar's strip and a sidebar, whose avatar and title
        /// would otherwise scale up or slide off its leading edge.
        [vis_cold(flight_fit)] matched_crop() => FlightFit::CropLeading;
        /// Like [`matched_crop`](Self::matched_crop), but centre the children on both axes
        /// of the moving frame. They keep their final layout and size as the frame grows or
        /// shrinks around them, so a centred label stays centred throughout the flight.
        [vis_cold(flight_fit)] matched_crop_centered() => FlightFit::CropCentered;
        /// Keep this [`matched`](Self::matched) element in its destination's paint order and
        /// ancestor compositing layers (clips, rounded clips, opacity, blur and turns) while it
        /// flies, instead of lifting it above the whole window.
        ///
        /// Matches SwiftUI `matchedGeometryEffect` hierarchy z-order: a sliding segmented-control
        /// selection pill stays behind labels painted after it in the same container, and hit
        /// testing follows the same order. Under Reduce Motion nothing is matched, as with
        /// [`matched`](Self::matched).
        ///
        /// ```
        /// use rune::{Color, el};
        ///
        /// let pill = el()
        ///     .key("seg-pill")
        ///     .matched("seg-pill")
        ///     .matched_in_place()
        ///     .fill(Color::WHITE);
        /// # let _ = pill;
        /// ```
        [vis_cold(flight_in_place)] matched_in_place() => true;
        /// Start the destination's fill at `color` instead of transparent when this keyed element
        /// is the source of [`Tx::launch`](crate::Tx::launch) or [`Tx::launch_gated`](crate::Tx::launch_gated).
        /// The flight's spring takes it to the destination's own fill, including its alpha.
        /// A fully transparent destination stays clear: its children may own the visible surface.
        [vis_cold(launch_fill)] launch_fill(color: Color) => Some(color);
        /// When an animated commit changes this element's width (a side panel springing open
        /// beside a column of text), it and everything in it take the layout they land at in
        /// that frame, so text wraps once rather than on every frame of the travel, and the whole
        /// slides as one: its first child that drew last frame starts where it was drawn and
        /// glides to its new place on this element's spring. Heights its growth rows change land
        /// with it. Motion checks take that frame's re-layout as designed. A window resize, an
        /// instant commit and Reduce Motion land as they otherwise would.
        [vis_cold(hold_landing)] hold_landing_width() => true;
        /// A stable motion-lint name, independent of keys and generations. Defaults to the NodeId
        /// in MotionTrace; tooling retains its keyed path fallback. Stored without copying the name.
        /// Give simultaneous generations distinct names when comparing their motion separately.
        [cold(trace_name)] trace_name(name: &'static str) => Some(name);
        /// Class and host for this subtree's trace metadata (descendants may override them).
        /// motion-lint pairs names by class too: use `("gpui", "pill")` to match a native Metal trace.
        /// The labels share the element's lazily allocated storage with its other rare fields.
        [cold(trace_namespace)] trace_namespace(class: &'static str, host: &'static str) => Some((class, host));
        /// A renderer-owned periodic or finite presentation track, on the shared clock. Reduced
        /// motion holds it at its calm pose unless the spec is
        /// [`LoopSpec::essential`](rune_motion::LoopSpec::essential).
        [cold(looping)] looping(spec: rune_motion::LoopSpec) => {
            rune_core::render_used::mark_layer_isolation(); if matches!(spec.kind, rune_motion::LoopKind::Rotation | rune_motion::LoopKind::RotationPaced { .. } | rune_motion::LoopKind::Sequence(_)) { crate::el::used::mark_vector(); }
            Some(Box::new(spec))
        };
        /// Play a slide ([`LoopSpec::slide`](rune_motion::LoopSpec::slide)), conic-angle
        /// ([`LoopSpec::conic_angle`](rune_motion::LoopSpec::conic_angle)), or dash-phase
        /// ([`LoopSpec::dash_phase`](rune_motion::LoopSpec::dash_phase)) loop `times` periods and
        /// then rest at its end pose instead of repeating forever, matching CSS
        /// `animation-iteration-count` with `animation-fill-mode: forwards`.
        ///
        /// Under Reduce Motion, a finite slide lands immediately at `to` and finite conic-angle or
        /// dash-phase loops hold their rest angle/phase (an essential one plays out); `0` rests
        /// immediately with no active frames. Use a new element [`key`](Self::key) to replay it.
        /// Other loop kinds ignore it. May be called before or after [`Self::looping`].
        ///
        /// ```
        /// use rune::{Easing, LoopSpec, el};
        ///
        /// let sweep = el()
        ///     .key("shimmer-1")
        ///     .looping(LoopSpec {
        ///         delay: 0.08,
        ///         ..LoopSpec::slide(0.55, [-1.0, 0.0], [2.0, 0.0]).easing(Easing::LINEAR)
        ///     })
        ///     .loop_times(1);
        /// # let _ = sweep;
        /// ```
        [cold(loop_times)] loop_times(times: u32) => Some(times);
        /// Removes any [`Self::motion_blur`] configuration without allocating cold storage if unset.
        [el(e)] clear_motion_blur() => if let Some(extra) = e.vis.cold.rare_extra_get_mut_if(|ex| ex.motion_blur.is_some()) {
            extra.motion_blur = None;
        };
        /// Bind directional shutter motion blur (`[dx, dy]` logical points over the shutter) to a
        /// latest-wins [`Live`](crate::Live) value or [`Tween`](crate::Tween) without rebuilding or
        /// laying out the view.
        ///
        /// When combined with [`Self::motion_blur`], that spec's `shutter_angle`, `frame_dt`,
        /// `max_radius`, and `smooth_shutter` scale and clamp the live vector. At `[0.0, 0.0]` or
        /// under Reduce Motion, skips offscreen isolation with zero GPU overhead.
        [el(e)] live_motion_blur(value: impl Into<crate::live::Binding<[f32; 2]>>) => { rune_core::render_used::mark_layer_effects(); e.bind_live(crate::live::Bound::new(value, crate::live::Property::MotionBlur)); };
        /// Bind affine shutter motion blur (`[dx, dy, d_angle, d_scale]`: translation in logical
        /// points, clockwise rotation in radians, and fractional scale change `Δs / s` about
        /// [`Self::origin`]) to a latest-wins [`Live`](crate::Live) value or [`Tween`](crate::Tween)
        /// without rebuilding or laying out the view.
        ///
        /// When combined with [`Self::motion_blur`], that spec's `shutter_angle`, `frame_dt`,
        /// `max_radius`, and `smooth_shutter` scale and clamp the live field. At rest or under
        /// Reduce Motion, skips offscreen isolation with zero GPU overhead.
        [el(e)] live_motion_blur_affine(value: impl Into<crate::live::Binding<[f32; 4]>>) => { rune_core::render_used::mark_layer_effects(); e.bind_live(crate::live::Bound::new(value, crate::live::Property::MotionBlurAffine)); };
    }

    /// An opacity, scale, translate and rotate keyframe sequence ([`Beat`](rune_motion::Beat))
    /// on the shared render clock: one-shot holding its final pose by default (landing
    /// immediately under Reduce Motion or explicit settle; a new key replays it), returning to
    /// the element's own pose when not playing with
    /// [`Sequence::release`](rune_motion::Sequence::release) (like CSS `animation-fill-mode: none`),
    /// or looping continuously with [`Sequence::repeating`](rune_motion::Sequence::repeating)
    /// (holding its calm first pose under Reduce Motion and cooling smoothly on removal).
    pub fn sequence(self, frames: rune_motion::Sequence) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.looping(rune_motion::LoopSpec::sequence(frames))
    }

    /// A box-shadow keyframe sequence ([`ShadowBeat`](rune_motion::ShadowBeat)) on the shared
    /// render clock driving this element's first [`El::box_shadow`] (offset, blur, spread and
    /// alpha multiplier): one-shot holding its final pose by default, returning to the element's
    /// resting shadow with [`ShadowSequence::release`](rune_motion::ShadowSequence::release), or
    /// looping continuously with [`ShadowSequence::repeating`](rune_motion::ShadowSequence::repeating)
    /// (holding its calm first pose under Reduce Motion and cooling smoothly on removal).
    pub fn shadow_sequence(self, frames: rune_motion::ShadowSequence) -> Self {
        self.looping(rune_motion::LoopSpec::shadow(frames))
    }

    /// Applies directional or affine shutter motion blur to this element and its subtree
    /// ([`MotionBlur`]).
    ///
    /// While moving, the subtree renders into a tightly bounded isolated layer and smears along
    /// its affine velocity field during composition with zero extra scratch textures. Disabled
    /// cleanly under Reduce Motion and skips offscreen isolation whenever the resolved smear is
    /// stationary (under 0.25 px). Passing [`MotionBlur::NONE`] clears any previous motion blur
    /// without allocating cold storage.
    pub fn motion_blur(mut self, blur: MotionBlur) -> Self {
        if blur == MotionBlur::NONE {
            if let Some(extra) = self.vis.cold.rare_extra_get_mut_if(|ex| ex.motion_blur.is_some()) {
                extra.motion_blur = None;
            }
            return self;
        }
        rune_core::render_used::mark_layer_effects(); self.vis.cold_mut().motion_blur = Some(Box::new(blur));
        self
    }

    /// Move wrapped glyphs between their two line layouts on the frame spring.
    /// For growing labels without embedded children; see `reflow_motion`.
    #[doc(hidden)]
    pub fn glide_wrap(mut self) -> Self {
        self.vis.cold_mut().glide_wrap = true;
        self
    }
}
