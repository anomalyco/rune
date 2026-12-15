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
    Anim, Color, Cx, Direction, Drag, DragHandler, El, KeyEvent, KeyHandler, LiveRegion, Phase,
    Spring, StateAccess, SwipeEdge, Transition, Tx, TxHandler, col, el, row, text,
};

pub use rune_headless::navigation_stack::{
    DEFAULT_COMMIT_PROGRESS, DEFAULT_COMMIT_VELOCITY, DEFAULT_EDGE_WIDTH,
    DEFAULT_MAX_SCRIM_OPACITY, DEFAULT_MIN_FLICK_PROGRESS, DEFAULT_TRANSITION_SECS,
    DEFAULT_UNDERLAY_PARALLAX, NavigationDirection, NavigationEffect, NavigationEvent,
    NavigationKeyAction, NavigationOffsets, NavigationPhase, NavigationStackState,
    NavigationSwipeConfig, decode_navigation_key, page_offsets,
};

use crate::{Button, ButtonVariant, ControlSize, Kit, glyphs, nonblank};

mod live;
use live::{
    FocusSync, LiveSlide, NavSlot, UnmanagedSwipe, apply_swipe_end_effects, build_scrim,
    consume_nav_effects, drag_travel, live_slot, resolve_drag_width, state_addr,
    take_tx_nav_focus, update_unmanaged,
};

#[cfg(test)]
#[path = "navigation_stack_tests.rs"]
mod tests;
#[cfg(test)]
mod fit_content_tests;
#[cfg(test)]
mod scroll_transition_tests;

/// Default height of the navigation bar content row in logical points (excluding top safe area).
pub const NAV_BAR_HEIGHT: f32 = 44.0;

const BAR_PAD_X: f32 = 8.0;
const TITLE_CLEARANCE_X: f32 = 88.0;
const DEFAULT_BACK_LABEL: &str = "Back";
const DEFAULT_STACK_LABEL: &str = "Navigation";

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
        let slot = NavSlot::State { addr: state_addr(state), focus_gen: state.focus_generation() };
        drop(consume_nav_effects(effects, slot, tx));
    }
    /// Pops the top page from `state` at `tx.clock()`, schedules any transition wake timer on
    /// `tx`, and returns the removed page identifier when `state.can_pop()` was true.
    pub fn pop(state: &mut NavigationStackState<Id>, tx: &mut Tx) -> Option<Id> {
        let effects = state.pop_at(tx.clock());
        let slot = NavSlot::State { addr: state_addr(state), focus_gen: state.focus_generation() };
        consume_nav_effects(effects, slot, tx)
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
        let reduced = self.reduced_motion || self.state.reduced_motion();
        let cfg = self.state.swipe_config();
        let slide_anim: Anim = if reduced { Anim::INSTANT } else { self.motion.unwrap_or(k.motion.disclosure).into() };
        let can_pop = self.state.can_pop();
        let slot = live_slot(&self.key);
        let measured_w = slot.width.get();

        let entries = self.state.entries();
        let len = entries.len();
        let entry_pages: Vec<NavigationPage> = entries.iter().map(|id| self.render_or_empty(id)).collect();
        let departing_page = match self.state.phase() {
            NavigationPhase::Popping { removed, .. } if !reduced => Some(self.render_or_empty(removed)),
            _ => None,
        };
        let (entry_slot_keys, dep_slot_key) = {
            let entry_page_keys: Vec<&str> = entry_pages.iter().map(|p| p.key.as_str()).collect();
            slot.resolve_slots(&self.key, &entry_page_keys, departing_page.as_ref().map(|p| p.key.as_str()))
        };
        let mut rendered: Vec<(String, NavigationPage)> = entry_slot_keys.into_iter().zip(entry_pages).collect();
        let departing = dep_slot_key.zip(departing_page);

        let has_visible_underlay = len >= 2
            && match self.state.phase() {
                NavigationPhase::Pushing { .. } | NavigationPhase::CancellingSwipe { .. } => !reduced,
                NavigationPhase::Swiping { .. } => true,
                NavigationPhase::Idle | NavigationPhase::Popping { .. } => false,
            };
        let covered_end = if has_visible_underlay { len - 2 } else { len - 1 };
        let active_key = rendered[len - 1].0.as_str();
        let prev_key = (len >= 2).then(|| rendered[len - 2].0.as_str());
        let covered_keys: Vec<String> = rendered[..covered_end].iter().map(|(key, _)| key.clone()).collect();
        let mut mounted_keys: Vec<String> = rendered.iter().map(|(key, _)| key.clone()).collect();
        if let Some((dep_key, _)) = &departing {
            mounted_keys.push(dep_key.clone());
        }
        let active_is_new = slot.prepare_pages(&mounted_keys, active_key, prev_key, &covered_keys);

        let targets = LiveTargets {
            active: active_key,
            underlay: if has_visible_underlay { prev_key } else { None },
            departing: departing.as_ref().map(|(key, _)| key.as_str()),
            covered: &covered_keys,
            active_is_new,
        };
        self.sync_live(&slot, &targets, measured_w, cfg, rtl, reduced);

        let back_handler = self.make_back_handler(&slot, reduced);
        let drag_handler = (can_pop && (self.edge_swipe || self.pointer_edge_swipe))
            .then(|| self.make_drag_handler(&slot, cfg))
            .flatten();

        let fit_content = self.sizing == NavigationSizing::FitContent;
        let active_bg = rendered[len - 1].1.background.unwrap_or(k.c.page);
        let focus_sync = self.plan_focus_sync(&slot, &rendered[len - 1].0, &rendered[len - 1].1);

        let bind_offset = |el: El, slot_key: &str| -> El {
            let live = slot.page_live(slot_key);
            if reduced { el.live_offset(&live) } else { el.live_offset(live.smooth_with(slide_anim)) }
        };

        let (active_slot_key, active_page) = rendered.pop().expect("non-empty navigation stack");
        let underlay_entry = has_visible_underlay.then(|| rendered.pop().expect("underlay entry"));

        let mut layers = Vec::with_capacity(len + 4);
        for (slot_key, page) in rendered {
            let covered = self
                .build_page_layer(k, &slot_key, page, LayerKind::Covered, false, rtl, None)
                .hidden(true)
                .inert()
                .a11y_hidden()
                .transition(Transition::none());
            layers.push(bind_offset(covered, &slot_key));
        }

        if let Some((underlay_key, underlay_page)) = underlay_entry {
            let under = self
                .build_page_layer(k, &underlay_key, underlay_page, LayerKind::Underlay, len > 2, rtl, None)
                .inert()
                .a11y_hidden()
                .transition(Transition::none());
            layers.push(bind_offset(under, &underlay_key));
            layers.push(build_scrim(&self.key, k, &slot, slide_anim));
        }

        let mut front = self
            .build_page_layer(k, &active_slot_key, active_page, LayerKind::Active, can_pop, rtl, back_handler.clone())
            .transition(Transition::none());
        if has_visible_underlay {
            front = crate::shadows(k, front, &k.elevation.floating);
        }
        if !reduced
            && let NavigationPhase::Pushing { attempt, .. } = self.state.phase()
            && slot.has_pending_push(&active_slot_key, *attempt)
        {
            let push_slot = Rc::clone(&slot);
            let push_key = active_slot_key.clone();
            let push_attempt = *attempt;
            front = front.on_layout_any(move |_, tx| {
                push_slot.release_pending_push(&push_key, push_attempt);
                tx.live_only();
            });
        }
        layers.push(bind_offset(front, &active_slot_key));

        if let Some((departing_key, departing_page)) = departing {
            layers.push(build_scrim(&self.key, k, &slot, slide_anim));
            let departing_el = crate::shadows(
                k,
                self.build_page_layer(k, &departing_key, departing_page, LayerKind::Departing, true, rtl, None),
                &k.elevation.floating,
            )
            .inert()
            .a11y_hidden()
            .transition(Transition::none());
            layers.push(bind_offset(departing_el, &departing_key));
        }
        if let Some(sentinel) = focus_sync { layers.push(sentinel); }

        if self.pointer_edge_swipe && let Some(handler) = drag_handler.clone() {
            let strip_w = cfg.edge_width + if rtl { self.safe_area[1] } else { self.safe_area[3] };
            let strip = if rtl {
                el().pin(None, Some(0.0), Some(0.0), Some(0.0))
            } else {
                el().pin(Some(0.0), Some(0.0), None, Some(0.0))
            };
            layers.push(strip.key([self.key.as_str(), "-edge-strip"].concat()).w(strip_w.max(1.0)).touch_drag_axis(true).on_drag_handler(handler).a11y_hidden());
        }

        let width_slot = Rc::clone(&slot);
        let stack_label = self.label.unwrap_or_else(|| DEFAULT_STACK_LABEL.to_owned());
        let mut root = if fit_content {
            let mut r = col()
                .key(self.key).role("navigation").label(stack_label).dir(self.direction)
                .w_full().shrink().min_w(0.0).min_h(0.0).fill(active_bg).clip_soft(0.0);
            if reduced {
                r = r.frame_motion(Anim::INSTANT);
            } else if let Some(spring) = self.motion {
                r = r.frame_motion(spring);
            }
            r
        } else {
            el()
                .key(self.key).role("navigation").label(stack_label).dir(self.direction)
                .w_full().h_full().min_w(0.0).min_h(0.0).clip_soft(0.0)
        }
        .on_layout_any(move |rect, tx| {
            if rect[2].is_finite() && rect[2] > 0.0 {
                let prev = width_slot.width.replace(rect[2]);
                if (prev - rect[2]).abs() > 0.5 && !reduced && !width_slot.drag_active.get() {
                    let park_x = page_offsets(0.0, rect[2], cfg, rtl).underlay_x;
                    width_slot.snap_covered_pages(park_x);
                }
            }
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
        match &self.render_page { Some(render) => render(id), None => NavigationPage::new("empty", "", el()) }
    }

    fn plan_focus_sync(&self, slot: &Rc<LiveSlide>, active_slot_key: &str, active_page: &NavigationPage) -> Option<El> {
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
        let tx_ring = take_tx_nav_focus(state_addr(self.state), focus_gen);
        let needs_sync = match slot.last_focus_gen.get() {
            None => { slot.last_focus_gen.set(Some(focus_gen)); false }
            Some(last) => last != focus_gen,
        };
        if !needs_sync { slot.focus_sync.set(None); slot.tx_nav_handled.set(false); return None; }
        if let Some(ring) = tx_ring {
            slot.pending_focus_ring.set(Some(ring));
            slot.tx_nav_handled.set(true);
        }

        let active_title = nonblank(active_page.title.as_str());
        let active_scope = active_slot_key.to_owned();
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
        let prev_target = step.checked_sub(1).and_then(|i| candidates.get(i).cloned());
        let has_more = step + 1 < candidates.len();
        let due = self.state.due().map(|(_, due)| due);
        let sync_slot = Rc::clone(slot);
        Some(
            el().key(format!("{}-focus-sync-{focus_gen}-{step}", self.key))
                .size(0.0, 0.0).pin(Some(0.0), Some(0.0), None, None)
                .transition(Transition::none()).inert().a11y_hidden()
                .on_mount_handler(TxHandler::any(move |tx: &mut Tx| {
                    if sync_slot.last_focus_gen.get() == Some(focus_gen) { tx.live_only(); return; }
                    let via_tx = step == 0 && sync_slot.tx_nav_handled.take();
                    if step == 0 {
                        if let Some(title) = &active_title { tx.announce(title.clone(), LiveRegion::Polite); }
                        if let Some(due) = due { tx.wake_at(due); }
                    }
                    let ring = sync_slot.focus_sync.get().filter(|s| s.generation == focus_gen).map(|s| s.ring)
                        .unwrap_or_else(|| sync_slot.pending_focus_ring.take().unwrap_or_else(|| tx.by_keys() || tx.focus_visible()));
                    let landed = if step == 0 {
                        via_tx && tx.focus_within(&active_scope)
                    } else {
                        prev_target.as_deref().is_some_and(|prev| {
                            tx.focus_within(&active_scope) && tx.focus_within(prev)
                        })
                    };
                    if !landed && let Some(target) = &target {
                        if target == &active_scope {
                            tx.focus(target.clone(), ring);
                        } else {
                            tx.focus_in(active_scope.clone(), target.clone(), ring);
                        }
                    }
                    if landed || !has_more || target.is_none() {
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

    fn sync_live(
        &self,
        slot: &LiveSlide,
        targets: &LiveTargets<'_>,
        measured_w: f32,
        cfg: NavigationSwipeConfig,
        rtl: bool,
        reduced: bool,
    ) {
        let dir_sign = if rtl { -1.0 } else { 1.0 };
        let rest = page_offsets(0.0, measured_w, cfg, rtl);
        let park_x = if reduced || measured_w <= 0.0 { 0.0 } else { rest.underlay_x };
        match self.state.phase() {
            NavigationPhase::Idle => {
                slot.last_attempt.set(None);
                slot.clear_pending_push();
                if !slot.drag_active.get() {
                    slot.snap_page(targets.active, 0.0);
                    for key in targets.covered {
                        slot.snap_page(key, park_x);
                    }
                    slot.scrim_opacity.snap(0.0);
                }
            }
            NavigationPhase::Pushing { .. }
            | NavigationPhase::Popping { .. }
            | NavigationPhase::CancellingSwipe { .. }
                if reduced =>
            {
                slot.last_attempt.set(None);
                slot.clear_pending_push();
                slot.snap_page(targets.active, 0.0);
                for key in targets.covered {
                    slot.snap_page(key, 0.0);
                }
                slot.scrim_opacity.snap(0.0);
            }
            NavigationPhase::Pushing { attempt, .. } if slot.last_attempt.get() != Some(*attempt) => {
                slot.last_attempt.set(Some(*attempt));
                slot.clear_pending_push();
                for key in targets.covered {
                    slot.snap_page(key, park_x);
                }
                if measured_w <= 0.0 {
                    slot.snap_page(targets.active, 0.0);
                    if let Some(u) = targets.underlay { slot.snap_page(u, 0.0); }
                    slot.scrim_opacity.snap(0.0);
                } else {
                    if targets.active_is_new {
                        slot.snap_page(targets.active, dir_sign * measured_w);
                        slot.arm_pending_push(targets.active, *attempt);
                    } else {
                        slot.set_page(targets.active, 0.0);
                    }
                    if let Some(u) = targets.underlay { slot.set_page(u, rest.underlay_x); }
                    slot.scrim_opacity.set(rest.scrim_opacity);
                }
            }
            NavigationPhase::Popping { velocity, attempt, .. } if slot.last_attempt.get() != Some(*attempt) => {
                slot.last_attempt.set(Some(*attempt));
                slot.clear_pending_push();
                for key in targets.covered {
                    slot.snap_page(key, park_x);
                }
                if measured_w <= 0.0 {
                    slot.snap_page(targets.active, 0.0);
                    if let Some(d) = targets.departing { slot.snap_page(d, 0.0); }
                    slot.scrim_opacity.snap(0.0);
                } else {
                    if let Some(d) = targets.departing {
                        slot.set_page_with_velocity(d, dir_sign * measured_w, dir_sign * *velocity);
                    }
                    slot.set_page(targets.active, 0.0);
                    slot.scrim_opacity.set(0.0);
                }
            }
            NavigationPhase::Swiping { progress, width, .. } => {
                slot.last_attempt.set(None);
                slot.clear_pending_push();
                for key in targets.covered {
                    slot.snap_page(key, park_x);
                }
                if !slot.drag_active.get() {
                    let w = if measured_w > 0.0 { measured_w } else { *width };
                    let o = page_offsets(*progress, w, cfg, rtl);
                    slot.snap_page(targets.active, o.top_x);
                    if let Some(u) = targets.underlay { slot.snap_page(u, o.underlay_x); }
                    slot.scrim_opacity.snap(o.scrim_opacity);
                }
            }
            NavigationPhase::CancellingSwipe { velocity, attempt, .. } if slot.last_attempt.get() != Some(*attempt) => {
                slot.last_attempt.set(Some(*attempt));
                slot.clear_pending_push();
                for key in targets.covered {
                    slot.snap_page(key, park_x);
                }
                if measured_w <= 0.0 {
                    slot.snap_page(targets.active, 0.0);
                    if let Some(u) = targets.underlay { slot.snap_page(u, 0.0); }
                    slot.scrim_opacity.snap(0.0);
                } else {
                    slot.set_page_with_velocity(targets.active, 0.0, dir_sign * *velocity);
                    if let Some(u) = targets.underlay { slot.set_page(u, rest.underlay_x); }
                    slot.scrim_opacity.set(rest.scrim_opacity);
                }
            }
            _ => {}
        }
    }

    fn make_back_handler(&self, slot: &Rc<LiveSlide>, explicit_reduced: bool) -> Option<TxHandler> {
        let Some(lens) = &self.lens else { return self.on_back.clone() };
        let (lens, on_pop, slot) = (Rc::clone(lens), self.on_pop.clone(), Rc::clone(slot));
        Some(TxHandler::from_erased(move |mut state: StateAccess<'_>, tx: &mut Tx| {
            let popped = {
                let Some(nav) = lens(state.reborrow()) else { return };
                if !nav.can_pop() { return; }
                if explicit_reduced && !nav.reduced_motion() { drop(nav.set_reduced_motion(true)); }
                consume_nav_effects(nav.pop_at(tx.clock()), NavSlot::Live(&slot), tx)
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
                        drop(consume_nav_effects(nav.begin_swipe(width, now), NavSlot::Live(&slot), tx));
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
            let width = resolve_drag_width(&slot, d);
            let travel = drag_travel(d, rtl).clamp(0.0, width);
            let now = tx.clock();
            let cfg = fallback_cfg.sanitized();
            match d.phase {
                Phase::Down => {
                    slot.drag_active.set(true);
                    *slot.unmanaged_swipe.borrow_mut() = Some(UnmanagedSwipe {
                        offset: 0.0, width, velocity: 0.0, last_move_time: now, last_time: now, has_velocity: false,
                    });
                    slot.snap_active_pair(page_offsets(0.0, width, cfg, rtl));
                    tx.live_only();
                }
                Phase::Move => {
                    let mut guard = slot.unmanaged_swipe.borrow_mut();
                    let Some(sw) = guard.as_mut() else { tx.live_only(); return };
                    update_unmanaged(sw, travel, width, now);
                    slot.snap_active_pair(page_offsets((sw.offset / sw.width).clamp(0.0, 1.0), sw.width, cfg, rtl));
                    tx.live_only();
                }
                Phase::Up => {
                    slot.drag_active.set(false);
                    let Some(mut sw) = slot.unmanaged_swipe.borrow_mut().take() else { tx.live_only(); return };
                    if !d.cancelled() { update_unmanaged(&mut sw, travel, width, now); }
                    let progress = (sw.offset / sw.width).clamp(0.0, 1.0);
                    let vel = if now - sw.last_move_time > 0.12 { 0.0 } else { sw.velocity };
                    slot.snap_active_to_rest();
                    if !d.cancelled() && cfg.should_commit(progress, vel) { on_back.call(state, tx); } else { tx.live_only(); }
                }
            }
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn build_page_layer(
        &self, k: &Kit, slot_key: &str, page: NavigationPage, kind: LayerKind,
        show_back: bool, rtl: bool, back_handler: Option<TxHandler>,
    ) -> El {
        let is_active = kind == LayerKind::Active;
        let chrome_prefix = if is_active {
            self.key.clone()
        } else {
            format!("{slot_key}-inactive")
        };
        let [safe_top, safe_right, safe_bottom, safe_left] = self.safe_area;
        let has_title = !page.title.trim().is_empty();
        let in_flow = self.sizing == NavigationSizing::FitContent && is_active;
        let mut layer = col().key(slot_key);
        layer = if in_flow {
            layer.w_full().shrink().min_w(0.0).min_h(0.0)
        } else {
            layer.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        }
        .fill(page.background.unwrap_or(k.c.page));
        if is_active {
            layer = layer.focusable(true).tab_index(-1).keyboard_focus_only();
        }

        if !page.hide_bar {
            let mut leading = Vec::with_capacity(page.leading.len() + 1);
            if show_back && !page.hide_back_button {
                let back_text = page.back_label.unwrap_or_else(|| self.default_back_label.clone());
                let chevron = if rtl { &glyphs::CHEVRON_RIGHT } else { &glyphs::CHEVRON_LEFT };
                let mut btn = Button::new(back_text).variant(ButtonVariant::Ghost).control_size(ControlSize::Large).icon(chevron);
                if let Some(h) = back_handler { btn = btn.on_press(h); }
                leading.push(btn.build(k).key([chrome_prefix.as_str(), "-back"].concat()));
            }
            leading.extend(page.leading);

            let mut title_el = text(page.title.clone()).key([chrome_prefix.as_str(), "-title"].concat()).font(k.ty.ui_medium).color(k.c.text_base).truncate();
            if is_active {
                title_el = title_el.role("heading");
                if has_title { title_el = title_el.focusable(true).tab_index(-1).keyboard_focus_only(); }
            }

            let center = row().key([chrome_prefix.as_str(), "-bar-center"].concat()).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .center().px(TITLE_CLEARANCE_X).child(title_el);
            let bar_h = self.bar_height.unwrap_or_else(|| NAV_BAR_HEIGHT + k.text_size(28.0) - 28.0);
            let mut band = row().key([chrome_prefix.as_str(), "-bar-row"].concat()).w_full().h(bar_h)
                .pl(BAR_PAD_X + safe_left).pr(BAR_PAD_X + safe_right).gap(8.0).center_y()
                .child(center)
                .child(row().key([chrome_prefix.as_str(), "-bar-leading"].concat()).gap(4.0).center_y().shrink().min_w(0.0).children(leading))
                .child(row().key([chrome_prefix.as_str(), "-bar-spacer"].concat()).grow(1.0).a11y_hidden())
                .child(row().key([chrome_prefix.as_str(), "-bar-trailing"].concat()).gap(4.0).center_y().children(page.trailing));
            if is_active {
                band = band.role("toolbar");
                if let Some(lbl) = nonblank(page.title) { band = band.label(lbl); }
            }
            let hairline = el().key([chrome_prefix.as_str(), "-bar-divider"].concat()).w_full().h(k.divider_thickness()).fill(k.c.border_muted).a11y_hidden();
            layer = layer.child(col().key([chrome_prefix.as_str(), "-bar"].concat()).w_full().pt(safe_top).fill(page.bar_fill.unwrap_or(k.c.bg_base)).child(band).child(hairline));
        }

        let mut body = col().key([slot_key, "-body"].concat()).w_full().min_h(0.0).pl(safe_left).pr(safe_right);
        body = if in_flow { body.shrink() } else { body.grow(1.0) };
        if self.pad_bottom_safe_area && safe_bottom > 0.0 { body = body.pb(safe_bottom); }
        layer.child(body.child(page.content))
    }
}

struct LiveTargets<'a> {
    active: &'a str,
    underlay: Option<&'a str>,
    departing: Option<&'a str>,
    covered: &'a [String],
    active_is_new: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LayerKind { Covered, Underlay, Active, Departing }
