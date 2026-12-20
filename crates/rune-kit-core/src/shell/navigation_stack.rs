//! Cross-platform styled [`NavigationStack`] over a single [`rune::Runtime`].
//!
//! Renders a themed navigation bar following [`Cx::safe_area`](rune::Cx::safe_area) (centred title,
//! conditional back control when `depth() > 1`, optional leading/trailing actions), interactive
//! leading-edge back swipe via [`El::on_edge_drag`] with [`Tx::live_only`] live slide offsets
//! (plus optional desktop mouse/touch edge strip via [`NavigationStack::pointer_edge_swipe`]),
//! horizontal slide/parallax/scrim transitions, keyboard `Escape` / `BrowserBack`, RTL mirroring,
//! Reduce Motion support, and `navigation` / `toolbar` / `heading` / `button` a11y roles.

use std::rc::Rc;

use rune::{
    Color, Cx, Direction, Drag, DragHandler, El, Phase, Spring, StateAccess, SwipeEdge, Tx, TxHandler, el,
};

pub use rune_headless::navigation_stack::{
    DEFAULT_COMMIT_PROGRESS, DEFAULT_COMMIT_VELOCITY, DEFAULT_EDGE_WIDTH,
    DEFAULT_MAX_SCRIM_OPACITY, DEFAULT_MIN_FLICK_PROGRESS, DEFAULT_TRANSITION_SECS,
    DEFAULT_UNDERLAY_PARALLAX, NavigationDirection, NavigationEffect, NavigationEvent,
    NavigationKeyAction, NavigationOffsets, NavigationPhase, NavigationStackState,
    NavigationSwipeConfig, decode_navigation_key, page_offsets,
};

use crate::{Kit, nonblank};

mod build;
mod live;
use build::{
    NavHandlers, NavPages, NavPhaseInfo, NavSpec, NavStateSnapshot, build_stack, make_unmanaged_drag_handler,
};
use live::{LiveSlide, apply_swipe_end_effects, consume_nav_effects, drag_travel, live_slot, resolve_drag_width};

#[cfg(test)]
#[path = "navigation_stack_tests.rs"]
mod tests;
#[cfg(test)]
mod fit_content_tests;
#[cfg(test)]
mod scroll_transition_tests;

/// Default height of the navigation bar content row in logical points (excluding top safe area).
pub const NAV_BAR_HEIGHT: f32 = 44.0;

const DEFAULT_BACK_LABEL: &str = "Back";

type StackLens<Id> = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut NavigationStackState<Id>>>;
type PopCallback<Id> = Rc<dyn Fn(StateAccess<'_>, &Id, &mut Tx)>;
type PageBuilder<'a, Id> = Box<dyn Fn(&Id) -> NavigationPage + 'a>;

fn clamp_inset(v: f32) -> f32 { if v.is_finite() { v.max(0.0) } else { 0.0 } }
fn sanitize_safe_area(i: [f32; 4]) -> [f32; 4] {
    [clamp_inset(i[0]), clamp_inset(i[1]), clamp_inset(i[2]), clamp_inset(i[3])]
}

/// Content and bar configuration for one page rendered inside a [`NavigationStack`].
pub struct NavigationPage {
    key: String,
    title: String,
    back_label: Option<String>,
    hide_back_button: bool,
    hide_bar: bool,
    leading: Vec<El>,
    trailing: Vec<El>,
    content: El,
    bar_fill: Option<Color>,
    background: Option<Color>,
    initial_focus: Option<String>,
    focus_return: Option<String>,
}

impl NavigationPage {
    /// Creates a page with stable element key `key`, navigation bar `title`, and body `content`.
    pub fn new(key: impl Into<String>, title: impl Into<String>, content: El) -> Self {
        Self {
            key: key.into(), title: title.into(), back_label: None, hide_back_button: false,
            hide_bar: false, leading: Vec::new(), trailing: Vec::new(), content,
            bar_fill: None, background: None, initial_focus: None, focus_return: None,
        }
    }
    /// Sets custom text and accessible name on this page's back button (blank falls back to default).
    pub fn back_label(mut self, label: impl Into<String>) -> Self { self.back_label = nonblank(label); self }
    /// Hides the back button on this page even when `depth() > 1`.
    pub fn hide_back_button(mut self, hide: bool) -> Self { self.hide_back_button = hide; self }
    /// Hides the top navigation bar while keeping interactive edge-swipe back active.
    pub fn hide_bar(mut self, hide: bool) -> Self { self.hide_bar = hide; self }
    /// Appends an extra control to the leading side of the navigation bar (after any back button).
    pub fn leading(mut self, element: El) -> Self { self.leading.push(element); self }
    /// Appends a control to the trailing side of the navigation bar.
    pub fn trailing(mut self, element: El) -> Self { self.trailing.push(element); self }
    /// Overrides the navigation bar background fill (defaults to `kit.c.bg_base`).
    pub fn bar_fill(mut self, color: Color) -> Self { self.bar_fill = Some(color); self }
    /// Overrides the page body surface fill (defaults to `kit.c.page`).
    pub fn background(mut self, color: Color) -> Self { self.background = Some(color); self }
    /// Sets the element key focused when this page becomes active via [`NavigationEffect::FocusTop`].
    pub fn initial_focus(mut self, key: impl Into<String>) -> Self { self.initial_focus = nonblank(key); self }
    /// Sets the element key on the underlying page to restore focus to when this page pops.
    pub fn focus_return(mut self, key: impl Into<String>) -> Self { self.focus_return = nonblank(key); self }
}

/// Vertical sizing mode for [`NavigationStack`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NavigationSizing {
    /// Fills its parent (`w_full().h_full()`) with every page layer pinned to all four edges
    /// (default). Use inside bounded containers such as full-window shells or fixed-height dialogs.
    #[default]
    Fill,
    /// Sizes vertically to the active top page's intrinsic height (`w_full()`, auto height), while
    /// keeping any underlay, departing page, and scrim pinned and clipped during slide transitions.
    /// Use inside content-sized containers such as [`crate::Dialog::fit`], popovers, and cards.
    FitContent,
}

/// Styled cross-platform navigation stack builder backed by [`NavigationStackState`].
pub struct NavigationStack<'a, Id> {
    key: String,
    state: &'a NavigationStackState<Id>,
    sizing: NavigationSizing,
    safe_area: [f32; 4],
    pad_bottom_safe_area: bool,
    reduced_motion: bool,
    direction: Direction,
    label: Option<String>,
    default_back_label: String,
    bar_height: Option<f32>,
    edge_swipe: bool,
    swipe_edge: Option<SwipeEdge>,
    pointer_edge_swipe: bool,
    escape_pops: bool,
    motion: Option<Spring>,
    render_page: Option<PageBuilder<'a, Id>>,
    lens: Option<StackLens<Id>>,
    on_pop: Option<PopCallback<Id>>,
    on_back: Option<TxHandler>,
}

impl<'a, Id> NavigationStack<'a, Id> {
    /// Creates a navigation stack keyed `key` reading `state`.
    pub fn new(key: impl Into<String>, state: &'a NavigationStackState<Id>) -> Self {
        Self {
            key: key.into(), state, sizing: NavigationSizing::Fill, safe_area: [0.0; 4],
            pad_bottom_safe_area: true, reduced_motion: false, direction: Direction::Ltr,
            label: None, default_back_label: DEFAULT_BACK_LABEL.to_owned(), bar_height: None,
            edge_swipe: true, swipe_edge: None, pointer_edge_swipe: false, escape_pops: true,
            motion: None, render_page: None, lens: None, on_pop: None, on_back: None,
        }
    }
    /// Sets how the stack sizes vertically ([`NavigationSizing::Fill`] by default).
    pub fn sizing(mut self, sizing: NavigationSizing) -> Self { self.sizing = sizing; self }
    /// Sizes the stack vertically to the active top page's intrinsic height instead of filling its
    /// parent (shorthand for [`Self::sizing`]`(`[`NavigationSizing::FitContent`]`)`).
    ///
    /// Keeps the active page in normal flow so content-sized containers such as
    /// [`crate::Dialog::fit`], popovers, and cards grow and shrink smoothly to match each step
    /// while any underlay, departing layer, and scrim stay pinned and clipped during slide
    /// transitions. Respects reduced motion by landing height changes in one commit.
    pub fn fit_content(mut self) -> Self { self.sizing = NavigationSizing::FitContent; self }
    /// Reads [`Cx::safe_area`] and [`Cx::is_reduced_motion`] from the active view context.
    pub fn with_cx<S: 'static>(self, cx: &Cx<S>) -> Self {
        self.safe_area(cx.safe_area()).reduced_motion(cx.is_reduced_motion())
    }
    /// Sets safe-area insets `[top, right, bottom, left]` in logical points.
    pub fn safe_area(mut self, insets: [f32; 4]) -> Self { self.safe_area = sanitize_safe_area(insets); self }
    /// Controls whether the page body pads its bottom by `safe_area[2]` (defaults to `true`).
    pub fn pad_bottom_safe_area(mut self, pad: bool) -> Self { self.pad_bottom_safe_area = pad; self }
    /// Forces reduced-motion behaviour (also active whenever `state.reduced_motion()` is `true`).
    pub fn reduced_motion(mut self, reduced: bool) -> Self { self.reduced_motion = reduced; self }
    /// Sets layout direction (`Direction::Rtl` mirrors slides, chevron, and default edge to `Right`).
    pub fn direction(mut self, dir: Direction) -> Self { self.direction = dir; self }
    /// Sets the accessible landmark name on the root `navigation` element.
    pub fn label(mut self, label: impl Into<String>) -> Self { self.label = nonblank(label); self }
    /// Sets the fallback back-button label used when [`NavigationPage::back_label`] is unset.
    pub fn default_back_label(mut self, label: impl Into<String>) -> Self { if let Some(t) = nonblank(label) { self.default_back_label = t; } self }
    /// Overrides the navigation bar content row height in logical points.
    pub fn bar_height(mut self, points: f32) -> Self { if points.is_finite() && points > 0.0 { self.bar_height = Some(points); } self }
    /// Enables or disables interactive leading-edge swipe back via [`El::on_edge_drag`].
    pub fn edge_swipe(mut self, enabled: bool) -> Self { self.edge_swipe = enabled; self }
    /// Overrides the window edge listened to by [`El::on_edge_drag`].
    pub fn swipe_edge(mut self, edge: SwipeEdge) -> Self { self.swipe_edge = Some(edge); self }
    /// Mounts an optional transparent leading-edge strip using `touch_drag_axis(true)` and
    /// `on_drag` for desktop mouse drag-back (defaults to `false`).
    pub fn pointer_edge_swipe(mut self, enabled: bool) -> Self { self.pointer_edge_swipe = enabled; self }
    /// Controls whether `Escape` pops when `depth() > 1` (defaults to `true`, via `El::on_escape`).
    pub fn escape_pops(mut self, enabled: bool) -> Self { self.escape_pops = enabled; self }
    /// Overrides the horizontal slide spring (defaults to `kit.motion.disclosure`).
    pub fn motion(mut self, spring: Spring) -> Self { self.motion = Some(spring); self }
    /// Supplies the closure rendering a [`NavigationPage`] for each currently mounted route.
    pub fn page(mut self, render: impl Fn(&Id) -> NavigationPage + 'a) -> Self { self.render_page = Some(Box::new(render)); self }
    /// Registers a manual back handler when [`Self::bind`] is not used.
    pub fn on_back<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self { self.on_back = Some(TxHandler::try_new(f)); self }
    /// Pre-erased variant of [`Self::on_back`].
    pub fn on_back_handler(mut self, handler: TxHandler) -> Self { self.on_back = Some(handler); self }
}

impl<Id: Clone> NavigationStack<'_, Id> {
    /// Pushes `id` onto `state` at `tx.clock()` and schedules any transition wake timer on `tx`.
    /// The mounted [`NavigationStack`] consumes [`NavigationEffect::FocusTop`] on the same frame
    /// to move focus onto the newly active page and politely announce its title.
    pub fn push(state: &mut NavigationStackState<Id>, id: Id, tx: &mut Tx) {
        let effects = state.push_at(id, tx.clock());
        drop(consume_nav_effects(state, effects, tx));
    }
    /// Pops the top page from `state` at `tx.clock()`, schedules any transition wake timer on
    /// `tx`, and returns the removed page identifier when `state.can_pop()` was true.
    pub fn pop(state: &mut NavigationStackState<Id>, tx: &mut Tx) -> Option<Id> {
        let effects = state.pop_at(tx.clock());
        consume_nav_effects(state, effects, tx)
    }
}

impl<'a, Id: Clone + PartialEq + 'static> NavigationStack<'a, Id> {
    /// Binds this stack directly to its app-owned [`NavigationStackState`] field.
    pub fn bind<S: 'static>(
        mut self,
        lens: impl for<'s> Fn(&'s mut S) -> &'s mut NavigationStackState<Id> + 'static,
    ) -> Self {
        self.lens = Some(Rc::new(move |state: StateAccess<'_>| state.cast::<S>().map(&lens)));
        self
    }

    /// Observes pages popped via [`Self::bind`].
    pub fn on_pop<S: 'static>(mut self, f: impl Fn(&mut S, &Id, &mut Tx) + 'static) -> Self {
        self.on_pop = Some(Rc::new(move |state: StateAccess<'_>, id: &Id, tx: &mut Tx| {
            if let Some(s) = state.cast::<S>() { f(s, id, tx); }
        }));
        self
    }

    /// Builds the themed navigation stack [`El`].
    pub fn build(self, k: &Kit) -> El {
        let reduced = self.reduced_motion || self.state.reduced_motion();
        let cfg = self.state.swipe_config();
        let can_pop = self.state.can_pop();
        let slot = live_slot(&self.key);
        let entries: Vec<NavigationPage> = self.state.entries().iter().map(|id| self.render_or_empty(id)).collect();
        let (phase, departing) = match self.state.phase() {
            NavigationPhase::Idle => (NavPhaseInfo::Idle, None),
            NavigationPhase::Pushing { attempt, .. } => (NavPhaseInfo::Pushing { attempt: *attempt }, None),
            NavigationPhase::Popping { removed, velocity, attempt, .. } => (
                NavPhaseInfo::Popping { velocity: *velocity, attempt: *attempt },
                (!reduced).then(|| self.render_or_empty(removed)),
            ),
            NavigationPhase::Swiping { progress, width, .. } => {
                (NavPhaseInfo::Swiping { progress: *progress, width: *width }, None)
            }
            NavigationPhase::CancellingSwipe { velocity, attempt, .. } => {
                (NavPhaseInfo::CancellingSwipe { velocity: *velocity, attempt: *attempt }, None)
            }
        };
        let back = self.make_back_handler(&slot, reduced);
        let drag = (can_pop && (self.edge_swipe || self.pointer_edge_swipe))
            .then(|| self.make_drag_handler(&slot, cfg))
            .flatten();
        let snap = NavStateSnapshot {
            reduced,
            cfg,
            can_pop,
            phase,
            focus_gen: self.state.focus_generation(),
            depth: self.state.depth(),
            last_direction: self.state.last_direction(),
            tx_nav_focus: self.state.tx_nav_focus(),
            due: self.state.due().map(|(_, due)| due),
        };
        let spec = NavSpec {
            key: self.key,
            sizing: self.sizing,
            safe_area: self.safe_area,
            pad_bottom_safe_area: self.pad_bottom_safe_area,
            direction: self.direction,
            label: self.label,
            default_back_label: self.default_back_label,
            bar_height: self.bar_height,
            edge_swipe: self.edge_swipe,
            swipe_edge: self.swipe_edge,
            pointer_edge_swipe: self.pointer_edge_swipe,
            escape_pops: self.escape_pops,
            motion: self.motion,
        };
        build_stack(spec, snap, NavPages { entries, departing }, NavHandlers { slot, back, drag }, k)
    }

    fn render_or_empty(&self, id: &Id) -> NavigationPage {
        match &self.render_page { Some(render) => render(id), None => NavigationPage::new("empty", "", el()) }
    }

    fn make_back_handler(&self, slot: &Rc<LiveSlide>, explicit_reduced: bool) -> Option<TxHandler> {
        let Some(lens) = &self.lens else { return self.on_back.clone() };
        let (lens, on_pop, slot) = (Rc::clone(lens), self.on_pop.clone(), Rc::clone(slot));
        Some(TxHandler::from_erased(move |mut state: StateAccess<'_>, tx: &mut Tx| {
            let popped = {
                let Some(nav) = lens(state.reborrow()) else { return };
                if !nav.can_pop() { return; }
                if explicit_reduced && !nav.reduced_motion() { drop(nav.set_reduced_motion(true)); }
                let effects = nav.pop_at(tx.clock());
                consume_nav_effects(nav, effects, tx)
            };
            if popped.is_some() {
                slot.drag_active.set(false);
                slot.clear_pending_push();
            }
            if let (Some(cb), Some(removed)) = (&on_pop, popped.as_ref()) {
                cb(state, removed, tx);
            }
        }))
    }

    fn make_drag_handler(&self, slot: &Rc<LiveSlide>, fallback_cfg: NavigationSwipeConfig) -> Option<DragHandler> {
        let (stack_dir, explicit_reduced) = (self.direction, self.reduced_motion);
        if let Some(lens) = &self.lens {
            let (lens, on_pop, slot) = (Rc::clone(lens), self.on_pop.clone(), Rc::clone(slot));
            return Some(DragHandler::from_erased(move |mut state: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| {
                let rtl = d.direction() == Direction::Rtl || stack_dir == Direction::Rtl;
                let width = resolve_drag_width(&slot, d);
                let travel = drag_travel(d, rtl);
                let now = tx.clock();
                let dir_sign = if rtl { -1.0 } else { 1.0 };
                match d.phase {
                    Phase::Down => {
                        let Some(nav) = lens(state) else { return };
                        if !nav.can_pop() { tx.live_only(); return; }
                        if explicit_reduced && !nav.reduced_motion() { drop(nav.set_reduced_motion(true)); }
                        let cfg = nav.swipe_config();
                        let effects = nav.begin_swipe(width, now);
                        drop(consume_nav_effects(nav, effects, tx));
                        slot.drag_active.set(true);
                        slot.last_attempt.set(None);
                        slot.clear_pending_push();
                        slot.snap_active_pair(page_offsets(0.0, width, cfg, rtl));
                    }
                    Phase::Move => {
                        let Some(nav) = lens(state) else { return };
                        if !nav.is_swiping() { tx.live_only(); return; }
                        let cfg = nav.swipe_config();
                        for eff in nav.update_swipe(travel, width, now) {
                            if let NavigationEffect::SwipeLiveChanged { progress, .. } = eff {
                                slot.snap_active_pair(page_offsets(progress, width, cfg, rtl));
                            }
                        }
                        tx.live_only();
                    }
                    Phase::Up => {
                        let popped = {
                            let Some(nav) = lens(state.reborrow()) else { return };
                            if !nav.is_swiping() { slot.drag_active.set(false); tx.live_only(); return; }
                            let cfg = nav.swipe_config();
                            let reduced = explicit_reduced || nav.reduced_motion();
                            if !d.cancelled() { drop(nav.update_swipe(travel, width, now)); }
                            let effects = nav.end_swipe(None, d.cancelled(), now);
                            slot.drag_active.set(false);
                            slot.last_attempt.set(nav.due().map(|(a, _)| a));
                            let snap_immediately = reduced || nav.phase().is_idle();
                            apply_swipe_end_effects(nav, effects, &slot, width, cfg, rtl, dir_sign, snap_immediately, tx)
                        };
                        if let (Some(cb), Some(removed)) = (&on_pop, popped.as_ref()) {
                            cb(state, removed, tx);
                        }
                    }
                }
            }));
        }

        let on_back = self.on_back.clone()?;
        Some(make_unmanaged_drag_handler(on_back, slot, stack_dir, fallback_cfg))
    }
}
