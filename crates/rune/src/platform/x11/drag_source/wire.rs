//! Live `x11rb` XDND v5 drag-source wire driver.
//!
//! Runs the XDND event loop on a dedicated private `RustConnection` worker thread woken via
//! `poll(2)` over the X11 socket and a `StopSignal` (zero idle polling and zero blocking of
//! winit's UI thread, so animations and `DragItem::within_app` drops keep running without
//! deadlock). Outcomes are delivered back on the UI thread through `pump()`.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use rustc_hash::FxHashSet;
use x11rb::connection::Connection;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, EventMask, PropMode,
    Property, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent,
};
use x11rb::wrapper::ConnectionExt as _;

use super::icon::window::DragIconWindow;
use super::machine::{self, DragId, Effect, Event};
use super::protocol::{
    decode_finished, decode_status, encode_drop, encode_enter,
    encode_leave, encode_position, x11_offers_from_item,
};
use super::x11_ops::{
    SessionSetup, cleanup_setup, find_xdnd_target, handle_xds_selection, mods_from_mask,
    resolve_lazy_offer, setup_session,
};
use crate::drag_out::{DragImage, DragOutStart, DragOutcome};
use crate::platform::wayland::pipe::timeout_ms;
use crate::platform::wayland::pipe::unix::{
    DoneFlag, SignalOnDrop, StopSignal, THREAD_JOIN_BOUND, join_bounded,
};

pub(crate) type Done = Box<dyn FnOnce(DragOutcome)>;
pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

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
pub(crate) struct WindowGuard {
    xid: u32,
}

impl WindowGuard {
    /// Registers `window`'s X11 XID, returning `None` off X11 (e.g. Wayland).
    pub(crate) fn register(window: &winit::window::Window) -> Option<Self> {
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
    pending_done: HashMap<DragId, Done>,
    completed: Arc<Mutex<Vec<(DragId, DragOutcome)>>>,
}

impl Default for UiDragState {
    fn default() -> Self {
        Self {
            next_id: 1,
            active: None,
            pending_done: HashMap::new(),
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
pub(crate) fn pump() {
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
pub(crate) fn shutdown() {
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
/// a private `RustConnection` worker thread so Rune's UI loop keeps drawing smoothly.
pub(crate) fn begin_drag(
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

#[allow(clippy::too_many_arguments)]
fn run_worker(
    drag_id: DragId,
    origin_window: u32,
    offered_ops: crate::drag_out::DragOperations,
    within_app: bool,
    mut setup: SessionSetup,
    stop: Arc<StopSignal>,
    cancel_reason: Arc<AtomicU8>,
    completed: Arc<Mutex<Vec<(DragId, DragOutcome)>>>,
    wake: Wake,
) {
    let mut state = machine::State::Idle;
    let mut deadline: Option<Instant> = None;
    let mut outcome: Option<DragOutcome> = None;

    let start_effects = machine::step(
        &mut state,
        &setup.atoms,
        Event::Start {
            drag_id,
            origin_window,
            source_window: setup.source_window,
            timestamp: setup.timestamp,
            offered_ops,
            within_app,
            offers: setup.offers.clone(),
            max_direct_bytes: setup.max_direct_bytes,
        },
    );
    execute_effects(&mut setup, start_effects, &mut deadline, &mut outcome);

    // Deliver initial pointer position so an immediate drop or hover enters the target at once.
    if outcome.is_none() {
        let (rx, ry, mods) = setup.initial_pointer;
        let icon_xid = setup.icon_window.as_ref().map_or(0, DragIconWindow::xid);
        let target = find_xdnd_target(&setup.conn, setup.root, rx, ry, setup.source_window, icon_xid, &setup.atoms);
        let is_own = target.is_some_and(|t| is_own_window(t.window));
        let fx = machine::step(
            &mut state,
            &setup.atoms,
            Event::PointerMotion {
                root_x: rx,
                root_y: ry,
                timestamp: setup.timestamp,
                mods,
                target,
                is_own_window: is_own,
            },
        );
        execute_effects(&mut setup, fx, &mut deadline, &mut outcome);
    }

    let conn_fd = setup.conn.stream().as_raw_fd();
    let stop_fd = stop.poll_fd();

    while outcome.is_none() && !state.is_idle() {
        // Drain all buffered events on the connection before blocking in poll(2).
        loop {
            match setup.conn.poll_for_event() {
                Ok(Some(ev)) => {
                    let fx = handle_xevent(&mut state, &setup, ev);
                    execute_effects(&mut setup, fx, &mut deadline, &mut outcome);
                    if outcome.is_some() || state.is_idle() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    let fx = machine::step(&mut state, &setup.atoms, Event::DisplayLost);
                    execute_effects(&mut setup, fx, &mut deadline, &mut outcome);
                    break;
                }
            }
        }
        if outcome.is_some() || state.is_idle() {
            break;
        }

        // Check cancellation or deadline before polling.
        if let Some(ev) = pending_cancel(&cancel_reason, origin_window) {
            let fx = machine::step(&mut state, &setup.atoms, ev);
            execute_effects(&mut setup, fx, &mut deadline, &mut outcome);
            break;
        }
        if let Some(due) = deadline
            && crate::time::now() >= due
        {
            deadline = None;
            let fx = machine::step(&mut state, &setup.atoms, Event::Timeout);
            execute_effects(&mut setup, fx, &mut deadline, &mut outcome);
            continue;
        }

        let wait_ms = match deadline {
            Some(due) => timeout_ms(due.saturating_duration_since(crate::time::now())),
            None => -1,
        };
        let mut pfds = [
            libc::pollfd { fd: conn_fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: stop_fd, events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: `conn_fd` and `stop_fd` stay open for the lifetime of this worker loop.
        let ret = unsafe { libc::poll(pfds.as_mut_ptr(), 2, wait_ms) };
        if ret < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            let fx = machine::step(&mut state, &setup.atoms, Event::DisplayLost);
            execute_effects(&mut setup, fx, &mut deadline, &mut outcome);
            break;
        }
        if pfds[1].revents != 0 {
            let ev = pending_cancel(&cancel_reason, origin_window).unwrap_or(Event::Shutdown);
            let fx = machine::step(&mut state, &setup.atoms, ev);
            execute_effects(&mut setup, fx, &mut deadline, &mut outcome);
            break;
        }
        if pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            let fx = machine::step(&mut state, &setup.atoms, Event::DisplayLost);
            execute_effects(&mut setup, fx, &mut deadline, &mut outcome);
            break;
        }
        if pfds[0].revents & libc::POLLIN != 0 {
            // Pull one event from the socket into x11rb's queue (remaining events drain at loop top).
            match setup.conn.wait_for_event() {
                Ok(ev) => {
                    let fx = handle_xevent(&mut state, &setup, ev);
                    execute_effects(&mut setup, fx, &mut deadline, &mut outcome);
                }
                Err(_) => {
                    let fx = machine::step(&mut state, &setup.atoms, Event::DisplayLost);
                    execute_effects(&mut setup, fx, &mut deadline, &mut outcome);
                    break;
                }
            }
        }
    }

    cleanup_setup(setup);
    let final_outcome = outcome.unwrap_or(DragOutcome::Cancelled);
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

fn handle_xevent(state: &mut machine::State, setup: &SessionSetup, ev: XEvent) -> Vec<Effect> {
    match ev {
        XEvent::MotionNotify(m) => {
            let icon_xid = setup.icon_window.as_ref().map_or(0, DragIconWindow::xid);
            let target = find_xdnd_target(
                &setup.conn,
                setup.root,
                m.root_x,
                m.root_y,
                setup.source_window,
                icon_xid,
                &setup.atoms,
            );
            let is_own = target.is_some_and(|t| is_own_window(t.window));
            machine::step(
                state,
                &setup.atoms,
                Event::PointerMotion {
                    root_x: m.root_x,
                    root_y: m.root_y,
                    timestamp: m.time,
                    mods: mods_from_mask(m.state),
                    target,
                    is_own_window: is_own,
                },
            )
        }
        XEvent::ButtonRelease(b) if b.detail == 1 => {
            machine::step(state, &setup.atoms, Event::ButtonReleased { timestamp: b.time })
        }
        XEvent::KeyPress(k) => {
            if setup.escape_keycode == Some(k.detail) {
                machine::step(state, &setup.atoms, Event::EscapePressed)
            } else if let Ok(c) = setup.conn.query_pointer(setup.root)
                && let Ok(p) = c.reply()
            {
                machine::step(
                    state,
                    &setup.atoms,
                    Event::ModifiersChanged {
                        root_x: p.root_x,
                        root_y: p.root_y,
                        timestamp: k.time,
                        mods: mods_from_mask(p.mask),
                    },
                )
            } else {
                Vec::new()
            }
        }
        XEvent::KeyRelease(k) => {
            if let Ok(c) = setup.conn.query_pointer(setup.root)
                && let Ok(p) = c.reply()
            {
                machine::step(
                    state,
                    &setup.atoms,
                    Event::ModifiersChanged {
                        root_x: p.root_x,
                        root_y: p.root_y,
                        timestamp: k.time,
                        mods: mods_from_mask(p.mask),
                    },
                )
            } else {
                Vec::new()
            }
        }
        XEvent::ClientMessage(cm) if cm.format == 32 => {
            let data = cm.data.as_data32();
            if cm.type_ == setup.atoms.status {
                let msg = decode_status(data, &setup.atoms);
                machine::step(
                    state,
                    &setup.atoms,
                    Event::XdndStatus {
                        target: msg.target,
                        accepted: msg.accepted,
                        want_position: msg.want_position,
                        suppress_rect: msg.suppress_rect,
                        action: msg.action,
                    },
                )
            } else if cm.type_ == setup.atoms.finished {
                let ver = state.dropped_target_version().unwrap_or(super::protocol::XDND_VERSION);
                let msg = decode_finished(data, ver, &setup.atoms);
                machine::step(
                    state,
                    &setup.atoms,
                    Event::XdndFinished {
                        target: msg.target,
                        accepted: msg.accepted,
                        action: msg.action,
                    },
                )
            } else {
                Vec::new()
            }
        }
        XEvent::SelectionRequest(sr) => {
            if handle_xds_selection(setup, &sr) {
                return if state.dropped_target_version().is_some() {
                    vec![Effect::ScheduleTimeout(machine::DROP_FINISH_TIMEOUT)]
                } else {
                    Vec::new()
                };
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
                        return out;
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
            out
        }
        XEvent::SelectionClear(sc) if sc.selection == setup.atoms.selection => {
            machine::step(state, &setup.atoms, Event::SelectionClear)
        }
        XEvent::PropertyNotify(pn) if pn.state == Property::DELETE => machine::step(
            state,
            &setup.atoms,
            Event::PropertyDeleted { window: pn.window, property: pn.atom },
        ),
        _ => Vec::new(),
    }
}

fn execute_effects(
    setup: &mut SessionSetup,
    effects: Vec<Effect>,
    deadline: &mut Option<Instant>,
    outcome: &mut Option<DragOutcome>,
) {
    let conn = &setup.conn;
    let atoms = &setup.atoms;
    for effect in effects {
        match effect {
            Effect::SendEnter { target, source_window, type_atoms } => {
                let data = encode_enter(source_window, target.version, &type_atoms);
                let ev = ClientMessageEvent::new(32, target.window, atoms.enter, data);
                conn.send_event(false, target.proxy, EventMask::NO_EVENT, ev).ok();
            }
            Effect::SendPosition { target, source_window, root_x, root_y, timestamp, action } => {
                let data = encode_position(
                    source_window,
                    root_x,
                    root_y,
                    timestamp,
                    action.to_atom(atoms),
                );
                let ev = ClientMessageEvent::new(32, target.window, atoms.position, data);
                conn.send_event(false, target.proxy, EventMask::NO_EVENT, ev).ok();
            }
            Effect::SendLeave { target, source_window } => {
                let data = encode_leave(source_window);
                let ev = ClientMessageEvent::new(32, target.window, atoms.leave, data);
                conn.send_event(false, target.proxy, EventMask::NO_EVENT, ev).ok();
            }
            Effect::SendDrop { target, source_window, timestamp } => {
                let data = encode_drop(source_window, timestamp);
                let ev = ClientMessageEvent::new(32, target.window, atoms.drop, data);
                conn.send_event(false, target.proxy, EventMask::NO_EVENT, ev).ok();
            }
            Effect::MoveDragIcon { root_x, root_y } => {
                if let Some(icon) = &setup.icon_window {
                    icon.move_to(conn, root_x, root_y);
                }
            }
            Effect::UngrabAndHideIcon => {
                conn.ungrab_pointer(x11rb::CURRENT_TIME).ok();
                conn.ungrab_keyboard(x11rb::CURRENT_TIME).ok();
                conn.unmap_window(setup.source_window).ok();
                if let Some(icon) = setup.icon_window.take() {
                    icon.destroy(conn);
                }
            }
            Effect::ReplySelectionDirect {
                requestor,
                selection,
                target_atom,
                property,
                time,
                format,
                data_type,
                bytes,
            } => {
                let write_ok = if format == 32 {
                    let words: Vec<u32> = bytes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .copied()
                        .map(u32::from_ne_bytes)
                        .collect();
                    conn.change_property32(PropMode::REPLACE, requestor, property, data_type, &words).is_ok()
                } else {
                    conn.change_property8(PropMode::REPLACE, requestor, property, data_type, &bytes).is_ok()
                };
                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time,
                    requestor,
                    selection,
                    target: target_atom,
                    property: if write_ok { property } else { x11rb::NONE },
                };
                conn.send_event(false, requestor, EventMask::NO_EVENT, notify).ok();
            }
            Effect::StartSelectionIncr {
                requestor,
                selection,
                target_atom,
                property,
                time,
                total_len,
            } => {
                conn.change_window_attributes(
                    requestor,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                ).ok();
                let write_ok = conn
                    .change_property32(PropMode::REPLACE, requestor, property, atoms.incr, &[total_len])
                    .is_ok();
                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time,
                    requestor,
                    selection,
                    target: target_atom,
                    property: if write_ok { property } else { x11rb::NONE },
                };
                conn.send_event(false, requestor, EventMask::NO_EVENT, notify).ok();
            }
            Effect::WriteIncrChunk { requestor, property, target_atom, bytes } => {
                conn.change_property8(PropMode::REPLACE, requestor, property, target_atom, &bytes).ok();
            }
            Effect::RefuseSelection { requestor, selection, target_atom, time } => {
                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time,
                    requestor,
                    selection,
                    target: target_atom,
                    property: x11rb::NONE,
                };
                conn.send_event(false, requestor, EventMask::NO_EVENT, notify).ok();
            }
            Effect::ScheduleTimeout(dur) => {
                *deadline = Some(crate::time::now() + dur);
            }
            Effect::Complete { outcome: out, .. } => {
                *deadline = None;
                *outcome = Some(out);
            }
            Effect::Flush => {
                conn.flush().ok();
            }
        }
    }
}
