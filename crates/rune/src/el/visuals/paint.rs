//! Paint builders: fill, corners, borders, shadows, gradients, shapes, clips, opacity, blur and compositing.

use super::*;

impl El {
    #[inline]
    pub fn fill(mut self, c: Color) -> Self {
        self.set_fill(c);
        self
    }

    /// [`El::fill`] in place.
    #[inline]
    pub fn set_fill(&mut self, c: Color) -> &mut Self {
        self.vis.fill = c;
        self
    }

    #[inline]
    pub fn radius(mut self, r: f32) -> Self {
        self.set_radius(r);
        self
    }

    /// [`El::radius`] in place.
    #[inline]
    pub fn set_radius(&mut self, r: f32) -> &mut Self {
        self.vis.set_radii([r; 4]);
        self
    }

    /// Round the corners with Apple's continuous curve (`CALayerCornerCurve.continuous`, SwiftUI's
    /// `.continuous` style), which eases into the straight edges over about 1.53 times the radius
    /// instead of meeting them at a circular arc. Applies to the fill, border, image, outline,
    /// `clip_rounded` and system material; shadows keep circular corners, like a CALayer
    /// shadow from a `CGPath(roundedRect:)`.
    pub fn continuous_corners(mut self) -> Self {
        self.vis_flags.set(VisualFlags::CONTINUOUS_CORNERS, true);
        self
    }

    /// Per-corner radius: top-left, top-right, bottom-right, bottom-left.
    pub fn corners(mut self, r: [f32; 4]) -> Self {
        self.vis.set_radii(r);
        self
    }

    /// A ring `width` points wide just inside the border box, following the corner radii, as a
    /// CSS `border` draws with `box-sizing: border-box`. It takes no layout space and draws over
    /// the fill, which runs under it to the outer edge, so a translucent border on a filled box
    /// shows the fill through it, as in CSS. Inset [`Self::box_shadow`]s draw between the two,
    /// inside the ring. The width snaps to device pixels as a CSS border's does: under one pixel
    /// it draws one, above that it floors to whole pixels. For a ring at its exact fractional
    /// width, as CSS `box-shadow: inset 0 0 0 0.5px` draws, use an inset [`Self::box_shadow`]
    /// with that spread.
    #[inline]
    pub fn border(mut self, width: f32, c: Color) -> Self {
        self.set_border(width, c);
        self
    }

    /// [`El::border`] in place.
    #[inline]
    pub fn set_border(&mut self, width: f32, c: Color) -> &mut Self {
        self.vis.set_border(width, c);
        if let Some(cold) = self.vis.cold.get_mut_if_some() {
            cold.border_bottom = None;
            cold.border_sides = None;
        }
        self
    }

    /// A border with its own width on each side, `[top, right, bottom, left]` points, in one
    /// colour, as CSS `border-top`, `border-right`, `border-bottom` and `border-left` draw: a
    /// zero side draws nothing, and the ring follows the corner radii, narrowing round a corner
    /// from one side's width to the other's. Drawn like [`Self::border`], over the fill and
    /// taking no layout space, with each width snapped to device pixels the same way. So a
    /// `border-bottom: 0.5px` hairline is `.border_sides([0.0, 0.0, 0.5, 0.0], c)`, its one
    /// device pixel the box's last row. Dashes and gradients draw the widest side all round.
    /// Replaces any `border`, and `border` replaces it.
    pub fn border_sides(mut self, widths: [f32; 4], c: Color) -> Self {
        let widths = widths.map(|w| if w.is_finite() { w.max(0.0) } else { 0.0 });
        self.vis.set_border(widths.into_iter().fold(0.0, f32::max), c);
        let uniform = widths.iter().all(|&w| w == widths[0]);
        if !uniform || self.vis.cold.get_mut_if_some().is_some() {
            let cold = self.vis.cold_mut();
            cold.border_bottom = None;
            cold.border_sides = (!uniform).then_some(widths);
        }
        self
    }

    /// Makes this element's [`Self::border`] or [`Self::border_sides`] take room in layout, as a
    /// CSS border does: its padding and content lay out inside it, each side as wide as it
    /// draws, snapped as Chromium snaps a border width to device pixels. So a
    /// `border-bottom: 0.5px` row is one whole device pixel taller at any scale (0.8 points at
    /// 1.25x), and a stack of them ends where a web page's does.
    pub fn border_layout(mut self) -> Self {
        self.vis.cold_mut().border_layout = true;
        self
    }

    /// Draws a colour icon (one whose body names its own colours, such as a file-type badge) as
    /// its silhouette in this element's colour, as an SVG mask of the icon filled with
    /// `currentColor` draws it (`@opencode/ui` FileIcon's `mono`): a file tab's badge in one
    /// colour until the tab is selected or hovered. A monochrome icon draws as it always does.
    pub fn icon_one_color(mut self) -> Self {
        self.vis.cold_mut().icon_one_color = true;
        self
    }

    /// Multiplies the SVG `stroke-width` of every stroked element in an [`icon`]
    /// by `scale` (default `1.0`), keeping strokes optically balanced across small and large
    /// sizes. Applies to monochrome, animated monochrome, and multi-colour SVG icons; non-finite
    /// or non-positive values fall back to `1.0`.
    pub fn icon_stroke_scale(mut self, scale: f32) -> Self {
        let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        if s != 1.0 || !self.vis.cold.is_empty() {
            self.vis.cold_mut().icon_stroke_scale = s;
        }
        self
    }

    /// Sets the animation sampling frequency in Hz for a monochrome animated SVG [`icon`] on this
    /// element (default `30.0` Hz; [`Cycle::DISPLAY_RATE`](crate::Cycle::DISPLAY_RATE) / `0.0`
    /// follows the display refresh rate while motion is active, still respecting
    /// [`App::ambient_fps`](crate::App::ambient_fps) when unsteered and skipping atlas writes when
    /// quantized pixels are unchanged).
    ///
    /// Positive finite values clamp to at least `1.0` Hz and keep timer-paced wakes with forward
    /// pixel-change probing; zero, non-positive, and non-finite values select display-rate
    /// sampling. On a text element with pills or inline icons, this also sets the fallback rate
    /// for any pill or inline icon that does not set its own.
    pub fn icon_anim_fps(mut self, fps: f32) -> Self {
        let rate = crate::AnimRate::from_fps(fps);
        if rate != crate::AnimRate::ICON_DEFAULT || !self.vis.cold.is_empty() {
            self.vis.cold_mut().icon_anim_rate = rate;
        }
        self
    }

    /// Configures application-controlled playback for a monochrome animated SVG [`icon`] on this
    /// element: play, pause, speed (including reverse `< 0.0`), loop mode (`Once`, `Loop`,
    /// `PingPong`), restart tokens, and explicit progress or timestamp seeks.
    ///
    /// Composes cleanly with [`El::icon_anim_fps`] and [`El::live_icon_progress`] (which takes
    /// precedence while bound). Under reduced motion, automatic playback pauses at rest (or snaps
    /// to its target endpoint when [`AnimPlayback::snap_on_reduced_motion`](crate::AnimPlayback::snap_on_reduced_motion) is set), while
    /// explicit progress and seconds seeks are always honored. On a text element with pills or
    /// inline icons, this also sets the fallback playback for any pill or inline icon that does
    /// not set its own.
    pub fn icon_playback(mut self, playback: crate::AnimPlayback) -> Self {
        if playback != crate::AnimPlayback::AUTO || !self.vis.cold.is_empty() {
            self.vis.cold_mut().icon_playback = playback;
        }
        self
    }

    /// Holds a monochrome animated SVG [`icon`] at normalized `progress` in `0.0..=1.0` of its
    /// clip duration (shorthand for `self.icon_playback(AnimPlayback::progress(progress))`).
    /// For 120 Hz zero-rebuild scrubbing from a handler, see [`El::live_icon_progress`].
    pub fn icon_progress(self, progress: f32) -> Self {
        self.icon_playback(crate::AnimPlayback::progress(progress))
    }

    /// A border whose colour runs from `top` at the top edge to `bottom` at the bottom edge,
    /// e.g. a top-lit hairline rim. Drawn like [`El::border`], inside the box over the fill.
    /// Replaces any `border`, and `border` replaces it.
    pub fn border_gradient(mut self, width: f32, top: Color, bottom: Color) -> Self {
        self.vis.set_border(width, top);
        let cold = self.vis.cold_mut();
        cold.border_bottom = Some(bottom);
        cold.border_sides = None;
        self
    }

    /// Dashes the border (`border` or `border_gradient`): `dash` points on, `gap` points off,
    /// with butt ends, along the ring's centre line, round the corners too. The pattern starts
    /// with a dash where the top edge leaves the top-left corner and runs clockwise. The period
    /// stretches or shrinks a little so a whole number of dashes fits, and the last gap meets the
    /// first dash cleanly. The fill shows through the gaps, and the dashes draw over it as a
    /// solid border does. A zero `dash` or `gap` keeps the border solid.
    pub fn border_dash(mut self, dash: f32, gap: f32) -> Self {
        let valid = dash.is_finite() && gap.is_finite() && dash > 0.0 && gap > 0.0;
        let v = valid.then_some([dash, gap]);
        if v.is_some() || !self.vis.cold.is_empty() {
            self.vis.cold_mut().border_dash = v;
        }
        self
    }

    /// Starts the dash pattern `phase` points into itself (SwiftUI's `dashPhase`), so growing it
    /// marches the dashes anticlockwise. A phase of `dash + gap` is one whole period. It is
    /// applied as given every frame and never springs (a spring would run a wrapped phase
    /// backwards), so drive it from a clock for marching ants.
    pub fn border_dash_phase(mut self, phase: f32) -> Self {
        let p = if phase.is_finite() { phase } else { 0.0 };
        if p != 0.0 || !self.vis.cold.is_empty() {
            self.vis.cold_mut().border_dash_phase = p;
        }
        self
    }

    /// An outer drop shadow offset by `(0, y)` with CSS `blur` radius (`blur = 2σ`; pass
    /// `2.0 * r` to match `CALayer.shadowRadius`). Springs like [`Self::box_shadow`].
    /// Unfilled boxes (`alpha == 0`) glow across their full rect; see [`Self::shadow_outside`].
    pub fn shadow(mut self, y: f32, blur: f32, color: Color) -> Self {
        self.vis.cold_mut().shadows.push(Shadow { y, blur, color, ..Shadow::default() });
        self
    }

    /// A full box shadow (offset, spread, inset), e.g. one layer of a CSS elevation token.
    /// `s.blur` follows CSS (`blur = 2σ`, twice `CALayer.shadowRadius`). The first four
    /// shadows spring: a change to one's offset, blur or spread moves on the element's layout
    /// spring and its colour on the colour spring, so a pressed card's shadow tightens as it
    /// sinks. Under Reduce Motion, and in an instant transaction, the geometry lands at once.
    /// Translucent fills leave the interior clear; unfilled boxes keep the full rect for glows
    /// unless [`Self::shadow_outside`] is set.
    pub fn box_shadow(mut self, s: Shadow) -> Self {
        self.vis.cold_mut().shadows.push(s);
        self
    }

    /// Clip outer shadows ([`Self::shadow`], [`Self::box_shadow`], [`Self::stuck_shadow`]) to
    /// outside the border box even when unfilled (`alpha == 0`), matching CSS `box-shadow` (inset
    /// shadows are unaffected; translucent and dimmed fills already leave the interior clear).
    /// Honours [`Self::continuous_corners`] with a single clamped corner radius; slanted boxes
    /// ([`Self::slant`]) do not cut an interior hole.
    pub fn shadow_outside(mut self) -> Self {
        self.vis.cold_mut().shadow_outside = true;
        self
    }

    /// A vertical gradient from `top` to `bottom` painted over the fill (CSS `linear-gradient(180deg, ..)`).
    pub fn gradient(mut self, top: Color, bottom: Color) -> Self {
        self.vis.cold_mut().gradient = Some(Box::new([top, bottom]));
        self
    }

    /// A radial gradient painted over the fill and clipped to the element's rounded corners.
    ///
    /// `center` is in normalized element coordinates (`[0.5, 0.5]` is the centre, `[0.0, 0.0]` top-left).
    /// `radius` is in points (`f32` for a circle or `[rx, ry]` for an ellipse).
    /// `stops` are up to 16 `(position, color)` pairs along `0.0..=1.0` from `center` (`0.0`) to
    /// `radius` (`1.0`). The first 8 stops' colours spring in Oklab when changed; all interpolate
    /// in premultiplied colour across the quad, matching [`El::gradient`].
    pub fn radial_gradient(
        mut self,
        center: [f32; 2],
        radius: impl Into<RadialRadius>,
        stops: impl AsRef<[(f32, Color)]>,
    ) -> Self {
        let [rx, ry] = radius.into().0;
        let valid = center[0].is_finite()
            && center[1].is_finite()
            && rx.is_finite()
            && ry.is_finite()
            && rx > 0.0
            && ry > 0.0;
        let r = valid
            .then(|| normalize_gradient_stops(GradientGeometry::Radial { center, radius: [rx, ry] }, stops.as_ref()))
            .flatten()
            .map(Box::new);
        if r.is_some() || !self.vis.cold.is_empty() {
            self.vis.cold_mut().radial = r;
        }
        self
    }

    /// A linear gradient at `angle` radians (CSS convention: `0.0` is bottom-to-top, `PI / 2` is
    /// left-to-right, `PI` is top-to-bottom like [`El::gradient`]) with up to 16 stops, painted over
    /// the fill: enough for the eased gradients CSS writes as a stop list, such as a scrim that
    /// fades out on an easing curve (`linear-gradient(180deg, bg 0%, … 16 stops …, transparent)`).
    pub fn linear_gradient(mut self, angle: f32, stops: impl AsRef<[(f32, Color)]>) -> Self {
        let r = angle
            .is_finite()
            .then(|| normalize_gradient_stops(GradientGeometry::Linear { angle }, stops.as_ref()))
            .flatten()
            .map(Box::new);
        if r.is_some() || !self.vis.cold.is_empty() {
            self.vis.cold_mut().radial = r;
        }
        self
    }

    /// A conic (sweep) gradient painted over the fill and clipped to the element's rounded
    /// corners, matching CSS `conic-gradient(from <from_angle>rad at <cx>% <cy>%, ...)`.
    ///
    /// `center` is in normalized element coordinates (`[0.5, 0.5]` is the centre, `[0.0, 0.0]`
    /// top-left). `from_angle` is in radians following CSS convention: `0.0` starts at 12 o'clock
    /// and sweeps clockwise (`FRAC_PI_2` at 3 o'clock, `PI` at 6 o'clock, `3 * FRAC_PI_2` at 9
    /// o'clock), matching [`El::linear_gradient`]. `from_angle` is applied directly every frame
    /// without springing (like [`El::border_dash_phase`]), so wrapping past `TAU` never springs
    /// backwards. `stops` are up to 16 `(position, color)` pairs along `0.0..=1.0` around one
    /// full turn. The first 8 stops' colours spring in Oklab when changed; all interpolate in
    /// premultiplied colour across the quad, matching [`El::radial_gradient`] and
    /// [`El::linear_gradient`].
    pub fn conic_gradient(
        mut self,
        center: [f32; 2],
        from_angle: f32,
        stops: impl AsRef<[(f32, Color)]>,
    ) -> Self {
        let valid = center[0].is_finite() && center[1].is_finite() && from_angle.is_finite();
        let r = valid
            .then(|| {
                normalize_gradient_stops(
                    GradientGeometry::Conic { center, from_angle },
                    stops.as_ref(),
                )
            })
            .flatten()
            .map(Box::new);
        if r.is_some() || !self.vis.cold.is_empty() {
            self.vis.cold_mut().radial = r;
        }
        self
    }

    /// Paints `shape` (strokes and fills in this element's points, origin top-left) over the
    /// fill and under any text. It does not affect layout or hit testing.
    pub fn shape(mut self, shape: Shape) -> Self {
        let sh = (!shape.is_empty()).then(|| Rc::new(shape));
        if sh.is_some() || !self.vis.cold.is_empty() {
            let cold = self.vis.cold_mut();
            cold.shape = sh;
            cold.shape_builder = None;
        }
        self
    }

    /// Paints a [`Shape`] built from the element's laid-out size `[width, height]` (in points)
    /// and the window's device `scale` on the frame the element is painted, over the fill and
    /// under any text. It does not affect layout or hit testing.
    ///
    /// Unlike [`Shape::view_box`], this lets you anchor geometry to the box's right or bottom
    /// edge or adapt stroke widths and element counts to the laid-out size without stretching,
    /// and without a one-frame layout-callback delay (including inside [`El::virtual_rows`]).
    /// Combine with [`Shape::rect`], [`Shape::rounded_rect`], or [`Shape::rounded_rect_corners`]
    /// so axis-aligned bars and boxes snap to device pixels in window space like box elements
    /// while preserving scroll-shifted paint reuse.
    pub fn shape_with(mut self, build: impl Fn([f32; 2], f32) -> Shape + 'static) -> Self {
        let cold = self.vis.cold_mut();
        cold.shape = None;
        cold.shape_builder = Some(Rc::new(crate::el::visual::ShapeBuilder::new(build)));
        self
    }

    /// Like [`Self::shape_with`], re-building whenever `(size, scale)` **or** the passive `rev`
    /// counter changes, and handing back the previously cached, cleared [`Shape`] buffer so
    /// steady-state updates reuse its operation storage without allocating.
    ///
    /// Mutating `rev` is strictly passive: it carries no waker, never schedules a frame, never
    /// sets `animating`, never dirties the view, and never triggers layout. Quiet/speculative
    /// idle frame comparisons hold the last painted revision so a pending `rev` bump alone never
    /// turns an `Unchanged` frame into `Drawn`. On the next real drawn frame, only this leaf
    /// (its ancestor path and any enclosing [`El::cache`] layer) repaints while sibling subtrees
    /// stay reused.
    ///
    /// Callers must advance `rev` monotonically whenever the underlying data changes (never reuse
    /// an earlier revision number for different geometry) and must not mutate `rev` from inside
    /// `build`.
    pub fn shape_with_rev(
        mut self,
        rev: Rc<std::cell::Cell<u64>>,
        build: impl Fn([f32; 2], f32, Shape) -> Shape + 'static,
    ) -> Self {
        let cold = self.vis.cold_mut();
        cold.shape = None;
        cold.shape_builder = Some(Rc::new(crate::el::visual::ShapeBuilder::new_rev(rev, build)));
        self
    }

    /// Paints a live, thread-safe [`LiveShape`](crate::LiveShape) over the element's fill and
    /// under any text, updating without rebuilding or laying out the view.
    ///
    /// Calling [`LiveShape::set`](crate::LiveShape::set) or
    /// [`LiveShape::update`](crate::LiveShape::update) (from a
    /// [`Tx::live_only`](crate::Tx::live_only) handler or any background thread) wakes idle
    /// windows and overlays, invalidates only this leaf (its ancestor path and any enclosing
    /// [`El::cache`] layer), and leaves sibling subtrees reused.
    pub fn live_shape(mut self, shape: &crate::LiveShape) -> Self {
        let cold = self.vis.cold_mut();
        cold.shape = None;
        cold.shape_builder = Some(Rc::new(crate::el::visual::ShapeBuilder::new_live_shape(shape.clone())));
        self
    }

    /// Like [`Self::shape_with_rev`], re-building whenever `(size, scale)` **or** `rev` changes
    /// with a cleared, capacity-recycled [`Shape`] buffer, except **active**: calling
    /// [`LiveRev::bump`](crate::LiveRev::bump) (from a [`Tx::live_only`](crate::Tx::live_only)
    /// handler or any background thread) wakes idle windows and overlays instead of holding
    /// across quiet frames.
    ///
    /// Only this leaf (its ancestor path and any enclosing [`El::cache`] layer) repaints while
    /// sibling subtrees stay reused. Do not call [`LiveRev::bump`](crate::LiveRev::bump) from
    /// inside `build`.
    pub fn shape_with_live(
        mut self,
        rev: &crate::LiveRev,
        build: impl Fn([f32; 2], f32, Shape) -> Shape + 'static,
    ) -> Self {
        let cold = self.vis.cold_mut();
        cold.shape = None;
        cold.shape_builder = Some(Rc::new(crate::el::visual::ShapeBuilder::new_live_rev(rev.clone(), build)));
        self
    }

    /// A ring `offset` points outside the border box (CSS `outline` + `outline-offset`). Width
    /// and offset snap to device pixels as [`Self::border`]'s width does.
    pub fn outline(mut self, width: f32, offset: f32, color: Color) -> Self {
        self.vis.cold_mut().outline = Some(Outline { width, offset, color });
        self
    }

    #[inline]
    pub fn opacity(mut self, o: f32) -> Self {
        self.set_opacity(o);
        self
    }

    /// [`El::opacity`] in place.
    #[inline]
    pub fn set_opacity(&mut self, o: f32) -> &mut Self {
        self.vis.opacity = o;
        self
    }

    /// Gaussian blur of the completed subtree, in points (standard deviation). Zero has no
    /// filter cost. The renderer caps sigma at 64 device pixels; bounds grow by three sigma.
    pub fn blur(mut self, sigma: f32) -> Self {
        let sigma = sigma.max(0.0);
        if sigma != 0.0 || !self.vis.cold.is_empty() {
            self.vis.cold_mut().blur = sigma;
        }
        self
    }

    /// Override the blur target's curve. Ordinary changes use the element's motion spring.
    pub fn blur_motion(mut self, anim: impl Into<Anim>) -> Self {
        self.vis.cold_mut().blur_motion = Some(Box::new(anim.into()));
        self
    }

    /// Brightness filter multiplier for this element and its subtree, matching CSS
    /// `filter: brightness(factor)` in sRGB space: `1.0` leaves colours unchanged, `0.0` turns
    /// painted RGB black while preserving alpha, and values above `1.0` brighten and clamp each
    /// channel to `1.0`. Negative values clamp to `0.0`; non-finite values reset to `1.0`.
    /// Nested brightness multipliers compose multiplicatively. Changes animate on the element's
    /// colour spring (override with [`Self::brightness_motion`]).
    ///
    /// Applies to painted colours across fills, borders, gradients, shadows, text, monochrome
    /// icons, vector shapes, outlines and tinted images with zero offscreen layer overhead;
    /// untinted raster images and native video surfaces pass through unchanged.
    ///
    /// ```
    /// use rune::{el, oklch};
    /// let bright = el().fill(oklch(0.6, 0.15, 240.0)).brightness(1.25);
    /// # let _ = bright;
    /// ```
    pub fn brightness(mut self, factor: f32) -> Self {
        let b = if factor.is_finite() { factor.max(0.0) } else { 1.0 };
        if b != 1.0 || !self.vis.cold.is_empty() {
            self.vis.cold_mut().brightness = b;
        }
        self
    }

    /// Override the curve [`Self::brightness`] changes on. Ordinary changes use the element's
    /// colour motion spring.
    pub fn brightness_motion(mut self, anim: impl Into<Anim>) -> Self {
        self.vis.cold_mut().brightness_motion = Some(Box::new(anim.into()));
        self
    }

    /// Dim each paint leaf in the currently built subtree, independently. Unlike `opacity`,
    /// overlapping draws retain their individual coverage and no group layer is introduced. A
    /// box with a solid fill still fades as `opacity` would: its outer shadows stay outside it
    /// and its fill and gradient fade as one.
    /// Call after adding children. Useful for static disabled styling; animation and hit-test
    /// opacity still belong to `opacity` / `live_opacity`.
    pub fn dim(mut self, alpha: f32) -> Self {
        fn apply(e: &mut El, alpha: f32) {
            e.expand_memo();
            if alpha < 1.0 || !e.vis.cold.is_empty() {
                e.vis.cold_mut().paint_alpha *= alpha;
            }
            for child in &mut e.children { apply(child, alpha); }
        }
        apply(&mut self, alpha.clamp(0.0, 1.0));
        self
    }

    /// Fade the whole subtree as one composited layer, like CSS `opacity`: a label over its
    /// button's fill shows the fill as it is, not faded through, and overlapping children don't
    /// show through each other. Static, as [`Self::dim`] is: a change lands at once, and
    /// animation and hit-test opacity still belong to `opacity` / `live_opacity`. Only an
    /// element below 1 whose paint overlaps (children, or more than one paint of its own) draws
    /// offscreen; anything else just takes the alpha. Repeated calls multiply. Inspection tools
    /// read the composed product via [`ElementInfo::layer_opacity`](crate::ElementInfo::layer_opacity)
    /// (and `layerOpacity` in `--tree` JSON).
    pub fn layer_opacity(mut self, alpha: f32) -> Self {
        let alpha = alpha.clamp(0.0, 1.0);
        if alpha < 1.0 || !self.vis.cold.is_empty() {
            self.vis.cold_mut().layer_opacity *= alpha;
        }
        self
    }

    /// Add children's premultiplied colours while a direct child is between opacity 0 and 1.
    /// Give two overlaid states opacity `1-t` and `t` for a dissolve without a midpoint alpha dip.
    /// Put a shared background outside this scope; its own paint also participates in addition.
    /// At rest (all direct children at 0 or 1), draw normally without a dissolve layer. Overlapping
    /// opaque states therefore use source-over at rest; this API is for replacing states.
    pub fn dissolve(mut self) -> Self {
        self.vis_flags.set(VisualFlags::PLUS_LIGHTER, true);
        self
    }

    /// Rasterize this subtree once into an offscreen texture when settled and composite that
    /// texture until the subtree's draw output changes, including while an ancestor's
    /// [`live_offset`](Self::live_offset) or [`live_scale`](Self::live_scale) moves it. While a
    /// spring, transition, or effect slot inside the subtree is active, it draws live and
    /// re-caches once settled.
    pub fn cache(mut self) -> Self {
        self.vis_flags.set(VisualFlags::CACHE, true);
        self
    }

    /// Cache this subtree like [`Self::cache`], also mixing `key` into its invalidation signature.
    pub fn cache_key(mut self, key: u64) -> Self {
        self.vis_flags.set(VisualFlags::CACHE, true);
        self.vis.cold_mut().cache_key = Some(key);
        self
    }

    /// Tags this element's instances (and its descendants', until one sets its own) for a
    /// compositor: `Runtime::marks` runs parallel to `Runtime::instances`.
    pub fn mark(mut self, mark: u32) -> Self {
        if mark != 0 || !self.vis.cold.is_empty() {
            self.vis.cold_mut().mark = mark;
        }
        self
    }

    /// Clamps a soft-clip fade width to `[0.0, 65504.0]`, normalizing `NaN` and `-0.0` to `0.0`.
    #[inline]
    fn clamp_clip_fade(w: f32) -> f32 {
        if w <= 0.0 || w.is_nan() { 0.0 } else { w.min(65504.0) }
    }

    /// Negated [`Self::clamp_clip_fade`] tagging linear ramps while keeping `0.0` positive.
    #[inline]
    fn neg_clip_fade(w: f32) -> f32 {
        let c = Self::clamp_clip_fade(w);
        if c == 0.0 { 0.0 } else { -c }
    }

    /// A scroll area's wrapper passes its clip to the viewport, beside which it draws the bar.
    fn set_clip_with_axes(&mut self, clip: [f32; 4], axes: crate::el::ClipAxes) {
        let cold = if self.vis.clip_to_content
            && let Some(viewport) = self.children.first_mut()
        {
            viewport.vis.cold_mut()
        } else {
            self.vis.cold_mut()
        };
        cold.clip = Some(clip);
        cold.clip_axes = axes;
    }

    /// Clip children to this box with soft gradient edges (never a hard crop).
    #[inline]
    pub fn clip_soft(mut self, fade: f32) -> Self {
        self.set_clip_soft(fade);
        self
    }

    /// [`El::clip_soft`] in place.
    pub fn set_clip_soft(&mut self, fade: f32) -> &mut Self {
        self.set_clip_with_axes([fade; 4], crate::el::ClipAxes::Both);
        self
    }

    /// Clip children strictly horizontally (`left..right`) to this element's presented box while
    /// inheriting vertical clip bounds from the enclosing ancestor (CSS `overflow-x: clip;
    /// overflow-y: visible`). Preserves glyph ascenders, descenders, underlines, and focus rings
    /// without extra vertical padding or offscreen layers on the common path. If this clip cuts
    /// through an enclosing [`Self::clip_rounded`] / [`Self::clip_corners`] corner square, paint
    /// isolates a layer to preserve the rounded corner centres (clips strictly inside the central
    /// strip stay unisolated). Scroll viewports always clip both axes to their viewport rect.
    #[inline]
    pub fn clip_x(mut self) -> Self {
        self.set_clip_with_axes([0.0; 4], crate::el::ClipAxes::X);
        self
    }

    /// Clip children strictly horizontally with symmetrical eased soft fade ramps of `width`
    /// points on both left and right edges while inheriting vertical bounds from the enclosing
    /// clip. See [`Self::clip_fade_x_edges`] for independent edge widths.
    #[inline]
    pub fn clip_fade_x(self, width: f32) -> Self {
        self.clip_fade_x_edges(width, width)
    }

    /// Clip children strictly horizontally with independent eased soft fade widths (`left`,
    /// `right`, in points; mirrors in right-to-left containers) while inheriting vertical bounds
    /// from the enclosing clip. Non-positive and `NaN` widths produce a crisp anti-aliased edge.
    #[inline]
    pub fn clip_fade_x_edges(mut self, left: f32, right: f32) -> Self {
        self.set_clip_with_axes(
            [Self::clamp_clip_fade(left), 0.0, Self::clamp_clip_fade(right), 0.0],
            crate::el::ClipAxes::X,
        );
        self
    }

    /// [`Self::clip_fade_x_edges`] with linear ramps (matching [`Self::clip_fade_linear`]): alpha
    /// falls linearly from opaque `width` points inside each horizontal edge to transparent at the
    /// edge, while inheriting vertical bounds from the enclosing clip.
    #[inline]
    pub fn clip_fade_x_linear(mut self, left: f32, right: f32) -> Self {
        self.set_clip_with_axes([Self::neg_clip_fade(left), 0.0, Self::neg_clip_fade(right), 0.0], crate::el::ClipAxes::X);
        self
    }

    /// Clip children strictly vertically (`top..bottom`) to this element's presented box while
    /// inheriting horizontal clip bounds from the enclosing ancestor (CSS `overflow-x: visible;
    /// overflow-y: clip`). Scroll viewports always clip both axes to their viewport rect.
    #[inline]
    pub fn clip_y(mut self) -> Self {
        self.set_clip_with_axes([0.0; 4], crate::el::ClipAxes::Y);
        self
    }

    /// Clip this element and its descendants to its presented rounded rectangle. Follows
    /// [`El::corners`] and [`El::continuous_corners`] when set on this element; otherwise rounds
    /// all four corners by `radius` points (capped at half the shorter edge). Filters run before
    /// this mask. Nested masks intersect without moving either rectangle's corners; complex
    /// intersections use a layer. Hit testing uses the rectangular clip bounds, including visually
    /// clipped corner areas.
    pub fn clip_rounded(mut self, radius: f32) -> Self {
        let cold = self.vis.cold_mut();
        cold.clip_corners = None;
        cold.clip_radius = Some(radius.max(0.0));
        self
    }

    /// Clip this element and its descendants to its presented rectangle with per-corner radii
    /// `[top_left, top_right, bottom_right, bottom_left]` in points, capped at half the shorter
    /// edge and following [`El::continuous_corners`]. Unlike [`El::clip_rounded`], ignores the
    /// element's paint radii. Hit testing still uses the rectangular clip bounds.
    pub fn clip_corners(mut self, radii: [f32; 4]) -> Self {
        let clamped = radii.map(|r| r.max(0.0));
        let cold = self.vis.cold_mut();
        cold.clip_corners = Some(clamped);
        cold.clip_radius = Some(clamped.into_iter().fold(0.0, f32::max));
        self
    }

    /// Clamps this element's rounded clip mask ([`Self::clip_rounded`], [`Self::clip_corners`])
    /// along the scrolling axes of its nearest scroll viewport ancestor, so an inner card's
    /// rounded corners stay aligned with the stationary viewport edges while its rows scroll.
    #[doc(hidden)]
    pub fn clip_in_scroll(mut self) -> Self {
        self.vis.cold_mut().clip_in_scroll = true;
        self
    }

    /// Punch a round hole through this element and everything it and its descendants draw: clear
    /// within `inner` points of `center` (points from the element's top-left, which may lie
    /// outside it), whole from `outer` points, and ramping linearly between, as CSS
    /// `mask-image: radial-gradient(circle at x y, transparent inner, black outer)` does. Equal
    /// radii cut an anti-aliased edge. Room for a badge over an avatar's corner:
    /// `.cutout_circle([16.0, 0.0], 4.0, 5.0)` under a 6 point dot at the corner. The subtree
    /// draws in an isolated layer, whose composite cuts the hole; hit testing ignores it.
    /// Replaces any circular cutouts already on this element; use [`Self::cutout_circles`] to
    /// punch several holes.
    pub fn cutout_circle(mut self, center: [f32; 2], inner: f32, outer: f32) -> Self {
        let inner = inner.max(0.0);
        let cutouts = &mut self.vis.cold_mut().cutouts;
        cutouts.clear();
        cutouts.push([center[0], center[1], inner, outer.max(inner)]);
        self
    }

    /// Punch several round holes through this element and everything it and its descendants draw,
    /// intersecting their alpha masks as CSS `mask-image` layers with `mask-composite: intersect`
    /// do. Each `(center, inner, outer)` tuple follows [`Self::cutout_circle`]; non-finite
    /// entries are skipped. Calling this more than once appends to earlier cutouts on this
    /// element (including one set by [`Self::cutout_circle`]); each additional hole adds one
    /// nested isolated layer pass. Hit testing ignores cutouts.
    ///
    /// ```no_run
    /// # use rune::{Color, el};
    /// let ticket = el().size(200.0, 80.0).fill(Color::WHITE).cutout_circles([
    ///     ([0.0, 40.0], 7.0, 8.0),
    ///     ([200.0, 40.0], 7.0, 8.0),
    /// ]);
    /// ```
    pub fn cutout_circles(mut self, circles: impl IntoIterator<Item = ([f32; 2], f32, f32)>) -> Self {
        let mut iter = circles
            .into_iter()
            .filter(|&(c, inner, outer)| {
                c[0].is_finite() && c[1].is_finite() && inner.is_finite() && outer.is_finite()
            })
            .peekable();
        if iter.peek().is_some() {
            let cutouts = &mut self.vis.cold_mut().cutouts;
            for (center, inner, outer) in iter {
                let inner = inner.max(0.0);
                cutouts.push([center[0], center[1], inner, outer.max(inner)]);
            }
        }
        self
    }

    /// Soft clip with a fade width per side (left, top, right, bottom).
    pub fn clip_fade(mut self, left: f32, top: f32, right: f32, bottom: f32) -> Self {
        self.set_clip_with_axes([left, top, right, bottom].map(Self::clamp_clip_fade), crate::el::ClipAxes::Both);
        self
    }

    /// [`Self::clip_fade`] with linear ramps: alpha falls in proportion to distance, from whole
    /// `width` in from each side to nothing at it, rather than easing at both ends. A mask that
    /// runs straight into an edge, such as a transcript fading into the top of a composer.
    pub fn clip_fade_linear(mut self, left: f32, top: f32, right: f32, bottom: f32) -> Self {
        self.set_clip_with_axes([left, top, right, bottom].map(Self::neg_clip_fade), crate::el::ClipAxes::Both);
        self
    }

    /// Multiplies this element and its entire subtree's premultiplied alpha by a linear gradient
    /// evaluated over the element's laid-out box.
    ///
    /// `angle` is in radians following CSS convention (matching [`Self::linear_gradient`]): `0.0`
    /// runs bottom-to-top, `FRAC_PI_2` runs left-to-right, and `PI` runs top-to-bottom. Mirrors
    /// horizontally in right-to-left containers. `stops` are up to 16 `(position, alpha)` pairs in
    /// `0.0..=1.0` (sorted stably so coincident positions form hard steps). `NaN` stops are skipped,
    /// infinite positions/alphas clamp to `0.0..=1.0`, and a non-finite `angle`, empty stop list,
    /// or uniformly opaque (`1.0`) mask is a zero-cost no-op that clears any previous mask without
    /// allocating an offscreen layer.
    pub fn mask_linear(mut self, angle: f32, stops: impl AsRef<[(f32, f32)]>) -> Self {
        self.set_mask_linear(angle, stops);
        self
    }

    /// [`El::mask_linear`] in place.
    pub fn set_mask_linear(&mut self, angle: f32, stops: impl AsRef<[(f32, f32)]>) -> &mut Self {
        let mask = normalize_alpha_mask_stops(angle, stops.as_ref()).map(Box::new);
        if mask.is_some() || !self.vis.cold.is_empty() {
            self.vis.cold_mut().mask = mask;
        }
        self
    }

    /// Fades this element and its subtree horizontally at the start and end edges using normalized
    /// box fractions in `0.0..=1.0` (e.g. `.mask_fade_x(0.1, 0.1)` for a carousel row). Mirrors in
    /// right-to-left containers; zero/negative/NaN widths on both sides are a zero-cost no-op.
    pub fn mask_fade_x(self, start: f32, end: f32) -> Self {
        match edge_fade_stops(start, end) {
            Some((stops, len)) => self.mask_linear(std::f32::consts::FRAC_PI_2, &stops[..len]),
            None => self.clear_mask(),
        }
    }

    /// Fades this element and its subtree vertically at the top and bottom edges using normalized
    /// box fractions in `0.0..=1.0`. Zero/negative/NaN widths on both sides are a zero-cost no-op.
    pub fn mask_fade_y(self, top: f32, bottom: f32) -> Self {
        match edge_fade_stops(top, bottom) {
            Some((stops, len)) => self.mask_linear(std::f32::consts::PI, &stops[..len]),
            None => self.clear_mask(),
        }
    }

    /// Removes any linear alpha mask set by [`Self::mask_linear`], [`Self::mask_fade_x`], or
    /// [`Self::mask_fade_y`]. No-op without cold allocation when no mask is set.
    pub fn clear_mask(mut self) -> Self {
        if let Some(cold) = self.vis.cold.get_mut_if_some() {
            cold.mask = None;
        }
        self
    }

    /// Applies this element's soft clip fade ramps ([`Self::clip_fade`], [`Self::clip_fade_linear`])
    /// only while a descendant in its subtree is animating `prop::OFFSET` or `prop::PRESENCE`,
    /// falling back to a hard rectangular clip at rest.
    #[doc(hidden)]
    pub fn clip_fade_while_moving(mut self) -> Self {
        if self.vis.clip_to_content
            && let Some(viewport) = self.children.first_mut()
        {
            viewport.vis.cold_mut().clip_fade_while_moving = true;
        } else {
            self.vis.cold_mut().clip_fade_while_moving = true;
        }
        self
    }
}
