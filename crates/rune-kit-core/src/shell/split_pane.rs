//! A nestable two-pane flex split ([`SplitPane`]) along [`SplitAxis::Horizontal`] or
//! [`SplitAxis::Vertical`] with a draggable divider, per-side minimum point sizes, keyboard
//! stepping, `separator` accessibility, pointer shielding over child panes during drags, and
//! lost-release recovery that scales to arbitrarily nested splits in one window.
//!
//! The app owns its split tree and each split's ratio (`f32` in `0.0..=1.0`). Compose
//! [`SplitPane`]s recursively to lay out arbitrary binary split trees such as `A | (B / C)`.

use std::cell::OnceCell;
use std::rc::Rc;

use rune::{Color, Cursor, Direction, Drag, El, Key, KeyEvent, Orientation, Tx};
use rune_headless::split_drag::{DragDirection, SplitKeyAxis};
pub(crate) use rune_headless::split_drag::clamp_ratio;

mod bind;
mod build;
mod drag;

use self::drag::SplitDrag;

#[cfg(test)]
use self::drag::{SplitMap, active_drag, cached_span, kept, path_contains, pointer_all};
#[cfg(test)]
use crate::Kit;
#[cfg(test)]
use rune::el;
#[cfg(test)]
use rune_headless::split_drag::ratio_bounds;
#[cfg(test)]
use std::cell::RefCell;

#[cfg(test)]
#[path = "split_pane_tests.rs"]
mod tests;

const DEFAULT_DIVIDER_WIDTH: f32 = 1.0;
const DEFAULT_HANDLE_SIZE: f32 = 6.0;
const DEFAULT_FINE_STEP: f32 = 0.02;
const DEFAULT_COARSE_STEP: f32 = 0.10;
const DEFAULT_LABEL: &str = "Resize panes";

/// The layout direction of a [`SplitPane`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SplitAxis {
    /// Two panes placed side by side (`row`), separated by a vertical divider (`Cursor::ResizeEw`).
    #[default]
    Horizontal,
    /// Two panes stacked top to bottom (`col`), separated by a horizontal divider (`Cursor::ResizeNs`).
    Vertical,
}

impl SplitAxis {
    fn cursor(self) -> Cursor {
        match self { SplitAxis::Horizontal => Cursor::ResizeEw, SplitAxis::Vertical => Cursor::ResizeNs }
    }
    /// WAI-ARIA `aria-orientation` of the separator bar itself: a vertical bar divides side-by-side
    /// panes, and a horizontal bar divides top-and-bottom panes.
    fn aria_orientation(self) -> Orientation {
        match self { SplitAxis::Horizontal => Orientation::Vertical, SplitAxis::Vertical => Orientation::Horizontal }
    }
    fn span(self, size: [f32; 2]) -> f32 {
        match self { SplitAxis::Horizontal => size[0], SplitAxis::Vertical => size[1] }
    }
    fn key_axis(self) -> SplitKeyAxis {
        match self { SplitAxis::Horizontal => SplitKeyAxis::Horizontal, SplitAxis::Vertical => SplitKeyAxis::Vertical }
    }
    fn drag_input(self, d: &Drag) -> (f32, DragDirection) {
        match self {
            SplitAxis::Horizontal => (d.dx, DragDirection::from_reversed(d.direction() == Direction::Rtl)),
            SplitAxis::Vertical => (d.dy, DragDirection::Forward),
        }
    }
}

/// Where a [`SplitPane`]'s [`min_first`](SplitPane::min_first) and
/// [`min_second`](SplitPane::min_second) point minimums are enforced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MinApplies {
    /// Clamp both the drawn pane layout and user-driven changes (default).
    #[default]
    LayoutAndChanges,
    /// Clamp only user-driven changes (drag, keyboard step, assistive range), leaving the
    /// drawn layout at the ratio given to [`SplitPane::new`].
    Changes,
}

/// Returns the drawn split ratio in `0.0..=1.0`, enforcing minimums only for
/// [`MinApplies::LayoutAndChanges`].
pub(crate) fn drawn_ratio(
    ratio: f32,
    available: f32,
    min_first: f32,
    min_second: f32,
    min_applies: MinApplies,
) -> f32 {
    match min_applies {
        MinApplies::LayoutAndChanges => clamp_ratio(ratio, available, min_first, min_second),
        MinApplies::Changes => if ratio.is_finite() { ratio.clamp(0.0, 1.0) } else { 0.5 },
    }
}

/// Returns whether a measured container `span` falls strictly below the configured overlay breakpoint.
pub(crate) fn is_overlay_span(span: f32, overlay_below: Option<f32>) -> bool {
    match overlay_below {
        Some(bp) if bp.is_finite() && bp > 0.0 => span.is_finite() && span > 0.0 && span < bp,
        _ => false,
    }
}

/// Effective minimum for the first pane: `0.0` while the secondary pane floats as an overlay
/// because the first pane already occupies the full container underneath.
pub(crate) fn effective_min_first(span: f32, min_first: f32, overlay_below: Option<f32>) -> f32 {
    if is_overlay_span(span, overlay_below) { 0.0 } else { min_first }
}

#[derive(Clone, Copy)]
struct HandleCfg {
    axis: SplitAxis,
    ratio: f32,
    min_first: f32,
    min_second: f32,
    min_applies: MinApplies,
    overlay_below: Option<f32>,
    divider_width: f32,
    fine: f32,
    coarse: f32,
    tab_stop: bool,
}

impl HandleCfg {
    fn clamp_inputs(self, drag: Option<&Rc<SplitDrag>>, measured: Option<f32>) -> (f32, f32) {
        let span = drag.map(|d| d.span.get()).filter(|&s| s > 0.0).or(measured).unwrap_or(0.0);
        let avail = (span - self.divider_width).max(0.0);
        let min_f = effective_min_first(span, self.min_first, self.overlay_below);
        (avail, min_f)
    }
}

type ChangeBind = Box<dyn FnOnce(El, HandleCfg, Rc<OnceCell<Rc<SplitDrag>>>, Option<f32>) -> El>;
type DoubleBind = Box<dyn FnOnce(El, El, bool) -> (El, El)>;
type DismissBind = Box<dyn FnOnce(El, El) -> (El, El)>;

enum HandleOverlay {
    El(El),
    With(Box<dyn FnOnce(SplitAxis, bool) -> El>),
}

/// A nestable two-pane flex split with a draggable divider handle.
///
/// The app owns the split tree and each split's `ratio` in `0.0..=1.0`. Nest `SplitPane`s
/// arbitrarily deep (for example `A | (B / C)`) with a unique [`Self::key`] on each split.
///
/// While a divider is dragged, every other pane in the split tree is shielded from pointer move
/// and hover events so drags passing over interactive surfaces never leak into them, and lost
/// releases recover automatically on blur, cancel, unmount, or subsequent pointer motion.
///
/// ```
/// # use rune::{El, el};
/// # use rune_kit_core::{Kit, SplitAxis, SplitPane};
/// # struct App { outer: f32, inner: f32 }
/// # let s = App { outer: 0.4, inner: 0.5 };
/// # let k = &Kit::neutral(true);
/// let right = SplitPane::vertical(s.inner, el().key("b"), el().key("c"))
///     .key("right-split")
///     .min_sizes(80.0, 80.0)
///     .label("Resize top and bottom panes")
///     .on_change(|s: &mut App, r| s.inner = r)
///     .on_double_press(|s: &mut App| s.inner = 0.5)
///     .build(k);
/// let _root: El = SplitPane::new(SplitAxis::Horizontal, s.outer, el().key("a"), right)
///     .key("root-split")
///     .min_sizes(120.0, 160.0)
///     .label("Resize left and right panes")
///     .tab_stop(true)
///     .on_change(|s: &mut App, r| s.outer = r)
///     .on_double_press(|s: &mut App| s.outer = 0.5)
///     .build(k);
/// ```
pub struct SplitPane {
    axis: SplitAxis,
    ratio: f32,
    first: El,
    second: El,
    key: Option<String>,
    handle_key: Option<String>,
    min_first: f32,
    min_second: f32,
    min_applies: MinApplies,
    overlay_below: Option<f32>,
    overlay_scrim: Option<Color>,
    divider_width: f32,
    handle_size: f32,
    handle_hit_slop: f32,
    divider_color: Option<Color>,
    hover_color: Option<Color>,
    active_color: Option<Color>,
    disabled: bool,
    handle_overlay: Option<HandleOverlay>,
    label: Option<String>,
    help: Option<String>,
    tab_stop: bool,
    step: [f32; 2],
    bind_change: Option<ChangeBind>,
    bind_double: Option<DoubleBind>,
    bind_dismiss: Option<DismissBind>,
}

impl SplitPane {
    /// Creates a two-pane split along `axis` with `first` taking `ratio` (`0.0..=1.0`) of the
    /// available space and `second` taking `1.0 - ratio`.
    pub fn new(axis: SplitAxis, ratio: f32, first: El, second: El) -> SplitPane {
        SplitPane {
            axis,
            ratio: if ratio.is_finite() { ratio.clamp(0.0, 1.0) } else { 0.5 },
            first,
            second,
            key: None,
            handle_key: None,
            min_first: 0.0,
            min_second: 0.0,
            min_applies: MinApplies::LayoutAndChanges,
            overlay_below: None,
            overlay_scrim: None,
            divider_width: DEFAULT_DIVIDER_WIDTH,
            handle_size: DEFAULT_HANDLE_SIZE,
            handle_hit_slop: 0.0,
            divider_color: None,
            hover_color: None,
            active_color: None,
            disabled: false,
            handle_overlay: None,
            label: None,
            help: None,
            tab_stop: false,
            step: [DEFAULT_FINE_STEP, DEFAULT_COARSE_STEP],
            bind_change: None,
            bind_double: None,
            bind_dismiss: None,
        }
    }
    /// Shorthand for `SplitPane::new(SplitAxis::Horizontal, ratio, first, second)`.
    pub fn horizontal(ratio: f32, first: El, second: El) -> SplitPane { SplitPane::new(SplitAxis::Horizontal, ratio, first, second) }
    /// Shorthand for `SplitPane::new(SplitAxis::Vertical, ratio, first, second)`.
    pub fn vertical(ratio: f32, first: El, second: El) -> SplitPane { SplitPane::new(SplitAxis::Vertical, ratio, first, second) }
    /// Sets the split container's key (default `"split-pane"`) and derives the handle's key as
    /// `"{key}-handle"` unless [`Self::handle_key`] is set. Give each nested `SplitPane` its own key.
    pub fn key(mut self, key: impl Into<String>) -> Self { self.key = Some(key.into()); self }
    /// Sets an explicit key for the draggable divider handle element.
    pub fn handle_key(mut self, key: impl Into<String>) -> Self { self.handle_key = Some(key.into()); self }
    /// Minimum size in points for the first pane (clamped against the measured container size). Default `0.0`.
    pub fn min_first(mut self, points: f32) -> Self { self.min_first = if points.is_finite() { points.max(0.0) } else { 0.0 }; self }
    /// Minimum size in points for the second pane (clamped against the measured container size). Default `0.0`.
    pub fn min_second(mut self, points: f32) -> Self { self.min_second = if points.is_finite() { points.max(0.0) } else { 0.0 }; self }
    /// Sets minimum sizes in points for both `first` and `second` panes.
    pub fn min_sizes(self, first: f32, second: f32) -> Self { self.min_first(first).min_second(second) }
    /// Controls whether [`Self::min_first`] and [`Self::min_second`] clamp both the drawn layout
    /// and user changes ([`MinApplies::LayoutAndChanges`], default) or only user-driven changes
    /// ([`MinApplies::Changes`]), leaving the drawn layout at the caller's ratio.
    pub fn min_applies(mut self, applies: MinApplies) -> Self { self.min_applies = applies; self }
    /// Collapses the secondary pane into a docked overlay drawer when the container's measured
    /// span along `axis` (width for [`SplitAxis::Horizontal`], height for [`SplitAxis::Vertical`])
    /// is strictly less than `points`.
    ///
    /// While overlaid, `first` occupies the full container and `second` floats anchored to the
    /// trailing edge (right in LTR horizontal, left in RTL horizontal, bottom in vertical) at its
    /// clamped size — keeping the same draggable divider handle, keyboard separator, double-press
    /// callback, and stored `ratio`. Because `first` already fills the container, `min_first` does
    /// not constrain the drawer while overlaid; `min_second` is still enforced up to the available
    /// span. At or above `points` (or before layout measurement), the panes render side by side.
    ///
    /// Non-finite or `<= 0.0` values disable overlay mode. Give each nested `SplitPane` a unique
    /// [`Self::key`] so layout measurement scopes to that split.
    ///
    /// ```
    /// # use rune::el;
    /// # use rune_kit_core::{Kit, SplitPane};
    /// # struct App { ratio: f32, open: bool }
    /// # let s = App { ratio: 0.7, open: true };
    /// # let k = &Kit::neutral(true);
    /// let _pane = SplitPane::horizontal(s.ratio, el().key("main"), el().key("inspector"))
    ///     .key("workspace")
    ///     .min_sizes(480.0, 320.0)
    ///     .overlay_below(1024.0)
    ///     .overlay_scrim(k.c.scrim)
    ///     .on_overlay_dismiss(|s: &mut App| s.open = false)
    ///     .on_change(|s: &mut App, r| s.ratio = r)
    ///     .build(k);
    /// ```
    pub fn overlay_below(mut self, points: f32) -> Self {
        self.overlay_below = (points.is_finite() && points > 0.0).then_some(points);
        self
    }
    /// Backdrop color painted over `first` behind the floating `second` drawer while in overlay
    /// mode (for example `kit.c.scrim`). Ignored while in inline mode.
    ///
    /// Setting a scrim intercepts pointer input over the exposed portion of `first`. When neither
    /// `overlay_scrim` nor [`Self::on_overlay_dismiss`] is set, no scrim is mounted and `first`
    /// stays interactive behind the drawer.
    pub fn overlay_scrim(mut self, color: Color) -> Self {
        self.overlay_scrim = Some(color);
        self
    }
    /// Called when the user dismisses the floating `second` drawer in overlay mode by pressing the
    /// backdrop outside `second` (primary or secondary press) or pressing `Escape` outside an
    /// active divider drag. Ignored while in inline mode.
    ///
    /// Mounts a transparent press-catching scrim keyed `"{key}-scrim"` (or `"split-scrim"` when
    /// keyless) unless [`Self::overlay_scrim`] supplies a tint.
    pub fn on_overlay_dismiss<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_overlay_dismiss_tx(move |s: &mut S, _| f(s))
    }
    /// [`Self::on_overlay_dismiss`] with access to the commit transaction [`Tx`].
    pub fn on_overlay_dismiss_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        let f = Rc::new(f);
        self.bind_dismiss = Some(Box::new(move |scrim: El, drawer: El| {
            let f_primary = Rc::clone(&f);
            let f_secondary = Rc::clone(&f);
            let scrim = scrim
                .on_press(move |s: &mut S, tx: &mut Tx| f_primary(s, tx))
                .on_secondary_press(move |s: &mut S, _, tx: &mut Tx| f_secondary(s, tx));
            let drawer = drawer.on_escape(move |s: &mut S, tx: &mut Tx| f(s, tx));
            (scrim, drawer)
        }));
        self
    }
    /// Thickness in points of the visible divider line between the panes (default `1.0`).
    pub fn divider_width(mut self, points: f32) -> Self { self.divider_width = if points.is_finite() { points.max(0.0) } else { DEFAULT_DIVIDER_WIDTH }; self }
    /// Hit-target width (horizontal) or height (vertical) of the grab handle in points (default `6.0`).
    pub fn handle_size(mut self, points: f32) -> Self { self.handle_size = if points.is_finite() && points > 0.0 { points } else { DEFAULT_HANDLE_SIZE }; self }
    /// Optional extra pointer hit-area outset (in points) across the grab handle's resize axis via
    /// [`El::hit_slop_xy`](rune::El::hit_slop_xy) without changing layout (default `0.0`).
    pub fn handle_hit_slop(mut self, points: f32) -> Self { self.handle_hit_slop = points; self }
    /// Color of the divider line at rest (default `kit.c.border_muted`).
    pub fn divider_color(mut self, color: Color) -> Self { self.divider_color = Some(color); self }
    /// Color of the divider line while the handle is hovered (ignored when [`Self::disabled`]).
    pub fn hover_color(mut self, color: Color) -> Self { self.hover_color = Some(color); self }
    /// Color of the divider line while dragged (default `kit.c.border_focus`).
    pub fn active_color(mut self, color: Color) -> Self { self.active_color = Some(color); self }
    /// Disables resizing: suppresses resize cursor, pointer drag, double-press, keyboard stepping,
    /// assistive range changes, and cancels any active drag so no drag shield is orphaned.
    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
    /// Mounts a custom visual overlay centred inside the divider handle (for example a hover grip
    /// pill using `group_opacity`). Replaces any prior [`Self::handle_overlay_with`].
    pub fn handle_overlay(mut self, overlay: El) -> Self {
        self.handle_overlay = Some(HandleOverlay::El(overlay));
        self
    }
    /// Builds a custom overlay centred inside the divider handle with `(axis, disabled)`.
    /// Replaces any prior [`Self::handle_overlay`].
    pub fn handle_overlay_with(mut self, f: impl FnOnce(SplitAxis, bool) -> El + 'static) -> Self {
        self.handle_overlay = Some(HandleOverlay::With(Box::new(f)));
        self
    }
    /// Accessible name for the `separator` handle (default `"Resize panes"`). Blank strings keep the default.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = crate::nonblank(label);
        self
    }
    /// Hover tooltip text ([`El::help`](rune::El::help)) attached to the divider handle. Blank
    /// strings leave no tooltip.
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.help = crate::nonblank(text);
        self
    }
    /// Makes the divider handle a keyboard Tab stop with a visible focus ring (default `false`,
    /// matching `SplitView`). While focused, axis arrows step by `fine` (Shift for `coarse`),
    /// `Home`/`End` jump to the clamped bounds, and `Enter`/`Space` invoke [`Self::on_double_press`].
    pub fn tab_stop(mut self, on: bool) -> Self { self.tab_stop = on; self }
    /// Ratio increments for plain (`fine`) and Shift-modified (`coarse`) arrow keys, and the step
    /// reported for assistive technology (`fine`). Default `(0.02, 0.10)`.
    pub fn step(mut self, fine: f32, coarse: f32) -> Self {
        let fine = if fine.is_finite() && fine > 0.0 { fine } else { DEFAULT_FINE_STEP };
        let coarse = if coarse.is_finite() && coarse > 0.0 { coarse } else { fine };
        self.step = [fine, coarse];
        self
    }
    /// Called with the new clamped ratio (`0.0..=1.0`) on drag, keyboard step, assistive range
    /// adjustment, or cancelled-drag restore.
    pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, f32) + 'static) -> Self {
        self.on_change_tx(move |s: &mut S, ratio, _| f(s, ratio))
    }
    /// [`Self::on_change`] with access to the commit transaction [`Tx`].
    pub fn on_change_tx<S: 'static>(mut self, f: impl Fn(&mut S, f32, &mut Tx) + 'static) -> Self {
        self.bind_change = Some(bind::change_bind::<S>(f));
        self
    }
    /// Called when the user double-clicks the divider handle, or presses `Enter`/`Space` while
    /// focused (`tab_stop(true)`). Never forces a hardcoded `0.5` reset.
    pub fn on_double_press<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_double_press_tx(move |s: &mut S, _| f(s))
    }
    /// [`Self::on_double_press`] with access to the commit transaction [`Tx`].
    pub fn on_double_press_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        let f = Rc::new(f);
        self.bind_double = Some(Box::new(move |handle: El, mut anchor: El, tab_stop: bool| {
            let f_dbl = Rc::clone(&f);
            let handle = handle.on_double_press(move |s: &mut S, tx: &mut Tx| f_dbl(s, tx));
            if tab_stop {
                anchor = anchor.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
                    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo || ev.mods.shift { return false; }
                    if !matches!(&ev.key, Key::Enter) && !matches!(&ev.key, Key::Text(t) if t == " ") { return false; }
                    if tx.key_repeat() { tx.live_only(); } else { f(s, tx); }
                    true
                });
            }
            (handle, anchor)
        }));
        self
    }
}
