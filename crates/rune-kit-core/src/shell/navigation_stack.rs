//! Cross-platform styled [`NavigationStack`] over a single [`rune::Runtime`].
//!
//! Renders a themed navigation bar following [`Cx::safe_area`](rune::Cx::safe_area) (centred title,
//! conditional back control when `depth() > 1`, optional leading/trailing actions), interactive
//! leading-edge back swipe via [`El::on_edge_drag`] with [`Tx::live_only`] live slide offsets
//! (plus optional desktop mouse/touch edge strip via [`NavigationStack::pointer_edge_swipe`]),
//! horizontal slide/parallax/scrim transitions, keyboard `Escape` / `BrowserBack`, RTL mirroring,
//! Reduce Motion support, and `navigation` / `toolbar` / `heading` / `button` a11y roles.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::machine::{Attempt, Effects};
use rune::{
    Anim, Color, Cx, Direction, Drag, DragHandler, El, KeyEvent, KeyHandler, Live, LiveRegion,
    Phase, Spring, StateAccess, SwipeEdge, Transition, Tx, TxHandler, col, el, row, text,
};

pub use rune_headless::navigation_stack::{
    DEFAULT_COMMIT_PROGRESS, DEFAULT_COMMIT_VELOCITY, DEFAULT_EDGE_WIDTH,
    DEFAULT_MAX_SCRIM_OPACITY, DEFAULT_MIN_FLICK_PROGRESS, DEFAULT_TRANSITION_SECS,
    DEFAULT_UNDERLAY_PARALLAX, NavigationDirection, NavigationEffect, NavigationEvent,
    NavigationKeyAction, NavigationOffsets, NavigationPhase, NavigationStackState,
    NavigationSwipeConfig, decode_navigation_key, page_offsets,
};

use crate::{Button, ButtonVariant, ControlSize, Kit, glyphs, nonblank};

#[cfg(test)]
#[path = "navigation_stack_tests.rs"]
mod tests;

/// Default height of the navigation bar content row in logical points (excluding top safe area).
pub const NAV_BAR_HEIGHT: f32 = 44.0;

const BAR_PAD_X: f32 = 8.0;
const TITLE_CLEARANCE_X: f32 = 88.0;
const DEFAULT_BACK_LABEL: &str = "Back";
const DEFAULT_STACK_LABEL: &str = "Navigation";
const KEPT_STACKS: usize = 64;

type StackLens<Id> = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut NavigationStackState<Id>>>;
type PopCallback<Id> = Rc<dyn Fn(StateAccess<'_>, &Id, &mut Tx)>;
type PageBuilder<'a, Id> = Box<dyn Fn(&Id) -> NavigationPage + 'a>;

fn clamp_inset(v: f32) -> f32 { if v.is_finite() { v.max(0.0) } else { 0.0 } }
fn sanitize_safe_area(i: [f32; 4]) -> [f32; 4] {
    [clamp_inset(i[0]), clamp_inset(i[1]), clamp_inset(i[2]), clamp_inset(i[3])]
}

#[derive(Clone, Copy)]
struct FocusSync { generation: u64, step: usize, ring: bool }

struct LiveSlide {
    top_offset: Live<[f32; 2]>,
    underlay_offset: Live<[f32; 2]>,
    scrim_opacity: Live<f32>,
    width: Cell<f32>,
    drag_active: Cell<bool>,
    last_attempt: Cell<Option<Attempt>>,
    last_focus_gen: Cell<Option<u64>>,
    pending_focus_ring: Cell<Option<bool>>,
    focus_returns: RefCell<Vec<Option<String>>>,
    pending_focus_return: RefCell<Option<(u64, String)>>,
    focus_sync: Cell<Option<FocusSync>>,
    unmanaged_swipe: RefCell<Option<UnmanagedSwipe>>,
}

#[derive(Clone, Copy)]
struct UnmanagedSwipe {
    offset: f32,
    width: f32,
    velocity: f32,
    last_move_time: f64,
    last_time: f64,
    has_velocity: bool,
}

impl LiveSlide {
    fn new() -> Self {
        Self {
            top_offset: Live::new([0.0, 0.0]), underlay_offset: Live::new([0.0, 0.0]),
            scrim_opacity: Live::new(0.0), width: Cell::new(0.0), drag_active: Cell::new(false),
            last_attempt: Cell::new(None), last_focus_gen: Cell::new(None),
            pending_focus_ring: Cell::new(None), focus_returns: RefCell::new(Vec::new()),
            pending_focus_return: RefCell::new(None), focus_sync: Cell::new(None), unmanaged_swipe: RefCell::new(None),
        }
    }
    fn snap_rest(&self) {
        self.top_offset.snap([0.0, 0.0]);
        self.underlay_offset.snap([0.0, 0.0]);
        self.scrim_opacity.snap(0.0);
    }
    fn snap_offsets(&self, o: NavigationOffsets) {
        self.top_offset.snap([o.top_x, 0.0]);
        self.underlay_offset.snap([o.underlay_x, 0.0]);
        self.scrim_opacity.snap(o.scrim_opacity);
    }
}

#[derive(Default)]
struct StackMap(HashMap<String, Rc<LiveSlide>>);

fn live_slot(key: &str) -> Rc<LiveSlide> {
    let slot = rune::runtime_slot(StackMap::default, None);
    let mut guard = slot.borrow_mut();
    let map = &mut guard.0;
    // Every build looks its stack up: a hit borrows `key` and never allocates one.
    if let Some(hit) = map.get(key) {
        return Rc::clone(hit);
    }
    if map.len() >= KEPT_STACKS {
        map.retain(|_, v| Rc::strong_count(v) > 1 || v.drag_active.get());
        if map.len() >= KEPT_STACKS { map.retain(|_, v| v.drag_active.get()); }
    }
    let created = Rc::new(LiveSlide::new());
    map.insert(key.to_owned(), Rc::clone(&created));
    created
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

/// Styled cross-platform navigation stack builder backed by [`NavigationStackState`].
pub struct NavigationStack<'a, Id> {
    key: String,
    state: &'a NavigationStackState<Id>,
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
            key: key.into(), state, safe_area: [0.0; 4], pad_bottom_safe_area: true,
            reduced_motion: false, direction: Direction::Ltr, label: None,
            default_back_label: DEFAULT_BACK_LABEL.to_owned(), bar_height: None,
            edge_swipe: true, swipe_edge: None, pointer_edge_swipe: false, escape_pops: true,
            motion: None, render_page: None, lens: None, on_pop: None, on_back: None,
        }
    }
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
    pub fn default_back_label(mut self, label: impl Into<String>) -> Self {
        if let Some(t) = nonblank(label) { self.default_back_label = t; }
        self
    }
    /// Overrides the navigation bar content row height in logical points.
    pub fn bar_height(mut self, points: f32) -> Self {
        if points.is_finite() && points > 0.0 { self.bar_height = Some(points); }
        self
    }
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
    pub fn page(mut self, render: impl Fn(&Id) -> NavigationPage + 'a) -> Self {
        self.render_page = Some(Box::new(render));
        self
    }
    /// Registers a manual back handler when [`Self::bind`] is not used.
    pub fn on_back<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_back = Some(TxHandler::try_new(f));
        self
    }
    /// Pre-erased variant of [`Self::on_back`].
    pub fn on_back_handler(mut self, handler: TxHandler) -> Self { self.on_back = Some(handler); self }
}

impl<Id: Clone> NavigationStack<'_, Id> {
    /// Pushes `id` onto `state` at `tx.clock()` and schedules any transition wake timer on `tx`.
    /// The mounted [`NavigationStack`] consumes [`NavigationEffect::FocusTop`] on the same frame
    /// to move focus onto the newly active page and politely announce its title.
    pub fn push(state: &mut NavigationStackState<Id>, id: Id, tx: &mut Tx) {
        for eff in state.push_at(id, tx.clock()) {
            if let NavigationEffect::WakeAt { due, .. } = eff { tx.wake_at(due); }
        }
    }
    /// Pops the top page from `state` at `tx.clock()`, schedules any transition wake timer on
    /// `tx`, and returns the removed page identifier when `state.can_pop()` was true.
    pub fn pop(state: &mut NavigationStackState<Id>, tx: &mut Tx) -> Option<Id> {
        consume_nav_effects(state.pop_at(tx.clock()), None, tx)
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
        let rtl = self.direction == Direction::Rtl;
        let dir_sign = if rtl { -1.0 } else { 1.0 };
        let reduced = self.reduced_motion || self.state.reduced_motion();
        let cfg = self.state.swipe_config();
        let slide_anim: Anim = if reduced { Anim::INSTANT } else { self.motion.unwrap_or(k.motion.disclosure).into() };
        let can_pop = self.state.can_pop();
        let slot = live_slot(&self.key);
        let measured_w = slot.width.get();

        self.sync_live(&slot, measured_w, cfg, rtl, reduced);

        let back_handler = self.make_back_handler(&slot, rtl, reduced);
        let drag_handler = (can_pop && (self.edge_swipe || self.pointer_edge_swipe))
            .then(|| self.make_drag_handler(&slot, cfg))
            .flatten();

        let active_page = self.render_or_empty(self.state.top());
        let focus_sync = self.plan_focus_sync(&slot, &active_page);

        let mut layers = Vec::with_capacity(4);
        match self.state.phase() {
            NavigationPhase::Idle => {
                let mut front = self.build_page_layer(k, active_page, LayerKind::Active, can_pop, rtl, back_handler.clone());
                if reduced { front = front.transition(Transition::none()); }
                layers.push(front.live_offset(&slot.top_offset));
            }
            NavigationPhase::Pushing { from, .. } => {
                let under = self.build_page_layer(k, self.render_or_empty(from), LayerKind::Underlay, false, rtl, None)
                    .inert().a11y_hidden().live_offset(slot.underlay_offset.smooth_with(slide_anim));
                layers.push(under);
                layers.push(build_scrim(&self.key, k, &slot, slide_anim));
                let mut front = crate::shadows(
                    k,
                    self.build_page_layer(k, active_page, LayerKind::Active, can_pop, rtl, back_handler.clone()),
                    &k.elevation.floating,
                );
                if !reduced && measured_w > 0.0 {
                    front = front
                        .transition(Transition::asymmetric(Transition::offset(dir_sign * measured_w, 0.0), Transition::identity()))
                        .transition_motion(slide_anim, slide_anim);
                }
                layers.push(front.live_offset(slot.top_offset.smooth_with(slide_anim)));
            }
            NavigationPhase::Popping { removed, .. } => {
                let dest = self.build_page_layer(k, active_page, LayerKind::Active, can_pop, rtl, back_handler.clone())
                    .live_offset(slot.underlay_offset.smooth_with(slide_anim));
                layers.push(dest);
                layers.push(build_scrim(&self.key, k, &slot, slide_anim));
                let departing = crate::shadows(
                    k,
                    self.build_page_layer(k, self.render_or_empty(removed), LayerKind::Departing, true, rtl, None),
                    &k.elevation.floating,
                ).inert().a11y_hidden().live_offset(slot.top_offset.smooth_with(slide_anim));
                layers.push(departing);
            }
            NavigationPhase::Swiping { .. } | NavigationPhase::CancellingSwipe { .. } => {
                if let Some(prev_id) = self.state.previous() {
                    let under = self.build_page_layer(k, self.render_or_empty(prev_id), LayerKind::Underlay, self.state.depth() > 2, rtl, None)
                        .inert().a11y_hidden().live_offset(slot.underlay_offset.smooth_with(slide_anim));
                    layers.push(under);
                    layers.push(build_scrim(&self.key, k, &slot, slide_anim));
                }
                let front = crate::shadows(
                    k,
                    self.build_page_layer(k, active_page, LayerKind::Active, can_pop, rtl, back_handler.clone()),
                    &k.elevation.floating,
                ).live_offset(slot.top_offset.smooth_with(slide_anim));
                layers.push(front);
            }
        }
        if let Some(sentinel) = focus_sync { layers.push(sentinel); }

        if self.pointer_edge_swipe && let Some(handler) = drag_handler.clone() {
            let strip_w = cfg.edge_width + if rtl { self.safe_area[1] } else { self.safe_area[3] };
            let strip = if rtl {
                el().pin(Some(0.0), Some(0.0), Some(0.0), None)
            } else {
                el().pin(Some(0.0), None, Some(0.0), Some(0.0))
            };
            layers.push(strip.key([self.key.as_str(), "-edge-strip"].concat()).w(strip_w.max(1.0)).touch_drag_axis(true).on_drag_handler(handler).a11y_hidden());
        }

        let width_slot = Rc::clone(&slot);
        let stack_label = self.label.unwrap_or_else(|| DEFAULT_STACK_LABEL.to_owned());
        let mut root = el()
            .key(self.key).role("navigation").label(stack_label).dir(self.direction)
            .w_full().h_full().min_w(0.0).min_h(0.0).clip_soft(0.0)
            .on_layout_any(move |rect, tx| {
                if rect[2].is_finite() && rect[2] > 0.0 { width_slot.width.set(rect[2]); }
                tx.live_only();
            })
            .children(layers);

        if can_pop {
            if self.edge_swipe && let Some(handler) = drag_handler {
                let edge = self.swipe_edge.unwrap_or(if rtl { SwipeEdge::Right } else { SwipeEdge::Left });
                root = root.on_edge_drag_handler(edge, cfg.edge_width, handler);
            }
            if let Some(back) = back_handler {
                if self.escape_pops { root = root.on_escape_handler(back.clone()); }
                root = root.on_key_handler(KeyHandler::from_erased(move |state, ev: &KeyEvent, tx| {
                    if decode_navigation_key(ev) == Some(NavigationKeyAction::Back) {
                        back.call(state, tx);
                        return true;
                    }
                    false
                }));
            }
        }
        root
    }

    fn render_or_empty(&self, id: &Id) -> NavigationPage {
        match &self.render_page {
            Some(render) => render(id),
            None => NavigationPage::new("empty", "", el()),
        }
    }

    fn plan_focus_sync(&self, slot: &Rc<LiveSlide>, active_page: &NavigationPage) -> Option<El> {
        let focus_gen = self.state.focus_generation();
        let depth = self.state.depth();
        let is_pop = self.state.last_direction() == Some(NavigationDirection::Pop);
        let popped_return = {
            let mut returns = slot.focus_returns.borrow_mut();
            let drained = if returns.len() > depth { returns.drain(depth..).next().flatten() } else { None };
            if returns.len() < depth { returns.resize(depth, None); }
            returns[depth - 1] = active_page.focus_return.clone();
            let mut pending = slot.pending_focus_return.borrow_mut();
            if !is_pop || pending.as_ref().is_some_and(|(g, _)| *g != focus_gen) { *pending = None; }
            if is_pop && let Some(key) = drained { *pending = Some((focus_gen, key)); }
            pending.as_ref().map(|(_, k)| k.clone())
        };
        let needs_sync = match slot.last_focus_gen.get() {
            None => { slot.last_focus_gen.set(Some(focus_gen)); false }
            Some(last) => last != focus_gen,
        };
        if !needs_sync { slot.focus_sync.set(None); return None; }

        let active_title = nonblank(active_page.title.as_str());
        let active_scope = format!("{}-page-{}", self.key, active_page.key);
        let mut candidates = Vec::with_capacity(4);
        let mut push_unique = |key: String| { if !candidates.contains(&key) { candidates.push(key); } };
        if is_pop && let Some(key) = popped_return { push_unique(key); }
        if let Some(key) = active_page.initial_focus.clone() { push_unique(key); }
        if !active_page.hide_bar && active_title.is_some() { push_unique([self.key.as_str(), "-title"].concat()); }
        push_unique(active_scope.clone());

        let sync = slot.focus_sync.get().filter(|s| s.generation == focus_gen);
        let step = sync.map_or(0, |s| s.step);
        if sync.is_none() { slot.focus_sync.set(None); }
        let target = candidates.get(step).cloned();
        let has_more = step + 1 < candidates.len();
        let due = self.state.due().map(|(_, due)| due);
        let sync_slot = Rc::clone(slot);
        Some(
            el().key(format!("{}-focus-sync-{focus_gen}-{step}", self.key))
                .size(0.0, 0.0).pin(Some(0.0), None, None, Some(0.0))
                .transition(Transition::none()).inert().a11y_hidden()
                .on_mount_handler(TxHandler::any(move |tx: &mut Tx| {
                    if sync_slot.last_focus_gen.get() == Some(focus_gen) { tx.live_only(); return; }
                    if step == 0 {
                        if let Some(title) = &active_title { tx.announce(title.clone(), LiveRegion::Polite); }
                        if let Some(due) = due { tx.wake_at(due); }
                    }
                    let ring = sync_slot.focus_sync.get().filter(|s| s.generation == focus_gen).map(|s| s.ring)
                        .unwrap_or_else(|| sync_slot.pending_focus_ring.take().unwrap_or_else(|| tx.by_keys() || tx.focus_visible()));
                    let within = tx.focus_within(&active_scope);
                    if !within && let Some(target) = &target { tx.focus(target.clone(), ring); }
                    if within || !has_more || target.is_none() {
                        sync_slot.last_focus_gen.set(Some(focus_gen));
                        sync_slot.focus_sync.set(None);
                        *sync_slot.pending_focus_return.borrow_mut() = None;
                    } else {
                        sync_slot.focus_sync.set(Some(FocusSync { generation: focus_gen, step: step + 1, ring }));
                    }
                    tx.live_only();
                })),
        )
    }

    fn sync_live(&self, slot: &LiveSlide, measured_w: f32, cfg: NavigationSwipeConfig, rtl: bool, reduced: bool) {
        let dir_sign = if rtl { -1.0 } else { 1.0 };
        match self.state.phase() {
            NavigationPhase::Idle => {
                slot.last_attempt.set(None);
                if !slot.drag_active.get() { slot.snap_rest(); }
            }
            NavigationPhase::Pushing { attempt, .. } if slot.last_attempt.get() != Some(*attempt) => {
                slot.last_attempt.set(Some(*attempt));
                if reduced || measured_w <= 0.0 {
                    slot.snap_rest();
                } else {
                    let rest = page_offsets(0.0, measured_w, cfg, rtl);
                    slot.top_offset.snap([0.0, 0.0]);
                    slot.underlay_offset.set([rest.underlay_x, 0.0]);
                    slot.scrim_opacity.set(rest.scrim_opacity);
                }
            }
            NavigationPhase::Popping { velocity, attempt, .. } if slot.last_attempt.get() != Some(*attempt) => {
                slot.last_attempt.set(Some(*attempt));
                if reduced || measured_w <= 0.0 {
                    slot.snap_rest();
                } else {
                    set_x_offset(&slot.top_offset, dir_sign * measured_w, dir_sign * *velocity);
                    slot.underlay_offset.set([0.0, 0.0]);
                    slot.scrim_opacity.set(0.0);
                }
            }
            NavigationPhase::Swiping { progress, width, .. } => {
                slot.last_attempt.set(None);
                if !slot.drag_active.get() {
                    let w = if measured_w > 0.0 { measured_w } else { *width };
                    slot.snap_offsets(page_offsets(*progress, w, cfg, rtl));
                }
            }
            NavigationPhase::CancellingSwipe { velocity, attempt, .. } if slot.last_attempt.get() != Some(*attempt) => {
                slot.last_attempt.set(Some(*attempt));
                if reduced || measured_w <= 0.0 {
                    slot.snap_rest();
                } else {
                    let rest = page_offsets(0.0, measured_w, cfg, rtl);
                    set_x_offset(&slot.top_offset, 0.0, dir_sign * *velocity);
                    slot.underlay_offset.set([rest.underlay_x, 0.0]);
                    slot.scrim_opacity.set(rest.scrim_opacity);
                }
            }
            _ => {}
        }
    }

    fn make_back_handler(&self, slot: &Rc<LiveSlide>, rtl: bool, explicit_reduced: bool) -> Option<TxHandler> {
        let Some(lens) = &self.lens else { return self.on_back.clone() };
        let (lens, on_pop, slot) = (Rc::clone(lens), self.on_pop.clone(), Rc::clone(slot));
        Some(TxHandler::from_erased(move |mut state: StateAccess<'_>, tx: &mut Tx| {
            let (popped, reduced, width, attempt) = {
                let Some(nav) = lens(state.reborrow()) else { return };
                if !nav.can_pop() { return; }
                let reduced = explicit_reduced || nav.reduced_motion();
                if explicit_reduced && !nav.reduced_motion() { drop(nav.set_reduced_motion(true)); }
                let popped = consume_nav_effects(nav.pop_at(tx.clock()), Some(&slot), tx);
                (popped, reduced, slot.width.get(), nav.due().map(|(a, _)| a))
            };
            if popped.is_some() {
                slot.drag_active.set(false);
                if let Some(att) = attempt { slot.last_attempt.set(Some(att)); }
                if reduced || width <= 0.0 {
                    slot.snap_rest();
                } else {
                    let dir_sign = if rtl { -1.0 } else { 1.0 };
                    slot.top_offset.set([dir_sign * width, 0.0]);
                    slot.underlay_offset.set([0.0, 0.0]);
                    slot.scrim_opacity.set(0.0);
                }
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
                let width = resolve_drag_width(&slot, d.w);
                let travel = drag_travel(d, rtl);
                let now = tx.clock();
                let dir_sign = if rtl { -1.0 } else { 1.0 };
                match d.phase {
                    Phase::Down => {
                        let Some(nav) = lens(state) else { return };
                        if !nav.can_pop() { tx.live_only(); return; }
                        if explicit_reduced && !nav.reduced_motion() { drop(nav.set_reduced_motion(true)); }
                        let cfg = nav.swipe_config();
                        drop(consume_nav_effects(nav.begin_swipe(width, now), Some(&slot), tx));
                        slot.drag_active.set(true);
                        slot.last_attempt.set(None);
                        slot.snap_offsets(page_offsets(0.0, width, cfg, rtl));
                    }
                    Phase::Move => {
                        let Some(nav) = lens(state) else { return };
                        if !nav.is_swiping() { tx.live_only(); return; }
                        let cfg = nav.swipe_config();
                        for eff in nav.update_swipe(travel, width, now) {
                            if let NavigationEffect::SwipeLiveChanged { progress, .. } = eff {
                                slot.snap_offsets(page_offsets(progress, width, cfg, rtl));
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
                            apply_swipe_end_effects(effects, &slot, width, cfg, rtl, dir_sign, reduced || nav.phase().is_idle(), tx)
                        };
                        if let (Some(cb), Some(removed)) = (&on_pop, popped.as_ref()) {
                            cb(state, removed, tx);
                        }
                    }
                }
            }));
        }

        let on_back = self.on_back.clone()?;
        let slot = Rc::clone(slot);
        Some(DragHandler::from_erased(move |state: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| {
            let rtl = d.direction() == Direction::Rtl || stack_dir == Direction::Rtl;
            let width = resolve_drag_width(&slot, d.w);
            let travel = drag_travel(d, rtl).clamp(0.0, width);
            let now = tx.clock();
            let cfg = fallback_cfg.sanitized();
            match d.phase {
                Phase::Down => {
                    slot.drag_active.set(true);
                    *slot.unmanaged_swipe.borrow_mut() = Some(UnmanagedSwipe {
                        offset: 0.0, width, velocity: 0.0, last_move_time: now, last_time: now, has_velocity: false,
                    });
                    slot.snap_offsets(page_offsets(0.0, width, cfg, rtl));
                    tx.live_only();
                }
                Phase::Move => {
                    let mut guard = slot.unmanaged_swipe.borrow_mut();
                    let Some(sw) = guard.as_mut() else { tx.live_only(); return };
                    update_unmanaged(sw, travel, width, now);
                    slot.snap_offsets(page_offsets((sw.offset / sw.width).clamp(0.0, 1.0), sw.width, cfg, rtl));
                    tx.live_only();
                }
                Phase::Up => {
                    slot.drag_active.set(false);
                    let Some(mut sw) = slot.unmanaged_swipe.borrow_mut().take() else { tx.live_only(); return };
                    if !d.cancelled() { update_unmanaged(&mut sw, travel, width, now); }
                    let progress = (sw.offset / sw.width).clamp(0.0, 1.0);
                    let vel = if now - sw.last_move_time > 0.12 { 0.0 } else { sw.velocity };
                    slot.snap_rest();
                    if !d.cancelled() && cfg.should_commit(progress, vel) { on_back.call(state, tx); } else { tx.live_only(); }
                }
            }
        }))
    }

    fn build_page_layer(
        &self,
        k: &Kit,
        page: NavigationPage,
        kind: LayerKind,
        show_back: bool,
        rtl: bool,
        back_handler: Option<TxHandler>,
    ) -> El {
        let prefix = match kind {
            LayerKind::Active => self.key.clone(),
            LayerKind::Underlay => [self.key.as_str(), "-underlay"].concat(),
            LayerKind::Departing => [self.key.as_str(), "-departing"].concat(),
        };
        let [safe_top, safe_right, safe_bottom, safe_left] = self.safe_area;
        let has_title = !page.title.trim().is_empty();
        let mut layer = col()
            .key(format!("{prefix}-page-{}", page.key))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(page.background.unwrap_or(k.c.page));
        if matches!(kind, LayerKind::Active) {
            layer = layer.focusable(true).tab_index(-1).keyboard_focus_only();
        }

        if !page.hide_bar {
            let mut leading = Vec::with_capacity(page.leading.len() + 1);
            if show_back && !page.hide_back_button {
                let back_text = page.back_label.unwrap_or_else(|| self.default_back_label.clone());
                let chevron = if rtl { &glyphs::CHEVRON_RIGHT } else { &glyphs::CHEVRON_LEFT };
                let mut btn = Button::new(back_text).variant(ButtonVariant::Ghost).control_size(ControlSize::Large).icon(chevron);
                if let Some(h) = back_handler { btn = btn.on_press(h); }
                leading.push(btn.build(k).key([prefix.as_str(), "-back"].concat()));
            }
            leading.extend(page.leading);

            let mut title_el = text(page.title.clone()).key([prefix.as_str(), "-title"].concat()).font(k.ty.ui_medium).color(k.c.text_base).truncate();
            if matches!(kind, LayerKind::Active) {
                title_el = title_el.role("heading");
                if has_title { title_el = title_el.focusable(true).tab_index(-1).keyboard_focus_only(); }
            }

            let center = row().key([prefix.as_str(), "-bar-center"].concat()).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .center().px(TITLE_CLEARANCE_X).child(title_el);
            let bar_h = self.bar_height.unwrap_or_else(|| NAV_BAR_HEIGHT + k.text_size(28.0) - 28.0);
            let mut band = row().key([prefix.as_str(), "-bar-row"].concat()).w_full().h(bar_h)
                .pl(BAR_PAD_X + safe_left).pr(BAR_PAD_X + safe_right).gap(8.0).center_y()
                .child(center)
                .child(row().key([prefix.as_str(), "-bar-leading"].concat()).gap(4.0).center_y().shrink().min_w(0.0).children(leading))
                .child(row().key([prefix.as_str(), "-bar-spacer"].concat()).grow(1.0).a11y_hidden())
                .child(row().key([prefix.as_str(), "-bar-trailing"].concat()).gap(4.0).center_y().children(page.trailing));
            if matches!(kind, LayerKind::Active) {
                band = band.role("toolbar");
                if let Some(lbl) = nonblank(page.title) { band = band.label(lbl); }
            }
            let hairline = el().key([prefix.as_str(), "-bar-divider"].concat()).w_full().h(k.divider_thickness()).fill(k.c.border_muted).a11y_hidden();
            layer = layer.child(col().key([prefix.as_str(), "-bar"].concat()).w_full().pt(safe_top).fill(page.bar_fill.unwrap_or(k.c.bg_base)).child(band).child(hairline));
        }

        let mut body = col().key([prefix.as_str(), "-body"].concat()).w_full().grow(1.0).min_h(0.0).pl(safe_left).pr(safe_right);
        if self.pad_bottom_safe_area && safe_bottom > 0.0 { body = body.pb(safe_bottom); }
        layer.child(body.child(page.content))
    }
}

#[derive(Clone, Copy)]
enum LayerKind { Active, Underlay, Departing }

fn build_scrim(key: &str, k: &Kit, slot: &LiveSlide, anim: Anim) -> El {
    el().key([key, "-scrim"].concat()).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(k.c.black).live_opacity(slot.scrim_opacity.smooth_with(anim)).inert().a11y_hidden()
}

fn set_x_offset(live: &Live<[f32; 2]>, target_x: f32, vel_x: f32) {
    if vel_x.abs() > 1e-2 { live.set_with_velocity([target_x, 0.0], [vel_x, 0.0]); } else { live.set([target_x, 0.0]); }
}

fn resolve_drag_width(slot: &LiveSlide, drag_w: f32) -> f32 {
    if drag_w.is_finite() && drag_w > 0.0 { slot.width.set(drag_w); drag_w } else { slot.width.get().max(1.0) }
}

fn drag_travel(d: &Drag, rtl: bool) -> f32 {
    let raw = match d.edge() {
        Some(SwipeEdge::Right) => -d.dx,
        Some(SwipeEdge::Left) => d.dx,
        _ => if rtl { -d.dx } else { d.dx },
    };
    if raw.is_finite() { raw.max(0.0) } else { 0.0 }
}

fn update_unmanaged(sw: &mut UnmanagedSwipe, travel: f32, width: f32, now: f64) {
    let w = if width.is_finite() && width > 0.0 { width } else { sw.width };
    let clamped = travel.clamp(0.0, w);
    let delta = clamped - sw.offset;
    if delta.abs() >= 1e-4 {
        let dt = now - sw.last_time;
        if dt >= 1e-4 {
            let instant = delta / (dt as f32);
            sw.velocity = if sw.has_velocity { sw.velocity * 0.35 + instant * 0.65 } else { instant };
            sw.has_velocity = true;
        }
        sw.last_move_time = now;
    } else if now - sw.last_move_time > 0.12 {
        sw.velocity = 0.0;
        sw.has_velocity = false;
    }
    sw.offset = clamped;
    sw.width = w;
    sw.last_time = now;
}

fn consume_nav_effects<Id>(effects: Effects<NavigationEffect<Id>>, slot: Option<&LiveSlide>, tx: &mut Tx) -> Option<Id> {
    let mut popped = None;
    for eff in effects {
        match eff {
            NavigationEffect::Popped(id) => popped = Some(id),
            NavigationEffect::WakeAt { due, .. } => tx.wake_at(due),
            NavigationEffect::FocusTop => {
                if let Some(s) = slot { s.pending_focus_ring.set(Some(tx.by_keys() || tx.focus_visible())); }
            }
            NavigationEffect::Pushed(_) | NavigationEffect::Replaced { .. }
            | NavigationEffect::SwipeLiveChanged { .. } | NavigationEffect::SwipeCommitted { .. }
            | NavigationEffect::SwipeCancelled { .. } => {}
        }
    }
    popped
}

#[allow(clippy::too_many_arguments)]
fn apply_swipe_end_effects<Id>(
    effects: Effects<NavigationEffect<Id>>,
    slot: &LiveSlide,
    width: f32,
    cfg: NavigationSwipeConfig,
    rtl: bool,
    dir_sign: f32,
    snap_immediately: bool,
    tx: &mut Tx,
) -> Option<Id> {
    let mut popped = None;
    for eff in effects {
        match eff {
            NavigationEffect::SwipeCommitted { velocity, .. } => {
                if snap_immediately {
                    slot.snap_rest();
                } else {
                    slot.top_offset.set_with_velocity([dir_sign * width, 0.0], [dir_sign * velocity, 0.0]);
                    slot.underlay_offset.set([0.0, 0.0]);
                    slot.scrim_opacity.set(0.0);
                }
            }
            NavigationEffect::SwipeCancelled { velocity, .. } => {
                if snap_immediately {
                    slot.snap_rest();
                } else {
                    let rest = page_offsets(0.0, width, cfg, rtl);
                    slot.top_offset.set_with_velocity([0.0, 0.0], [dir_sign * velocity, 0.0]);
                    slot.underlay_offset.set([rest.underlay_x, 0.0]);
                    slot.scrim_opacity.set(rest.scrim_opacity);
                }
            }
            NavigationEffect::Popped(id) => popped = Some(id),
            NavigationEffect::WakeAt { due, .. } => tx.wake_at(due),
            NavigationEffect::FocusTop => slot.pending_focus_ring.set(Some(tx.by_keys() || tx.focus_visible())),
            NavigationEffect::Pushed(_) | NavigationEffect::Replaced { .. }
            | NavigationEffect::SwipeLiveChanged { .. } => {}
        }
    }
    popped
}