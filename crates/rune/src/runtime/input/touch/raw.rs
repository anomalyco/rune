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

/// A queued raw multi-touch action drained inside `frame()` via [`Action::Touch`].
pub(in crate::runtime) enum RawTouchAction {
    /// One host touch event in arrival order (`token == 0` passes straight through to
    /// [`TouchState`] to preserve FIFO ordering behind a pending `on_touch` decision).
    Event {
        token: u64,
        epoch: u64,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time: f64,
        pointer: cx::PrimaryPointer,
        telemetry: Option<PointerTelemetry>,
        chain: Vec<String>,
    },
    /// Synthetic cancellation emitted on `cancel_pointer`, window blur, unmount, exiting
    /// transition, inert toggle, modal occlusion, handler removal, or duplicate `Started` id.
    Cancel {
        path: String,
        event: TouchEvent,
        fallback: TouchFn,
    },
}

impl RawTouchAction {
    /// Representative element path for interaction tracing and debug `live_only` diagnostics.
    #[inline]
    pub(in crate::runtime) fn path(&self) -> Option<&str> {
        match self {
            Self::Event { chain, .. } => chain.first().map(String::as_str),
            Self::Cancel { path, .. } => Some(path.as_str()),
        }
    }
}

#[inline]
fn resolve_touch_telemetry(id: u64, telemetry: Option<PointerTelemetry>) -> PointerTelemetry {
    telemetry.unwrap_or_else(|| PointerTelemetry::touch(id, None))
}

struct EnqueuedContact {
    id: u64,
    token: u64,
    last: (f32, f32),
    last_telemetry: Option<PointerTelemetry>,
    /// `true` while `Pending` (awaiting `Started` dispatch) or `Claimed`; `false` once resolved
    /// as `Declined` and handed off to [`TouchState`].
    owns_touching: bool,
}

struct ClaimedContact {
    id: u64,
    path: String,
    start_local: [f32; 2],
    last_local: [f32; 2],
    last_size: [f32; 2],
    last_window: (f32, f32),
    last_telemetry: PointerTelemetry,
    handler: TouchFn,
}

enum ContactRoute {
    Claimed(ClaimedContact),
    Declined,
}

enum RouteKind {
    Missing,
    Declined,
    Claimed(String),
}

/// Unbounded per-finger raw multi-touch routing state owned by [`Touch`].
#[derive(Default)]
pub(in crate::runtime) struct RawTouches {
    enqueued: Vec<EnqueuedContact>,
    routes: Vec<(u64, ContactRoute)>,
    pub(in crate::runtime) replay: Vec<Queued>,
    seq: u64,
    epoch: u64,
    maybe_queued: bool,
}

impl RawTouches {
    /// Whether any physically-down finger is currently pending an `on_touch` decision or claimed
    /// by an `on_touch` handler.
    #[inline]
    pub(in crate::runtime) fn has_down_contact(&self) -> bool {
        self.enqueued.iter().any(|c| c.owns_touching)
    }

    /// Last mapped window position for an active raw contact `id` (used when an off-plane mapped
    /// release cancels that finger).
    #[inline]
    pub(in crate::runtime) fn last_window_pos(&self, id: u64) -> Option<(f32, f32)> {
        self.enqueued.iter().find(|c| c.id == id).map(|c| c.last)
    }

    /// Clears all tracking without delivering callbacks (stage reset).
    pub(in crate::runtime) fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.enqueued.clear();
        self.routes.clear();
        self.replay.clear();
        self.maybe_queued = false;
    }

    fn next_token(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        if self.seq == 0 {
            self.seq = 1;
        }
        self.seq
    }

    fn remove_enqueued_id(&mut self, id: u64) -> Option<EnqueuedContact> {
        let pos = self.enqueued.iter().position(|c| c.id == id)?;
        Some(self.enqueued.remove(pos))
    }

    fn remove_enqueued_token(&mut self, token: u64) {
        if let Some(pos) = self.enqueued.iter().position(|c| c.token == token) {
            self.enqueued.remove(pos);
        }
    }

    fn insert_route(&mut self, token: u64, route: ContactRoute) {
        if let Some((_, slot)) = self.routes.iter_mut().find(|(t, _)| *t == token) {
            *slot = route;
        } else {
            self.routes.push((token, route));
        }
    }

    fn take_route(&mut self, token: u64) -> Option<ContactRoute> {
        let pos = self.routes.iter().position(|(t, _)| *t == token)?;
        Some(self.routes.remove(pos).1)
    }

    fn route_kind(&self, token: u64) -> RouteKind {
        match self.routes.iter().find(|(t, _)| *t == token) {
            None => RouteKind::Missing,
            Some((_, ContactRoute::Declined)) => RouteKind::Declined,
            Some((_, ContactRoute::Claimed(c))) => RouteKind::Claimed(c.path.clone()),
        }
    }

    fn claimed_mut(&mut self, token: u64) -> Option<&mut ClaimedContact> {
        self.routes.iter_mut().find_map(|(t, r)| match r {
            ContactRoute::Claimed(c) if *t == token => Some(c),
            _ => None,
        })
    }

    fn mark_declined(&mut self, token: u64) {
        if let Some(entry) = self.enqueued.iter_mut().find(|c| c.token == token) {
            entry.owns_touching = false;
        }
        self.insert_route(token, ContactRoute::Declined);
    }
}

impl RuntimeCore {
    fn has_pending_raw_touch(&mut self) -> bool {
        if !self.pointer.touch.raw.maybe_queued {
            return false;
        }
        let epoch = self.pointer.touch.raw.epoch;
        let found = self.frame.queue.iter().any(|a| {
            matches!(a, Action::Touch(RawTouchAction::Event { epoch: e, .. }) if *e == epoch)
        });
        if !found {
            self.pointer.touch.raw.maybe_queued = false;
        }
        found
    }

    fn push_raw_touch_event(&mut self, action: RawTouchAction) {
        self.pointer.touch.raw.maybe_queued = true;
        self.frame.queue.push(Action::Touch(action));
    }

    /// Offers a host touch event to the raw multi-touch queue. Returns `true` when this module
    /// queued the event, or `false` to take the untouched synchronous [`TouchState`] path.
    pub(super) fn enqueue_raw_touch(
        &mut self,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time: f64,
        pointer: cx::PrimaryPointer,
    ) -> bool {
        let has_pending = self.has_pending_raw_touch();
        let epoch = self.pointer.touch.raw.epoch;
        let telemetry = self.scoped_pointer_telemetry();
        match phase {
            TouchPhase::Started => {
                // Recover cleanly if the OS dropped a prior `Ended` for the same finger id.
                if let Some(prev) = self.pointer.touch.raw.remove_enqueued_id(id) {
                    match self.pointer.touch.raw.take_route(prev.token) {
                        Some(ContactRoute::Claimed(c)) => {
                            let cancel_time = if time.is_finite() { time } else { self.input_clock() };
                            self.queue_raw_touch_cancel(c, cancel_time);
                        }
                        Some(ContactRoute::Declined) => {
                            self.pointer.touch.raw.insert_route(prev.token, ContactRoute::Declined);
                            self.push_raw_touch_event(RawTouchAction::Event {
                                token: prev.token,
                                epoch,
                                id,
                                phase: TouchPhase::Cancelled,
                                x: prev.last.0,
                                y: prev.last.1,
                                time,
                                pointer,
                                telemetry: prev.last_telemetry,
                                chain: Vec::new(),
                            });
                        }
                        None => {
                            self.push_raw_touch_event(RawTouchAction::Event {
                                token: prev.token,
                                epoch,
                                id,
                                phase: TouchPhase::Cancelled,
                                x: prev.last.0,
                                y: prev.last.1,
                                time,
                                pointer,
                                telemetry: prev.last_telemetry,
                                chain: Vec::new(),
                            });
                        }
                    }
                }
                let chain = self.gesture_chain_from(self.raw_chain_start(x, y), |g| g.touch.is_some());
                let pending_now = has_pending || self.pointer.touch.raw.maybe_queued;
                if chain.is_empty() && !pending_now {
                    return false;
                }
                let token = self.pointer.touch.raw.next_token();
                self.pointer.touch.raw.enqueued.push(EnqueuedContact {
                    id,
                    token,
                    last: (x, y),
                    last_telemetry: telemetry,
                    owns_touching: true,
                });
                self.push_raw_touch_event(RawTouchAction::Event {
                    token,
                    epoch,
                    id,
                    phase: TouchPhase::Started,
                    x,
                    y,
                    time,
                    pointer,
                    telemetry,
                    chain,
                });
                true
            }
            TouchPhase::Moved => {
                if let Some(entry) = self.pointer.touch.raw.enqueued.iter_mut().find(|c| c.id == id) {
                    entry.last = (x, y);
                    entry.last_telemetry = telemetry;
                    let token = entry.token;
                    let owns_touching = entry.owns_touching;
                    if !owns_touching && !has_pending {
                        return false;
                    }
                    self.push_raw_touch_event(RawTouchAction::Event {
                        token,
                        epoch,
                        id,
                        phase: TouchPhase::Moved,
                        x,
                        y,
                        time,
                        pointer,
                        telemetry,
                        chain: Vec::new(),
                    });
                    return true;
                }
                if has_pending {
                    self.push_raw_touch_event(RawTouchAction::Event {
                        token: 0,
                        epoch,
                        id,
                        phase: TouchPhase::Moved,
                        x,
                        y,
                        time,
                        pointer,
                        telemetry,
                        chain: Vec::new(),
                    });
                    return true;
                }
                false
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if let Some(entry) = self.pointer.touch.raw.remove_enqueued_id(id) {
                    if !entry.owns_touching && !has_pending {
                        self.pointer.touch.raw.take_route(entry.token);
                        return false;
                    }
                    self.push_raw_touch_event(RawTouchAction::Event {
                        token: entry.token,
                        epoch,
                        id,
                        phase,
                        x,
                        y,
                        time,
                        pointer,
                        telemetry,
                        chain: Vec::new(),
                    });
                    return true;
                }
                if has_pending {
                    self.push_raw_touch_event(RawTouchAction::Event {
                        token: 0,
                        epoch,
                        id,
                        phase,
                        x,
                        y,
                        time,
                        pointer,
                        telemetry,
                        chain: Vec::new(),
                    });
                    return true;
                }
                false
            }
        }
    }

    fn live_touch_handler(&self, path: &str) -> Option<(usize, TouchFn)> {
        let i = self.live_index(path)?;
        if !self.allowed(i) {
            return None;
        }
        let f = self.tree.nodes[i].handlers.gestures.as_deref()?.touch.clone()?;
        Some((i, f))
    }

    fn node_local_and_size(&self, i: usize, x: f32, y: f32) -> ([f32; 2], [f32; 2]) {
        let r = self.tree.nodes[i].target;
        (self.to_local(i, x, y), [r[2] - r[0], r[3] - r[1]])
    }

    fn node_geometry_ready(&self, i: usize) -> bool {
        self.tree.built || self.tree.built_ids.get(i) == Some(&self.tree.nodes[i].id)
    }

    fn queue_raw_touch_cancel(&mut self, c: ClaimedContact, time: f64) {
        let (local, size, fallback) = match self.live_touch_handler(&c.path) {
            Some((i, fresh)) if self.node_geometry_ready(i) => {
                let (local, size) = self.node_local_and_size(i, c.last_window.0, c.last_window.1);
                (local, size, fresh)
            }
            Some((_, fresh)) => (c.last_local, c.last_size, fresh),
            None => (c.last_local, c.last_size, c.handler),
        };
        let event = TouchEvent {
            id: c.id,
            phase: TouchPhase::Cancelled,
            x: local[0],
            y: local[1],
            w: size[0],
            h: size[1],
            start_x: c.start_local[0],
            start_y: c.start_local[1],
            window_x: c.last_window.0,
            window_y: c.last_window.1,
            time,
            telemetry: c.last_telemetry,
        };
        self.frame.queue.push(Action::Touch(RawTouchAction::Cancel {
            path: c.path,
            event,
            fallback,
        }));
    }

    /// Cancels all active claimed raw touch contacts (delivering `TouchPhase::Cancelled` once per
    /// finger in claim order) and invalidates any un-dispatched queued raw touch events.
    pub(in crate::runtime) fn cancel_raw_touches(&mut self) {
        self.pointer.touch.raw.epoch = self.pointer.touch.raw.epoch.wrapping_add(1);
        self.pointer.touch.raw.enqueued.clear();
        self.pointer.touch.raw.replay.clear();
        self.pointer.touch.raw.maybe_queued = false;
        let routes = std::mem::take(&mut self.pointer.touch.raw.routes);
        if routes.is_empty() {
            return;
        }
        let time = self.pointer.touch.event_time.unwrap_or_else(|| self.input_clock());
        for (_, route) in routes {
            if let ContactRoute::Claimed(c) = route {
                self.queue_raw_touch_cancel(c, time);
            }
        }
    }

    /// After a commit: refreshes live `on_touch` fallback handlers, and cancels any claimed
    /// contact whose element unmounted, began exiting, turned inert, became occluded by a modal,
    /// or dropped its `on_touch` handler.
    pub(in crate::runtime) fn sync_held_raw_touches(&mut self) {
        if self.pointer.touch.raw.routes.is_empty() {
            return;
        }
        let routes = std::mem::take(&mut self.pointer.touch.raw.routes);
        let mut kept = Vec::with_capacity(routes.len());
        let mut cancelled = Vec::new();
        for (token, route) in routes {
            match route {
                ContactRoute::Declined => kept.push((token, ContactRoute::Declined)),
                ContactRoute::Claimed(mut c) => {
                    if let Some((_, fresh)) = self.live_touch_handler(&c.path) {
                        c.handler = fresh;
                        kept.push((token, ContactRoute::Claimed(c)));
                    } else {
                        self.pointer.touch.raw.remove_enqueued_token(token);
                        cancelled.push(c);
                    }
                }
            }
        }
        self.pointer.touch.raw.routes = kept;
        if !cancelled.is_empty() {
            let time = self.pointer.touch.event_time.unwrap_or_else(|| self.input_clock());
            for c in cancelled {
                self.queue_raw_touch_cancel(c, time);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn replay_builtin_touch(
        &mut self,
        app: &mut dyn AppDriver,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time: f64,
        pointer: cx::PrimaryPointer,
        telemetry: Option<PointerTelemetry>,
    ) {
        if phase != TouchPhase::Cancelled {
            self.sync_primary_pointer(pointer);
        }
        let start = self.frame.queue.len();
        let mut dispatch = |rt: &mut Self| match phase {
            TouchPhase::Started => rt.touch_down(app, id, x, y, time),
            TouchPhase::Moved => rt.touch_move(app, id, x, y, time),
            TouchPhase::Ended | TouchPhase::Cancelled => {
                rt.touch_up(app, id, x, y, time, phase == TouchPhase::Cancelled);
            }
        };
        if let Some(telemetry) = telemetry {
            self.with_pointer_telemetry(telemetry, dispatch);
        } else {
            dispatch(self);
        }
        let spawned = self.frame.queue.split_off(start);
        if !spawned.is_empty() {
            self.pointer.touch.raw.replay.extend(spawned);
        }
    }

    /// Runs one queued [`RawTouchAction`] inside the frame's action drain.
    pub(in crate::runtime) fn run_raw_touch(
        &mut self,
        app: &mut dyn AppDriver,
        action: RawTouchAction,
        one: &mut Tx,
    ) -> bool {
        match action {
            RawTouchAction::Cancel { path, event, fallback } => {
                let f = if let Some((i, fresh)) = self.live_touch_handler(&path) {
                    if self.is_node_local_only(i) {
                        one.local_only = true;
                    }
                    fresh
                } else {
                    if self.path_local_only(&path) {
                        one.local_only = true;
                    }
                    fallback
                };
                let _ = f(app.states(), event, one);
                true
            }
            RawTouchAction::Event { token, epoch, id, phase, x, y, time, pointer, telemetry, chain } => {
                if epoch != self.pointer.touch.raw.epoch {
                    return false;
                }
                let event_time = if time.is_finite() { time } else { self.input_clock() };
                if token == 0 {
                    self.replay_builtin_touch(app, id, phase, x, y, event_time, pointer, telemetry);
                    return false;
                }
                let ev_telemetry = resolve_touch_telemetry(id, telemetry);
                match phase {
                    TouchPhase::Started => {
                        for path in chain {
                            let Some((i, f)) = self.live_touch_handler(&path) else {
                                continue;
                            };
                            let (local, size) = self.node_local_and_size(i, x, y);
                            let ev = TouchEvent {
                                id,
                                phase: TouchPhase::Started,
                                x: local[0],
                                y: local[1],
                                w: size[0],
                                h: size[1],
                                start_x: local[0],
                                start_y: local[1],
                                window_x: x,
                                window_y: y,
                                time: event_time,
                                telemetry: ev_telemetry,
                            };
                            if Tx::took(f(app.states(), ev, one), one) {
                                if self.is_node_local_only(i) {
                                    one.local_only = true;
                                }
                                self.pointer.touch.raw.insert_route(
                                    token,
                                    ContactRoute::Claimed(ClaimedContact {
                                        id,
                                        path,
                                        start_local: local,
                                        last_local: local,
                                        last_size: size,
                                        last_window: (x, y),
                                        last_telemetry: ev_telemetry,
                                        handler: f,
                                    }),
                                );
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
                            if let Some((i, fresh)) = self.live_touch_handler(&path) {
                                let ready = self.node_geometry_ready(i);
                                let computed = ready.then(|| self.node_local_and_size(i, x, y));
                                let local_only = self.is_node_local_only(i);
                                let Some(c) = self.pointer.touch.raw.claimed_mut(token) else {
                                    return false;
                                };
                                let (local, size) = computed.unwrap_or_else(|| {
                                    (
                                        [c.last_local[0] + (x - c.last_window.0), c.last_local[1] + (y - c.last_window.1)],
                                        c.last_size,
                                    )
                                });
                                let ev = TouchEvent {
                                    id: c.id,
                                    phase: TouchPhase::Moved,
                                    x: local[0],
                                    y: local[1],
                                    w: size[0],
                                    h: size[1],
                                    start_x: c.start_local[0],
                                    start_y: c.start_local[1],
                                    window_x: x,
                                    window_y: y,
                                    time: event_time,
                                    telemetry: ev_telemetry,
                                };
                                c.last_local = local;
                                c.last_size = size;
                                c.last_window = (x, y);
                                c.last_telemetry = ev_telemetry;
                                c.handler = fresh.clone();
                                if local_only {
                                    one.local_only = true;
                                }
                                let _ = fresh(app.states(), ev, one);
                                true
                            } else {
                                self.pointer.touch.raw.remove_enqueued_token(token);
                                let Some(ContactRoute::Claimed(c)) = self.pointer.touch.raw.take_route(token) else {
                                    return false;
                                };
                                let ev = TouchEvent {
                                    id: c.id,
                                    phase: TouchPhase::Cancelled,
                                    x: c.last_local[0],
                                    y: c.last_local[1],
                                    w: c.last_size[0],
                                    h: c.last_size[1],
                                    start_x: c.start_local[0],
                                    start_y: c.start_local[1],
                                    window_x: c.last_window.0,
                                    window_y: c.last_window.1,
                                    time: event_time,
                                    telemetry: c.last_telemetry,
                                };
                                if self.path_local_only(&c.path) {
                                    one.local_only = true;
                                }
                                let _ = (c.handler)(app.states(), ev, one);
                                true
                            }
                        }
                    },
                    TouchPhase::Ended | TouchPhase::Cancelled => {
                        match self.pointer.touch.raw.take_route(token) {
                            None => false,
                            Some(ContactRoute::Declined) => {
                                self.replay_builtin_touch(app, id, phase, x, y, event_time, pointer, telemetry);
                                false
                            }
                            Some(ContactRoute::Claimed(c)) => {
                                if let Some((i, fresh)) = self.live_touch_handler(&c.path) {
                                    let (local, size) = if self.node_geometry_ready(i) {
                                        self.node_local_and_size(i, x, y)
                                    } else {
                                        (
                                            [c.last_local[0] + (x - c.last_window.0), c.last_local[1] + (y - c.last_window.1)],
                                            c.last_size,
                                        )
                                    };
                                    let end_telemetry = if phase == TouchPhase::Cancelled {
                                        telemetry.unwrap_or(c.last_telemetry)
                                    } else {
                                        resolve_touch_telemetry(c.id, telemetry)
                                    };
                                    let ev = TouchEvent {
                                        id: c.id,
                                        phase,
                                        x: local[0],
                                        y: local[1],
                                        w: size[0],
                                        h: size[1],
                                        start_x: c.start_local[0],
                                        start_y: c.start_local[1],
                                        window_x: x,
                                        window_y: y,
                                        time: event_time,
                                        telemetry: end_telemetry,
                                    };
                                    if self.is_node_local_only(i) {
                                        one.local_only = true;
                                    }
                                    let _ = fresh(app.states(), ev, one);
                                    true
                                } else {
                                    let ev = TouchEvent {
                                        id: c.id,
                                        phase: TouchPhase::Cancelled,
                                        x: c.last_local[0],
                                        y: c.last_local[1],
                                        w: c.last_size[0],
                                        h: c.last_size[1],
                                        start_x: c.start_local[0],
                                        start_y: c.start_local[1],
                                        window_x: c.last_window.0,
                                        window_y: c.last_window.1,
                                        time: event_time,
                                        telemetry: c.last_telemetry,
                                    };
                                    if self.path_local_only(&c.path) {
                                        one.local_only = true;
                                    }
                                    let _ = (c.handler)(app.states(), ev, one);
                                    true
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Whether a declined `on_touch` event queued built-in fallback actions for this frame.
    #[inline]
    pub(in crate::runtime) fn has_raw_touch_replay(&self) -> bool {
        !self.pointer.touch.raw.replay.is_empty()
    }

    /// Runs built-in actions spawned when a declined `on_touch` event fell through to
    /// [`TouchState`], preserving panic recovery, `live_only`, `local_only`, pick reads, and
    /// `tx.cancel_pointer()` semantics within the same frame.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn flush_raw_touch_replay(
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
        let replay = std::mem::take(&mut self.pointer.touch.raw.replay);
        for q in replay {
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
            let res = self.run_action(app, q.action, q.press_activation, tx);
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
            if self.commit.panic.caught_in_frame() {
                break;
            }
            self.run_pick_reads(app, tx);
            if self.commit.panic.caught_in_frame() {
                break;
            }
            *drag_cancelled |= self.flush_cancel_pointer(
                app,
                tx,
                ran,
                ran_shared,
                why,
                handler_ran,
                #[cfg(debug_assertions)]
                ran_other,
            );
            if self.commit.panic.caught_in_frame() {
                break;
            }
        }
    }
}

#[cfg(test)]
#[path = "raw_tests.rs"]
mod tests;