//! Anchored [`Popover`] surface component with single-shot [`Popover::build`] and split
//! [`Popover::build_trigger`] / [`Popover::build_overlay`], external [`Popover::anchor_key`],
//! virtual point [`Popover::at`], optional pointer [`Popover::arrow`], and optional pass-through
//! [`Popover::non_blocking_dismiss`].

use std::rc::Rc;

use rune::{Align, Color, El, LineCap, Shape, Side, Transition, Tx, col, el, row, text};

use super::overlay::{anchor_origin, anchor_trigger, content_key, scrim_key, trigger_key};
use super::popover::{PopupSurface, raised_with, resolve_popup_border, resolve_popup_fill};
use crate::{Acts, ControlSize, IconButton, IconButtonVariant, Kit, Placement};

/// Default pointer arrow height in points when [`Popover::arrow`] is enabled (base width `2 * size`).
const DEFAULT_ARROW_SIZE: f32 = 6.0;

/// Builds dismissal wiring for an open popover given `(scrim_key, popover_escape, non_blocking)`.
/// Returns `(dismiss, outside_observer)` where `outside_observer` is mounted inside the surface
/// when `non_blocking` is `true` so outside presses close the popover while passing through.
type CloseDismiss = Box<dyn FnOnce(String, bool, bool) -> (Option<crate::headless::Dismiss>, Option<El>)>;

/// Where [`Popover::build_overlay`] anchors its floating surface.
#[derive(Clone, Debug, Default, PartialEq)]
enum PopoverAnchor {
    /// Default `{key}-trigger` wrapper returned by [`Popover::build_trigger`] / [`Popover::build`].
    #[default]
    Trigger,
    /// Caller-supplied element key already mounted elsewhere in the view.
    Key(String),
    /// Virtual `0x0` window-space point mounted as `{key}-point` inside `layer`.
    Point(f32, f32),
    /// Explicit window-point rect `[x, y, w, h]` anchored via [`El::anchored_rect_fit`].
    Rect([f32; 4]),
}

/// `Popover::new("share").trigger(button).title("Share").open(s.open).build(&kit, &mut layer)`.
///
/// It stays inside the window on both axes when overflowing, and its body shrinks: give a long
/// body a scroll viewport (`.shrink().min_h(0.0)`) to scroll in. For triggers rendered inside a
/// clipped or `rune::memo` subtree, pair [`Self::build_trigger`] with a root-mounted
/// [`Self::build_overlay`] using the same `key`, or anchor directly via [`Self::anchor_key`] or
/// [`Self::at`].
pub struct Popover {
    key: String,
    trigger: Option<El>,
    anchor: PopoverAnchor,
    title: Option<String>,
    label: Option<String>,
    description: Option<String>,
    body: Vec<El>,
    open: bool,
    placement: Placement,
    gutter: f32,
    boundary: Option<String>,
    padding: f32,
    min_width: Option<f32>,
    max_width: Option<f32>,
    width: Option<f32>,
    surface: PopupSurface,
    arrow: bool,
    arrow_size: f32,
    modal_wheel_outside: bool,
    non_blocking_dismiss: bool,
    close: Acts,
    dismiss: Option<CloseDismiss>,
}

impl Popover {
    #[inline]
    pub fn new(key: impl Into<String>) -> Popover {
        Self::new_inner(key.into())
    }

    fn new_inner(key: String) -> Popover {
        Popover {
            key,
            trigger: None,
            anchor: PopoverAnchor::Trigger,
            title: None,
            label: None,
            description: None,
            body: Vec::new(),
            open: false,
            placement: Placement::Bottom,
            gutter: 4.0,
            boundary: None,
            padding: 12.0,
            min_width: None,
            max_width: None,
            width: None,
            surface: PopupSurface::default(),
            arrow: false,
            arrow_size: DEFAULT_ARROW_SIZE,
            modal_wheel_outside: false,
            non_blocking_dismiss: false,
            close: Acts::default(),
            dismiss: None,
        }
    }
    pub fn trigger(mut self, t: El) -> Self {
        self.trigger = Some(t);
        self
    }
    /// Overrides the element key the floating surface anchors to (default `{key}-trigger`), for
    /// anchoring to an independently keyed element in the view (for example a status-bar button
    /// or coach-mark target) when mounting via [`Self::build_overlay`]. Also sets the focus-return
    /// target and modal backdrop scope (`El::anchored_backdrop`). Passing an empty string restores
    /// the default `{key}-trigger`.
    ///
    /// Replaces any prior [`Self::at`] point (last call wins).
    pub fn anchor_key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        self.anchor = if key.is_empty() { PopoverAnchor::Trigger } else { PopoverAnchor::Key(key) };
        self
    }
    /// Anchors the floating surface to a virtual `0x0` window point `(x, y)` (mounted inside
    /// `layer` as `{key}-point`, `.a11y_hidden()`), honoring [`Self::placement`], [`Self::gutter`],
    /// and [`Self::arrow`]. Non-finite coordinates clamp to `0.0`.
    ///
    /// Replaces any prior [`Self::anchor_key`] (last call wins). Focus return targets
    /// `{key}-trigger` when a trigger is mounted (matching [`crate::Menu::at`]).
    pub fn at(mut self, x: f32, y: f32) -> Self {
        let fx = if x.is_finite() { x } else { 0.0 };
        let fy = if y.is_finite() { y } else { 0.0 };
        self.anchor = PopoverAnchor::Point(fx, fy);
        self
    }
    /// Anchors the floating surface to an explicit window-point rect `[x, y, w, h]` via
    /// [`El::anchored_rect_fit`](rune::El::anchored_rect_fit), honoring [`Self::placement`],
    /// [`Self::gutter`], [`Self::boundary`], and [`Self::arrow`]. Replaces any prior
    /// [`Self::anchor_key`] or [`Self::at`] (last call wins).
    pub fn anchor_rect(mut self, rect: [f32; 4]) -> Self {
        self.anchor = PopoverAnchor::Rect(rect);
        self
    }
    /// The body's inset on every side, 12 by default; 0 lets a body draw edge to edge, such as a
    /// search field over a divider.
    pub fn padding(mut self, p: f32) -> Self {
        self.padding = p;
        self
    }
    pub fn title(mut self, t: impl Into<String>) -> Self {
        self.title = Some(t.into());
        self
    }
    /// The accessible name of a popover without a [`Self::title`] ("Emoji", "Search models").
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }
    pub fn child(mut self, c: El) -> Self {
        self.body.push(c);
        self
    }
    pub fn open(mut self, o: bool) -> Self {
        self.open = o;
        self
    }
    pub fn placement(mut self, p: Placement) -> Self {
        self.placement = p;
        self
    }
    pub fn gutter(mut self, g: f32) -> Self {
        self.gutter = g;
        self
    }
    /// Keeps the open popover inside the element keyed `key` (intersected with the window) when it
    /// flips, aligns, clamps, and fits ([`El::anchored_in`](rune::El::anchored_in)) — for example
    /// a pane, split region, or safe area left free by system bars and an on-screen keyboard.
    ///
    /// Passing an empty string clears any previously configured boundary and returns to clamping
    /// against the full window (matching [`Menu::boundary`](crate::Menu::boundary) and
    /// [`PopupList::boundary`](crate::PopupList::boundary)). Falls back to the window when no
    /// element with `key` is mounted.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::Popover;
    ///
    /// let _popover = Popover::new("share").boundary("safe-area");
    /// ```
    pub fn boundary(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        self.boundary = (!key.is_empty()).then_some(key);
        self
    }
    /// Draws a decorative pointer arrow (`.a11y_hidden()`) on the popover edge facing its anchor
    /// using the kit's resolved surface fill and border colour. Tracks resolved placement flips
    /// via `rune::memo::anchor_placement`, centers on the anchor clamped inside the surface's
    /// corner radii, and offsets the [`crate::FloatingPlacement`] gap by the arrow height so the
    /// arrow tip stays [`Self::gutter`] points clear of the anchor.
    ///
    /// Off by default (`false`). Adjust the arrow height with [`Self::arrow_size`] (default `6.0`).
    pub fn arrow(mut self, enabled: bool) -> Self {
        self.arrow = enabled;
        self
    }
    /// Height in points of the pointer arrow shown when [`Self::arrow`] is enabled (base width
    /// `2 * size`, default `6.0`). `0.0` hides the arrow; negative or non-finite values clamp to
    /// `0.0`. May be called before or after [`Self::arrow`].
    pub fn arrow_size(mut self, size: f32) -> Self {
        self.arrow_size = crate::tokens::metrics::non_neg(size);
        self
    }
    /// Blurs what the window draws behind the popover surface ([`El::backdrop_blur`](rune::El::backdrop_blur)),
    /// overriding [`Kit::metrics`](crate::Kit::metrics)'s `popup_backdrop`. `0.0` turns blur off;
    /// negative or non-finite values clamp to `0.0`.
    pub fn backdrop_blur(mut self, sigma: f32) -> Self {
        self.surface = self.surface.backdrop_blur(sigma);
        self
    }
    /// Replaces the popover's surface fill colour (for example a translucent tint over
    /// [`Self::backdrop_blur`]), overriding the theme fill and `Kit::metrics.popup_backdrop`.
    pub fn surface_fill(mut self, fill: Color) -> Self {
        self.surface = self.surface.surface_fill(fill);
        self
    }
    /// Minimum width of the popover surface in points (defaults to
    /// [`Kit::metrics`](crate::Kit::metrics)'s `popover.min_width`, 200). Overridden by
    /// [`Self::width`]; negative or non-finite values clamp to `0.0`.
    pub fn min_width(mut self, w: f32) -> Self {
        self.min_width = Some(crate::tokens::metrics::non_neg(w));
        self
    }
    /// Maximum width of the popover surface in points (defaults to
    /// [`Kit::metrics`](crate::Kit::metrics)'s `popover.max_width`, 320). Overridden by
    /// [`Self::width`]; negative or non-finite values clamp to `0.0`.
    pub fn max_width(mut self, w: f32) -> Self {
        self.max_width = Some(crate::tokens::metrics::non_neg(w));
        self
    }
    /// Fixes the surface width in points, overriding [`Self::min_width`], [`Self::max_width`],
    /// and [`Kit::metrics`](crate::Kit::metrics)'s `popover` clamp. Negative or non-finite values
    /// clamp to `0.0`.
    pub fn width(mut self, w: f32) -> Self {
        self.width = Some(crate::tokens::metrics::non_neg(w));
        self
    }
    /// Close requests: the close button and presses outside, and Escape when the kit asks
    /// ([`Kit::popover_escape`]).
    pub fn on_close<S: 'static>(mut self, f: impl Fn(&mut S) + Clone + 'static) -> Self {
        let close = f.clone();
        self.dismiss = Some(Box::new(move |key, escape, non_blocking| {
            build_close_dismiss(key, escape, non_blocking, Rc::new(move |s: &mut S, _: &mut Tx| close(s)))
        }));
        self.close.press(f);
        self
    }
    /// [`Self::on_close`] whose callback receives the change's [`Tx`], so closing from the
    /// close button or an outside press can focus, scroll, or announce in the same commit.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::Tx;
    /// use rune_kit::Popover;
    ///
    /// struct App { open: bool }
    /// let _popover = Popover::new("share").on_close_tx(|s: &mut App, tx: &mut Tx| {
    ///     s.open = false;
    ///     tx.focus("after", true);
    /// });
    /// ```
    pub fn on_close_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        let f = Rc::new(f);
        let dismiss = Rc::clone(&f);
        self.dismiss = Some(Box::new(move |key, escape, non_blocking| {
            build_close_dismiss(key, escape, non_blocking, dismiss)
        }));
        self.close.press_tx(move |s: &mut S, tx: &mut Tx| f(s, tx));
        self
    }
    /// Dismisses the popover on a non-momentum wheel event outside its surface and forwards that
    /// wheel to what lies beneath (matching [`El::modal_wheel_outside`](rune::El::modal_wheel_outside)).
    ///
    /// Off by default (`false`): outside wheels are swallowed by the dismiss scrim. Requires
    /// [`Self::on_close`] or [`Self::on_close_tx`] (in any order). Applies to blocking dismissal
    /// (`non_blocking_dismiss(false)`); when [`Self::non_blocking_dismiss`] is `true`, no scrim
    /// is mounted so wheels pass straight through. Wheels inside the popover continue scrolling
    /// the popover's own content without dismissing it.
    ///
    /// ```
    /// # use rune_kit_core::Popover;
    /// # struct App { open: bool }
    /// let _popover = Popover::new("share")
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .modal_wheel_outside(true);
    /// ```
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self {
        self.modal_wheel_outside = enabled;
        self
    }
    /// When `true` and [`Self::on_close`] or [`Self::on_close_tx`] is set, omits the blocking
    /// outside-press scrim and instead observes window button-down events via a passive child
    /// (`El::on_any_press`), matching [`crate::PopupList::non_blocking_dismiss`]. Outside clicks
    /// both close the popover and pass straight through to the clicked target (and hover/wheel
    /// events pass through unimpeded), while leaving the returned surface's own `on_any_press`
    /// slot free for callers. Escape dismissal still follows [`Kit::popover_escape`].
    ///
    /// Off by default (`false`). May be called before or after [`Self::on_close`] /
    /// [`Self::on_close_tx`].
    pub fn non_blocking_dismiss(mut self, enabled: bool) -> Self {
        self.non_blocking_dismiss = enabled;
        self
    }

    fn trigger_el(&mut self) -> El {
        // The trigger reads as open or closed; omit has_popup/controls to keep existing a11y
        // trees stable across Popover and Combobox callers.
        let open = self.open;
        let trigger = self.trigger.take().map(|t| t.expanded(open));
        anchor_trigger(trigger_key(&self.key), trigger)
    }

    /// Builds only the keyed trigger anchor (`{key}-trigger`) without mounting the popover surface
    /// or scrim, for pairing with [`Self::build_overlay`] using the same `key` when the trigger
    /// sits inside a clipped or `rune::memo` subtree and overlays mount at the window root
    /// (matching [`crate::Menu::build_trigger`]).
    pub fn build_trigger(mut self, _k: &Kit) -> El {
        self.trigger_el()
    }

    /// Pushes only the open popover's optional virtual point (`{key}-point` for [`Self::at`]),
    /// dismiss scrim (unless [`Self::non_blocking_dismiss`] is `true`), and anchored floating
    /// surface (`{key}-content`, with title/close/description/body/arrow/focus return) into
    /// `layer`. Does nothing while closed. Pair with [`Self::build_trigger`] using the same `key`,
    /// or anchor via [`Self::anchor_key`] / [`Self::at`] (matching [`crate::Menu::build_overlay`]).
    pub fn build_overlay(self, k: &Kit, layer: &mut Vec<El>) {
        if !self.open {
            return;
        }
        let default_trigger = trigger_key(&self.key);
        let panel_key = content_key(&self.key);
        enum ResolvedAnchor {
            Key(String),
            Rect([f32; 4]),
        }
        let (resolved_anchor, focus_return_key) = match self.anchor {
            PopoverAnchor::Trigger => (ResolvedAnchor::Key(default_trigger.clone()), default_trigger),
            PopoverAnchor::Key(custom) => (ResolvedAnchor::Key(custom.clone()), custom),
            PopoverAnchor::Point(x, y) => {
                let point = format!("{}-point", self.key);
                layer.push(el().key(point.clone()).absolute(x, y).size(0.0, 0.0).unmirrored().a11y_hidden());
                (ResolvedAnchor::Key(point), default_trigger)
            }
            PopoverAnchor::Rect(rect) => (ResolvedAnchor::Rect(rect), default_trigger),
        };

        let active_arrow = (self.arrow && self.arrow_size > 0.0).then_some(self.arrow_size);
        let (resolved_side, resolved_align) = if active_arrow.is_some() {
            rune::memo::anchor_placement(&panel_key).unwrap_or_else(|| self.placement.split())
        } else {
            self.placement.split()
        };

        let (dismiss, outside_observer) = match self.dismiss {
            Some(make_dismiss) => make_dismiss(scrim_key(&self.key), k.popover_escape, self.non_blocking_dismiss),
            None => (None, None),
        };

        let c = &k.c;
        let pm = k.popover_metrics();
        let mut content = match self.width {
            Some(w) => col().w(w),
            None => {
                let (min_w, max_w) = match (self.min_width, self.max_width) {
                    (Some(min), Some(max)) => (min, max.max(min)),
                    (Some(min), None) => (min, pm.max_width.max(min)),
                    (None, Some(max)) => (pm.min_width.min(max), max),
                    (None, None) => (pm.min_width, pm.max_width),
                };
                col().min_w(min_w).max_w(max_w)
            }
        }
        .child(crate::headless::dialog_focus_shield());
        if let Some(observer) = outside_observer {
            content = content.child(observer);
        }
        if let Some(t) = &self.title {
            let close = IconButton::new(k.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .label(rune::labels::label(rune::Label::Close));
            let close = self.close.apply(close.build(k).key("close"), true);
            content = content.child(
                row()
                    .key("header")
                    .padding(12.0)
                    .pb(0.0)
                    .gap(8.0)
                    .center_y()
                    .justify_between()
                    .child(text(t.clone()).key("title").font(k.ty.body_medium).color(c.text_strong).truncate())
                    .child(close),
            );
        }
        if let Some(d) = &self.description {
            content = content.child(
                row().key("description").px(12.0).child(text(d.clone()).font(k.ty.text_small).color(c.std_text).wrap().shrink()),
            );
        }
        content = content.child(col().key("body").padding(self.padding).shrink().min_h(0.0).children(self.body));

        if let Some(size) = active_arrow {
            let fill = resolve_popup_fill(k, k.c.surface_raised, self.surface.surface_fill);
            let (border_width, border) = resolve_popup_border(k);
            let horizontal = matches!(resolved_side, Side::Top | Side::Bottom);
            let anchor_span = match &resolved_anchor {
                ResolvedAnchor::Key(key) => read_cross_span(key, horizontal),
                ResolvedAnchor::Rect([x, y, w, h]) => {
                    let (pos, len) = if horizontal { (*x, w.max(0.0)) } else { (*y, h.max(0.0)) };
                    (pos.is_finite() && len.is_finite()).then_some([pos, len])
                }
            };
            if let Some(arrow_el) = build_arrow_el(
                anchor_span,
                &panel_key,
                resolved_side,
                resolved_align,
                size,
                k.radius.md,
                fill,
                border_width,
                border,
            ) {
                content = content.child(arrow_el);
            }
        }

        let mut surface_label = None;
        if let Some(l) = self.label {
            surface_label = crate::headless::nonblank(l);
        }
        if let Some(t) = &self.title {
            surface_label = crate::headless::nonblank(t.as_str());
        }

        let mut surface = raised_with(k, content, k.radius.md, self.surface)
            .transition(Transition::scale_anchor(0.96, anchor_origin(resolved_side, resolved_align)))
            .token_motion(k.motion.overlay)
            .key(panel_key)
            .role("dialog")
            .description(self.description.unwrap_or_default())
            .focus_return(focus_return_key);
        if let Some(label) = surface_label {
            surface = surface.label(label);
        }

        if let Some(mut d) = dismiss {
            if self.modal_wheel_outside {
                d = d.modal_wheel_outside(true);
            }
            surface = match &resolved_anchor {
                ResolvedAnchor::Key(key) => d.mount_anchored(surface, key, layer),
                ResolvedAnchor::Rect(_) => d.mount(surface, layer),
            };
        }

        let effective_gap = self.gutter + active_arrow.unwrap_or(0.0);
        let mut floating = crate::headless::FloatingPlacement::new(self.placement).gap(effective_gap);
        if let Some(boundary) = self.boundary {
            floating = floating.boundary(boundary);
        }
        let positioned = match resolved_anchor {
            ResolvedAnchor::Key(key) => floating.apply(surface, &key),
            ResolvedAnchor::Rect(rect) => floating.apply_rect(surface, rect),
        };
        layer.push(positioned);
    }

    pub fn build(mut self, k: &Kit, layer: &mut Vec<El>) -> El {
        let trigger = self.trigger_el();
        self.build_overlay(k, layer);
        trigger
    }
}

fn build_close_dismiss<S: 'static>(
    scrim_key: String,
    escape: bool,
    non_blocking: bool,
    on_close: Rc<dyn Fn(&mut S, &mut Tx)>,
) -> (Option<crate::headless::Dismiss>, Option<El>) {
    if non_blocking {
        let esc = Rc::clone(&on_close);
        let dismiss = escape.then(|| {
            crate::headless::Dismiss::escape_only_tx(move |s: &mut S, tx: &mut Tx| esc(s, tx))
        });
        let observer = el()
            .key("dismiss-observer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .a11y_hidden()
            .on_any_press(move |s: &mut S, _btn, p, tx| {
                if p.x < 0.0 || p.y < 0.0 || p.x > p.w || p.y > p.h {
                    on_close(s, tx);
                }
            });
        (dismiss, Some(observer))
    } else if escape {
        (
            Some(crate::headless::Dismiss::non_modal_tx(scrim_key, move |s: &mut S, tx: &mut Tx| {
                on_close(s, tx)
            })),
            None,
        )
    } else {
        (
            Some(crate::headless::Dismiss::outside_only_tx(scrim_key, move |s: &mut S, tx: &mut Tx| {
                on_close(s, tx)
            })),
            None,
        )
    }
}

#[inline]
fn f32_norm_bits(v: f32) -> u32 {
    if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() }
}

/// Reads the cross-axis window span `[origin, length]` of `key`, invalidating only when those
/// two coordinates change (so scrolling along the main axis causes zero view rebuilds).
fn read_cross_span(key: &str, horizontal: bool) -> Option<[f32; 2]> {
    let [p, l] = rune::memo::window_layout_with(key, move |r| {
        let (pos, len) = if horizontal { (r[0], r[2]) } else { (r[1], r[3]) };
        (pos.is_finite() && len.is_finite()).then(|| [f32_norm_bits(pos), f32_norm_bits(len)])
    })??;
    Some([f32::from_bits(p), f32::from_bits(l)])
}

/// Computes `(center, half_base)` along the popover edge facing its anchor, clamped strictly
/// inside the flat span between the surface's corner radii. Returns `None` when no positive flat
/// span remains (for example a pill-rounded or zero-length edge) or `size <= 0`.
pub(crate) fn arrow_span(
    edge_len: f32,
    radius: f32,
    size: f32,
    align: Align,
    anchor_center_local: Option<f32>,
) -> Option<(f32, f32)> {
    if !size.is_finite() || size <= 0.0 || !edge_len.is_finite() || edge_len <= 0.0 {
        return None;
    }
    let cr = radius.max(0.0).min(edge_len * 0.5);
    let lo = cr;
    let hi = edge_len - cr;
    let hb = size.min((hi - lo).max(0.0) * 0.5);
    if hb <= 0.0 {
        return None;
    }
    let cmin = lo + hb;
    let cmax = hi - hb;
    let center = if cmin >= cmax {
        (lo + hi) * 0.5
    } else if let Some(target) = anchor_center_local.filter(|v| v.is_finite()) {
        target.clamp(cmin, cmax)
    } else {
        match align {
            Align::Start => cmin,
            Align::Center => (lo + hi) * 0.5,
            Align::End => cmax,
        }
    };
    Some((center, hb))
}

/// Builds the arrow [`Shape`] translated by `offset` along the cross axis (0 when the arrow
/// element is tightly sized to `2 * hb`).
fn arrow_shape(side: Side, hb: f32, pad_in: f32, offset: f32, fill: Color, bw: f32, border: Color) -> Shape {
    let opaque_fill = fill.a >= 1.0 - f32::EPSILON;
    let has_fill = fill.a > 0.0;
    let has_border = bw > 0.0 && border.a > 0.0;
    let half_bw = bw * 0.5;
    let tip_inset = if has_border { half_bw.min(hb * 0.5) } else { 0.0 };
    let cover_seam = opaque_fill && has_border && 2.0 * hb > bw;

    let mut shape = Shape::new();
    match side {
        // Popover sits below the anchor: arrow along top edge, pointing up.
        Side::Bottom => {
            if has_fill {
                shape = shape.fill(
                    vec![[offset, hb], [offset + hb, tip_inset], [offset + 2.0 * hb, hb]],
                    fill,
                );
                if cover_seam {
                    shape = shape.rect([offset + half_bw, hb, 2.0 * hb - bw, bw], fill);
                }
            }
            if has_border {
                let base_y = if opaque_fill { hb + half_bw } else { hb };
                shape = shape.stroke_with(
                    vec![[offset, base_y], [offset + hb, tip_inset], [offset + 2.0 * hb, base_y]],
                    false,
                    bw,
                    LineCap::Round,
                    border,
                );
            }
        }
        // Popover sits above the anchor: arrow along bottom edge, pointing down.
        Side::Top => {
            if has_fill {
                shape = shape.fill(
                    vec![
                        [offset, pad_in],
                        [offset + hb, pad_in + hb - tip_inset],
                        [offset + 2.0 * hb, pad_in],
                    ],
                    fill,
                );
                if cover_seam {
                    shape = shape.rect([offset + half_bw, 0.0, 2.0 * hb - bw, bw], fill);
                }
            }
            if has_border {
                let base_y = if opaque_fill { pad_in - half_bw } else { pad_in };
                shape = shape.stroke_with(
                    vec![
                        [offset, base_y],
                        [offset + hb, pad_in + hb - tip_inset],
                        [offset + 2.0 * hb, base_y],
                    ],
                    false,
                    bw,
                    LineCap::Round,
                    border,
                );
            }
        }
        // Popover sits right of the anchor: arrow along left edge, pointing left.
        Side::Right => {
            if has_fill {
                shape = shape.fill(
                    vec![[hb, offset], [tip_inset, offset + hb], [hb, offset + 2.0 * hb]],
                    fill,
                );
                if cover_seam {
                    shape = shape.rect([hb, offset + half_bw, bw, 2.0 * hb - bw], fill);
                }
            }
            if has_border {
                let base_x = if opaque_fill { hb + half_bw } else { hb };
                shape = shape.stroke_with(
                    vec![[base_x, offset], [tip_inset, offset + hb], [base_x, offset + 2.0 * hb]],
                    false,
                    bw,
                    LineCap::Round,
                    border,
                );
            }
        }
        // Popover sits left of the anchor: arrow along right edge, pointing right.
        Side::Left => {
            if has_fill {
                shape = shape.fill(
                    vec![
                        [pad_in, offset],
                        [pad_in + hb - tip_inset, offset + hb],
                        [pad_in, offset + 2.0 * hb],
                    ],
                    fill,
                );
                if cover_seam {
                    shape = shape.rect([0.0, offset + half_bw, bw, 2.0 * hb - bw], fill);
                }
            }
            if has_border {
                let base_x = if opaque_fill { pad_in - half_bw } else { pad_in };
                shape = shape.stroke_with(
                    vec![
                        [base_x, offset],
                        [pad_in + hb - tip_inset, offset + hb],
                        [base_x, offset + 2.0 * hb],
                    ],
                    false,
                    bw,
                    LineCap::Round,
                    border,
                );
            }
        }
    }
    shape
}

#[allow(clippy::too_many_arguments)]
fn build_arrow_el(
    anchor_span: Option<[f32; 2]>,
    panel_key: &str,
    side: Side,
    align: Align,
    size: f32,
    radius: f32,
    fill: Color,
    border_width: f32,
    border: Color,
) -> Option<El> {
    let has_border = border_width > 0.0 && border.a > 0.0;
    if fill.a <= 0.0 && !has_border {
        return None;
    }
    let horizontal = matches!(side, Side::Top | Side::Bottom);
    let panel_span = read_cross_span(panel_key, horizontal);
    let pad_in = if fill.a >= 1.0 - f32::EPSILON && has_border { border_width } else { 0.0 };

    if let Some([panel_pos, edge_len]) = panel_span {
        let anchor_center_local = anchor_span.map(|[ap, al]| (ap + al * 0.5) - panel_pos);
        let (center, hb) = arrow_span(edge_len, radius, size, align, anchor_center_local)?;
        let shape = arrow_shape(side, hb, pad_in, 0.0, fill, border_width, border);
        let base = el().key("arrow").unmirrored().a11y_hidden().shape(shape);
        let positioned = match side {
            Side::Bottom => base.pin(Some(center - hb), Some(-hb), None, None).size(2.0 * hb, hb + pad_in),
            Side::Top => base.pin(Some(center - hb), None, None, Some(-hb)).size(2.0 * hb, hb + pad_in),
            Side::Right => base.pin(Some(-hb), Some(center - hb), None, None).size(hb + pad_in, 2.0 * hb),
            Side::Left => base.pin(None, Some(center - hb), Some(-hb), None).size(hb + pad_in, 2.0 * hb),
        };
        return Some(positioned);
    }

    // Unmeasured initial pass (or standalone build without Runtime layout): span the facing edge
    // and place the arrow using the resolved alignment via `shape_with`.
    let strip = el().key("arrow").unmirrored().a11y_hidden().shape_with(move |[w, h], _| {
        let edge_len = if horizontal { w } else { h };
        let Some((center, hb)) = arrow_span(edge_len, radius, size, align, None) else {
            return Shape::new();
        };
        arrow_shape(side, hb, pad_in, center - hb, fill, border_width, border)
    });
    Some(match side {
        Side::Bottom => strip.pin(Some(0.0), Some(-size), Some(0.0), None).h(size + pad_in),
        Side::Top => strip.pin(Some(0.0), None, Some(0.0), Some(-size)).h(size + pad_in),
        Side::Right => strip.pin(Some(-size), Some(0.0), None, Some(0.0)).w(size + pad_in),
        Side::Left => strip.pin(None, Some(0.0), Some(-size), Some(0.0)).w(size + pad_in),
    })
}

#[cfg(test)]
#[path = "popover_split_tests.rs"]
mod split_tests;
