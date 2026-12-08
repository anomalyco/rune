//! Motion builders: transforms, origin, time scale and hover, press and group curves.

use super::*;

impl El {
    /// Draw this element and everything in it `k` times its size about its
    /// [`origin`](Self::origin) (default centre `(0.5, 0.5)`), like SwiftUI's `scaleEffect`:
    /// fills, borders, text, icons and images all scale, and text rasterizes at the scaled size
    /// once it rests. Layout keeps the unscaled size, so siblings don't move; hit testing follows
    /// the drawn rect in paint order. Scaling does not clip to the parent: put
    /// [`Self::clip_soft`] (e.g. `.clip_soft(0.0)`) or [`Self::clip_rounded`] on an unscaled
    /// parent viewport wrapping this element—not on the scaled element itself, whose own clip
    /// scales with its drawn rect—or the scaled subtree will paint over siblings and take their
    /// presses. A change springs on the element's layout
    /// spring (or [`Self::scale_motion`]); under Reduce Motion, and in an instant transaction, it
    /// lands at once. Multiplies with transitions, `live_scale`, `hover_scale`, `group_scale` and `press_scale`. Anything not
    /// finite or below zero is `1.0`.
    pub fn scale(mut self, k: f32) -> Self {
        self.scale = if k.is_finite() && k >= 0.0 { k } else { 1.0 };
        self
    }

    /// The curve [`Self::scale`] changes on.
    pub fn scale_motion(mut self, anim: impl Into<Anim>) -> Self {
        self.vis.cold_mut().scale_motion = Some(Box::new(anim.into()));
        self
    }

    /// Draw this element and everything in it turned `radians` clockwise about its
    /// [`origin`](Self::origin), like SwiftUI's `rotationEffect`: fills, borders, shadows,
    /// text, icons, images, [`Self::effect`] slots, [`Self::native_surface`] and
    /// [`Self::video`] all turn. Layout keeps the upright box, so siblings don't move.
    /// A change springs on the element's layout spring (or [`Self::rotate_motion`]); under
    /// Reduce Motion, and in an instant transaction, it lands at once. A leaf element that paints
    /// only a vector [`Shape`] turns its geometry directly about its [`origin`](Self::origin)
    /// without allocating an offscreen layer; any other turned subtree draws into an isolated
    /// layer that composites turned (on Windows DirectComposition,
    /// a playing [`Self::video`] leaves its upright hardware video layer and draws in that
    /// isolated layer). OS-composited views placed outside Rune's layer tree—native
    /// [`Self::system_material`] backdrop views and any external child view (such as a platform
    /// web view) positioned from the reported rect—stay upright. Hit testing follows the turned
    /// box; the reported rect uses its upright bounding box. Anything not finite is `0.0`.
    pub fn rotate(mut self, radians: f32) -> Self {
        let r = if radians.is_finite() { radians } else { 0.0 };
        if r != 0.0 || !self.vis.cold.is_empty() {
            self.vis.cold_mut().rotate = r;
        }
        self
    }

    /// The curve [`Self::rotate`] changes on.
    pub fn rotate_motion(mut self, anim: impl Into<Anim>) -> Self {
        self.vis.cold_mut().rotate_motion = Some(Box::new(anim.into()));
        self
    }

    /// Lean this element's own box horizontally by `radians` inside its layout rect: a positive
    /// angle moves the top edge to the right (like CSS `skewX(-radians)`), shortening each
    /// horizontal edge by `|tan(radians)| * height` so the parallelogram stays inside its box.
    ///
    /// Leans the element's fill, uniform border, outline, focus ring, angled linear gradient,
    /// hover/press/focus overlays, and direct [`Self::effect`] slot (`EffectSite::slant` /
    /// `EffectSlot::slant`). Children, text, shadows, clips, vertical/radial/conic gradients,
    /// per-side borders, and dashed borders stay upright. Pointer hit testing follows the
    /// slanted parallelogram while upright children keep their own upright hit rects.
    ///
    /// Narrow boxes (`|tan(radians)| * height >= width`) clamp the lean to the box's width so
    /// the shape stays inside its rect. `0.0`, non-finite angles, and `|radians| >= FRAC_PI_2`
    /// draw upright and emit the same instances as no slant.
    pub fn slant(mut self, radians: f32) -> Self {
        let t = if radians.is_finite() && radians.abs() < std::f32::consts::FRAC_PI_2 {
            let t = radians.tan();
            if t.is_finite() && t != 0.0 { t } else { 0.0 }
        } else {
            0.0
        };
        if t != 0.0 || !self.vis.cold.is_empty() {
            self.vis.cold_mut().slant = t;
        }
        self
    }

    /// The point this element scales and rotates about, in units of its own size: `(0.5, 0.5)`
    /// (the default) is its centre, `(0.5, 1.0)` the middle of its bottom edge, which stays put
    /// while a keycap sinks. Like SwiftUI's `anchor:`. [`Self::scale`], [`Self::rotate`],
    /// `live_scale`, `live_w_frac`, `live_h_frac`, `live_rotation`, `hover_scale`, `group_scale`, `press_scale` and a transition's scale all pivot here once it's set;
    /// [`Self::offset`] ignores it. Values outside 0..1 pivot outside the element; anything not
    /// finite is the centre.
    pub fn origin(mut self, x: f32, y: f32) -> Self {
        let o = (x.is_finite() && y.is_finite() && (x, y) != (0.5, 0.5)).then_some([x, y]);
        if o.is_some() || !self.vis.cold.is_empty() {
            self.vis.cold_mut().origin = o;
        }
        self
    }

    /// Run the animations of this element and everything in it at `k` times normal speed:
    /// springs, transitions (enter, exit, layout), implicit animations, hover and press
    /// fades, loops and word reveals. `0.0` freezes them exactly where they are, `0.5` is slow
    /// motion, and changing `k` carries on from the same place. Nested scales multiply, and
    /// all of them multiply with the window's [`Cx::time_scale`](crate::Cx::time_scale).
    ///
    /// Only time slows. State still updates at once: a hover or press is tracked as usual and
    /// only its fade waits. An exiting element drops its own factor and follows its ancestors
    /// still in the tree, so one under a frozen subtree stays mid-exit until that scale rises,
    /// then finishes and is removed. A frozen subtree requests no frames.
    /// Scrolling, growth stacks and `Tween` keep the window's clock: they follow input and
    /// layout, and a frozen scroll view would ignore the wheel. Anything not finite or below
    /// zero is `1.0`.
    pub fn time_scale(mut self, k: f32) -> Self {
        let k = if k.is_finite() && k >= 0.0 { k } else { 1.0 };
        if k != 1.0 || !self.cold.is_empty() {
            self.cold_mut().time_scale = k;
        }
        self
    }

    /// Curves for this element's hover track: `enter` when the pointer arrives, `exit` when it
    /// leaves (e.g. a delayed reveal).
    pub fn hover_motion(mut self, enter: impl Into<Anim>, exit: impl Into<Anim>) -> Self {
        let c = self.vis.cold_mut();
        c.hover_motion = Some(Rc::new((enter.into(), exit.into())));
        c.hover_motion_default = false;
        self
    }

    /// [`Self::hover_motion`] with curves a theme or token chose rather than this element: an
    /// explicit [`Self::hover_motion`] on this element (before or after) or an enclosing
    /// [`Self::hover_motion_within`] overrides it.
    pub fn token_hover_motion(mut self, enter: impl Into<Anim>, exit: impl Into<Anim>) -> Self {
        if self.vis.hover_motion.is_none() || self.vis.hover_motion_default {
            let c = self.vis.cold_mut();
            c.hover_motion = Some(Rc::new((enter.into(), exit.into())));
            c.hover_motion_default = true;
        }
        self
    }

    /// The pair set by [`Self::hover_motion`] or [`Self::token_hover_motion`].
    pub fn hover_motion_curves(&self) -> Option<(Anim, Anim)> {
        self.vis.hover_motion.as_deref().copied()
    }

    /// Curves for this element's press tracks ([`Self::press`], [`Self::press_fill`],
    /// [`Self::press_border`], [`Self::press_color`], [`Self::press_scale`] and
    /// [`Self::press_offset`]): `down` while a press is held and `up` on release or leave.
    ///
    /// When unset, press highlights and colour use `tok::motion::INSTANT` down / `SNAPPY` up,
    /// and `press_scale` / `press_offset` use `INSTANT` down / `POP` up. Under Reduce Motion,
    /// `press_scale` and `press_offset` stay off and press highlight curves reduce as opacity
    /// tracks do ([`Anim::INSTANT`] stays
    /// instant).
    ///
    /// ```
    /// use rune::{Color, Curve, Easing, el};
    ///
    /// let btn = el()
    ///     .press(Color::WHITE.alpha(0.12))
    ///     .press_scale(0.97)
    ///     .press_motion(
    ///         Curve::tween(0.12, Easing::EASE_OUT),
    ///         Curve::tween(0.16, Easing::EASE_OUT),
    ///     );
    /// # let _ = btn;
    /// ```
    pub fn press_motion(mut self, down: impl Into<Anim>, up: impl Into<Anim>) -> Self {
        self.vis.cold_mut().press_motion = Some(Rc::new((down.into(), up.into())));
        self
    }

    /// [`Self::press_motion`] with curves a theme or token chose rather than this element: an
    /// explicit [`Self::press_motion`] on this element (before or after) overrides it.
    pub fn token_press_motion(mut self, down: impl Into<Anim>, up: impl Into<Anim>) -> Self {
        if self.vis.press_motion.is_none() {
            self.vis.cold_mut().press_motion = Some(Rc::new((down.into(), up.into())));
        }
        self
    }

    /// The pair set by [`Self::press_motion`] or [`Self::token_press_motion`].
    pub fn press_motion_curves(&self) -> Option<(Anim, Anim)> {
        self.vis.press_motion.as_deref().copied()
    }

    /// Default hover curves for this element and everything below it: any hover track (an
    /// element with [`Self::hover`] or [`Self::hover_group`]) without its own
    /// [`Self::hover_motion`] uses the nearest ancestor's pair, and [`Self::anchored`] overlays
    /// inherit from their anchor, so kit controls whose inner elements you can't reach follow it
    /// too. Set it on the root of the view (or on what you pass to `rune_kit::root`, which
    /// carries it to the overlays it layers beside the view). Without any, hover lands at once
    /// and fades out over 0.1 s. Rows highlighted by `focus_highlight` (menu items, select
    /// options) are never faded.
    pub fn hover_motion_within(mut self, enter: impl Into<Anim>, exit: impl Into<Anim>) -> Self {
        self.vis.cold_mut().hover_within = Some(Rc::new((enter.into(), exit.into())));
        self
    }

    /// The pair set by [`Self::hover_motion_within`].
    pub fn hover_within_curves(&self) -> Option<(Anim, Anim)> {
        self.vis.hover_within.as_deref().copied()
    }

    /// Curves of this element's own for its [`Self::group_opacity`], [`Self::group_color`],
    /// [`Self::group_fill`], [`Self::group_border`], and [`Self::group_scale`]:
    /// `enter` when its hover group lights or keyboard focus shows it, `exit` when neither
    /// does any more. Without it the element follows its group's hover track, so everything
    /// the group reveals moves on the group's curves ([`Self::hover_motion`]); with it, one
    /// member can fade (a CSS `transition` on that element) beside others that cut.
    ///
    /// ```
    /// use rune::{Anim, Curve, Easing, el};
    ///
    /// let fade = Curve::tween(0.15, Easing::EASE_IN_OUT);
    /// let row = el().hover_group().hover_motion(Anim::INSTANT, Anim::INSTANT)
    ///     .child(el().group_opacity(0.0, 1.0).group_motion(fade, fade))
    ///     .child(el().group_opacity(0.0, 1.0));
    /// # let _ = row;
    /// ```
    pub fn group_motion(mut self, enter: impl Into<Anim>, exit: impl Into<Anim>) -> Self {
        self.vis.cold_mut().group_motion = Some(Rc::new((enter.into(), exit.into())));
        self
    }

    /// Wall-clock opacity loop, using the shared loop engine and host wake deadline.
    pub fn cycle(self, c: Cycle) -> Self {
        self.looping(rune_motion::LoopSpec::cycle(c))
    }

    /// Turn this element's icon by `radians`, clockwise about its centre: a disclosure chevron
    /// pointing right when closed and down when open. A change springs on the element's
    /// [`motion`](Self::motion) and jumps under reduced motion. Only the glyph turns; layout and
    /// hit testing keep the upright box.
    pub fn icon_rotation(mut self, radians: f32) -> Self {
        let r = if radians.is_finite() { radians } else { 0.0 };
        if r != 0.0 || !self.vis.cold.is_empty() {
            self.vis.cold_mut().icon_turn = r;
        }
        self
    }
}
