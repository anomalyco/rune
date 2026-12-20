//! Slide-over side [`Drawer`] overlay (`SwipeEdge::Left` / `SwipeEdge::Right`) with live
//! swipe-to-open from closed, live swipe-to-dismiss while open, and velocity-preserving spring
//! settle via `Live::set_with_velocity`.
//!
//! Pure state lives in [`DrawerState`] (re-exported from `rune-headless`). Attach
//! [`Drawer::attach_edge_swipe`] to a custom app shell root element for touch edge-swipe-to-open
//! (`El::on_edge_drag` by default, with optional pointer edge-drag via
//! [`Drawer::pointer_edge_drag`]), then call [`Drawer::build`] to mount the drawer into your
//! overlay layer.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::{
    ArenaDecision, ArenaEvent, ArenaMember, ArenaOutput, ArenaPointerKind, ArenaResolution, ContactTracker, Cx, Drag,
    DragHandler, El, FlingRule, GestureArenaHandler, GesturePhase, Live, Phase, RecognizerOutput, Spring, StateAccess,
    SwipeEdge, Tx, TxHandler,
};

pub use rune_headless::drawer::{
    DrawerConfig, DrawerEffect, DrawerEvent, DrawerPhase, DrawerState, drawer_edge_strip_key, drawer_key,
    drawer_layer_key,
};

use crate::{Kit, nonblank};

mod build;

const DEFAULT_PADDING: f32 = 16.0;
const KEPT_DRAWERS: usize = 64;
const POINTER_EDGE_SLOP: f32 = 8.0;

type DrawerLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut DrawerState>>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum EdgePanPhase {
    Idle,
    Armed { contact_id: u64, origin: (f32, f32) },
    Active { contact_id: u64, prev: (f32, f32), total: (f32, f32), last_time: f64 },
    Done,
}

fn edge_zone_bounds(edge: SwipeEdge, edge_width: f32, viewport_w: f32, safe: [f32; 4]) -> (f32, f32) {
    // Match `edge_drag::in_zone` in window-space logical points.
    match edge {
        SwipeEdge::Right => (viewport_w - safe[1] - edge_width, f32::INFINITY),
        _ => (f32::NEG_INFINITY, safe[3] + edge_width),
    }
}

fn in_edge_zone(pos: (f32, f32), min_x: f32, max_x: f32) -> bool {
    pos.0.is_finite() && pos.0 >= min_x && pos.0 <= max_x
}

/// Mouse/pen-only horizontal edge-pan recognizer with movement slop matching `El::on_edge_drag`.
///
/// Leaves `Down` pending so clicks within `POINTER_EDGE_SLOP` (and vertical or outward drags)
/// pass straight through to underlying controls; only inward horizontal travel past slop accepts
/// and cancels the competing press. Eligibility (non-touch and inside the edge zone) is filtered
/// before registration via `El::on_gesture_arena_handler_when` so ineligible presses never join
/// the arena or trigger sole-survivor promotion on competing single-recognizer children.
struct PointerEdgePanRecognizer {
    open_sign: f32,
    min_x: f32,
    max_x: f32,
    slop: f32,
    arena_won: bool,
    phase: EdgePanPhase,
    pending: Vec<RecognizerOutput>,
}

impl PointerEdgePanRecognizer {
    fn new(min_x: f32, max_x: f32, open_sign: f32) -> Self {
        Self {
            open_sign,
            min_x,
            max_x,
            slop: POINTER_EDGE_SLOP,
            arena_won: false,
            phase: EdgePanPhase::Idle,
            pending: Vec::new(),
        }
    }

    fn emit(&mut self, item: RecognizerOutput, out: &mut Vec<RecognizerOutput>) {
        if self.arena_won {
            out.push(item);
        } else {
            self.pending.push(item);
        }
    }

    fn reject(&mut self) -> ArenaDecision {
        self.phase = EdgePanPhase::Done;
        ArenaDecision::Reject
    }
}

fn pan_out(
    phase: GesturePhase,
    pos: (f32, f32),
    d: (f32, f32),
    total: (f32, f32),
    time: f64,
    cancelled: bool,
) -> RecognizerOutput {
    RecognizerOutput::Pan { phase, pos, dx: d.0, dy: d.1, total_dx: total.0, total_dy: total.1, time, cancelled }
}

impl ArenaMember for PointerEdgePanRecognizer {
    fn name(&self) -> &'static str {
        "drawer_pointer_edge_pan"
    }

    fn priority(&self) -> i32 {
        1
    }

    fn on_event(
        &mut self,
        event: &ArenaEvent,
        contacts: &ContactTracker,
        out: &mut Vec<RecognizerOutput>,
    ) -> ArenaDecision {
        let ArenaEvent::Pointer(ev) = *event else {
            return ArenaDecision::Pending;
        };
        match self.phase {
            EdgePanPhase::Idle => {
                if ev.kind == ArenaPointerKind::Down {
                    if ev.touch || contacts.len() > 1 || !in_edge_zone(ev.pos, self.min_x, self.max_x) {
                        return self.reject();
                    }
                    self.phase = EdgePanPhase::Armed { contact_id: ev.contact_id, origin: ev.pos };
                }
                ArenaDecision::Pending
            }
            EdgePanPhase::Armed { contact_id, origin } => {
                if ev.touch || contacts.len() > 1 {
                    return self.reject();
                }
                if ev.contact_id != contact_id {
                    return ArenaDecision::Pending;
                }
                match ev.kind {
                    ArenaPointerKind::Move => {
                        let (dx0, dy0) = (ev.pos.0 - origin.0, ev.pos.1 - origin.1);
                        if !dx0.is_finite() || !dy0.is_finite() {
                            return ArenaDecision::Pending;
                        }
                        let (inward, ay) = (dx0 * self.open_sign, dy0.abs());
                        if inward > self.slop && inward > ay {
                            let excess = (inward - self.slop) * self.open_sign;
                            self.phase = EdgePanPhase::Active {
                                contact_id,
                                prev: ev.pos,
                                total: (excess, dy0),
                                last_time: ev.time,
                            };
                            self.emit(
                                pan_out(GesturePhase::Began, origin, (0.0, 0.0), (0.0, 0.0), ev.time, false),
                                out,
                            );
                            self.emit(
                                pan_out(GesturePhase::Moved, ev.pos, (excess, dy0), (excess, dy0), ev.time, false),
                                out,
                            );
                            if self.arena_won { ArenaDecision::Pending } else { ArenaDecision::Accept }
                        } else if ay > self.slop || -inward > self.slop {
                            self.reject()
                        } else {
                            ArenaDecision::Pending
                        }
                    }
                    ArenaPointerKind::Up | ArenaPointerKind::Cancel => self.reject(),
                    ArenaPointerKind::Down => ArenaDecision::Pending,
                }
            }
            EdgePanPhase::Active { contact_id, prev, total, .. } => {
                if ev.contact_id != contact_id {
                    return ArenaDecision::Pending;
                }
                match ev.kind {
                    ArenaPointerKind::Move => {
                        let (dx, dy) = (ev.pos.0 - prev.0, ev.pos.1 - prev.1);
                        if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
                            return ArenaDecision::Pending;
                        }
                        let next_total = (total.0 + dx, total.1 + dy);
                        self.phase =
                            EdgePanPhase::Active { contact_id, prev: ev.pos, total: next_total, last_time: ev.time };
                        self.emit(pan_out(GesturePhase::Moved, ev.pos, (dx, dy), next_total, ev.time, false), out);
                        ArenaDecision::Pending
                    }
                    ArenaPointerKind::Up | ArenaPointerKind::Cancel => {
                        let cancelled = ev.kind == ArenaPointerKind::Cancel;
                        self.phase = EdgePanPhase::Done;
                        self.emit(pan_out(GesturePhase::Ended, ev.pos, (0.0, 0.0), total, ev.time, cancelled), out);
                        ArenaDecision::Pending
                    }
                    ArenaPointerKind::Down => ArenaDecision::Pending,
                }
            }
            EdgePanPhase::Done => ArenaDecision::Pending,
        }
    }

    fn on_resolve(&mut self, resolution: ArenaResolution, out: &mut Vec<RecognizerOutput>) {
        match resolution {
            ArenaResolution::Accepted => {
                self.arena_won = true;
                out.append(&mut self.pending);
            }
            ArenaResolution::Rejected => {
                self.pending.clear();
                self.phase = EdgePanPhase::Done;
            }
            ArenaResolution::Cancelled => {
                self.pending.clear();
                if self.arena_won
                    && let EdgePanPhase::Active { prev, total, last_time, .. } = self.phase
                {
                    out.push(pan_out(GesturePhase::Ended, prev, (0.0, 0.0), total, last_time, true));
                }
                self.phase = EdgePanPhase::Done;
            }
        }
    }

    fn reset(&mut self) {
        self.arena_won = false;
        self.phase = EdgePanPhase::Idle;
        self.pending.clear();
    }
}

struct LiveDrawer {
    offset: Live<[f32; 2]>,
    scrim_opacity: Live<f32>,
    drag_active: Cell<bool>,
    opened_interactively: Cell<bool>,
    last_commit: Cell<u64>,
}

impl LiveDrawer {
    fn new(commit: u64) -> Self {
        Self {
            offset: Live::new([0.0, 0.0]),
            scrim_opacity: Live::new(0.0),
            drag_active: Cell::new(false),
            opened_interactively: Cell::new(false),
            last_commit: Cell::new(commit),
        }
    }

    fn snap(&self, x: f32, scrim: f32) {
        self.offset.snap([x, 0.0]);
        self.scrim_opacity.snap(scrim);
    }

    fn set_with_velocity(&self, reduced: bool, x: f32, scrim: f32, vx: f32) {
        if reduced {
            self.snap(x, scrim);
            return;
        }
        if vx.is_finite() && vx.abs() > 1e-2 {
            self.offset.set_with_velocity([x, 0.0], [vx, 0.0]);
        } else {
            self.offset.set([x, 0.0]);
        }
        self.scrim_opacity.set(scrim);
    }
}

#[derive(Default)]
struct DrawerMap(HashMap<String, Rc<LiveDrawer>>);

fn rest_drawer_map(map: &mut DrawerMap, commit_gen: u64) {
    map.0.retain(|_, v| (commit_gen > 0 && v.last_commit.get() == commit_gen) || v.drag_active.get());
    if map.0.is_empty() {
        map.0.shrink_to_fit();
    } else {
        let cap = map.0.len().saturating_mul(2).max(8);
        if map.0.capacity() > crate::budget::hash_usable_cap(cap) {
            map.0.shrink_to(cap);
        }
    }
}

fn drawer_map() -> Rc<RefCell<DrawerMap>> {
    rune::runtime_slot(DrawerMap::default, Some(rest_drawer_map))
}

fn live_slot(key: &str) -> Rc<LiveDrawer> {
    let commit = rune::runtime_commit_generation();
    let slot = drawer_map();
    let mut guard = slot.borrow_mut();
    let map = &mut guard.0;
    if let Some(hit) = map.get(key) {
        hit.last_commit.set(commit);
        return Rc::clone(hit);
    }
    if map.len() >= KEPT_DRAWERS {
        map.retain(|_, v| Rc::strong_count(v) > 1 || v.drag_active.get());
        if map.len() >= KEPT_DRAWERS {
            map.retain(|_, v| v.drag_active.get());
        }
    }
    let created = Rc::new(LiveDrawer::new(commit));
    map.insert(key.to_owned(), Rc::clone(&created));
    created
}

/// Slide-over side drawer builder.
pub struct Drawer {
    key: String,
    state: DrawerState,
    edge: Option<SwipeEdge>,
    width: Option<f32>,
    max_fraction: Option<f32>,
    edge_width: Option<f32>,
    dismissible: Option<bool>,
    outside_dismiss: bool,
    fling: Option<FlingRule>,
    pointer_edge_drag: bool,
    padding: f32,
    title: Option<String>,
    label: Option<String>,
    close_button: bool,
    close_label: Option<String>,
    body: Vec<El>,
    footer: Option<El>,
    motion: Option<Spring>,
    reduced_motion: bool,
    focus_return: Option<String>,
    lens: Option<DrawerLens>,
    on_open: Option<TxHandler>,
    on_close: Option<TxHandler>,
}

impl Drawer {
    pub fn new(key: impl Into<String>, state: &DrawerState) -> Self {
        Self {
            key: key.into(),
            state: state.clone(),
            edge: None,
            width: None,
            max_fraction: None,
            edge_width: None,
            dismissible: None,
            outside_dismiss: true,
            fling: None,
            pointer_edge_drag: false,
            padding: DEFAULT_PADDING,
            title: None,
            label: None,
            close_button: false,
            close_label: None,
            body: Vec::new(),
            footer: None,
            motion: None,
            reduced_motion: false,
            focus_return: None,
            lens: None,
            on_open: None,
            on_close: None,
        }
    }

    pub fn edge(mut self, edge: SwipeEdge) -> Self {
        self.edge = Some(edge);
        self
    }
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }
    pub fn max_fraction(mut self, frac: f32) -> Self {
        self.max_fraction = Some(frac);
        self
    }
    pub fn edge_width(mut self, width: f32) -> Self {
        self.edge_width = Some(width);
        self
    }
    pub fn dismissible(mut self, dismissible: bool) -> Self {
        self.dismissible = Some(dismissible);
        self
    }
    pub fn outside_dismiss(mut self, enabled: bool) -> Self {
        self.outside_dismiss = enabled;
        self
    }
    pub fn fling(mut self, rule: FlingRule) -> Self {
        self.fling = Some(rule);
        self
    }
    /// Opts into a movement-gated pointer (mouse/pen) edge-drag strip (`GestureArena` pan slop) in
    /// addition to touch `El::on_edge_drag` when attaching via [`Self::attach_edge_swipe`]. Clicks
    /// within slop, hover, and wheel events pass through to underlying controls. Defaults to `false`.
    pub fn pointer_edge_drag(mut self, enabled: bool) -> Self {
        self.pointer_edge_drag = enabled;
        self
    }
    pub fn padding(mut self, padding: f32) -> Self {
        if padding.is_finite() {
            self.padding = padding.max(0.0);
        }
        self
    }
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = nonblank(title);
        self
    }
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }
    pub fn close_button(mut self, shown: bool) -> Self {
        self.close_button = shown;
        self
    }
    pub fn close_label(mut self, label: impl Into<String>) -> Self {
        self.close_label = nonblank(label);
        self
    }
    pub fn child(mut self, child: El) -> Self {
        self.body.push(child);
        self
    }
    pub fn children(mut self, children: impl IntoIterator<Item = El>) -> Self {
        self.body.extend(children);
        self
    }
    pub fn footer(mut self, footer: El) -> Self {
        self.footer = Some(footer);
        self
    }
    pub fn motion(mut self, spring: Spring) -> Self {
        self.motion = Some(spring);
        self
    }
    pub fn reduced_motion(mut self, reduced: bool) -> Self {
        self.reduced_motion = reduced;
        self
    }
    pub fn focus_return(mut self, key: impl Into<String>) -> Self {
        self.focus_return = nonblank(key);
        self
    }

    pub fn bind<S: 'static>(mut self, lens: impl for<'s> Fn(&'s mut S) -> &'s mut DrawerState + 'static) -> Self {
        self.lens = Some(Rc::new(move |state: StateAccess<'_>| state.cast::<S>().map(|s| lens(s))));
        self
    }

    pub fn on_open<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_open_tx(move |s: &mut S, _| f(s))
    }
    pub fn on_open_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_open = Some(TxHandler::try_new(f));
        self
    }
    pub fn on_close<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_close_tx(move |s: &mut S, _| f(s))
    }
    pub fn on_close_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_close = Some(TxHandler::try_new(f));
        self
    }

    fn effective_config(&self) -> DrawerConfig {
        let mut cfg = *self.state.config();
        if let Some(edge) = self.edge {
            cfg.edge = edge;
        }
        if let Some(width) = self.width {
            cfg.width = width;
        }
        if let Some(frac) = self.max_fraction {
            cfg.max_fraction = frac;
        }
        if let Some(ew) = self.edge_width {
            cfg.edge_width = ew;
        }
        if let Some(d) = self.dismissible {
            cfg.dismissible = d;
        }
        if let Some(f) = self.fling {
            cfg.fling = f;
        }
        cfg
    }

    fn drag_ctx(
        &self,
        opening: bool,
        cfg: DrawerConfig,
        panel_w: f32,
        reduced: bool,
        slot: &Rc<LiveDrawer>,
    ) -> Option<DragCtx> {
        Some(DragCtx {
            lens: self.lens.clone()?,
            on_open: self.on_open.clone(),
            on_close: self.on_close.clone(),
            slot: Rc::clone(slot),
            opening,
            cfg,
            panel_w,
            reduced,
        })
    }

    fn make_drag_handler(
        &self,
        opening: bool,
        cfg: DrawerConfig,
        panel_w: f32,
        reduced: bool,
        slot: &Rc<LiveDrawer>,
    ) -> Option<DragHandler> {
        let ctx = self.drag_ctx(opening, cfg, panel_w, reduced, slot)?;
        Some(DragHandler::from_erased(move |state: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| {
            let now = tx.clock();
            ctx.step(state, d.phase, d.dx, now, d.cancelled(), Some(d.velocity()[0]), tx);
        }))
    }

    fn make_pointer_edge_handler(
        &self,
        cfg: DrawerConfig,
        panel_w: f32,
        reduced: bool,
        slot: &Rc<LiveDrawer>,
    ) -> Option<GestureArenaHandler> {
        let ctx = self.drag_ctx(true, cfg, panel_w, reduced, slot)?;
        Some(GestureArenaHandler::from_erased(move |state: StateAccess<'_>, out: ArenaOutput, tx: &mut Tx| {
            let RecognizerOutput::Pan { phase, total_dx, time, cancelled, .. } = out.output else {
                return;
            };
            let now = if time.is_finite() { time } else { tx.clock() };
            let drag_phase = match phase {
                GesturePhase::Began => Phase::Down,
                GesturePhase::Moved => Phase::Move,
                GesturePhase::Ended => Phase::Up,
            };
            ctx.step(state, drag_phase, total_dx, now, cancelled, None, tx);
        }))
    }

    /// Attaches edge-swipe-to-open onto `root` (touch `El::on_edge_drag` by default, plus an
    /// optional enclosing `GestureArena` ancestor wrapper when [`Self::pointer_edge_drag`] is
    /// enabled so underlying `GestureArena` handlers stay inside the hit chain and compete cleanly).
    /// Keeps the handler mounted while `Closed` and `DraggingOpen` so in-flight open swipes are
    /// never cancelled, and keeps the wrapper node mounted while `pointer_edge_drag` is enabled so
    /// `root`'s subtree identity does not churn across open/close transitions.
    pub fn attach_edge_swipe<S: 'static>(&self, root: El, cx: &Cx<S>) -> El {
        self.attach_edge_swipe_inner(root, cx.window_size(), cx.safe_area(), cx.is_reduced_motion())
    }

    /// Mounts the drawer into `layer` while open or being swiped open.
    pub fn build<S: 'static>(self, k: &Kit, cx: &Cx<S>, layer: &mut Vec<El>) {
        self.build_inner(k, cx.window_size(), cx.safe_area(), cx.is_reduced_motion(), layer);
    }
}

struct DragCtx {
    lens: DrawerLens,
    on_open: Option<TxHandler>,
    on_close: Option<TxHandler>,
    slot: Rc<LiveDrawer>,
    opening: bool,
    cfg: DrawerConfig,
    panel_w: f32,
    reduced: bool,
}

impl DragCtx {
    fn step(
        &self,
        mut state: StateAccess<'_>,
        phase: Phase,
        dx: f32,
        now: f64,
        cancelled: bool,
        raw_vx: Option<f32>,
        tx: &mut Tx,
    ) {
        let closed_x = -self.cfg.open_sign() * self.panel_w;
        match phase {
            Phase::Down => {
                let Some(drawer) = (self.lens)(state) else { return };
                if (self.opening && drawer.is_open()) || (!self.opening && !drawer.is_open()) {
                    return;
                }
                drawer.set_config(self.cfg);
                drop(drawer.step(DrawerEvent::DragStart { opening: self.opening, now }));
                self.slot.drag_active.set(true);
                if self.opening {
                    self.slot.opened_interactively.set(true);
                }
                self.slot.snap(drawer.visual_offset_x(self.panel_w), drawer.scrim_opacity());
                // When opening from closed, let one view rebuild mount the drawer into `layer`.
                if !self.opening {
                    tx.live_only();
                }
            }
            Phase::Move => {
                let Some(drawer) = (self.lens)(state) else { return };
                if !drawer.is_dragging() {
                    tx.live_only();
                    return;
                }
                drop(drawer.step(DrawerEvent::DragMove { dx, panel_width: self.panel_w, now }));
                self.slot.snap(drawer.visual_offset_x(self.panel_w), drawer.scrim_opacity());
                tx.live_only();
            }
            Phase::Up if cancelled => {
                let (target_x, target_scrim) = {
                    let Some(drawer) = (self.lens)(state) else { return };
                    drop(drawer.step(DrawerEvent::DragCancel));
                    let open = drawer.is_open();
                    (if open { 0.0 } else { closed_x }, if open { 1.0 } else { 0.0 })
                };
                self.slot.drag_active.set(false);
                self.slot.set_with_velocity(self.reduced, target_x, target_scrim, 0.0);
            }
            Phase::Up => {
                let vel_opt = raw_vx.filter(|v| v.is_finite() && v.abs() > 1e-2);
                let (mut opened, mut dismissed) = (false, false);
                let (target_x, target_scrim, release_vx) = {
                    let Some(drawer) = (self.lens)(state.reborrow()) else { return };
                    for eff in
                        drawer.step(DrawerEvent::DragEnd { dx, panel_width: self.panel_w, now, velocity_x: vel_opt })
                    {
                        match eff {
                            DrawerEffect::Opened => opened = true,
                            DrawerEffect::Dismissed => dismissed = true,
                            DrawerEffect::SnappedOpen | DrawerEffect::SnappedClosed => {}
                        }
                    }
                    let open = drawer.is_open();
                    (if open { 0.0 } else { closed_x }, if open { 1.0 } else { 0.0 }, drawer.last_release_velocity())
                };
                self.slot.drag_active.set(false);
                self.slot.set_with_velocity(self.reduced, target_x, target_scrim, release_vx);
                if opened && let Some(cb) = &self.on_open {
                    cb.call(state, tx);
                } else if dismissed && let Some(cb) = &self.on_close {
                    cb.call(state, tx);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "drawer_tests.rs"]
mod tests;
