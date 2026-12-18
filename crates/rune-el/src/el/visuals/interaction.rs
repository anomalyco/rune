//! Interaction appearance: hover and press overlays, colors, scales and hover groups.

use super::*;

impl El {
    /// Overlay drawn over the fill while hovered.
    #[inline]
    pub fn hover(mut self, c: Color) -> Self {
        self.set_hover(c);
        self
    }

    /// [`El::hover`] in place.
    #[inline]
    pub fn set_hover(&mut self, c: Color) -> &mut Self {
        self.vis.set_hover(c);
        self
    }

    /// Overlay drawn over the fill while pressed.
    #[inline]
    pub fn press(mut self, c: Color) -> Self {
        self.set_press(c);
        self
    }

    /// [`El::press`] in place.
    #[inline]
    pub fn set_press(&mut self, c: Color) -> &mut Self {
        self.vis.set_press(c);
        self
    }

    /// Replacement fill colour while hovered, like CSS `:hover { background-color }`.
    /// `Color::TRANSPARENT` is a real override; active fill gradients fade out as it applies.
    /// ```
    /// use rune::{Color, el};
    /// let b = el().fill(Color::TRANSPARENT).hover_fill(Color::WHITE.alpha(0.12));
    /// # let _ = b;
    /// ```
    pub fn hover_fill(mut self, c: Color) -> Self {
        self.vis.cold_mut().hover_fill = Some(c);
        self
    }

    /// Replacement fill colour while pressed, like CSS `:active { background-color }`.
    /// Overrides [`Self::hover_fill`] while held; `Color::TRANSPARENT` is a real override.
    /// ```
    /// use rune::{Color, el};
    /// let b = el().fill(Color::BLACK).press_fill(Color::WHITE.alpha(0.2));
    /// # let _ = b;
    /// ```
    pub fn press_fill(mut self, c: Color) -> Self {
        self.vis.cold_mut().press_fill = Some(c);
        self
    }

    /// Replacement border colour while hovered, like CSS `:hover { border-color }`.
    /// Applies when the element has a non-zero border width; `Color::TRANSPARENT` hides it.
    /// ```
    /// use rune::{Color, el};
    /// let b = el().border(1.0, Color::BLACK).hover_border(Color::WHITE);
    /// # let _ = b;
    /// ```
    pub fn hover_border(mut self, c: Color) -> Self {
        self.vis.cold_mut().hover_border = Some(c);
        self
    }

    /// Replacement border colour while pressed, like CSS `:active { border-color }`.
    /// Overrides [`Self::hover_border`] while held; `Color::TRANSPARENT` hides it.
    /// ```
    /// use rune::{Color, el};
    /// let b = el().border(1.0, Color::BLACK).press_border(Color::WHITE);
    /// # let _ = b;
    /// ```
    pub fn press_border(mut self, c: Color) -> Self {
        self.vis.cold_mut().press_border = Some(c);
        self
    }

    /// Replacement uniform corner radius (in points) while hovered. Paint-only with zero view
    /// commits, layout changes, hit-box changes, or explicit descendant clipping changes;
    /// switches discretely without animation. Negative or non-finite values clamp to `0.0`,
    /// and `0.0` is a real override (squaring a rounded box on hover). Overrides
    /// [`Self::group_radius`] when both apply.
    ///
    /// ```
    /// use rune::{Color, el};
    /// let row = el().fill(Color::WHITE).radius(0.0).hover_radius(8.0);
    /// # drop(row);
    /// ```
    pub fn hover_radius(mut self, points: f32) -> Self {
        let r = if points.is_finite() && points > 0.0 { points } else { 0.0 };
        self.vis.cold_mut().hover_radius = Some(r);
        self
    }

    /// Target [`Self::brightness`] multiplier while hovered, matching CSS
    /// `:hover { filter: brightness(factor) }` (e.g. `1.1`). Animates on the hover track
    /// ([`Self::hover_motion`]); negative values clamp to `0.0`, non-finite values remove it.
    ///
    /// ```
    /// use rune::{el, oklch};
    /// let btn = el().fill(oklch(0.55, 0.16, 250.0)).hover_brightness(1.1);
    /// # let _ = btn;
    /// ```
    pub fn hover_brightness(mut self, factor: f32) -> Self {
        let b = factor.is_finite().then(|| factor.max(0.0));
        if b.is_some() || self.vis.cold.hover_brightness.is_some() {
            self.vis.cold_mut().hover_brightness = b;
        }
        self
    }

    /// Target [`Self::brightness`] multiplier while pressed, matching CSS
    /// `:active { filter: brightness(factor) }` (e.g. `0.92`). Overrides
    /// [`Self::hover_brightness`] while held and animates on the press track
    /// ([`Self::press_motion`]); negative values clamp to `0.0`, non-finite values remove it.
    pub fn press_brightness(mut self, factor: f32) -> Self {
        let b = factor.is_finite().then(|| factor.max(0.0));
        if b.is_some() || self.vis.cold.press_brightness.is_some() {
            self.vis.cold_mut().press_brightness = b;
        }
        self
    }

    /// Grow (or shrink) to `scale` about the centre (or [`Self::origin`]) while the pointer is
    /// over this element or keyboard focus is visible on it, springing back when it leaves.
    /// Curves follow [`Self::hover_motion`] (or [`Self::hover_motion_within`]); when unset,
    /// enter uses `tok::motion::INSTANT` and exit uses `tok::motion::INSTANT_EXIT`.
    ///
    /// Composes multiplicatively with [`Self::scale`], [`Self::live_scale`],
    /// [`Self::group_scale`], and [`Self::press_scale`]. Paint-only with zero view commits;
    /// layout and hit testing keep the resting size, disabled/inert elements and Reduce Motion
    /// keep it at rest (`1.0`). `1.0` (or anything not finite or not positive) removes it.
    ///
    /// ```
    /// use rune::el;
    /// let tile = el().size(120.0, 120.0).hover_scale(1.015);
    /// # drop(tile);
    /// ```
    pub fn hover_scale(mut self, scale: f32) -> Self {
        let s = (scale.is_finite() && scale > 0.0 && scale != 1.0).then_some(scale);
        if s.is_some() {
            rune_core::render_used::mark_layer_isolation();
        }
        if s.is_some() || self.vis.cold.hover_scale.is_some() {
            self.vis.cold_mut().hover_scale = s;
        }
        self
    }

    /// Shrink to `scale` about the centre (or [`Self::origin`]) while a press on this element is
    /// held, as iOS tiles and buttons do (0.96 to 0.97), springing back on release or when the
    /// pointer leaves (override the down/up curves with [`Self::press_motion`]).
    /// Put it on the element with `on_press`. Layout and hit testing keep the resting size, and
    /// Reduce Motion turns it off. `1.0` (or anything not positive) removes it. For non-uniform
    /// squash and stretch, see [`Self::press_scale_xy`].
    pub fn press_scale(self, scale: f32) -> Self {
        self.press_scale_xy(scale, scale)
    }

    /// Squash or stretch non-uniformly by `(sx, sy)` about the centre (or [`Self::origin`]) while a
    /// press on this element is held, springing back to `(1.0, 1.0)` on release or when the pointer
    /// leaves (override the down/up curves with [`Self::press_motion`]).
    ///
    /// Uniform factors (`sx == sy`) stay on the zero-layer crisp scale path used by
    /// [`Self::press_scale`]; non-uniform factors (`sx != sy`) compose as a 2D affine subtree
    /// transform about [`Self::origin`]. Put it on the element with `on_press`. Layout and hit
    /// testing keep the resting bounds, and Reduce Motion turns it off. `(1.0, 1.0)` (or anything
    /// not finite or not positive) removes it.
    ///
    /// ```
    /// use rune::el;
    ///
    /// let button = el().size(120.0, 40.0).press_scale_xy(1.06, 0.94);
    /// # drop(button);
    /// ```
    pub fn press_scale_xy(mut self, sx: f32, sy: f32) -> Self {
        let s = if sx.is_finite() && sy.is_finite() && sx > 0.0 && sy > 0.0 && (sx != 1.0 || sy != 1.0) {
            [sx, sy]
        } else {
            [1.0, 1.0]
        };
        if s[0] != s[1] {
            rune_core::render_used::mark_layer_effects();
            rune_core::render_used::mark_effect_warm();
        } else if s != [1.0, 1.0] {
            rune_core::render_used::mark_layer_isolation();
        }
        if s != [1.0, 1.0] || !self.handlers.is_empty() {
            self.handlers.press_scale = s;
        }
        self
    }

    /// Translate this element and its subtree by `(x, y)` points while a press on it is held
    /// (like a tactile button or keycap sinking into its lip, matching CSS
    /// `:active { transform: translate(x, y) }`), springing back to `(0.0, 0.0)` on release or when
    /// the pointer leaves (override the down/up curves with [`Self::press_motion`]).
    ///
    /// Put it on the element with `on_press`. Layout and hit testing keep the resting rect, and
    /// Reduce Motion turns it off. `(0.0, 0.0)` or non-finite inputs remove it.
    ///
    /// ```
    /// use rune::el;
    ///
    /// let keycap = el().size(80.0, 32.0).press_offset(0.0, 1.5);
    /// # let _ = keycap;
    /// ```
    pub fn press_offset(mut self, x: f32, y: f32) -> Self {
        let off = (x.is_finite() && y.is_finite() && (x != 0.0 || y != 0.0)).then_some([x, y]);
        if off.is_some() || !self.handlers.is_empty() {
            self.handlers.press_offset = off;
        }
        self
    }

    /// Track hover for descendants' `group_*` styles (see `Visual::hover_group`). Keyboard
    /// focus on the group or inside it lights it too, as CSS `:is(:hover, :has(:focus-visible))`
    /// does, so controls it reveals show when Tab reaches them.
    pub fn hover_group(mut self) -> Self {
        self.vis_flags.set(VisualFlags::HOVER_GROUP, true);
        self
    }

    /// Track press ownership for descendants marked with [`Self::group_press`] (or
    /// [`Self::group_press_scale`] / [`Self::group_press_scale_xy`] / [`Self::group_press_inset`]).
    ///
    /// Place this on the interactive outer element carrying `on_press` so an inner face child can
    /// scale or tint on press without scaling sibling focus rings or labels.
    pub fn press_group(mut self) -> Self {
        self.update_press_visual_extra(|p| p.press_group = true);
        self
    }

    /// Drive this element's press visuals (`press`, `press_fill`, `press_border`, `press_brightness`,
    /// `press_scale`, `press_scale_xy`, `press_scale_inset`, `press_offset`) from the nearest
    /// ancestor [`Self::press_group`] instead of only this element's own press ownership.
    pub fn group_press(mut self) -> Self {
        self.update_press_visual_extra(|p| p.group_press = true);
        self
    }

    /// Uniform [`Self::press_scale`] driven by the nearest ancestor [`Self::press_group`].
    pub fn group_press_scale(self, scale: f32) -> Self {
        self.group_press().press_scale(scale)
    }

    /// Non-uniform [`Self::press_scale_xy`] driven by the nearest ancestor [`Self::press_group`].
    pub fn group_press_scale_xy(self, sx: f32, sy: f32) -> Self {
        self.group_press().press_scale_xy(sx, sy)
    }

    /// Compute dynamic X/Y press scale factors from this element's laid-out size so each side
    /// shrinks inward by `(inset_x, inset_y)` points (or expands outward for negative insets)
    /// while pressed. `(0.0, 0.0)` or non-finite values remove it.
    pub fn press_scale_inset(mut self, inset_x: f32, inset_y: f32) -> Self {
        let z = |v: f32| if v == 0.0 { 0.0 } else { v };
        let inset = (inset_x.is_finite() && inset_y.is_finite() && (inset_x != 0.0 || inset_y != 0.0))
            .then_some([z(inset_x), z(inset_y)]);
        if inset.is_some() {
            rune_core::render_used::mark_layer_effects();
            rune_core::render_used::mark_effect_warm();
        }
        let bits = inset.map(|[x, y]| [x.to_bits(), y.to_bits()]);
        self.update_press_visual_extra(|p| p.press_inset_bits = bits);
        self
    }

    /// [`Self::press_scale_inset`] driven by the nearest ancestor [`Self::press_group`].
    pub fn group_press_inset(self, inset_x: f32, inset_y: f32) -> Self {
        self.group_press().press_scale_inset(inset_x, inset_y)
    }

    /// Under Reduce Motion, snap [`Self::press_scale`] / [`Self::press_scale_xy`] /
    /// [`Self::press_scale_inset`] directly to the pressed target while held (and back to `1.0` on
    /// release) instead of keeping it at `1.0`. Defaults to `false`.
    pub fn press_scale_snap_reduced_motion(mut self, snap: bool) -> Self {
        self.update_press_visual_extra(|p| p.press_snap_reduced = snap);
        self
    }

    /// [`Self::hover_group`], shared by every element on screen with the same `key`: the pointer
    /// over any of them hovers them all, so one group can span elements that don't nest, such as
    /// a reply's text and the footer under it in separate rows of a virtual list.
    pub fn hover_group_shared(mut self, key: impl Into<Rc<str>>) -> Self {
        self.vis_flags.set(VisualFlags::HOVER_GROUP, true);
        self.vis.cold_mut().hover_share = Some(key.into());
        self
    }

    /// [`Self::hover_group`], which follows keyboard focus as well now.
    #[doc(hidden)]
    pub fn hover_group_focus(self) -> Self {
        self.hover_group()
    }

    /// [`Self::hover_group`] that only the pointer lights: keyboard focus on it or inside it
    /// doesn't, as CSS `:hover` alone. What the group reveals still shows for focus of its own
    /// ([`Self::group_opacity`] on a focused control), and [`Self::group_focus_within`] names
    /// one more element whose focus shows it: a row whose chevron shows while its toggle has
    /// focus and whose menu button shows while it has focus itself, each without the other.
    pub fn hover_group_pointer(mut self) -> Self {
        self.vis_flags.set(VisualFlags::HOVER_GROUP, true);
        self.vis.cold_mut().hover_pointer_only = true;
        self
    }

    /// Opacity factor `rest` normally and `hovered` while the nearest ancestor group is hovered.
    pub fn group_opacity(mut self, rest: f32, hovered: f32) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.vis.cold_mut().group_opacity = Some([rest, hovered]);
        self
    }

    /// Text or icon colour while the nearest ancestor group is hovered.
    pub fn group_color(mut self, c: Color) -> Self {
        self.vis.cold_mut().group_color = Some(c);
        self
    }

    /// Replacement fill colour while the nearest ancestor hover group is hovered (or keyboard
    /// focus lights it, including via [`Self::group_focus_within`]). `Color::TRANSPARENT` is a
    /// real override; active fill gradients fade out as it applies. Overridden by
    /// [`Self::hover_fill`] and [`Self::press_fill`] while this element itself is hovered or
    /// pressed.
    ///
    /// ```
    /// use rune::{Color, el, row};
    /// let g = row().hover_group().child(el().fill(Color::TRANSPARENT).group_fill(Color::WHITE.alpha(0.12)));
    /// # drop(g);
    /// ```
    pub fn group_fill(mut self, c: Color) -> Self {
        self.vis.cold_mut().group_fill = Some(c);
        self
    }

    /// Replacement border colour while the nearest ancestor hover group is hovered (or keyboard
    /// focus lights it, including via [`Self::group_focus_within`]). Applies when the element has
    /// a non-zero border width; `Color::TRANSPARENT` hides it. Overridden by
    /// [`Self::hover_border`], [`Self::press_border`], and [`Self::focus_border`].
    ///
    /// ```
    /// use rune::{Color, el, row};
    /// let g = row().hover_group().child(el().border(1.0, Color::TRANSPARENT).group_border(Color::WHITE));
    /// # drop(g);
    /// ```
    pub fn group_border(mut self, c: Color) -> Self {
        self.vis.cold_mut().group_border = Some(c);
        self
    }

    /// Replacement uniform corner radius (in points) while the nearest ancestor hover group is
    /// hovered (or keyboard focus lights it, including via [`Self::group_focus_within`]).
    /// Paint-only with zero view commits, layout changes, hit-box changes, or explicit
    /// descendant clipping changes; switches discretely without animation. Negative or
    /// non-finite values clamp to `0.0`, and `0.0` is a real override. Overridden by
    /// [`Self::hover_radius`] while this element itself is hovered.
    ///
    /// ```
    /// use rune::{Color, el, row};
    /// let g = row().hover_group().child(el().fill(Color::WHITE).radius(0.0).group_radius(8.0));
    /// # drop(g);
    /// ```
    pub fn group_radius(mut self, points: f32) -> Self {
        let r = if points.is_finite() && points > 0.0 { points } else { 0.0 };
        self.vis.cold_mut().group_radius = Some(r);
        self
    }

    /// Grow (or shrink) to `scale` about the centre (or [`Self::origin`]) while the nearest
    /// ancestor [`Self::hover_group`] (or hover owner) is lit, or while keyboard focus is visible
    /// on or inside this element or its [`Self::group_focus_within`] ancestor. Curves follow
    /// [`Self::group_motion`], else the nearest hover group's [`Self::hover_motion`] (or
    /// [`Self::hover_motion_within`]), else `tok::motion::INSTANT` / `INSTANT_EXIT`.
    ///
    /// Composes multiplicatively with [`Self::scale`], [`Self::live_scale`],
    /// [`Self::hover_scale`], and [`Self::press_scale`]. Paint-only with zero view commits;
    /// layout and hit testing keep the resting size, disabled/inert elements and Reduce Motion
    /// keep it at rest (`1.0`). `1.0` (or anything not finite or not positive) removes it.
    ///
    /// ```
    /// use rune::{el, row};
    /// let card = row().hover_group().child(el().size(80.0, 80.0).group_scale(1.03));
    /// # drop(card);
    /// ```
    pub fn group_scale(mut self, scale: f32) -> Self {
        let s = (scale.is_finite() && scale > 0.0 && scale != 1.0).then_some(scale);
        if s.is_some() {
            rune_core::render_used::mark_layer_isolation();
        }
        if s.is_some() || self.vis.cold.group_scale.is_some() {
            self.vis.cold_mut().group_scale = s;
        }
        self
    }

    /// This element's [`Self::group_opacity`], [`Self::group_color`], [`Self::group_fill`],
    /// [`Self::group_border`], [`Self::group_radius`], and [`Self::group_scale`] also show while
    /// keyboard focus is on or inside its ancestor keyed `key` (as given to [`Self::key`]), as
    /// CSS `group-focus-visible/<name>` does: a glyph inside a button that shows while the
    /// button has focus, whatever lights the hover group around them. The nearest ancestor
    /// with that key is the one; without one this does nothing.
    pub fn group_focus_within(mut self, key: impl Into<Rc<str>>) -> Self {
        self.vis.cold_mut().group_focus = Some(key.into());
        self
    }

    /// While a press on this element is held, the text and icons in it (its own included) draw
    /// in `c`, on the same track as a [`Self::press`] overlay, with or without one: a ghost
    /// button whose icon brightens under the press, as CSS `:active { color }` does.
    pub fn press_color(mut self, c: Color) -> Self {
        self.vis.cold_mut().press_color = Some(c);
        self
    }

    /// Hovering this element shows only its own hover: while the pointer is on it, the
    /// elements it sits inside show no hover overlay and their `group_*` styles rest, as if the
    /// pointer had left them. A face or button inside a hoverable row, for one. Paint only: it
    /// changes no layout and needs no commit.
    pub fn hover_alone(mut self) -> Self {
        self.vis.cold_mut().hover_alone = true;
        self
    }
}
