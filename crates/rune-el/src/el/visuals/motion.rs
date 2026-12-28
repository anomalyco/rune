//! Motion builders: transforms, origin, time scale and hover, press and group curves.

use std::cell::{Cell, RefCell};

use rune_motion::{CubicBezier, Curve, Decay, Easing, Spring, Velocity};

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
        if self.scale != 1.0 {
            rune_core::render_used::mark_layer_isolation();
        }
        self
    }

    /// The curve [`Self::scale`] changes on.
    pub fn scale_motion(mut self, anim: impl Into<Anim>) -> Self {
        self.vis.cold_mut().scale_motion = Some(Box::new(anim.into()));
        self
    }

    /// The curve this element's text or icon colour changes on, overriding the default
    /// halved-duration (100 ms floor) colour spring without affecting other elements or
    /// properties in the same commit.
    ///
    /// Accepts a [`Spring`], a timed [`Curve`] (for example `Curve::tween(0.14, Easing::EASE)`),
    /// or an [`Anim`], and runs at its full duration. Under Reduce Motion, colour-fade reduction
    /// still applies; instant transactions land at once.
    pub fn text_color_motion(mut self, anim: impl Into<Anim>) -> Self {
        self.vis.cold_mut().text_color_motion = Some(Box::new(anim.into()));
        self
    }

    /// Scale this element and its entire subtree independently along X and Y by `(sx, sy)` about
    /// its [`origin`](Self::origin) (default centre `(0.5, 0.5)`).
    ///
    /// Negative factors mirror/flip the subtree (for example `scale_xy(-1.0, 1.0)` flips
    /// horizontally), while `0.0` collapses it cleanly to an empty, non-hittable rect. Strictly
    /// positive uniform pairs (`sx > 0.0 && sx == sy`) with no [`Self::skew_xy`] or
    /// [`Self::transform_matrix`] stay on the crisp vector/text [`Self::scale`] path without
    /// allocating an offscreen layer; non-uniform or negative scales composite through an isolated
    /// affine layer with exact inverse-matrix hit testing.
    ///
    /// Multiplies with [`Self::scale`] and composes in CSS order
    /// (`translate * rotate * skew_xy * scale_xy * transform_matrix`) about [`Self::origin`].
    /// Non-finite components default to `1.0`. Non-uniform and negative scales require the
    /// default-on `layer-effects` feature on `rune` (otherwise drawn untransformed, warning once).
    pub fn scale_xy(mut self, sx: f32, sy: f32) -> Self {
        let clean = |v: f32| if v.is_finite() { if v == 0.0 { 0.0 } else { v } } else { 1.0 };
        let next = [clean(sx), clean(sy)];
        if next == [1.0, 1.0] && self.vis.cold.get().is_none_or(|c| c.affine.is_none()) {
            return self;
        }
        let cold = self.vis.cold_mut();
        let tr = cold.affine.get_or_insert_with(|| Box::new(crate::el::SubtreeTransform::IDENTITY));
        if next[0] <= 0.0 || next[0] != next[1] { rune_core::render_used::mark_layer_effects(); rune_core::render_used::mark_effect_warm(); } else if next != [1.0, 1.0] { rune_core::render_used::mark_layer_isolation(); } tr.scale_xy = next;
        if tr.is_identity() {
            cold.affine = None;
        }
        self
    }

    /// Skew (shear) this element and its entire subtree by `(ax, ay)` radians about its
    /// [`origin`](Self::origin), matching CSS `skew(ax, ay)`:
    /// `(x, y) -> (x + tan(ax) * y, tan(ay) * x + y)` relative to `origin`.
    ///
    /// Unlike [`Self::slant`] (which leans only the element's own outer box while keeping children
    /// upright), `skew_xy` isolates and transforms the entire subtree together with exact
    /// inverse-matrix hit testing. Non-finite angles and `|angle| >= FRAC_PI_2` normalize to
    /// `0.0`. Singular combinations (such as `skew_xy(FRAC_PI_4, FRAC_PI_4)` where
    /// `tan(ax) * tan(ay) == 1.0`) collapse cleanly to an empty, non-hittable rect.
    ///
    /// Composes in CSS order (`translate * rotate * skew_xy * scale_xy * transform_matrix`) about
    /// [`Self::origin`]. Requires the default-on `layer-effects` feature on `rune` (otherwise
    /// drawn untransformed with a one-time warning).
    pub fn skew_xy(mut self, ax: f32, ay: f32) -> Self {
        let clean = |rad: f32| {
            if rad.is_finite() && rad.abs() < std::f32::consts::FRAC_PI_2 {
                let t = rad.tan();
                if t.is_finite() && t != 0.0 { t } else { 0.0 }
            } else {
                0.0
            }
        };
        let next = [clean(ax), clean(ay)];
        if next == [0.0, 0.0] && self.vis.cold.get().is_none_or(|c| c.affine.is_none()) {
            return self;
        }
        let cold = self.vis.cold_mut();
        let tr = cold.affine.get_or_insert_with(|| Box::new(crate::el::SubtreeTransform::IDENTITY));
        rune_core::render_used::mark_layer_effects(); rune_core::render_used::mark_effect_warm(); tr.skew_xy = next;
        if tr.is_identity() {
            cold.affine = None;
        }
        self
    }

    /// Apply a general 2×3 affine transform `[a, b, c, d, tx, ty]` to this element and its entire
    /// subtree about its [`origin`](Self::origin), in column-major CSS `matrix()` /
    /// `rune_motion::Transform::to_affine` order:
    /// `(x, y) -> (a * x + c * y + tx, b * x + d * y + ty)`, with `(x, y)` and `(tx, ty)` in
    /// logical points relative to `origin`.
    ///
    /// Any matrix containing a non-finite value resets to identity. Singular or near-singular
    /// finite matrices (zero determinant, e.g. `[1.0, 2.0, 2.0, 4.0, 0.0, 0.0]`) are preserved and
    /// collapse the subtree cleanly to an empty, non-hittable rect without `NaN` or panics.
    ///
    /// Composes in CSS order (`translate * rotate * skew_xy * scale_xy * transform_matrix`) about
    /// [`Self::origin`]. Requires the default-on `layer-effects` feature on `rune` (otherwise
    /// drawn untransformed with a one-time warning).
    pub fn transform_matrix(mut self, matrix: [f32; 6]) -> Self {
        let next = if matrix.iter().all(|v| v.is_finite()) {
            let clean = matrix.map(|v| if v == 0.0 { 0.0 } else { v });
            (clean != [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]).then_some(clean)
        } else {
            None
        };
        if next.is_none() && self.vis.cold.get().is_none_or(|c| c.affine.is_none()) {
            return self;
        }
        let cold = self.vis.cold_mut();
        let tr = cold.affine.get_or_insert_with(|| Box::new(crate::el::SubtreeTransform::IDENTITY));
        rune_core::render_used::mark_layer_effects(); rune_core::render_used::mark_effect_warm(); tr.matrix = next;
        if tr.is_identity() {
            cold.affine = None;
        }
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
    ///
    /// Offscreen-layer rotation (anything other than a pure vector [`Shape`] or plain solid-box
    /// leaf) requires the default-on `layer-effects` feature on `rune`; under
    /// `default-features = false` without it, the subtree draws upright with a one-time warning.
    pub fn rotate(mut self, radians: f32) -> Self {
        let r = if radians.is_finite() { radians } else { 0.0 };
        if r != 0.0 {
            rune_core::render_used::mark_layer_isolation();
            rune_core::render_used::mark_effect_warm(); crate::el::used::mark_vector();
        }
        if r != 0.0 || self.vis.cold.rotate != 0.0 {
            self.vis.cold_mut().rotate = r;
        }
        self
    }

    /// The curve [`Self::rotate`] changes on.
    pub fn rotate_motion(mut self, anim: impl Into<Anim>) -> Self {
        self.vis.cold_mut().rotate_motion = Some(Box::new(anim.into()));
        self
    }

    /// Turn this element and its entire subtree `radians` about the vertical axis through its
    /// [`origin`](Self::origin) with perspective foreshortening (controlled by
    /// [`Self::perspective`], defaulting to `1000.0` pt), like CSS
    /// `transform: perspective(d) rotateY(a)` / SwiftUI `rotation3DEffect`.
    ///
    /// Uses right-handed screen orientation: positive angles turn the right edge away from the
    /// viewer (shorter) and the left edge nearer (taller). Layout keeps the upright box so
    /// siblings do not move; the subtree draws into an isolated layer composited as a
    /// perspective-projected quad and hit testing follows the inverse homography. Composes in CSS
    /// order (`perspective * rotate * rotate_y * skew_xy * scale_xy * transform_matrix`) about
    /// [`Self::origin`]. Faces turned to or past ±90° (`cos(radians) <= 1e-6`) are culled and
    /// neither draw nor receive pointer hits.
    ///
    /// A change springs on the element's layout spring (or [`Self::rotate_y_motion`]); under
    /// Reduce Motion, and in an instant transaction, it lands at once. For scroll- or
    /// gesture-driven updates without rebuilding views, use [`Self::live_rotate_y`]. Non-finite
    /// values and `-0.0` normalize to `0.0`. Requires the default-on `layer-effects` feature on
    /// `rune` (otherwise drawn untransformed with a one-time warning).
    pub fn rotate_y(mut self, radians: f32) -> Self {
        let r = if radians.is_finite() && radians != 0.0 { radians } else { 0.0 };
        if r != 0.0 {
            rune_core::render_used::mark_layer_effects();
            rune_core::render_used::mark_effect_warm();
        }
        if r != 0.0 || self.vis.cold.rotate_y != 0.0 {
            self.vis.cold_mut().rotate_y = r;
        }
        self
    }

    /// The curve [`Self::rotate_y`] changes on.
    pub fn rotate_y_motion(mut self, anim: impl Into<Anim>) -> Self {
        self.vis.cold_mut().rotate_y_motion = Some(Box::new(anim.into()));
        self
    }

    /// Tilt this element and its entire subtree `radians` about the horizontal axis through its
    /// [`origin`](Self::origin) with perspective foreshortening (controlled by
    /// [`Self::perspective`], defaulting to `1000.0` pt), like CSS
    /// `transform: perspective(d) rotateX(a)`.
    ///
    /// Positive angles tip the top edge away from the viewer (narrower) and bring the bottom edge
    /// nearer (wider). Composes in order
    /// (`perspective * rotate * rotate_y * rotate_x * rotate_3d * transform_4x4 * affine`) about
    /// [`Self::origin`]. Faces turned to or past ±90° (`cos(radians) <= 1e-6`) are culled and
    /// neither draw nor receive pointer hits.
    ///
    /// A change springs on the element's layout spring (or [`Self::rotate_x_motion`]); under
    /// Reduce Motion, and in an instant transaction, it lands at once. For scroll- or
    /// gesture-driven updates without rebuilding views, use [`Self::live_rotate_x`]. Non-finite
    /// values and `-0.0` normalize to `0.0`. Requires the default-on `layer-effects` feature on
    /// `rune` (otherwise drawn untransformed with a one-time warning).
    pub fn rotate_x(mut self, radians: f32) -> Self {
        let r = if radians.is_finite() && radians != 0.0 { radians } else { 0.0 };
        if r != 0.0 {
            rune_core::render_used::mark_layer_effects();
            rune_core::render_used::mark_effect_warm();
        }
        if r != 0.0 || self.vis.cold.rotate_x != 0.0 {
            self.vis.cold_mut().rotate_x = r;
        }
        self
    }

    /// The curve [`Self::rotate_x`] changes on.
    pub fn rotate_x_motion(mut self, anim: impl Into<Anim>) -> Self {
        self.vis.cold_mut().rotate_x_motion = Some(Box::new(anim.into()));
        self
    }

    /// Rotate this element and its entire subtree by `radians` about the arbitrary 3D axis
    /// `(x, y, z)` through its [`origin`](Self::origin) using Rodrigues' axis-angle formula,
    /// matching CSS `rotate3d(x, y, z, a)`.
    ///
    /// Around `(1, 0, 0)` this matches [`Self::rotate_x`]; around `(0, 1, 0)` it matches
    /// [`Self::rotate_y`]; around `(0, 0, 1)` it matches [`Self::rotate`]. The axis vector is
    /// normalized safely in `f64`; a zero-length axis, zero angle, or any non-finite input is a
    /// no-op with zero cold allocation. Composes in order
    /// (`perspective * rotate * rotate_y * rotate_x * rotate_3d * transform_4x4 * affine`) about
    /// [`Self::origin`]. Requires the default-on `layer-effects` feature on `rune` (otherwise
    /// drawn untransformed with a one-time warning).
    pub fn rotate_3d(mut self, x: f32, y: f32, z: f32, radians: f32) -> Self {
        let next = if x.is_finite() && y.is_finite() && z.is_finite() && radians.is_finite() && radians != 0.0 {
            let (ax, ay, az) = (f64::from(x), f64::from(y), f64::from(z));
            let len = (ax * ax + ay * ay + az * az).sqrt();
            if len.is_finite() && len > 1e-12 {
                let clean = |v: f64| {
                    let f = v as f32;
                    if f == 0.0 { 0.0 } else { f }
                };
                let (ux, uy, uz) = (clean(ax / len), clean(ay / len), clean(az / len));
                (ux.is_finite() && uy.is_finite() && uz.is_finite()).then_some([ux, uy, uz, radians])
            } else {
                None
            }
        } else {
            None
        };
        if next.is_none() && self.vis.cold.get().is_none_or(|c| c.transform_3d.is_none()) {
            return self;
        }
        let cold = self.vis.cold_mut();
        let tr = cold.transform_3d.get_or_insert_with(|| Box::new(crate::el::Transform3d::IDENTITY));
        rune_core::render_used::mark_layer_effects(); rune_core::render_used::mark_effect_warm(); tr.rotate_3d = next;
        if tr.is_identity() {
            cold.transform_3d = None;
        }
        self
    }

    /// Apply a general column-major 4×4 matrix `m` (CSS `matrix3d` / OpenGL order, with
    /// translation `[m[12], m[13], m[14]]` in logical points) to this element and its entire
    /// subtree about its [`origin`](Self::origin), projected cleanly onto the `z = 0` plane as a
    /// 3×3 homography.
    ///
    /// When `m` already encodes perspective in its bottom row (`m[3]`, `m[7]`, or `m[11]`
    /// non-zero) and no additional 3D rotation or custom [`Self::perspective`] is set, it projects
    /// directly without double-applying the default perspective distance; otherwise
    /// [`Self::perspective`] (default `1000.0` pt) applies around [`Self::origin`]. Any matrix
    /// containing a non-finite value resets to identity without cold allocation; singular or
    /// behind-camera finite matrices collapse cleanly to an empty, non-hittable rect.
    ///
    /// Composes in order
    /// (`perspective * rotate * rotate_y * rotate_x * rotate_3d * transform_4x4 * affine`) about
    /// [`Self::origin`]. Requires the default-on `layer-effects` feature on `rune` (otherwise
    /// drawn untransformed with a one-time warning).
    pub fn transform_4x4(mut self, m: [f32; 16]) -> Self {
        const IDENTITY_4X4: [f32; 16] = [
            1.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            0.0, 0.0, 0.0, 1.0,
        ];
        let next = if m.iter().all(|v| v.is_finite()) {
            let clean = m.map(|v| if v == 0.0 { 0.0 } else { v });
            (clean != IDENTITY_4X4).then_some(clean)
        } else {
            None
        };
        if next.is_none() && self.vis.cold.get().is_none_or(|c| c.transform_3d.is_none()) {
            return self;
        }
        let cold = self.vis.cold_mut();
        let tr = cold.transform_3d.get_or_insert_with(|| Box::new(crate::el::Transform3d::IDENTITY));
        rune_core::render_used::mark_layer_effects(); rune_core::render_used::mark_effect_warm(); tr.matrix_4x4 = next;
        if tr.is_identity() {
            cold.transform_3d = None;
        }
        self
    }

    /// Set the perspective viewing distance in logical points for [`Self::rotate_y`],
    /// [`Self::rotate_x`], [`Self::rotate_3d`], [`Self::transform_4x4`], [`Self::live_rotate_y`],
    /// and [`Self::live_rotate_x`] on this element, with the vanishing point at
    /// [`Self::perspective_origin`] (or [`Self::origin`], default centre `(0.5, 0.5)`, when unset).
    ///
    /// Smaller positive values strengthen foreshortening; larger values approach orthographic
    /// projection. Non-positive (`<= 0.0`) or non-finite values reset to the default `1000.0` pt.
    /// Has zero overhead (no isolated layer) when the element has no active 3D transform.
    pub fn perspective(mut self, distance: f32) -> Self {
        let d = if distance.is_finite() && distance > 0.0 && distance != crate::el::DEFAULT_PERSPECTIVE_PT {
            distance
        } else {
            0.0
        };
        if d != 0.0 {
            rune_core::render_used::mark_layer_effects();
            rune_core::render_used::mark_effect_warm();
        }
        if d != 0.0 || self.vis.cold.perspective != 0.0 {
            self.vis.cold_mut().perspective = d;
        }
        self
    }

    /// Set the vanishing point (eye position) for [`Self::perspective`] and 3D transforms
    /// ([`Self::rotate_y`], [`Self::rotate_x`], [`Self::rotate_3d`], [`Self::transform_4x4`],
    /// [`Self::live_rotate_y`], [`Self::live_rotate_x`]), in units of this element's own size
    /// like [`Self::origin`] (matching CSS `perspective-origin`).
    ///
    /// Moves only the camera's vanishing point while [`Self::origin`] stays the rotation hinge.
    /// Unset (or reset with any non-finite coordinate), it follows [`Self::origin`]. Values
    /// outside `0..1` place the vanishing point outside the element. Has zero overhead (no
    /// isolated layer) when the element has no active 3D transform.
    pub fn perspective_origin(mut self, x: f32, y: f32) -> Self {
        let clean = |v: f32| if v == 0.0 { 0.0 } else { v };
        if x.is_finite() && y.is_finite() {
            rune_core::render_used::mark_layer_effects();
            rune_core::render_used::mark_effect_warm();
            self.vis.cold_mut().perspective_origin = Some([clean(x), clean(y)]);
        } else if let Some(extra) = self.vis.cold.rare_extra_get_mut_if(|e| e.perspective_origin.is_some()) {
            extra.perspective_origin = None;
        }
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
        if t != 0.0 || self.vis.cold.slant != 0.0 {
            self.vis.cold_mut().slant = t;
        }
        self
    }

    /// The point this element scales and rotates about, in units of its own size: `(0.5, 0.5)`
    /// (the default) is its centre, `(0.5, 1.0)` the middle of its bottom edge, which stays put
    /// while a keycap sinks. Like SwiftUI's `anchor:`. [`Self::scale`], [`Self::rotate`],
    /// [`Self::rotate_y`], [`Self::rotate_x`], [`Self::rotate_3d`], [`Self::transform_4x4`], [`Self::perspective`], `live_scale`, `live_w_frac`, `live_h_frac`, `live_rotation`, `live_rotate_y`, `live_rotate_x`, `hover_scale`, `group_scale`, `press_scale` and a transition's scale all pivot here once it's set;
    /// [`Self::offset`] ignores it. Values outside 0..1 pivot outside the element; anything not
    /// finite is the centre.
    pub fn origin(mut self, x: f32, y: f32) -> Self {
        let o = (x.is_finite() && y.is_finite() && (x, y) != (0.5, 0.5)).then_some([x, y]);
        if o.is_some() || self.vis.cold.origin.is_some() {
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
    #[inline]
    pub fn hover_motion(self, enter: impl Into<Anim>, exit: impl Into<Anim>) -> Self {
        self.hover_motion_inner(enter.into(), exit.into())
    }

    /// [`Self::hover_motion`] with curves a theme or token chose rather than this element: an
    /// explicit [`Self::hover_motion`] on this element (before or after) or an enclosing
    /// [`Self::hover_motion_within`] overrides it.
    #[inline]
    pub fn token_hover_motion(self, enter: impl Into<Anim>, exit: impl Into<Anim>) -> Self {
        if !self.accepts_token_hover_motion() {
            return self;
        }
        self.token_hover_motion_inner(enter.into(), exit.into())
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
    #[inline]
    pub fn press_motion(self, down: impl Into<Anim>, up: impl Into<Anim>) -> Self {
        self.press_motion_inner(down.into(), up.into())
    }

    /// [`Self::press_motion`] with curves a theme or token chose rather than this element: an
    /// explicit [`Self::press_motion`] on this element (before or after) overrides it.
    #[inline]
    pub fn token_press_motion(self, down: impl Into<Anim>, up: impl Into<Anim>) -> Self {
        if !self.accepts_token_press_motion() {
            return self;
        }
        self.token_press_motion_inner(down.into(), up.into())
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
    #[inline]
    pub fn hover_motion_within(self, enter: impl Into<Anim>, exit: impl Into<Anim>) -> Self {
        self.hover_motion_within_inner(enter.into(), exit.into())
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
    #[inline]
    pub fn group_motion(self, enter: impl Into<Anim>, exit: impl Into<Anim>) -> Self {
        self.group_motion_inner(enter.into(), exit.into())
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
        if r != 0.0 || self.vis.cold.icon_turn != 0.0 {
            self.vis.cold_mut().icon_turn = r;
        }
        self
    }
}

impl El {
    #[inline(never)]
    fn hover_motion_inner(mut self, enter: Anim, exit: Anim) -> Self {
        let c = self.vis.cold_mut();
        c.hover_motion = Some(cached_motion_pair(enter, exit));
        c.hover_motion_default = false;
        self
    }

    fn accepts_token_hover_motion(&self) -> bool {
        self.vis.hover_motion.is_none() || self.vis.hover_motion_default
    }

    #[inline(never)]
    fn token_hover_motion_inner(mut self, enter: Anim, exit: Anim) -> Self {
        let c = self.vis.cold_mut();
        c.hover_motion = Some(cached_motion_pair(enter, exit));
        c.hover_motion_default = true;
        self
    }

    #[inline(never)]
    fn press_motion_inner(mut self, down: Anim, up: Anim) -> Self {
        self.vis.cold_mut().press_motion = Some(cached_motion_pair(down, up));
        self
    }

    fn accepts_token_press_motion(&self) -> bool {
        self.vis.press_motion.is_none()
    }

    #[inline(never)]
    fn token_press_motion_inner(mut self, down: Anim, up: Anim) -> Self {
        self.vis.cold_mut().press_motion = Some(cached_motion_pair(down, up));
        self
    }

    #[inline(never)]
    fn hover_motion_within_inner(mut self, enter: Anim, exit: Anim) -> Self {
        self.vis.cold_mut().hover_within = Some(cached_motion_pair(enter, exit));
        self
    }

    #[inline(never)]
    fn group_motion_inner(mut self, enter: Anim, exit: Anim) -> Self {
        self.vis.cold_mut().group_motion = Some(cached_motion_pair(enter, exit));
        self
    }
}

const MOTION_PAIR_CACHE_LEN: usize = 8;

/// Bounded, inline thread-local cache for shared `Rc<(Anim, Anim)>` motion pairs.
///
/// `(Anim::INSTANT, Anim::INSTANT)` gets a dedicated slot so it never competes with custom curves
/// in the prefix-packed 8-entry MRU array (`slots`). Drained back to `0 B` on idle `rest()`.
struct MotionPairCache {
    instant: Option<Rc<(Anim, Anim)>>,
    slots: [Option<Rc<(Anim, Anim)>>; MOTION_PAIR_CACHE_LEN],
}

impl MotionPairCache {
    const fn new() -> Self {
        Self {
            instant: None,
            slots: [const { None }; MOTION_PAIR_CACHE_LEN],
        }
    }
}

rune_core::tls::thread_local! {
    static MOTION_PAIR_CACHE: RefCell<MotionPairCache> =
        const { RefCell::new(MotionPairCache::new()) };
    static MOTION_PAIR_REST_HOOK_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn cached_motion_pair(enter: Anim, exit: Anim) -> Rc<(Anim, Anim)> {
    let is_instant = crate::el::ElColdSlot::anim_eq_instant_bits(&enter)
        && crate::el::ElColdSlot::anim_eq_instant_bits(&exit);
    let mut need_hook = false;
    let mut evicted = None;
    let cached = MOTION_PAIR_CACHE
        .try_with(|cell| {
            let mut cache = cell.try_borrow_mut().ok()?;
            if is_instant {
                if let Some(hit) = &cache.instant {
                    return Some(Rc::clone(hit));
                }
                let rc = Rc::new((enter, exit));
                cache.instant = Some(Rc::clone(&rc));
                need_hook = true;
                return Some(rc);
            }
            // `slots` stays prefix-packed (`Some`s before `None`s), so the first `None` ends lookup.
            for i in 0..MOTION_PAIR_CACHE_LEN {
                let Some(slot) = &cache.slots[i] else {
                    break;
                };
                if anim_bits_eq(&slot.0, &enter) && anim_bits_eq(&slot.1, &exit) {
                    let hit = Rc::clone(slot);
                    if i != 0 {
                        cache.slots[..=i].rotate_right(1);
                    }
                    return Some(hit);
                }
            }
            let rc = Rc::new((enter, exit));
            cache.slots.rotate_right(1);
            evicted = cache.slots[0].replace(Rc::clone(&rc));
            need_hook = true;
            Some(rc)
        })
        .ok()
        .flatten();
    drop(evicted);
    if need_hook {
        register_motion_pair_rest_hook_once();
    }
    cached.unwrap_or_else(|| Rc::new((enter, exit)))
}

#[cold]
#[inline(never)]
fn register_motion_pair_rest_hook_once() {
    let should_register = MOTION_PAIR_REST_HOOK_REGISTERED
        .try_with(|flag| !flag.replace(true))
        .unwrap_or(false);
    if should_register {
        rune_core::rest_hooks::register_thread_rest_hook(clear_motion_pair_cache);
    }
}

fn clear_motion_pair_cache() {
    let drained = MOTION_PAIR_CACHE
        .try_with(|cell| {
            let mut cache = cell.try_borrow_mut().ok()?;
            Some((
                cache.instant.take(),
                std::mem::replace(&mut cache.slots, [const { None }; MOTION_PAIR_CACHE_LEN]),
            ))
        })
        .ok()
        .flatten();
    drop(drained);
}

/// Bit-exact equality for [`Anim`], comparing every float field with `f32::to_bits` so `-0.0` vs
/// `+0.0`, distinct `NaN` payloads, and distinct custom curves never alias. Exhaustive
/// destructuring ensures adding a field or variant to `Anim`, `Curve`, `Easing`, or `Velocity`
/// fails to compile until handled here.
fn anim_bits_eq(a: &Anim, b: &Anim) -> bool {
    let Anim {
        curve: ac,
        delay: ad,
        blend: ab,
        velocity: av,
        token: at,
        preserve_reduced_easing: ap,
        rest_within: ar,
    } = *a;
    let Anim {
        curve: bc,
        delay: bd,
        blend: bb,
        velocity: bv,
        token: bt,
        preserve_reduced_easing: bp,
        rest_within: br,
    } = *b;
    curve_bits_eq(ac, bc)
        && ad.to_bits() == bd.to_bits()
        && ab == bb
        && velocity_bits_eq(av, bv)
        && at == bt
        && ap == bp
        && ar.map(f32::to_bits) == br.map(f32::to_bits)
}

fn curve_bits_eq(a: Curve, b: Curve) -> bool {
    match a {
        Curve::Spring(Spring { duration: ad, bounce: ab }) => matches!(
            b,
            Curve::Spring(Spring { duration: bd, bounce: bb })
                if ad.to_bits() == bd.to_bits() && ab.to_bits() == bb.to_bits()
        ),
        Curve::Tween { duration: ad, easing: ae } => matches!(
            b,
            Curve::Tween { duration: bd, easing: be }
                if ad.to_bits() == bd.to_bits() && easing_bits_eq(ae, be)
        ),
        Curve::Decay(Decay { rate: ar }) => {
            matches!(b, Curve::Decay(Decay { rate: br }) if ar.to_bits() == br.to_bits())
        }
        Curve::Instant => matches!(b, Curve::Instant),
        Curve::Hermite { duration: ad, end_velocity: av } => matches!(
            b,
            Curve::Hermite { duration: bd, end_velocity: bv }
                if ad.to_bits() == bd.to_bits() && av.to_bits() == bv.to_bits()
        ),
    }
}

fn easing_bits_eq(a: Easing, b: Easing) -> bool {
    match a {
        Easing::Linear => matches!(b, Easing::Linear),
        Easing::CubicBezier(CubicBezier { x1: ax1, y1: ay1, x2: ax2, y2: ay2 }) => matches!(
            b,
            Easing::CubicBezier(CubicBezier { x1: bx1, y1: by1, x2: bx2, y2: by2 })
                if ax1.to_bits() == bx1.to_bits()
                    && ay1.to_bits() == by1.to_bits()
                    && ax2.to_bits() == bx2.to_bits()
                    && ay2.to_bits() == by2.to_bits()
        ),
        Easing::Steps(na, pa) => matches!(b, Easing::Steps(nb, pb) if na == nb && pa == pb),
        Easing::Piecewise(sa) => matches!(
            b,
            Easing::Piecewise(sb)
                if sa.len() == sb.len()
                    && (std::ptr::eq(sa.as_ptr(), sb.as_ptr())
                        || sa.iter().zip(sb.iter()).all(|(&[ax, ay], &[bx, by])| {
                            ax.to_bits() == bx.to_bits() && ay.to_bits() == by.to_bits()
                        }))
        ),
    }
}

fn velocity_bits_eq(a: Velocity, b: Velocity) -> bool {
    match a {
        Velocity::Inherit => matches!(b, Velocity::Inherit),
        Velocity::Zero => matches!(b, Velocity::Zero),
        Velocity::Uniform(va) => matches!(b, Velocity::Uniform(vb) if va.to_bits() == vb.to_bits()),
    }
}

#[cfg(test)]
fn motion_pair_cache_counts() -> (usize, usize) {
    MOTION_PAIR_CACHE
        .try_with(|cell| {
            let cache = cell.borrow();
            (usize::from(cache.instant.is_some()), cache.slots.iter().flatten().count())
        })
        .unwrap_or((0, 0))
}

#[cfg(test)]
fn with_motion_pair_cache_borrowed<R>(f: impl FnOnce() -> R) -> R {
    MOTION_PAIR_CACHE.with(|cell| {
        let _guard = cell.borrow_mut();
        f()
    })
}

#[cfg(test)]
#[path = "motion_cache_tests.rs"]
mod tests;
