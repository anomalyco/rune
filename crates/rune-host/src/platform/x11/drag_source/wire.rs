//! Live `libxcb` XDND v5 drag-source wire driver.
//!
//! Runs the XDND event loop on a dedicated private `XcbConn` worker thread woken via
//! `poll(2)` over the X11 socket and a `StopSignal` (zero idle polling and zero blocking of
//! winit's UI thread, so animations and `DragItem::within_app` drops keep running without
//! deadlock). Outcomes are delivered back on the UI thread through `pump()`.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use rune_core::fx::{FxHashMap, FxHashSet};
use rune_x11::{
    self as x11, Event as XEvent, ReplyError,
    xproto::{ChangeWindowAttributesAux, EventMask, MotionNotifyEvent, PropMode, Property},
};

use super::icon::window::DragIconWindow;
use super::machine::{self, DragId, Effect, Event};
use super::protocol::{
    decode_finished, decode_status, encode_drop, encode_enter, encode_leave, encode_position,
    x11_offers_from_item,
};
use super::x11_ops::{
    Disconnected, DragDriver, PollWait, SessionSetup, StepControl, check_conn, classify_poll,
    cleanup_setup, find_xdnd_target, handle_xds_selection, is_conn_dead, mods_from_mask,
    resolve_lazy_offer, run_drag_loop, send_client_msg, send_selection_notify, setup_session,
};
use rune_transfer::drag_out::{DragImage, DragOutStart, DragOutcome};
use crate::platform::wayland::pipe::timeout_ms;
use crate::platform::wayland::pipe::unix::{
    DoneFlag, SignalOnDrop, StopSignal, THREAD_JOIN_BOUND, join_bounded,
};

#[doc(hidden)] pub type Done = Box<dyn FnOnce(DragOutcome)>;
#[doc(hidden)] pub type Wake = Arc<dyn Fn() + Send + Sync>;

const CANCEL_NONE: u8 = 0;
const CANCEL_WINDOW_CLOSED: u8 = 1;
const CANCEL_SHUTDOWN: u8 = 2;

fn own_windows() -> &'static Mutex<FxHashSet<u32>> {
    static OWN: OnceLock<Mutex<FxHashSet<u32>>> = OnceLock::new();
    OWN.get_or_init(|| Mutex::new(FxHashSet::default()))
}

fn is_own_window(xid: u32) -> bool {
    own_windows().lock().unwrap_or_else(|e| e.into_inner()).contains(&xid)
}

/// RAII guard registering one Rune X11 window for `DragItem::within_app` muting and automatic
/// drag cancellation if the origin window closes mid-drag.
#[doc(hidden)] pub struct WindowGuard {
    xid: u32,
}

impl WindowGuard {
    /// Registers `window`'s X11 XID, returning `None` off X11 (e.g. Wayland).
    #[doc(hidden)] pub fn register(window: &winit::window::Window) -> Option<Self> {
        let (xid, _) = crate::platform::x11::window_ids(window)?;
        own_windows().lock().unwrap_or_else(|e| e.into_inner()).insert(xid);
        Some(Self { xid })
    }
}

impl Drop for WindowGuard {
    fn drop(&mut self) {
        own_windows().lock().unwrap_or_else(|e| e.into_inner()).remove(&self.xid);
        cancel_for_window(self.xid);
    }
}

struct ActiveWorker {
    drag_id: DragId,
    origin_window: u32,
    stop: Arc<StopSignal>,
    cancel_reason: Arc<AtomicU8>,
    done_flag: DoneFlag,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ActiveWorker {
    fn stop_and_join(&mut self, reason: u8) {
        self.cancel_reason.store(reason, Ordering::Release);
        self.stop.signal();
        if let Some(thread) = self.thread.take() {
            let _ = join_bounded(thread, &self.done_flag, THREAD_JOIN_BOUND);
        }
    }
}

struct UiDragState {
    next_id: DragId,
    active: Option<ActiveWorker>,
    pending_done: FxHashMap<DragId, Done>,
    completed: Arc<Mutex<Vec<(DragId, DragOutcome)>>>,
}

impl Default for UiDragState {
    fn default() -> Self {
        Self {
            next_id: 1,
            active: None,
            pending_done: FxHashMap::default(),
            completed: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

thread_local! {
    static UI_STATE: RefCell<UiDragState> = RefCell::new(UiDragState::default());
}

fn report_done(done: Done, outcome: DragOutcome) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| done(outcome))).is_err() {
        eprintln!("rune: drag end callback panicked");
    }
}

/// Drains any completed X11 drag-out outcomes on the UI thread and runs their `on_drag_end` hooks.
#[doc(hidden)] pub fn pump() {
    let mut ready: Vec<(Done, DragOutcome)> = Vec::new();
    UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        let outcomes: Vec<(DragId, DragOutcome)> = {
            let mut q = st.completed.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *q)
        };
        for (id, outcome) in outcomes {
            if st.active.as_ref().is_some_and(|w| w.drag_id == id)
                && let Some(mut worker) = st.active.take()
                && let Some(thread) = worker.thread.take()
            {
                let _ = join_bounded(thread, &worker.done_flag, THREAD_JOIN_BOUND);
            }
            if let Some(done) = st.pending_done.remove(&id) {
                ready.push((done, outcome));
            }
        }
    });
    for (done, outcome) in ready {
        report_done(done, outcome);
    }
}

fn cancel_for_window(xid: u32) {
    let mut cancelled: Option<Done> = None;
    UI_STATE.try_with(|cell| {
        let mut st = cell.borrow_mut();
        if st.active.as_ref().is_some_and(|w| w.origin_window == xid)
            && let Some(mut worker) = st.active.take()
        {
            let id = worker.drag_id;
            worker.stop_and_join(CANCEL_WINDOW_CLOSED);
            st.completed.lock().unwrap_or_else(|e| e.into_inner()).retain(|(cid, _)| *cid != id);
            cancelled = st.pending_done.remove(&id);
        }
    }).ok();
    if let Some(done) = cancelled {
        report_done(done, DragOutcome::Cancelled);
    }
}

/// Cancels any live X11 drag-out worker and joins it with a short bound before event-loop exit.
#[doc(hidden)] pub fn shutdown() {
    let mut cancelled: Vec<Done> = Vec::new();
    UI_STATE.try_with(|cell| {
        let mut st = cell.borrow_mut();
        if let Some(mut worker) = st.active.take() {
            worker.stop_and_join(CANCEL_SHUTDOWN);
        }
        st.completed.lock().unwrap_or_else(|e| e.into_inner()).clear();
        cancelled.extend(st.pending_done.drain().map(|(_, d)| d));
    }).ok();
    for done in cancelled {
        report_done(done, DragOutcome::Cancelled);
    }
}

/// Starts a native X11 XDND v5 drag-out session for `window`.
///
/// Acquires `XdndSelection`, releases winit's implicit button-press pointer grab, and grabs the
/// pointer synchronously on the UI thread to eliminate release races, then hands the session to
/// a private `XcbConn` worker thread so Rune's UI loop keeps drawing smoothly.
#[doc(hidden)] pub fn begin_drag(
    window: &winit::window::Window,
    start: DragOutStart,
    picture: Option<DragImage>,
    wake: Wake,
    done: Done,
) {
    // Tear down any prior drag cleanly before starting a new one.
    let mut replaced: Vec<Done> = Vec::new();
    UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if let Some(mut old) = st.active.take() {
            old.stop_and_join(CANCEL_SHUTDOWN);
            st.completed.lock().unwrap_or_else(|e| e.into_inner()).retain(|(cid, _)| *cid != old.drag_id);
            if let Some(old_done) = st.pending_done.remove(&old.drag_id) {
                replaced.push(old_done);
            }
        }
    });
    for old_done in replaced {
        report_done(old_done, DragOutcome::Cancelled);
    }

    let Some((origin_window, screen_hint)) = crate::platform::x11::window_ids(window) else {
        report_done(done, DragOutcome::Cancelled);
        return;
    };
    let offers_raw = x11_offers_from_item(&start.item);
    if offers_raw.is_empty() {
        report_done(done, DragOutcome::Cancelled);
        return;
    }
    let scale = window.scale_factor() as f32;
    let prepared_icon = picture.as_ref().and_then(|img| {
        super::icon::prepare_x11_icon(img, start.bounds, start.press, scale)
    });
    let offered_ops = start.item.operations();
    let within_app = start.item.drops_within_app();

    let single_promise = (start.item.promises().len() == 1
        && start.item.paths().is_empty()
        && start.item.data_for(super::protocol::TARGET_XDS).is_none())
    .then(|| start.item.promises()[0].clone());
    let Some(setup) = setup_session(
        window,
        origin_window,
        screen_hint,
        offered_ops,
        &offers_raw,
        single_promise,
        prepared_icon.as_ref(),
    ) else {
        report_done(done, DragOutcome::Cancelled);
        return;
    };

    let Some(stop) = StopSignal::new().map(Arc::new) else {
        cleanup_setup(setup);
        report_done(done, DragOutcome::Cancelled);
        return;
    };

    let (drag_id, completed) = UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        let id = st.next_id;
        st.next_id = st.next_id.wrapping_add(1).max(1);
        st.pending_done.insert(id, done);
        (id, st.completed.clone())
    });

    let cancel_reason = Arc::new(AtomicU8::new(CANCEL_NONE));
    let (done_tx, done_rx) = DoneFlag::new();
    let worker_stop = stop.clone();
    let worker_cancel = cancel_reason.clone();

    let spawned = std::thread::Builder::new().name("rune-x11-drag".into()).spawn(move || {
        let _signal = SignalOnDrop(done_tx);
        run_worker(
            drag_id,
            origin_window,
            offered_ops,
            within_app,
            setup,
            worker_stop,
            worker_cancel,
            completed,
            wake,
        );
    });

    match spawned {
        Ok(thread) => {
            UI_STATE.with(|cell| {
                cell.borrow_mut().active = Some(ActiveWorker {
                    drag_id,
                    origin_window,
                    stop,
                    cancel_reason,
                    done_flag: done_rx,
                    thread: Some(thread),
                });
            });
        }
        Err(_) => {
            let lost_done = UI_STATE.with(|cell| cell.borrow_mut().pending_done.remove(&drag_id));
            if let Some(d) = lost_done {
                report_done(d, DragOutcome::Cancelled);
            }
        }
    }
}

struct Worker {
    state: machine::State,
    setup: SessionSetup,
    deadline: Option<Instant>,
    outcome: Option<DragOutcome>,
    needs_flush: bool,
    display_lost: bool,
    conn_fd: RawFd,
    stop_fd: RawFd,
    origin_window: u32,
    cancel_reason: Arc<AtomicU8>,
}

impl Worker {
    fn apply_effects(&mut self, fx: Vec<Effect>) -> StepControl {
        let alive = execute_effects(
            &mut self.setup,
            fx,
            &mut self.deadline,
            &mut self.outcome,
            &mut self.needs_flush,
        );
        if matches!(
            &self.state,
            machine::State::Dragging(s) if s.hover.as_ref().is_none_or(|h| !h.waiting_status)
        ) {
            self.deadline = None;
        }
        if !alive {
            self.display_lost = true;
            StepControl::Disconnected
        } else if self.is_finished() {
            StepControl::Done
        } else {
            StepControl::Continue
        }
    }

    fn dispatch_motion_raw(
        &mut self,
        root_x: i16,
        root_y: i16,
        timestamp: u32,
        mods: crate::Mods,
    ) -> StepControl {
        if !self.is_dragging() {
            return StepControl::Continue;
        }
        let icon_xid = self.setup.icon_window.as_ref().map_or(0, DragIconWindow::xid);
        let Ok(target) = find_xdnd_target(
            &self.setup.conn,
            self.setup.root,
            root_x,
            root_y,
            self.setup.source_window,
            icon_xid,
            &self.setup.atoms,
        ) else {
            return StepControl::Disconnected;
        };
        let is_own = target.is_some_and(|t| is_own_window(t.window));
        let fx = machine::step(
            &mut self.state,
            &self.setup.atoms,
            Event::PointerMotion {
                root_x,
                root_y,
                timestamp,
                mods,
                target,
                is_own_window: is_own,
            },
        );
        self.apply_effects(fx)
    }
}

impl DragDriver for Worker {
    fn is_finished(&self) -> bool {
        self.outcome.is_some() || self.state.is_idle()
    }

    fn is_dragging(&self) -> bool {
        matches!(self.state, machine::State::Dragging(_))
    }

    fn poll_event(&mut self) -> Result<Option<XEvent>, Disconnected> {
        self.setup.conn.poll_for_event().map_err(|_| Disconnected)
    }

    fn is_immediate_cancel(&self, ev: &XEvent) -> bool {
        match ev {
            XEvent::KeyPress(k) => self.is_dragging() && self.setup.escape_keycode == Some(k.detail),
            XEvent::SelectionClear(sc) => sc.selection == self.setup.atoms.selection,
            _ => false,
        }
    }

    fn on_motion(&mut self, m: MotionNotifyEvent) -> StepControl {
        self.dispatch_motion_raw(m.root_x, m.root_y, m.time, mods_from_mask(m.state))
    }

    fn on_event(&mut self, ev: XEvent) -> StepControl {
        match handle_xevent(&mut self.state, &self.setup, ev) {
            Ok(fx) => self.apply_effects(fx),
            Err(Disconnected) => StepControl::Disconnected,
        }
    }

    fn check_cancel_and_timeout(&mut self) -> StepControl {
        if let Some(ev) = pending_cancel(&self.cancel_reason, self.origin_window) {
            let fx = machine::step(&mut self.state, &self.setup.atoms, ev);
            return self.apply_effects(fx);
        }
        if let Some(due) = self.deadline
            && crate::time::now() >= due
        {
            self.deadline = None;
            let fx = machine::step(&mut self.state, &self.setup.atoms, Event::Timeout);
            return self.apply_effects(fx);
        }
        StepControl::Continue
    }

    fn flush_if_needed(&mut self) -> bool {
        if !self.needs_flush {
            return true;
        }
        self.needs_flush = false;
        check_conn(self.setup.conn.flush())
    }

    fn wait(&mut self) -> PollWait {
        let wait_ms = match self.deadline {
            Some(due) => timeout_ms(due.saturating_duration_since(crate::time::now())),
            None => -1,
        };
        let mut pfds = [
            libc::pollfd { fd: self.conn_fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: self.stop_fd, events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: `conn_fd` and `stop_fd` stay open for the lifetime of this worker loop.
        let ret = unsafe { libc::poll(pfds.as_mut_ptr(), 2, wait_ms) };
        let interrupted =
            ret < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted;
        classify_poll(ret, interrupted, pfds[0].revents, pfds[1].revents)
    }

    fn on_stop(&mut self) {
        let ev = pending_cancel(&self.cancel_reason, self.origin_window).unwrap_or(Event::Shutdown);
        let fx = machine::step(&mut self.state, &self.setup.atoms, ev);
        if matches!(self.apply_effects(fx), StepControl::Disconnected) {
            self.on_display_lost();
        }
    }

    fn on_display_lost(&mut self) {
        self.display_lost = true;
        self.needs_flush = false;
        if self.outcome.is_none() && !self.state.is_idle() {
            let fx = machine::step(&mut self.state, &self.setup.atoms, Event::DisplayLost);
            for effect in fx {
                if let Effect::Complete { outcome, .. } = effect {
                    self.deadline = None;
                    self.outcome = Some(outcome);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_worker(
    drag_id: DragId,
    origin_window: u32,
    offered_ops: rune_transfer::drag_out::DragOperations,
    within_app: bool,
    setup: SessionSetup,
    stop: Arc<StopSignal>,
    cancel_reason: Arc<AtomicU8>,
    completed: Arc<Mutex<Vec<(DragId, DragOutcome)>>>,
    wake: Wake,
) {
    let conn_fd = setup.conn.as_raw_fd();
    let stop_fd = stop.poll_fd();
    let mut worker = Worker {
        state: machine::State::Idle,
        setup,
        deadline: None,
        outcome: None,
        needs_flush: false,
        display_lost: false,
        conn_fd,
        stop_fd,
        origin_window,
        cancel_reason,
    };

    let start_effects = machine::step(
        &mut worker.state,
        &worker.setup.atoms,
        Event::Start {
            drag_id,
            origin_window,
            source_window: worker.setup.source_window,
            timestamp: worker.setup.timestamp,
            offered_ops,
            within_app,
            offers: worker.setup.offers.clone(),
            max_direct_bytes: worker.setup.max_direct_bytes,
        },
    );
    if matches!(worker.apply_effects(start_effects), StepControl::Disconnected) {
        worker.on_display_lost();
    }

    // Deliver initial pointer position so an immediate drop or hover enters the target at once.
    if !worker.is_finished() && !worker.display_lost {
        let (rx, ry, mods) = worker.setup.initial_pointer;
        let ts = worker.setup.timestamp;
        if matches!(worker.dispatch_motion_raw(rx, ry, ts, mods), StepControl::Disconnected) {
            worker.on_display_lost();
        }
    }

    if !worker.is_finished() && !worker.display_lost {
        if worker.conn_fd < 0 {
            worker.on_display_lost();
        } else {
            run_drag_loop(&mut worker);
        }
    }

    drop(stop);
    if worker.display_lost {
        drop(worker.setup);
    } else {
        cleanup_setup(worker.setup);
    }
    let final_outcome = worker.outcome.unwrap_or(DragOutcome::Cancelled);
    completed.lock().unwrap_or_else(|e| e.into_inner()).push((drag_id, final_outcome));
    wake();
}

fn pending_cancel(reason: &AtomicU8, origin_window: u32) -> Option<Event> {
    match reason.load(Ordering::Acquire) {
        CANCEL_WINDOW_CLOSED => Some(Event::OriginWindowClosed { window: origin_window }),
        CANCEL_SHUTDOWN => Some(Event::Shutdown),
        _ => None,
    }
}

fn query_modifiers(
    state: &mut machine::State,
    setup: &SessionSetup,
    timestamp: u32,
) -> Result<Vec<Effect>, Disconnected> {
    let c = match setup.conn.query_pointer(setup.root) {
        Ok(c) => c,
        Err(err) => return if is_conn_dead(&err) { Err(Disconnected) } else { Ok(Vec::new()) },
    };
    let p = match c.reply() {
        Ok(p) => p,
        Err(ReplyError::ConnectionError(err)) if is_conn_dead(&err) => return Err(Disconnected),
        Err(_) => return Ok(Vec::new()),
    };
    Ok(machine::step(
        state,
        &setup.atoms,
        Event::ModifiersChanged {
            root_x: p.root_x,
            root_y: p.root_y,
            timestamp,
            mods: mods_from_mask(p.mask),
        },
    ))
}

fn handle_xevent(
    state: &mut machine::State,
    setup: &SessionSetup,
    ev: XEvent,
) -> Result<Vec<Effect>, Disconnected> {
    match ev {
        XEvent::ButtonRelease(b) if b.detail == 1 => {
            // `drain_pending_events` already forwarded `(b.root_x, b.root_y, b.time, b.state)`.
            Ok(machine::step(state, &setup.atoms, Event::ButtonReleased { timestamp: b.time }))
        }
        XEvent::KeyPress(k) if setup.escape_keycode == Some(k.detail) => {
            Ok(machine::step(state, &setup.atoms, Event::EscapePressed))
        }
        XEvent::KeyPress(k) | XEvent::KeyRelease(k) => query_modifiers(state, setup, k.time),
        XEvent::ClientMessage(cm) if cm.format == 32 => {
            let data = cm.data.as_data32();
            if cm.type_ == setup.atoms.status {
                let msg = decode_status(data, &setup.atoms);
                Ok(machine::step(
                    state,
                    &setup.atoms,
                    Event::XdndStatus {
                        target: msg.target,
                        accepted: msg.accepted,
                        want_position: msg.want_position,
                        suppress_rect: msg.suppress_rect,
                        action: msg.action,
                    },
                ))
            } else if cm.type_ == setup.atoms.finished {
                let ver = state.dropped_target_version().unwrap_or(super::protocol::XDND_VERSION);
                let msg = decode_finished(data, ver, &setup.atoms);
                Ok(machine::step(
                    state,
                    &setup.atoms,
                    Event::XdndFinished {
                        target: msg.target,
                        accepted: msg.accepted,
                        action: msg.action,
                    },
                ))
            } else {
                Ok(Vec::new())
            }
        }
        XEvent::SelectionRequest(sr) => {
            if handle_xds_selection(setup, &sr) {
                return Ok(if state.dropped_target_version().is_some() {
                    vec![Effect::ScheduleTimeout(machine::DROP_FINISH_TIMEOUT)]
                } else {
                    Vec::new()
                });
            }
            let mut ran_lazy = false;
            if sr.selection == setup.atoms.selection
                && let Some(resolved) = resolve_lazy_offer(setup, sr.target)
            {
                ran_lazy = true;
                match resolved {
                    Some(bytes) => state.replace_offer_bytes(sr.target, bytes),
                    None => {
                        let mut out = vec![
                            Effect::RefuseSelection {
                                requestor: sr.requestor,
                                selection: sr.selection,
                                target_atom: sr.target,
                                time: sr.time,
                            },
                            Effect::Flush,
                        ];
                        if state.dropped_target_version().is_some() {
                            out.push(Effect::ScheduleTimeout(machine::DROP_FINISH_TIMEOUT));
                        }
                        return Ok(out);
                    }
                }
            }
            let mut out = machine::step(
                state,
                &setup.atoms,
                Event::SelectionRequest {
                    requestor: sr.requestor,
                    selection: sr.selection,
                    target_atom: sr.target,
                    property: sr.property,
                    time: sr.time,
                },
            );
            if ran_lazy && state.dropped_target_version().is_some() {
                out.push(Effect::ScheduleTimeout(machine::DROP_FINISH_TIMEOUT));
            }
            Ok(out)
        }
        XEvent::SelectionClear(sc) if sc.selection == setup.atoms.selection => {
            Ok(machine::step(state, &setup.atoms, Event::SelectionClear))
        }
        XEvent::PropertyNotify(pn) if pn.state == Property::DELETE => Ok(machine::step(
            state,
            &setup.atoms,
            Event::PropertyDeleted { window: pn.window, property: pn.atom },
        )),
        _ => Ok(Vec::new()),
    }
}

fn execute_effects(
    setup: &mut SessionSetup,
    effects: Vec<Effect>,
    deadline: &mut Option<Instant>,
    outcome: &mut Option<DragOutcome>,
    needs_flush: &mut bool,
) -> bool {
    let conn = &setup.conn;
    let atoms = &setup.atoms;
    let mut alive = true;
    for effect in effects {
        match effect {
            Effect::ScheduleTimeout(dur) => *deadline = Some(crate::time::now() + dur),
            Effect::Complete { outcome: out, .. } => {
                *deadline = None;
                *outcome = Some(out);
            }
            _ if !alive => {}
            Effect::SendEnter { target, source_window, type_atoms } => {
                let data = encode_enter(source_window, target.version, &type_atoms);
                alive &= send_client_msg(conn, target.window, target.proxy, atoms.enter, data);
            }
            Effect::SendPosition { target, source_window, root_x, root_y, timestamp, action } => {
                let data = encode_position(source_window, root_x, root_y, timestamp, action.to_atom(atoms));
                alive &= send_client_msg(conn, target.window, target.proxy, atoms.position, data);
            }
            Effect::SendLeave { target, source_window } => {
                alive &= send_client_msg(conn, target.window, target.proxy, atoms.leave, encode_leave(source_window));
            }
            Effect::SendDrop { target, source_window, timestamp } => {
                alive &= send_client_msg(conn, target.window, target.proxy, atoms.drop, encode_drop(source_window, timestamp));
            }
            Effect::MoveDragIcon { root_x, root_y } => {
                if let Some(icon) = &setup.icon_window {
                    alive &= check_conn(icon.move_to(conn, root_x, root_y));
                    if alive {
                        *needs_flush = true;
                    }
                }
            }
            Effect::UngrabAndHideIcon => {
                alive &= check_conn(conn.ungrab_pointer(x11::CURRENT_TIME));
                if alive {
                    alive &= check_conn(conn.ungrab_keyboard(x11::CURRENT_TIME));
                }
                if alive {
                    alive &= check_conn(conn.unmap_window(setup.source_window));
                }
                if let Some(icon) = setup.icon_window.take()
                    && alive
                {
                    icon.destroy(conn);
                }
            }
            Effect::ReplySelectionDirect {
                requestor, selection, target_atom, property, time, format, data_type, bytes,
            } => {
                let write_res = if format == 32 {
                    let words: Vec<u32> =
                        bytes.as_chunks::<4>().0.iter().copied().map(u32::from_ne_bytes).collect();
                    conn.change_property32(PropMode::REPLACE, requestor, property, data_type, &words)
                } else {
                    conn.change_property8(PropMode::REPLACE, requestor, property, data_type, &bytes)
                };
                let write_ok = write_res.is_ok();
                if !check_conn(write_res) {
                    alive = false;
                    continue;
                }
                let prop = if write_ok { property } else { x11::NONE };
                alive &= send_selection_notify(conn, requestor, selection, target_atom, prop, time);
            }
            Effect::StartSelectionIncr {
                requestor, selection, target_atom, property, time, total_len,
            } => {
                let attr = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
                if !check_conn(conn.change_window_attributes(requestor, &attr)) {
                    alive = false;
                    continue;
                }
                let write_res =
                    conn.change_property32(PropMode::REPLACE, requestor, property, atoms.incr, &[total_len]);
                let write_ok = write_res.is_ok();
                if !check_conn(write_res) {
                    alive = false;
                    continue;
                }
                let prop = if write_ok { property } else { x11::NONE };
                alive &= send_selection_notify(conn, requestor, selection, target_atom, prop, time);
            }
            Effect::WriteIncrChunk { requestor, property, target_atom, bytes } => {
                alive &= check_conn(conn.change_property8(PropMode::REPLACE, requestor, property, target_atom, &bytes));
            }
            Effect::RefuseSelection { requestor, selection, target_atom, time } => {
                alive &= send_selection_notify(conn, requestor, selection, target_atom, x11::NONE, time);
            }
            Effect::Flush => {
                alive &= check_conn(conn.flush());
                *needs_flush = false;
            }
        }
    }
    alive
}
