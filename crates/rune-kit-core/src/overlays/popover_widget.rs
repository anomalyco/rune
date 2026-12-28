//! Anchored [`Popover`] surface component with single-shot [`Popover::build`] and split
//! [`Popover::build_trigger`] / [`Popover::build_overlay`], external [`Popover::anchor_key`],
//! virtual point [`Popover::at`], optional pointer [`Popover::arrow`], and optional pass-through
//! [`Popover::non_blocking_dismiss`].

use std::rc::Rc;

use rune::{Color, El, HasPopup, KeyEvent, KeyHandler, Shadow, Side, Transition, Tx, col, el, row, text};

mod arrow;

#[cfg(test)]
pub(crate) use self::arrow::{arrow_span, arrow_span_inset};
use self::arrow::{DEFAULT_ARROW_SIZE, build_arrow_el, read_cross_span};
use super::overlay::{anchor_origin, anchor_trigger, content_key, scrim_key, trigger_key};
use super::popover::{
    PopupSurface, is_outside_dismiss_button, picked_matches_excluded, raised_with_shadows,
    resolve_popup_border, resolve_popup_fill,
};
use crate::{Acts, ControlSize, IconButton, IconButtonVariant, Kit, Placement};

/// Builds dismissal wiring for an open popover given
/// `(scrim_key, escape, non_blocking, excluded_keys)`. Returns `(dismiss, outside_observer)` where
/// `outside_observer` is mounted inside the surface when `non_blocking` is `true` so outside
/// presses close the popover while passing through.
type CloseDismiss =
    Box<dyn FnOnce(String, bool, bool, Vec<String>) -> (Option<crate::headless::Dismiss>, Option<El>)>;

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
    content_key: Option<String>,
    trigger: Option<El>,
    anchor: PopoverAnchor,
    title: Option<String>,
    label: Option<String>,
    description: Option<String>,
    body: Vec<El>,
    open: bool,
    has_popup: Option<HasPopup>,
    controls: bool,
    placement: Placement,
    gutter: f32,
    boundary: Option<String>,
    padding: f32,
    min_width: Option<f32>,
    max_width: Option<f32>,
    width: Option<f32>,
    surface: PopupSurface,
    shadows: Option<Vec<Shadow>>,
    arrow: bool,
    arrow_size: f32,
    arrow_inset: Option<f32>,
    close_on_escape: Option<bool>,
    focus_return: bool,
    focus_return_key: Option<String>,
    on_key: Option<KeyHandler>,
    modal_wheel_outside: bool,
    modal_wheel_through: bool,
    non_blocking_dismiss: bool,
    exclude_anchor_press: bool,
    exclude_dismiss_keys: Vec<String>,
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
            content_key: None,
            trigger: None,
            anchor: PopoverAnchor::Trigger,
            title: None,
            label: None,
            description: None,
            body: Vec::new(),
            open: false,
            has_popup: Some(HasPopup::Dialog),
            controls: true,
            placement: Placement::Bottom,
            gutter: 4.0,
            boundary: None,
            padding: 12.0,
            min_width: None,
            max_width: None,
            width: None,
            surface: PopupSurface::default(),
            shadows: None,
            arrow: false,
            arrow_size: DEFAULT_ARROW_SIZE,
            arrow_inset: None,
            close_on_escape: None,
            focus_return: true,
            focus_return_key: None,
            on_key: None,
            modal_wheel_outside: false,
            modal_wheel_through: false,
            non_blocking_dismiss: false,
            exclude_anchor_press: true,
            exclude_dismiss_keys: Vec::new(),
            close: Acts::default(),
            dismiss: None,
        }
    }

    /// Overrides the element key stamped onto the open floating surface (default `{key}-content`).
    /// Passing an empty string restores the default `{key}-content`.
    pub fn content_key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        self.content_key = (!key.is_empty()).then_some(key);
        self
    }

    pub fn trigger(mut self, t: El) -> Self {
        self.trigger = Some(t);
        self
    }

    /// Sets `aria-haspopup` on the trigger (defaults to `Some(HasPopup::Dialog)`, matching
    /// [`crate::headless::Popover`]). Pass `None` to omit `aria-haspopup`.
    pub fn has_popup(mut self, kind: Option<HasPopup>) -> Self {
        self.has_popup = kind;
        self
    }

    /// Whether the trigger emits `aria-controls` targeting the open surface key (defaults to
    /// `true`, omitted while closed, matching [`crate::headless::Popover`]).
    pub fn controls(mut self, on: bool) -> Self {
        self.controls = on;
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
    /// Off by default (`false`). Adjust the arrow height with [`Self::arrow_size`] (default `6.0`)
    /// and minimum corner inset with [`Self::arrow_inset`] (default `0.0` or
    /// [`Metrics::popover_arrow_inset`](crate::Metrics::popover_arrow_inset)).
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

    /// Minimum distance in points between the pointer arrow's base and each corner beyond the
    /// surface's corner radius when [`Self::arrow`] is enabled. Defaults to
    /// [`Metrics::popover_arrow_inset`](crate::Metrics::popover_arrow_inset) (or `0.0` when unset).
    /// Passing `0.0` overrides a theme default; negative or non-finite values clamp to `0.0`.
    /// When the inset plus the arrow base exceeds the flat edge, the arrow stays centred at full
    /// size. May be called before or after [`Self::arrow`] and [`Self::arrow_size`].
    pub fn arrow_inset(mut self, inset: f32) -> Self {
        self.arrow_inset = Some(crate::tokens::metrics::non_neg(inset));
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

    /// Overrides the popover's box-shadow elevation layers (defaults to `k.elevation.md`). Pass an
    /// empty `Vec` to suppress elevation shadows altogether.
    pub fn shadows(mut self, layers: impl Into<Vec<Shadow>>) -> Self {
        self.shadows = Some(layers.into());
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

    /// Overrides [`Kit::popover_escape`] for this popover instance: `true` dismisses on `Escape`
    /// even when the kit disables it, and `false` suppresses `Escape` dismissal even when the kit
    /// enables it. Applies to both blocking and non-blocking dismissal in any builder call order.
    pub fn close_on_escape(mut self, enabled: bool) -> Self {
        self.close_on_escape = Some(enabled);
        self
    }

    /// Controls whether closing the popover returns keyboard focus to its trigger or anchor
    /// element (`true` by default). Set `false` for non-activating or editor-attached popovers
    /// that must not steal focus back when dismissed.
    pub fn focus_return(mut self, enabled: bool) -> Self {
        self.focus_return = enabled;
        self
    }

    /// Overrides the element key focus returns to when this popover closes (defaults to
    /// `{key}-trigger`, or the [`Self::anchor_key`] when set). Passing an empty string restores
    /// the default target. Ignored when [`Self::focus_return`] is `false`.
    pub fn focus_return_key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        self.focus_return_key = (!key.is_empty()).then_some(key);
        self
    }

    /// Handles key-down events bubbling from focused elements inside the open popover surface,
    /// wired via [`El::chain_on_key_handler`](rune::El::chain_on_key_handler). Return `true` to
    /// consume the key or `false` to let it continue bubbling (for example to `Escape` dismissal).
    pub fn on_key<S: 'static>(
        self,
        f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_key_handler(KeyHandler::new(f))
    }

    /// [`Self::on_key`] accepting a pre-erased [`KeyHandler`].
    pub fn on_key_handler(mut self, handler: KeyHandler) -> Self {
        self.on_key = Some(handler);
        self
    }

    /// Close requests: the close button and presses outside, and Escape when enabled
    /// ([`Self::close_on_escape`] or [`Kit::popover_escape`]).
    pub fn on_close<S: 'static>(mut self, f: impl Fn(&mut S) + Clone + 'static) -> Self {
        let close = f.clone();
        self.dismiss = Some(Box::new(move |key, escape, non_blocking, excluded| {
            build_close_dismiss(
                key,
                escape,
                non_blocking,
                excluded,
                Rc::new(move |s: &mut S, _: &mut Tx| close(s)),
            )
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
    ///     tx.focus("after", tx.by_keys());
    /// });
    /// ```
    pub fn on_close_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        let f = Rc::new(f);
        let dismiss = Rc::clone(&f);
        self.dismiss = Some(Box::new(move |key, escape, non_blocking, excluded| {
            build_close_dismiss(key, escape, non_blocking, excluded, dismiss)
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
        if enabled { self.modal_wheel_through = false; }
        self
    }

    /// Lets a wheel or trackpad scroll (including momentum) outside the popover scroll what lies
    /// beneath while the popover stays open (matching
    /// [`El::modal_wheel_through`](rune::El::modal_wheel_through)).
    ///
    /// Off by default (`false`). Wheels inside the popover stay inside it, and outside presses
    /// still dismiss it. Enabling this clears [`Self::modal_wheel_outside`] (and vice versa).
    pub fn modal_wheel_through(mut self, enabled: bool) -> Self {
        self.modal_wheel_through = enabled;
        if enabled { self.modal_wheel_outside = false; }
        self
    }

    /// When `true` and [`Self::on_close`] or [`Self::on_close_tx`] is set, omits the blocking
    /// outside-press scrim and instead observes window button-down events via a passive child
    /// (`El::on_any_press`), matching [`crate::PopupList::non_blocking_dismiss`]. Outside clicks
    /// both close the popover and pass straight through to the clicked target (and hover/wheel
    /// events pass through unimpeded), while leaving the returned surface's own `on_any_press`
    /// slot free for callers. Only primary, secondary, and middle presses dismiss; navigation and
    /// auxiliary buttons (`Back`, `Forward`, `Other`) are ignored. Presses on the popover's
    /// anchor/trigger are excluded by default
    /// ([`Self::exclude_anchor_press`]) so toggle buttons never double-toggle. Escape dismissal
    /// follows [`Self::close_on_escape`] or [`Kit::popover_escape`].
    ///
    /// Off by default (`false`). May be called before or after [`Self::on_close`] /
    /// [`Self::on_close_tx`].
    pub fn non_blocking_dismiss(mut self, enabled: bool) -> Self {
        self.non_blocking_dismiss = enabled;
        self
    }

    /// When `true` (default on [`Popover`]) and [`Self::non_blocking_dismiss`] is active, ignores
    /// outside presses that land on the popover's trigger (`{key}-trigger`) or [`Self::anchor_key`]
    /// (including nested labels and icons inside it) so clicking a toggle button closes the
    /// popover once instead of closing and immediately reopening it.
    pub fn exclude_anchor_press(mut self, exclude: bool) -> Self {
        self.exclude_anchor_press = exclude;
        self
    }

    /// Excludes presses landing on the element keyed `key` (or any descendant inside it) from
    /// triggering [`Self::non_blocking_dismiss`]. Empty strings are ignored.
    pub fn exclude_dismiss_key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        if !key.is_empty() && !self.exclude_dismiss_keys.iter().any(|k| k == &key) {
            self.exclude_dismiss_keys.push(key);
        }
        self
    }

    /// Excludes presses landing on any element keyed in `keys` (or any descendant inside them)
    /// from triggering [`Self::non_blocking_dismiss`]. Empty strings are ignored.
    pub fn exclude_dismiss_keys(
        mut self,
        keys: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        for key in keys {
            self = self.exclude_dismiss_key(key);
        }
        self
    }

    fn trigger_el(&mut self) -> El {
        let open = self.open;
        let has_popup = self.has_popup;
        let panel_key = (open && self.controls)
            .then(|| self.content_key.clone().unwrap_or_else(|| content_key(&self.key)));
        let trigger = self.trigger.take().map(|mut t| {
            t = t.expanded(open);
            if let Some(kind) = has_popup {
                t = t.has_popup(kind);
            }
            if let Some(panel_key) = panel_key {
                t = t.controls(panel_key);
            }
            t
        });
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
    /// surface (`{key}-content` or [`Self::content_key`], with title/close/description/body/arrow/
    /// focus return) into `layer`. Does nothing while closed. Pair with [`Self::build_trigger`]
    /// using the same `key`, or anchor via [`Self::anchor_key`] / [`Self::at`] (matching
    /// [`crate::Menu::build_overlay`]).
    pub fn build_overlay(self, k: &Kit, layer: &mut Vec<El>) {
        if !self.open {
            return;
        }
        let default_trigger = trigger_key(&self.key);
        let panel_key = self.content_key.unwrap_or_else(|| content_key(&self.key));
        enum ResolvedAnchor {
            Key(String),
            Rect([f32; 4]),
        }
        let (resolved_anchor, default_focus_return_key) = match self.anchor {
            PopoverAnchor::Trigger => (ResolvedAnchor::Key(default_trigger.clone()), default_trigger),
            PopoverAnchor::Key(custom) => (ResolvedAnchor::Key(custom.clone()), custom),
            PopoverAnchor::Point(x, y) => {
                let point = format!("{}-point", self.key);
                layer.push(el().key(point.as_str()).absolute(x, y).size(0.0, 0.0).unmirrored().a11y_hidden());
                (ResolvedAnchor::Key(point), default_trigger)
            }
            PopoverAnchor::Rect(rect) => (ResolvedAnchor::Rect(rect), default_trigger),
        };

        let mut excluded = self.exclude_dismiss_keys;
        if self.exclude_anchor_press
            && !default_focus_return_key.is_empty()
            && !excluded.iter().any(|k| k == &default_focus_return_key)
        {
            excluded.push(default_focus_return_key.clone());
        }

        let active_arrow = (self.arrow && self.arrow_size > 0.0).then_some(self.arrow_size);
        let (resolved_side, resolved_align) = if active_arrow.is_some() {
            rune::memo::anchor_placement(&panel_key).unwrap_or_else(|| self.placement.split())
        } else {
            self.placement.split()
        };

        let escape = self.close_on_escape.unwrap_or(k.popover_escape);
        let (dismiss, outside_observer) = match self.dismiss {
            Some(make_dismiss) => {
                make_dismiss(scrim_key(&self.key), escape, self.non_blocking_dismiss, excluded)
            }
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
            let inset = self.arrow_inset.unwrap_or_else(|| k.popover_arrow_inset());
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
                inset,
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

        let mut surface = raised_with_shadows(k, content, k.radius.md, self.surface, self.shadows.as_deref())
            .transition(Transition::scale_anchor(0.96, anchor_origin(resolved_side, resolved_align)))
            .token_motion(k.motion.overlay)
            .key(panel_key)
            .role("dialog")
            .description(self.description.unwrap_or_default());
        if self.focus_return {
            let target = self.focus_return_key.unwrap_or(default_focus_return_key);
            surface = surface.focus_return(target);
        }
        if let Some(label) = surface_label {
            surface = surface.label(label);
        }

        if let Some(mut d) = dismiss {
            if self.modal_wheel_through {
                d = d.modal_wheel_through(true);
            } else if self.modal_wheel_outside {
                d = d.modal_wheel_outside(true);
            }
            surface = match &resolved_anchor {
                ResolvedAnchor::Key(key) => d.mount_anchored(surface, key, layer),
                ResolvedAnchor::Rect(_) => d.mount(surface, layer),
            };
        }

        if let Some(on_key) = self.on_key {
            surface = surface.chain_on_key_handler(on_key);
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
    excluded: Vec<String>,
    on_close: Rc<dyn Fn(&mut S, &mut Tx)>,
) -> (Option<crate::headless::Dismiss>, Option<El>) {
    if non_blocking {
        let esc = Rc::clone(&on_close);
        let dismiss = escape.then(|| {
            crate::headless::Dismiss::escape_only_tx(move |s: &mut S, tx: &mut Tx| esc(s, tx))
        });
        let observer = if excluded.is_empty() {
            el().key("dismiss-observer")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .a11y_hidden()
                .on_any_press(move |s: &mut S, btn, p, tx| {
                    if is_outside_dismiss_button(btn)
                        && (p.x < 0.0 || p.y < 0.0 || p.x > p.w || p.y > p.h)
                    {
                        on_close(s, tx);
                    } else {
                        tx.live_only();
                    }
                })
        } else {
            let excluded: Rc<[String]> = excluded.into();
            el().key("dismiss-observer")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .a11y_hidden()
                .on_any_press(move |_s: &mut S, btn, p, tx| {
                    if is_outside_dismiss_button(btn)
                        && (p.x < 0.0 || p.y < 0.0 || p.x > p.w || p.y > p.h)
                    {
                        tx.live_only();
                        let excluded = Rc::clone(&excluded);
                        let on_close = Rc::clone(&on_close);
                        tx.elements_at(p.window_x, p.window_y, move |s: &mut S, stack, tx: &mut Tx| {
                            if picked_matches_excluded(&stack, &excluded) {
                                tx.live_only();
                                return;
                            }
                            on_close(s, tx);
                        });
                    } else {
                        tx.live_only();
                    }
                })
        };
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

#[cfg(test)]
mod arrow_tests;
#[cfg(test)]
#[path = "popover_dismiss_tests.rs"]
mod dismiss_tests;
#[cfg(test)]
#[path = "popover_split_tests.rs"]
mod split_tests;
