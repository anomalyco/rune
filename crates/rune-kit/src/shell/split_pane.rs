//! A nestable two-pane flex split ([`SplitPane`]) along [`SplitAxis::Horizontal`] or
//! [`SplitAxis::Vertical`] with a draggable divider, per-side minimum point sizes, keyboard
//! stepping, `separator` accessibility, pointer shielding over child panes during drags, and
//! lost-release recovery that scales to arbitrarily nested splits in one window.
//!
//! The app owns its split tree and each split's ratio (`f32` in `0.0..=1.0`). Compose
//! [`SplitPane`]s recursively to lay out arbitrary binary split trees such as `A | (B / C)`.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::{Color, Cursor, Direction, Drag, El, Key, KeyEvent, Orientation, Phase, Transition, Tx, col, el, memo, row};

use crate::Kit;
use crate::grip::Grip;

#[cfg(test)]
#[path = "split_pane_tests.rs"]
mod tests;

const DEFAULT_DIVIDER_WIDTH: f32 = 1.0;
const DEFAULT_HANDLE_SIZE: f32 = 6.0;
const DEFAULT_FINE_STEP: f32 = 0.02;
const DEFAULT_COARSE_STEP: f32 = 0.10;
const DEFAULT_LABEL: &str = "Resize panes";
const KEPT_SPLITS: usize = 256;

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
    fn travel(self, d: &Drag) -> f32 {
        match self {
            SplitAxis::Horizontal => if d.direction() == Direction::Rtl { -d.dx } else { d.dx },
            SplitAxis::Vertical => d.dy,
        }
    }
}

/// Inclusive ratio bounds `(min, max)` in `0.0..=1.0` that keep both panes at or above their
/// minimum point sizes within `available` points of pane space. When `min_first + min_second`
/// meets or exceeds `available`, both bounds collapse to the proportional split so clamping never panics.
pub(crate) fn ratio_bounds(available: f32, min_first: f32, min_second: f32) -> (f32, f32) {
    if !available.is_finite() || available <= 0.0 { return (0.0, 1.0); }
    let min_f = if min_first.is_finite() { min_first.max(0.0) } else { 0.0 };
    let min_s = if min_second.is_finite() { min_second.max(0.0) } else { 0.0 };
    let sum = min_f + min_s;
    if sum >= available {
        let mid = if sum > 0.0 { (min_f / sum).clamp(0.0, 1.0) } else { 0.5 };
        return (mid, mid);
    }
    let lo = (min_f / available).clamp(0.0, 1.0);
    let hi = (1.0 - min_s / available).clamp(lo, 1.0);
    (lo, hi)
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

/// Clamps `ratio` into the valid bounds for `available` points with `min_first` and `min_second`.
pub(crate) fn clamp_ratio(ratio: f32, available: f32, min_first: f32, min_second: f32) -> f32 {
    let r = if ratio.is_finite() { ratio.clamp(0.0, 1.0) } else { 0.5 };
    let (lo, hi) = ratio_bounds(available, min_first, min_second);
    r.clamp(lo, hi)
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

#[derive(Clone, Copy, Debug, PartialEq)]
struct DragStart { ratio: f32, available: f32, min_first: f32 }

/// Per-instance drag tracking kept across rebuilds by `(runtime_id, container_path)` so
/// arbitrarily many nested `SplitPane`s recover lost releases with no app-side grip state.
pub(crate) struct SplitDrag {
    grip: Cell<Grip<DragStart>>,
    span: Cell<f32>,
    axis: Cell<SplitAxis>,
    last_emitted: Cell<f32>,
    key: OnceCell<String>,
}

impl SplitDrag {
    fn new(axis: SplitAxis) -> SplitDrag {
        SplitDrag {
            grip: Cell::new(Grip::Idle),
            span: Cell::new(0.0),
            axis: Cell::new(axis),
            last_emitted: Cell::new(0.5),
            key: OnceCell::new(),
        }
    }
    pub(crate) fn is_dragging(&self) -> bool { self.grip.get().is_held() }
    fn step<R>(&self, f: impl FnOnce(&mut Grip<DragStart>) -> R) -> R {
        let mut g = self.grip.get();
        let out = f(&mut g);
        self.grip.set(g);
        out
    }
    fn press(&self, start: DragStart, at: [f32; 2]) { self.step(|g| g.press(start, Some(at))); self.last_emitted.set(start.ratio); }
    fn moved(&self, at: [f32; 2]) -> Option<DragStart> { self.step(|g| g.moved(at).copied()) }
    fn release(&self) -> Option<DragStart> { self.step(Grip::release) }
    fn pointer(&self, at: [f32; 2]) -> bool { self.step(|g| g.pointer(at)).is_some() }
}

thread_local! {
    static SPLITS: RefCell<HashMap<(u64, String), Rc<SplitDrag>>> = RefCell::new(HashMap::new());
}

fn kept(rt_id: u64, path: &str, axis: SplitAxis) -> Rc<SplitDrag> {
    let key = (rt_id, path.to_owned());
    SPLITS.with(|map| {
        let mut map = map.borrow_mut();
        if map.len() >= KEPT_SPLITS && !map.contains_key(&key) {
            map.retain(|_, v| Rc::strong_count(v) > 1 || v.is_dragging());
            if map.len() >= KEPT_SPLITS { map.retain(|_, v| v.is_dragging()); }
        }
        let entry = map.entry(key).or_insert_with(|| Rc::new(SplitDrag::new(axis)));
        if entry.axis.get() != axis {
            entry.axis.set(axis);
            entry.span.set(0.0);
        }
        Rc::clone(entry)
    })
}

fn has_active_drag(rt_id: u64) -> bool {
    SPLITS.with(|map| map.borrow().iter().any(|((id, _), drag)| *id == rt_id && drag.is_dragging()))
}

fn cached_span(rt_id: u64, key: &str, axis: SplitAxis) -> Option<f32> {
    if rt_id == 0 {
        return None;
    }
    SPLITS.with(|map| {
        let mut found = None;
        for ((id, _), drag) in map.borrow().iter() {
            if *id == rt_id
                && Rc::strong_count(drag) > 1
                && drag.key.get().is_some_and(|k| k == key)
            {
                if found.is_some() || drag.axis.get() != axis {
                    return None;
                }
                let sp = drag.span.get();
                if sp > 0.0 && sp.is_finite() {
                    found = Some(sp);
                } else {
                    return None;
                }
            }
        }
        found
    })
}

fn rect_width(r: [f32; 4]) -> f32 { r[2] }
fn rect_height(r: [f32; 4]) -> f32 { r[3] }

fn active_drag(rt_id: u64) -> Option<(String, SplitAxis)> {
    SPLITS.with(|map| {
        map.borrow().iter()
            .find(|((id, _), drag)| *id == rt_id && drag.is_dragging())
            .map(|((_, path), drag)| (path.clone(), drag.axis.get()))
    })
}

fn pointer_all(rt_id: u64, at: [f32; 2]) -> bool {
    let held: Vec<Rc<SplitDrag>> = SPLITS.with(|map| {
        map.borrow().iter()
            .filter(|((id, _), drag)| *id == rt_id && drag.is_dragging())
            .map(|(_, drag)| Rc::clone(drag))
            .collect()
    });
    let mut released = false;
    for drag in held {
        if drag.pointer(at) { released = true; }
    }
    released
}

fn path_contains(ancestor: &str, target: &str) -> bool {
    target == ancestor || target.strip_prefix(ancestor).is_some_and(|rest| rest.starts_with('/'))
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
/// # use rune_kit::{Kit, SplitAxis, SplitPane};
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
    divider_color: Option<Color>,
    active_color: Option<Color>,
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
            divider_color: None,
            active_color: None,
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
    /// # use rune_kit::{Kit, SplitPane};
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
                .on_press_tx(move |s: &mut S, tx: &mut Tx| f_primary(s, tx))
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
    /// Color of the divider line at rest (default `kit.c.border_muted`).
    pub fn divider_color(mut self, color: Color) -> Self { self.divider_color = Some(color); self }
    /// Color of the divider line while dragged (default `kit.c.border_focus`).
    pub fn active_color(mut self, color: Color) -> Self { self.active_color = Some(color); self }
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
        let f = Rc::new(f);
        self.bind_change = Some(Box::new(move |handle: El, cfg: HandleCfg, drag_cell, measured| {
            let live = Rc::new(Cell::new(cfg.ratio));
            let (f_drag, live_drag, cell_drag) = (Rc::clone(&f), Rc::clone(&live), Rc::clone(&drag_cell));
            let mut handle = handle.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
                let Some(drag) = cell_drag.get() else { tx.live_only(); return; };
                match d.phase {
                    Phase::Down => {
                        let (avail, min_f) = cfg.clamp_inputs(Some(drag), measured);
                        let start_ratio = drawn_ratio(live_drag.get(), avail, min_f, cfg.min_second, cfg.min_applies);
                        live_drag.set(start_ratio);
                        drag.press(DragStart { ratio: start_ratio, available: avail, min_first: min_f }, d.window_point());
                    }
                    Phase::Move => {
                        let Some(start) = drag.moved(d.window_point()) else { tx.live_only(); return; };
                        if start.available <= 0.0 { tx.live_only(); return; }
                        let raw = start.ratio + cfg.axis.travel(d) / start.available;
                        let next = clamp_ratio(raw, start.available, start.min_first, cfg.min_second);
                        if (next - drag.last_emitted.get()).abs() > f32::EPSILON {
                            drag.last_emitted.set(next);
                            live_drag.set(next);
                            tx.instant();
                            f_drag(s, next, tx);
                        } else {
                            tx.live_only();
                        }
                    }
                    Phase::Up => {
                        let Some(start) = drag.release() else { tx.live_only(); return; };
                        if d.cancelled() && (start.ratio - drag.last_emitted.get()).abs() > f32::EPSILON {
                            drag.last_emitted.set(start.ratio);
                            live_drag.set(start.ratio);
                            f_drag(s, start.ratio, tx);
                        }
                    }
                }
            });
            let (f_step, live_step, cell_step) = (Rc::clone(&f), Rc::clone(&live), Rc::clone(&drag_cell));
            handle = handle.on_step(move |s: &mut S, steps: i32, tx: &mut Tx| {
                let (avail, min_f) = cfg.clamp_inputs(cell_step.get(), measured);
                let before = live_step.get();
                let next = clamp_ratio(before + steps as f32 * cfg.fine, avail, min_f, cfg.min_second);
                if (next - before).abs() > f32::EPSILON { live_step.set(next); f_step(s, next, tx); } else { tx.live_only(); }
            });
            let (f_limit, live_limit, cell_limit) = (Rc::clone(&f), Rc::clone(&live), Rc::clone(&drag_cell));
            handle = handle.on_step_limit(move |s: &mut S, to_max: bool, tx: &mut Tx| {
                let (avail, min_f) = cfg.clamp_inputs(cell_limit.get(), measured);
                let before = live_limit.get();
                let next = clamp_ratio(if to_max { 1.0 } else { 0.0 }, avail, min_f, cfg.min_second);
                if (next - before).abs() > f32::EPSILON { live_limit.set(next); f_limit(s, next, tx); } else { tx.live_only(); }
            });
            let (f_set, live_set, cell_set) = (Rc::clone(&f), Rc::clone(&live), Rc::clone(&drag_cell));
            handle = handle.on_set_value(move |s: &mut S, value: f64, tx: &mut Tx| {
                if !value.is_finite() { tx.live_only(); return; }
                let (avail, min_f) = cfg.clamp_inputs(cell_set.get(), measured);
                let before = live_set.get();
                let next = clamp_ratio(value as f32, avail, min_f, cfg.min_second);
                if (next - before).abs() > f32::EPSILON { live_set.set(next); f_set(s, next, tx); } else { tx.live_only(); }
            });
            if cfg.tab_stop {
                let (f_key, live_key, cell_key) = (f, live, drag_cell);
                handle = handle.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
                    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo { return false; }
                    let (avail, min_f) = cfg.clamp_inputs(cell_key.get(), measured);
                    let before = live_key.get();
                    let next = match (cfg.axis, &ev.key) {
                        (SplitAxis::Horizontal, Key::Left | Key::Right) => {
                            let amount = if ev.mods.shift { cfg.coarse } else { cfg.fine };
                            let dir = if ev.key == Key::Right { 1.0 } else { -1.0 };
                            let sign = if tx.key_direction() == Direction::Rtl { -1.0 } else { 1.0 };
                            clamp_ratio(before + dir * sign * amount, avail, min_f, cfg.min_second)
                        }
                        (SplitAxis::Vertical, Key::Up | Key::Down) => {
                            let amount = if ev.mods.shift { cfg.coarse } else { cfg.fine };
                            let dir = if ev.key == Key::Down { 1.0 } else { -1.0 };
                            clamp_ratio(before + dir * amount, avail, min_f, cfg.min_second)
                        }
                        (_, Key::Home) if !ev.mods.shift => clamp_ratio(0.0, avail, min_f, cfg.min_second),
                        (_, Key::End) if !ev.mods.shift => clamp_ratio(1.0, avail, min_f, cfg.min_second),
                        _ => return false,
                    };
                    if (next - before).abs() > f32::EPSILON { live_key.set(next); f_key(s, next, tx); } else { tx.live_only(); }
                    true
                });
            }
            handle
        }));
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
            let handle = handle.on_double_press_tx(move |s: &mut S, tx: &mut Tx| f_dbl(s, tx));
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
    /// Builds the split layout element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let axis = self.axis;
        let has_explicit_key = self.key.is_some();
        let track_layout = self.overlay_below.is_some();
        let has_mins = self.min_first > 0.0 || self.min_second > 0.0;
        let container_key = self.key.unwrap_or_else(|| "split-pane".to_owned());
        let handle_key = self.handle_key.unwrap_or_else(|| {
            if has_explicit_key { format!("{container_key}-handle") } else { "split-handle".to_owned() }
        });
        let scrim_key = if has_explicit_key { format!("{container_key}-scrim") } else { "split-scrim".to_owned() };
        let read_span = |key: &str| match axis {
            SplitAxis::Horizontal => memo::layout_with(key, rect_width),
            SplitAxis::Vertical => memo::layout_with(key, rect_height),
        };
        let measured = if track_layout {
            read_span(&container_key)
        } else if has_explicit_key && has_mins {
            cached_span(rune::current_runtime_id(), &container_key, axis)
                .or_else(|| read_span(&container_key))
        } else {
            None
        };
        let min_applies = self.min_applies;
        let overlay = measured.is_some_and(|sp| is_overlay_span(sp, self.overlay_below));
        let available = measured.map(|sp| (sp - self.divider_width).max(0.0)).unwrap_or(0.0);
        let eff_min_first = if overlay { 0.0 } else { self.min_first };
        let (min_r, max_r) = ratio_bounds(available, eff_min_first, self.min_second);
        let drawn = drawn_ratio(self.ratio, available, eff_min_first, self.min_second, min_applies);
        let divider_color = self.divider_color.unwrap_or(k.c.border_muted);
        let active_color = self.active_color.unwrap_or(k.c.border_focus);
        let label = self.label.unwrap_or_else(|| DEFAULT_LABEL.to_owned());
        let cfg = HandleCfg {
            axis, ratio: drawn, min_first: self.min_first, min_second: self.min_second, min_applies,
            overlay_below: self.overlay_below, divider_width: self.divider_width,
            fine: self.step[0], coarse: self.step[1], tab_stop: self.tab_stop,
        };
        let drag_cell: Rc<OnceCell<Rc<SplitDrag>>> = Rc::new(OnceCell::new());

        let with_shield = |e: El| -> El {
            e.bind_path(move |slot_path, patch| {
                if let Some((active_path, active_axis)) = active_drag(rune::current_runtime_id())
                    && !path_contains(slot_path, &active_path)
                {
                    patch.child(
                        el().key("split-drag-shield").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                            .hit().cursor(active_axis.cursor()).fill(Color::TRANSPARENT).a11y_hidden().transition(Transition::none()),
                    );
                }
            })
        };
        let slot = |key: &'static str, weight: f32, content: El| -> El {
            let s = el().key(key).grow(weight).min_w(0.0).min_h(0.0).child(content.w_full().h_full().min_w(0.0).min_h(0.0));
            let s = match axis { SplitAxis::Horizontal => s.h_full(), SplitAxis::Vertical => s.w_full() };
            with_shield(s)
        };
        let mut divider = el().key("split-divider").fill(divider_color).a11y_hidden().bind_path(move |div_path, patch| {
            if let Some((active_path, _)) = active_drag(rune::current_runtime_id())
                && div_path == format!("{active_path}/split-panes/split-divider")
            {
                patch.child(
                    el().key("split-divider-active").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .fill(active_color).a11y_hidden().transition(Transition::none()),
                );
            }
        });
        divider = match axis {
            SplitAxis::Horizontal => divider.w(self.divider_width).min_w(self.divider_width).h_full(),
            SplitAxis::Vertical => divider.w_full().h(self.divider_width).min_h(self.divider_width),
        };
        let spacer = |key: &'static str, weight: f32| -> El {
            let s = el().key(key).grow(weight).min_w(0.0).min_h(0.0).a11y_hidden();
            match axis { SplitAxis::Horizontal => s.h_full(), SplitAxis::Vertical => s.w_full() }
        };
        let panes_base = match axis { SplitAxis::Horizontal => row(), SplitAxis::Vertical => col() }
            .key("split-panes").w_full().h_full().min_w(0.0).min_h(0.0);
        let panes = if overlay {
            // Keep `split-first`, `split-divider`, and `split-second` at the same tree paths as
            // inline mode so focus, scroll state, and nested splits survive crossing the breakpoint.
            let first_slot = with_shield(
                el().key("split-first").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .min_w(0.0).min_h(0.0).child(self.first.w_full().h_full().min_w(0.0).min_h(0.0)),
            );
            // `.hit()` alone does not claim `primary_target`; absorb primary presses with a
            // non-focusable `role("none")` no-op handler so clicks never leak to `first` or the
            // dismiss scrim while children remain in the accessibility tree.
            let mut second_slot = k.elevate(
                slot("split-second", 1.0 - drawn, self.second)
                    .role("none")
                    .fill(k.c.bg_base)
                    .hit()
                    .on_press_tx_any(|tx| tx.live_only())
                    .focusable(false),
                &k.elevation.floating,
            );
            let scrim = if self.overlay_scrim.is_some() || self.bind_dismiss.is_some() {
                let color = self.overlay_scrim.unwrap_or(Color::TRANSPARENT);
                let mut backdrop = with_shield(
                    el().key(scrim_key).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .role("none").a11y_hidden().hit().fill(color).focusable(false),
                );
                if let Some(bind_dismiss) = self.bind_dismiss {
                    (backdrop, second_slot) = bind_dismiss(backdrop, second_slot);
                } else {
                    backdrop = backdrop.on_press_tx_any(|tx| tx.live_only());
                }
                Some(backdrop)
            } else {
                None
            };
            panes_base
                .child(first_slot)
                .children(scrim)
                .child(spacer("split-overlay-spacer", drawn))
                .child(divider)
                .child(second_slot)
        } else {
            panes_base
                .child(slot("split-first", drawn, self.first))
                .child(divider)
                .child(slot("split-second", 1.0 - drawn, self.second))
        };

        let pad = ((self.handle_size - self.divider_width) * 0.5).max(0.0);
        let mut handle = el()
            .key(handle_key)
            .role("separator")
            .orientation(axis.aria_orientation())
            .label(label)
            .range_value(f64::from(drawn), f64::from(min_r), f64::from(max_r))
            .range_step(f64::from(self.step[0]))
            .cursor(axis.cursor())
            .fill(Color::TRANSPARENT)
            .transition(Transition::none());
        if let Some(help) = self.help { handle = handle.help(help); }
        handle = match axis {
            SplitAxis::Horizontal => handle.pin(Some(-pad), Some(0.0), Some(-pad), Some(0.0)),
            SplitAxis::Vertical => handle.pin(Some(0.0), Some(-pad), Some(0.0), Some(-pad)),
        };
        if let Some(bind) = self.bind_change { handle = bind(handle, cfg, Rc::clone(&drag_cell), measured); }
        handle = if self.tab_stop { handle.focusable(true).focus_ring(2.0, -2.0, k.c.border_focus) } else { handle.focusable(false) };

        let mut handle_anchor = el().key("split-handle-anchor");
        handle_anchor = match axis {
            SplitAxis::Horizontal => handle_anchor.w(self.divider_width).min_w(self.divider_width).h_full(),
            SplitAxis::Vertical => handle_anchor.w_full().h(self.divider_width).min_h(self.divider_width),
        };
        if let Some(bind_dbl) = self.bind_double { (handle, handle_anchor) = bind_dbl(handle, handle_anchor, self.tab_stop); }
        handle_anchor = handle_anchor.child(handle);

        let handle_track = match axis { SplitAxis::Horizontal => row(), SplitAxis::Vertical => col() }
            .key("split-handle-track").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .child(spacer("split-spacer-first", drawn))
            .child(handle_anchor)
            .child(spacer("split-spacer-second", 1.0 - drawn));

        let (cell_bind, cell_layout) = (Rc::clone(&drag_cell), drag_cell);
        let (raw_ratio, min_first, min_second, divider_width) =
            (self.ratio, self.min_first, self.min_second, self.divider_width);
        let key_for_bind = has_explicit_key.then(|| container_key.clone());
        el().key(container_key).w_full().h_full().min_w(0.0).min_h(0.0)
            .bind_path(move |path, patch| {
                let rt_id = rune::current_runtime_id();
                let drag = kept(rt_id, path, axis);
                if let Some(k) = &key_for_bind {
                    drag.key.get_or_init(|| k.clone());
                }
                if let Some(sp) = measured && (track_layout || drag.span.get() <= 0.0) {
                    drag.span.set(sp);
                }
                cell_bind.get_or_init(|| drag);
                if has_active_drag(rt_id) {
                    patch.on_pointer_move_any(move |p, tx| {
                        if !pointer_all(rt_id, [p.window_x, p.window_y]) { tx.live_only(); }
                    });
                }
            })
            .on_layout_any(move |rect, tx| {
                let Some(drag) = cell_layout.get() else { tx.live_only(); return; };
                let prev_span = drag.span.get();
                let new_span = axis.span([rect[2], rect[3]]);
                if (prev_span - new_span).abs() > f32::EPSILON {
                    drag.span.set(new_span);
                    if !track_layout && min_applies == MinApplies::LayoutAndChanges {
                        let next = clamp_ratio(raw_ratio, (new_span - divider_width).max(0.0), min_first, min_second);
                        if (next - drawn).abs() > 1e-4 { tx.instant(); return; }
                    }
                }
                tx.live_only();
            })
            .child(panes)
            .child(handle_track)
    }
}
