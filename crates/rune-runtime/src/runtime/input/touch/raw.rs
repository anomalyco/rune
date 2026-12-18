//! Per-finger raw multi-touch contact routing (`El::on_touch`, `El::on_touch_any`,
//! `El::on_touch_handler`) without a two-finger ceiling.
//!
//! Contacts land on [`RuntimeCore::enqueue_raw_touch`]. When no element under a new finger
//! registers an `on_touch` handler and no raw touch event is currently pending in `frame.queue`,
//! events bypass this module entirely and take the untouched synchronous [`TouchState`] path.
//! Otherwise events queue in strict FIFO arrival order as [`Action::Touch`]:
//! - On [`TouchPhase::Started`], handlers bubble innermost-first (respecting open modals,
//!   [`El::inert`](crate::El::inert), and exiting subtrees). Returning `true` claims that finger
//!   `id` with implicit target capture until `Ended` or `Cancelled`, suppressing built-in
//!   [`TouchState`] gestures for that finger alone.
//! - Returning `false` bubbles to outer `on_touch` handlers (retracting speculative `live_only` /
//!   `local_only` flags via [`Tx::took`]) and falls through to built-in [`TouchState`], flushing
//!   any spawned actions in the same frame so taps, drags, scrolls, and two-finger pinches run
//!   with zero extra frame latency.
//! - Window blur, [`RuntimeCore::cancel_pointer`], [`Tx::cancel_pointer`], unmount, exiting
//!   transitions, turning inert, modal occlusion, or dropping the `on_touch` handler deliver
//!   [`TouchPhase::Cancelled`] once via the live or cached fallback handler.

use super::*;
use crate::TouchEvent;
use crate::el::PointerTelemetry;
use crate::input::canvas_input::TouchFn;

/// Queued host touch event payload boxed behind [`RawTouchAction::Event`].
#[doc(hidden)] pub struct RawTouchEvent {
    token: u64,
    epoch: u64,
    #[doc(hidden)] pub id: u64,
    #[doc(hidden)] pub phase: TouchPhase,
    #[doc(hidden)] pub x: f32,
    #[doc(hidden)] pub y: f32,
    #[doc(hidden)] pub time: f64,
    pointer: cx::PrimaryPointer,
    telemetry: Option<PointerTelemetry>,
    chain: Box<[types::NodePath]>,
}

/// Synthetic raw-touch cancellation payload boxed behind [`RawTouchAction::Cancel`].
#[doc(hidden)] pub struct RawTouchCancel {
    path: Box<str>,
    event: TouchEvent,
    fallback: TouchFn,
}

/// A queued raw multi-touch action drained inside `frame()` via [`Action::Touch`].
#[doc(hidden)] pub enum RawTouchAction {
    /// One host touch event in arrival order (`token == 0` passes straight through to
    /// [`TouchState`] to preserve FIFO ordering behind a pending `on_touch` decision).
    Event(Box<RawTouchEvent>),
    /// Synthetic cancellation emitted on `cancel_pointer`, window blur, unmount, exiting
    /// transition, inert toggle, modal occlusion, handler removal, or duplicate `Started` id.
    Cancel(Box<RawTouchCancel>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<RawTouchAction>() <= 16);

impl RawTouchAction {
    /// Representative element path for interaction tracing and debug `live_only` diagnostics.
    #[inline]
    #[doc(hidden)] pub fn path(&self) -> Option<&str> {
        match self {
            Self::Event(ev) => ev.chain.first().map(types::NodePath::as_str),
            Self::Cancel(cancel) => Some(&cancel.path),
        }
    }
}

#[inline]
fn resolve_touch_telemetry(id: u64, telemetry: Option<PointerTelemetry>) -> PointerTelemetry {
    telemetry.unwrap_or_else(|| PointerTelemetry::touch(id, None))
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn build_touch_event(id: u64, phase: TouchPhase, local: [f32; 2], size: [f32; 2], start: [f32; 2], win: (f32, f32), time: f64, telemetry: PointerTelemetry) -> TouchEvent {
    TouchEvent::from_parts(id, phase, local[0], local[1], size[0], size[1], start[0], start[1], win.0, win.1, time, telemetry)
}

struct EnqueuedContact {
    #[doc(hidden)] pub id: u64,
    token: u64,
    #[doc(hidden)] pub last: (f32, f32),
    last_telemetry: Option<PointerTelemetry>,
    /// `true` while `Pending` (awaiting `Started` dispatch) or `Claimed`; `false` once resolved
    /// as `Declined` and handed off to [`TouchState`].
    owns_touching: bool,
}

struct ClaimedContact {
    #[doc(hidden)] pub id: u64,
    path: Box<str>,
    start_local: [f32; 2],
    last_local: [f32; 2],
    last_size: [f32; 2],
    last_window: (f32, f32),
    last_telemetry: PointerTelemetry,
    handler: TouchFn,
}

impl ClaimedContact {
    #[inline]
    fn projected(&self, win: (f32, f32)) -> ([f32; 2], [f32; 2]) {
        ([self.last_local[0] + (win.0 - self.last_window.0), self.last_local[1] + (win.1 - self.last_window.1)], self.last_size)
    }

    #[inline]
    fn cancel_event(&self, local: [f32; 2], size: [f32; 2], time: f64) -> TouchEvent {
        build_touch_event(self.id, TouchPhase::Cancelled, local, size, self.start_local, self.last_window, time, self.last_telemetry)
    }
}

enum ContactRoute { Claimed(Box<ClaimedContact>), Declined }

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ContactRoute>() == 8);

enum RouteKind<'a> { Missing, Declined, Claimed(&'a str) }

/// Unbounded per-finger raw multi-touch routing state owned by [`Touch`].
#[derive(Default)]
#[doc(hidden)] pub struct RawTouches {
    enqueued: Vec<EnqueuedContact>,
    routes: Vec<(u64, ContactRoute)>,
    #[doc(hidden)] pub replay: Vec<Queued>,
    #[doc(hidden)] pub seq: u64,
    epoch: u64,
    maybe_queued: bool,
}

impl RawTouches {
    /// Whether any physically-down finger is currently pending an `on_touch` decision or claimed
    /// by an `on_touch` handler.
    #[inline]
    #[doc(hidden)] pub fn has_down_contact(&self) -> bool { self.enqueued.iter().any(|c| c.owns_touching) }

    /// Last mapped window position for an active raw contact `id` (used when an off-plane mapped
    /// release cancels that finger).
    #[inline]
    #[doc(hidden)] pub fn last_window_pos(&self, id: u64) -> Option<(f32, f32)> {
        self.enqueued.iter().find(|c| c.id == id).map(|c| c.last)
    }

    /// Clears all tracking without delivering callbacks (stage reset).
    #[doc(hidden)] pub fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.enqueued.clear();
        self.routes.clear();
        self.replay.clear();
        self.maybe_queued = false;
    }

    fn next_token(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        if self.seq == 0 { self.seq = 1; }
        self.seq
    }

    fn remove_enqueued_id(&mut self, id: u64) -> Option<EnqueuedContact> {
        Some(self.enqueued.swap_remove(self.enqueued.iter().position(|c| c.id == id)?))
    }

    fn remove_enqueued_token(&mut self, token: u64) {
        if let Some(pos) = self.enqueued.iter().position(|c| c.token == token) { self.enqueued.swap_remove(pos); }
    }

    fn insert_route(&mut self, token: u64, route: ContactRoute) {
        if let Some((_, slot)) = self.routes.iter_mut().find(|(t, _)| *t == token) {
            *slot = route;
        } else {
            self.routes.push((token, route));
        }
    }

    fn take_route(&mut self, token: u64) -> Option<ContactRoute> {
        Some(self.routes.remove(self.routes.iter().position(|(t, _)| *t == token)?).1)
    }

    fn route_kind(&self, token: u64) -> RouteKind<'_> {
        match self.routes.iter().find(|(t, _)| *t == token) {
            None => RouteKind::Missing,
            Some((_, ContactRoute::Declined)) => RouteKind::Declined,
            Some((_, ContactRoute::Claimed(c))) => RouteKind::Claimed(&c.path),
        }
    }

    fn claimed_mut(&mut self, token: u64) -> Option<&mut ClaimedContact> {
        self.routes.iter_mut().find_map(|(t, r)| match r {
            ContactRoute::Claimed(c) if *t == token => Some(&mut **c),
            _ => None,
        })
    }

    fn mark_declined(&mut self, token: u64) {
        if let Some(entry) = self.enqueued.iter_mut().find(|c| c.token == token) { entry.owns_touching = false; }
        self.insert_route(token, ContactRoute::Declined);
    }
}

impl RuntimeCore {
    /// Whether `frame.queue` currently holds an undispatched raw touch event (`Action::Touch`),
    /// so built-in touch hold timers wait until raw `on_touch` decisions run in the same frame.
    #[inline]
    #[doc(hidden)] pub fn has_queued_raw_touch(&self) -> bool {
        if !self.pointer.touch.raw.maybe_queued { return false; }
        let epoch = self.pointer.touch.raw.epoch;
        self.frame.queue.iter().any(|a| {
            matches!(a, Action::Touch(RawTouchAction::Event(ev)) if ev.epoch == epoch)
        })
    }

    fn has_pending_raw_touch(&mut self) -> bool {
        if !self.pointer.touch.raw.maybe_queued { return false; }
        let epoch = self.pointer.touch.raw.epoch;
        let found = self.frame.queue.iter().any(|a| {
            matches!(a, Action::Touch(RawTouchAction::Event(ev)) if ev.epoch == epoch)
        });
        if !found { self.pointer.touch.raw.maybe_queued = false; }
        found
    }

    #[allow(clippy::too_many_arguments)]
    fn push_raw_event(&mut self, token: u64, id: u64, phase: TouchPhase, pos: (f32, f32), time: f64, pointer: cx::PrimaryPointer, telemetry: Option<PointerTelemetry>, chain: Vec<types::NodePath>) {
        let epoch = self.pointer.touch.raw.epoch;
        self.pointer.touch.raw.maybe_queued = true;
        self.frame.queue.push(Action::Touch(RawTouchAction::Event(Box::new(RawTouchEvent {
            token, epoch, id, phase, x: pos.0, y: pos.1, time, pointer, telemetry, chain: chain.into_boxed_slice(),
        }))));
    }

    #[inline]
    fn raw_cancel_time(&self) -> f64 { self.pointer.touch.event_time.unwrap_or_else(|| self.input_clock()) }

    /// Offers a host touch event to the raw multi-touch queue. Returns `true` when this module
    /// queued the event, or `false` to take the untouched synchronous [`TouchState`] path.
    #[doc(hidden)] pub fn enqueue_raw_touch(&mut self, id: u64, phase: TouchPhase, x: f32, y: f32, time: f64, pointer: cx::PrimaryPointer) -> bool {
        let has_pending = self.has_pending_raw_touch();
        let telemetry = self.scoped_pointer_telemetry();
        match phase {
            TouchPhase::Started => {
                // Recover cleanly if the OS dropped a prior `Ended` for the same finger id.
                if let Some(prev) = self.pointer.touch.raw.remove_enqueued_id(id) {
                    match self.pointer.touch.raw.take_route(prev.token) {
                        Some(ContactRoute::Claimed(c)) => {
                            let cancel_time = if time.is_finite() { time } else { self.input_clock() };
                            self.queue_raw_touch_cancel(*c, cancel_time);
                        }
                        other => {
                            if let Some(route) = other { self.pointer.touch.raw.insert_route(prev.token, route); }
                            self.push_raw_event(prev.token, id, TouchPhase::Cancelled, prev.last, time, pointer, prev.last_telemetry, Vec::new());
                        }
                    }
                }
                let chain = self.gesture_chain_from(self.raw_chain_start(x, y), |g| g.touch.is_some());
                if chain.is_empty() && !has_pending && !self.pointer.touch.raw.maybe_queued { return false; }
                let token = self.pointer.touch.raw.next_token();
                self.pointer.touch.raw.enqueued.push(EnqueuedContact {
                    id, token, last: (x, y), last_telemetry: telemetry, owns_touching: true,
                });
                self.push_raw_event(token, id, TouchPhase::Started, (x, y), time, pointer, telemetry, chain);
                true
            }
            TouchPhase::Moved | TouchPhase::Ended | TouchPhase::Cancelled => {
                let ending = phase != TouchPhase::Moved;
                let existing = if ending {
                    self.pointer.touch.raw.remove_enqueued_id(id).map(|e| (e.token, e.owns_touching))
                } else {
                    self.pointer.touch.raw.enqueued.iter_mut().find(|c| c.id == id).map(|e| {
                        e.last = (x, y);
                        e.last_telemetry = telemetry;
                        (e.token, e.owns_touching)
                    })
                };
                let token = match existing {
                    Some((token, owns_touching)) => {
                        if !owns_touching && !has_pending {
                            if ending { self.pointer.touch.raw.take_route(token); }
                            return false;
                        }
                        token
                    }
                    None if has_pending => 0,
                    None => return false,
                };
                self.push_raw_event(token, id, phase, (x, y), time, pointer, telemetry, Vec::new());
                true
            }
        }
    }

    fn live_touch_handler(&self, path: &str) -> Option<(usize, TouchFn)> {
        let i = self.live_index(path)?;
        if !self.allowed(i) || self.node_disabled(i) { return None; }
        Some((i, self.tree.nodes[i].handlers.gestures.as_deref()?.touch.clone()?))
    }

    fn node_local_and_size(&self, i: usize, x: f32, y: f32) -> ([f32; 2], [f32; 2]) {
        let r = self.tree.nodes[i].target;
        (self.to_local(i, x, y), [r[2] - r[0], r[3] - r[1]])
    }

    fn node_geometry_ready(&self, i: usize) -> bool {
        self.tree.built || self.tree.built_ids.get(i) == Some(&self.tree.nodes[i].id)
    }

    fn queue_raw_touch_cancel(&mut self, c: ClaimedContact, time: f64) {
        let live = self.live_touch_handler(&c.path);
        let (local, size) = live.as_ref()
            .filter(|p| self.node_geometry_ready(p.0))
            .map_or((c.last_local, c.last_size), |p| self.node_local_and_size(p.0, c.last_window.0, c.last_window.1));
        let event = c.cancel_event(local, size, time);
        let fallback = live.map_or(c.handler, |(_, fresh)| fresh);
        self.frame.queue.push(Action::Touch(RawTouchAction::Cancel(Box::new(RawTouchCancel { path: c.path, event, fallback }))));
    }

    /// Cancels all active claimed raw touch contacts (delivering `TouchPhase::Cancelled` once per
    /// finger in claim order) and invalidates any un-dispatched queued raw touch events.
    #[doc(hidden)] pub fn cancel_raw_touches(&mut self) {
        let routes = std::mem::take(&mut self.pointer.touch.raw.routes);
        self.pointer.touch.raw.clear();
        if routes.is_empty() { return; }
        let time = self.raw_cancel_time();
        for (_, route) in routes {
            if let ContactRoute::Claimed(c) = route { self.queue_raw_touch_cancel(*c, time); }
        }
    }

    /// After a commit: refreshes live `on_touch` fallback handlers, and cancels any claimed
    /// contact whose element unmounted, began exiting, turned inert, became occluded by a modal,
    /// or dropped its `on_touch` handler.
    #[doc(hidden)] pub fn sync_held_raw_touches(&mut self) {
        if self.pointer.touch.raw.routes.is_empty() { return; }
        let mut routes = std::mem::take(&mut self.pointer.touch.raw.routes);
        let mut cancelled = Vec::new();
        routes.retain_mut(|(token, route)| match route {
            ContactRoute::Declined => true,
            ContactRoute::Claimed(c) => {
                if let Some((_, fresh)) = self.live_touch_handler(&c.path) {
                    c.handler = fresh;
                    true
                } else {
                    self.pointer.touch.raw.remove_enqueued_token(*token);
                    if let ContactRoute::Claimed(c) = std::mem::replace(route, ContactRoute::Declined) {
                        cancelled.push(c);
                    }
                    false
                }
            }
        });
        self.pointer.touch.raw.routes = routes;
        if !cancelled.is_empty() {
            let time = self.raw_cancel_time();
            for c in cancelled { self.queue_raw_touch_cancel(*c, time); }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn replay_builtin_touch(&mut self, app: &mut dyn AppDriver, id: u64, phase: TouchPhase, x: f32, y: f32, time: f64, pointer: cx::PrimaryPointer, telemetry: Option<PointerTelemetry>) {
        if phase != TouchPhase::Cancelled { self.sync_primary_pointer(pointer); }
        let start = self.frame.queue.len();
        let mut dispatch = |rt: &mut Self| match phase {
            TouchPhase::Started => rt.observe_pointer_down(x, y, true, Some(id), |rt| rt.touch_down(app, id, x, y, time)),
            TouchPhase::Moved => rt.observe_pointer_touch_move(x, y, |rt| rt.touch_move(app, id, x, y, time)),
            TouchPhase::Ended | TouchPhase::Cancelled => rt.observe_pointer_up(x, y, true, Some(id), phase == TouchPhase::Cancelled, |rt| rt.touch_up(app, id, x, y, time, phase == TouchPhase::Cancelled)),
        };
        if let Some(telemetry) = telemetry { self.with_pointer_telemetry(telemetry, dispatch); } else { dispatch(self); }
        let spawned = self.frame.queue.split_off(start);
        if !spawned.is_empty() { self.pointer.touch.raw.replay.extend(spawned); }
    }

    #[inline]
    fn invoke_touch(&self, app: &mut dyn AppDriver, f: &TouchFn, ev: TouchEvent, local_only: bool, one: &mut Tx) -> bool {
        if local_only { one.local_only = true; }
        let _ = f(app.states(), ev, one);
        true
    }

    fn finish_gone_claimed(&self, app: &mut dyn AppDriver, c: ClaimedContact, time: f64, one: &mut Tx) -> bool {
        let ev = c.cancel_event(c.last_local, c.last_size, time);
        self.invoke_touch(app, &c.handler, ev, self.path_local_only(&c.path), one)
    }

    /// Runs one queued [`RawTouchAction`] inside the frame's action drain.
    #[doc(hidden)] pub fn run_raw_touch(&mut self, app: &mut dyn AppDriver, action: RawTouchAction, one: &mut Tx) -> bool {
        match action {
            RawTouchAction::Cancel(cancel) => {
                let RawTouchCancel { path, event, fallback } = *cancel;
                let (local_only, f) = match self.live_touch_handler(&path) {
                    Some((i, fresh)) => (self.is_node_local_only(i), fresh),
                    None => (self.path_local_only(&path), fallback),
                };
                self.invoke_touch(app, &f, event, local_only, one)
            }
            RawTouchAction::Event(ev) => {
                let RawTouchEvent { token, epoch, id, phase, x, y, time, pointer, telemetry, chain } = *ev;
                if epoch != self.pointer.touch.raw.epoch { return false; }
                let event_time = if time.is_finite() { time } else { self.input_clock() };
                // Preserve non-finite cancel timestamps for built-in replay so two-finger
                // cancellation discards an incomplete half-sample instead of looking newer.
                let replay_time = if phase == TouchPhase::Cancelled { time } else { event_time };
                if token == 0 {
                    self.replay_builtin_touch(app, id, phase, x, y, replay_time, pointer, telemetry);
                    return false;
                }
                let ev_telemetry = resolve_touch_telemetry(id, telemetry);
                match phase {
                    TouchPhase::Started => {
                        for path in chain.into_vec() {
                            let Some((i, f)) = self.live_touch_handler(&path) else { continue };
                            let (local, size) = self.node_local_and_size(i, x, y);
                            let ev = build_touch_event(id, TouchPhase::Started, local, size, local, (x, y), event_time, ev_telemetry);
                            if Tx::took(f(app.states(), ev, one), one) {
                                if self.is_node_local_only(i) { one.local_only = true; }
                                self.pointer.touch.raw.insert_route(token, ContactRoute::Claimed(Box::new(ClaimedContact {
                                    id, path: path.as_str().into(), start_local: local, last_local: local, last_size: size,
                                    last_window: (x, y), last_telemetry: ev_telemetry, handler: f,
                                })));
                                if self.kbd.armed_space.is_held() {
                                    let prev = crate::el::take_chain_flags(one);
                                    let (ran, node_local) = self.disarm_space_in_tx(app, one);
                                    if ran {
                                        if node_local { one.local_only = true; }
                                        crate::el::merge_chain_flags(one, prev);
                                    } else {
                                        crate::el::handlers::restore_chain_flags(one, prev);
                                    }
                                }
                                self.clear_observed_pointer_down();
                                self.emit_observed_pointer_node(rune_present::timing::stage::WindowPointerKind::Down, x, y, Some(i), rune_present::timing::stage::PointerHandled::Handler);
                                return true;
                            }
                        }
                        self.pointer.touch.raw.mark_declined(token);
                        self.replay_builtin_touch(app, id, TouchPhase::Started, x, y, event_time, pointer, telemetry);
                        false
                    }
                    TouchPhase::Moved => match self.pointer.touch.raw.route_kind(token) {
                        RouteKind::Missing => false,
                        RouteKind::Declined => {
                            self.replay_builtin_touch(app, id, TouchPhase::Moved, x, y, event_time, pointer, telemetry);
                            false
                        }
                        RouteKind::Claimed(path) => {
                            let live = self.live_touch_handler(path).map(|(i, fresh)| {
                                let computed = self.node_geometry_ready(i).then(|| self.node_local_and_size(i, x, y));
                                let local_only = self.is_node_local_only(i);
                                (i, fresh, computed, local_only)
                            });
                            if let Some((i, fresh, computed, local_only)) = live {
                                let Some(c) = self.pointer.touch.raw.claimed_mut(token) else { return false };
                                let (local, size) = computed.unwrap_or_else(|| c.projected((x, y)));
                                let ev = build_touch_event(c.id, TouchPhase::Moved, local, size, c.start_local, (x, y), event_time, ev_telemetry);
                                c.last_local = local;
                                c.last_size = size;
                                c.last_window = (x, y);
                                c.last_telemetry = ev_telemetry;
                                c.handler = fresh.clone();
                                let ran = self.invoke_touch(app, &fresh, ev, local_only, one);
                                self.emit_observed_pointer_node(rune_present::timing::stage::WindowPointerKind::Move, x, y, Some(i), rune_present::timing::stage::PointerHandled::Handler);
                                ran
                            } else {
                                self.pointer.touch.raw.remove_enqueued_token(token);
                                let Some(ContactRoute::Claimed(c)) = self.pointer.touch.raw.take_route(token) else { return false };
                                self.finish_gone_claimed(app, *c, event_time, one)
                            }
                        }
                    },
                    TouchPhase::Ended | TouchPhase::Cancelled => match self.pointer.touch.raw.take_route(token) {
                        None => false,
                        Some(ContactRoute::Declined) => {
                            self.replay_builtin_touch(app, id, phase, x, y, replay_time, pointer, telemetry);
                            false
                        }
                        Some(ContactRoute::Claimed(c)) => {
                            if let Some((i, fresh)) = self.live_touch_handler(&c.path) {
                                let (local, size) = if self.node_geometry_ready(i) {
                                    self.node_local_and_size(i, x, y)
                                } else {
                                    c.projected((x, y))
                                };
                                let end_telemetry = if phase == TouchPhase::Cancelled {
                                    telemetry.unwrap_or(c.last_telemetry)
                                } else {
                                    resolve_touch_telemetry(c.id, telemetry)
                                };
                                let ev = build_touch_event(c.id, phase, local, size, c.start_local, (x, y), event_time, end_telemetry);
                                let ran = self.invoke_touch(app, &fresh, ev, self.is_node_local_only(i), one);
                                self.emit_observed_pointer_node(rune_present::timing::stage::WindowPointerKind::Up, x, y, Some(i), rune_present::timing::stage::PointerHandled::Handler);
                                ran
                            } else {
                                self.finish_gone_claimed(app, *c, event_time, one)
                            }
                        }
                    },
                }
            }
        }
    }

    /// Whether a declined `on_touch` event queued built-in fallback actions for this frame.
    #[inline]
    #[doc(hidden)] pub fn has_raw_touch_replay(&self) -> bool { !self.pointer.touch.raw.replay.is_empty() }

    /// Runs built-in actions spawned when a declined `on_touch` event fell through to
    /// [`TouchState`], preserving panic recovery, `live_only`, `local_only`, pick reads, and
    /// `tx.cancel_pointer()` semantics within the same frame.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn flush_raw_touch_replay(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        ran: &mut bool,
        ran_shared: &mut bool,
        why: &mut u16,
        handler_ran: &mut bool,
        drag_cancelled: &mut bool,
        #[cfg(debug_assertions)] ran_other: &mut bool,
    ) {
        let mut replay = std::collections::VecDeque::from(std::mem::take(&mut self.pointer.touch.raw.replay));
        let mut cancel_seq = self.pointer.cancel_pointer_seq;
        let mut carry: Option<Box<capture::GestureOwners>> = None;
        while let Some(q) = replay.pop_front() {
            if *drag_cancelled {
                match &q.action {
                    Action::Drag(_, d, _) | Action::DragRepeat(_, d, _) if d.phase != Phase::Down => continue,
                    Action::Drag(_, d, _) if d.phase == Phase::Down => *drag_cancelled = false,
                    _ => {}
                }
            }
            let _input = crate::input::time::scope(q.at);
            #[cfg(debug_assertions)]
            let checks = self.frame.live_checks();
            let res = self.run_action(app, q.action, q.press_activation, q.mods_snapshot, tx);
            #[cfg(debug_assertions)]
            let non_live = res.ran && checks == self.frame.live_checks();
            #[cfg(not(debug_assertions))]
            let non_live = res.ran;
            #[cfg(debug_assertions)]
            { *ran_other |= non_live; }
            *handler_ran |= non_live;
            *ran_shared |= res.shared;
            if res.ran {
                *ran = true;
                *why |= if q.input { CommitWhy::INPUT } else { CommitWhy::DIRTY };
            }
            if self.commit.panic.caught_in_frame() { break; }
            self.run_pick_reads(app, tx);
            if self.commit.panic.caught_in_frame() { break; }
            *drag_cancelled |= self.flush_cancel_pointer(
                app, tx, ran, ran_shared, why, handler_ran,
                #[cfg(debug_assertions)] ran_other,
            );
            if self.commit.panic.caught_in_frame() { break; }
            if self.pointer.cancel_pointer_seq != cancel_seq {
                cancel_seq = self.pointer.cancel_pointer_seq;
                if let Some(fresh) = self.pointer.cancelled_gesture_owners.take() {
                    if let Some(c) = carry.as_deref_mut() {
                        if matches!(fresh.magnify, capture::GestureOwner::Owned(_)) { c.magnify = fresh.magnify; }
                        if matches!(fresh.rotate, capture::GestureOwner::Owned(_)) { c.rotate = fresh.rotate; }
                        if matches!(fresh.touch_wheel, capture::GestureOwner::Owned(_)) { c.touch_wheel = fresh.touch_wheel; }
                    } else {
                        carry = Some(fresh);
                    }
                }
                replay.retain_mut(|q| match &mut q.action {
                    Action::Gesture(chain, g) => g.retain_after_cancel(chain, carry.as_deref_mut()),
                    _ => true,
                });
            }
        }
        if carry.is_some() {
            self.pointer.cancelled_gesture_owners = carry;
        }
    }

    /// Whether a touch gesture has crossed slop into active pan, drag, edge-swipe, selection drag,
    /// or two-finger pinch/pan (false while a finger is still pending within `TOUCH_SLOP`).
    #[cfg_attr(not(any(target_os = "android", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn touch_gesture_active(&self) -> bool {
        self.pointer.touch.state.is_active_gesture() || self.pointer.drags_open > 0
    }

    /// Whether lifting finger `id` at logical view point `release_pos` ends a scroll gesture or a
    /// drag/multi-touch gesture that actually moved beyond `TOUCH_SLOP`, so web DOM activation must
    /// not re-open a dismissed soft keyboard on a previously focused field.
    ///
    /// Unlike [`Self::touch_gesture_active`], a `touch_drags_at_once` control that enters
    /// `Mode::Drag` on touch-down returns `false` while the finger stays within `TOUCH_SLOP`, so a
    /// deliberate tap on an already-focused custom IME control keeps keyboard activation.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn touch_release_is_moved_gesture(
        &self,
        id: u64,
        release_pos: Option<(f32, f32)>,
    ) -> bool {
        if self.pointer.drags_open > 0 {
            return true;
        }
        match &self.pointer.touch.state {
            TouchState::Single(f) => match f.mode {
                Mode::Pan { .. } | Mode::Edge { .. } | Mode::SelectDrag | Mode::WindowDragging => {
                    true
                }
                Mode::Drag => {
                    if !f.extra.is_empty() || self.edit.selectable.phase.drag_active() {
                        return true;
                    }
                    let slop = super::super::touch_machine::TOUCH_SLOP;
                    let held_moved = self.pointer.press.held().is_some_and(|h| {
                        h.touch
                            && (h.moved
                                || (f.id == id && release_pos.is_some_and(|p| !h.within_slop(p))))
                    });
                    let pos_past = (f.pos.0 - f.origin.0).hypot(f.pos.1 - f.origin.1) > slop;
                    let end_past = f.id == id
                        && release_pos
                            .is_some_and(|p| (p.0 - f.origin.0).hypot(p.1 - f.origin.1) > slop);
                    held_moved || pos_past || end_past
                }
                Mode::Pending { .. }
                | Mode::MultiPending { .. }
                | Mode::Caught { .. }
                | Mode::WindowDragPending
                | Mode::Cancelled
                | Mode::Absorbed
                | Mode::Menu => false,
            },
            TouchState::TwoFinger(_) => true,
            TouchState::Idle | TouchState::PostPinch(_) | TouchState::Draining(_) => false,
        }
    }
}
