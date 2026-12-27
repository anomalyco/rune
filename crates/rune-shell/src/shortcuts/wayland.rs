//! xdg-desktop-portal GlobalShortcuts over `rune-dbus`. One portal session holds the app's entire
//! active set of shortcuts: startup shortcuts bind together in one `BindShortcuts` call, runtime
//! changes close the current session and bind the new full set in a fresh session, and removing
//! the last shortcut closes the session without rebinding.
//!
//! All portal RPCs, signal watches, and the cancelable in-flight `CreateSession` -> `BindShortcuts`
//! consent flow run synchronously on one `Connection` inside a single `poll_until` worker loop
//! driven by an explicit [`InFlightBind`] state machine. A single interface-wide subscription on
//! `org.freedesktop.portal.GlobalShortcuts` preserves exact wire FIFO order across `Activated`
//! and `Deactivated` signals.

use super::{
    Backend, Shortcut, ShortcutDetails, ShortcutError, ShortcutId, ShortcutPhase, Sink,
    wayland_session::{self, BindOutcome, Effect, Event, PortalShortcut, State},
};
use crate::{
    machine::{Attempt, Effects, Seq},
    platform::portal::{self, CancelToken, DEST, PATH},
};
use rune_core::time::{Instant, now};
use rune_dbus::{
    Connection, Error, MatchRule, Message, ObjectPath, PollSource, SubscriptionId, TryRecv, Value,
    VarDict, WakeSender, poll_until, wake_channel,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

const INTERFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";
const SESSION_INTERFACE: &str = "org.freedesktop.portal.Session";
const PROPS_INTERFACE: &str = "org.freedesktop.DBus.Properties";
const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const CONSENT_TIMEOUT: Duration = Duration::from_secs(120);
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(250);

type BatchReply = mpsc::SyncSender<Vec<Result<(), ShortcutError>>>;
type UnitReply = mpsc::SyncSender<Result<(), ShortcutError>>;

enum Command {
    Register(Vec<PortalShortcut>, BatchReply),
    Unregister(ShortcutId, UnitReply),
}

struct StopSignal {
    cancel: CancelToken,
    conn: Mutex<Option<Connection>>,
}

impl StopSignal {
    fn new() -> std::io::Result<Self> {
        Ok(Self { cancel: CancelToken::new()?, conn: Mutex::new(None) })
    }

    fn attach_conn(&self, conn: &Connection) {
        let mut slot = crate::sync::lock_unpoisoned(&self.conn);
        if self.is_stopped() {
            drop(slot);
            conn.close();
            return;
        }
        *slot = Some(conn.clone());
    }

    fn stop(&self) { self.cancel.cancel(); }

    fn close_conn(&self) {
        if let Some(conn) = crate::sync::lock_unpoisoned(&self.conn).take() { conn.close(); }
    }

    fn stop_and_close(&self) { self.stop(); self.close_conn(); }

    fn is_stopped(&self) -> bool { self.cancel.is_cancelled() }
}

static LIVE: Mutex<Vec<(u64, Arc<StopSignal>)>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Aborts every live Wayland portal worker and closes its connection so host teardown cannot
/// stall waiting on an in-flight consent dialog or hung RPC. Per the XDG Desktop Portal spec,
/// disconnecting the owning bus connection automatically closes its pending requests and sessions.
#[doc(hidden)] pub fn cancel_all() {
    let live: Vec<Arc<StopSignal>> = crate::sync::lock_unpoisoned(&LIVE)
        .iter()
        .map(|(_, stop)| Arc::clone(stop))
        .collect();
    for stop in live {
        stop.stop_and_close();
    }
}

fn unregister_live(id: u64) {
    let mut live = crate::sync::lock_unpoisoned(&LIVE);
    if let Some(pos) = live.iter().position(|(entry_id, _)| *entry_id == id) {
        live.swap_remove(pos);
    }
}

#[doc(hidden)] pub struct Native {
    id: u64,
    commands: Option<WakeSender<Command>>,
    stop: Option<Arc<StopSignal>>,
    done: Option<mpsc::Receiver<()>>,
    worker: Option<JoinHandle<()>>,
}

/// Explicit state machine for an in-flight cancelable `CreateSession` -> `BindShortcuts` consent
/// round-trip sharing the worker's single [`Connection`].
enum InFlightBind {
    Idle,
    CreatingSession {
        attempt: Attempt,
        shortcuts: Vec<PortalShortcut>,
        request_path: String,
        sub_id: SubscriptionId,
        deadline: Instant,
    },
    BindingShortcuts {
        attempt: Attempt,
        session: ObjectPath,
        request_path: String,
        sub_id: SubscriptionId,
        deadline: Instant,
    },
}

impl InFlightBind {
    fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Idle => None,
            Self::CreatingSession { deadline, .. } | Self::BindingShortcuts { deadline, .. } => Some(*deadline),
        }
    }

    fn sub_id(&self) -> Option<SubscriptionId> {
        match self {
            Self::Idle => None,
            Self::CreatingSession { sub_id, .. } | Self::BindingShortcuts { sub_id, .. } => Some(*sub_id),
        }
    }

    fn attempt(&self) -> Option<Attempt> {
        match self {
            Self::Idle => None,
            Self::CreatingSession { attempt, .. } | Self::BindingShortcuts { attempt, .. } => Some(*attempt),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PortalSignal {
    Activated { session: ObjectPath, portal_id: String, token: Option<String> },
    Deactivated { session: ObjectPath, portal_id: String },
}

fn decode_portal_signal(msg: &Message) -> Option<PortalSignal> {
    match msg.header.member.as_deref() {
        Some("Activated") => {
            let (session, portal_id, _, options) =
                msg.decode_body::<(ObjectPath, String, u64, VarDict)>().ok()?;
            let token = options.get("activation_token").and_then(Value::as_str).map(str::to_owned);
            Some(PortalSignal::Activated { session, portal_id, token })
        }
        Some("Deactivated") => {
            let (session, portal_id, _, _) =
                msg.decode_body::<(ObjectPath, String, u64, VarDict)>().ok()?;
            Some(PortalSignal::Deactivated { session, portal_id })
        }
        _ => None,
    }
}

#[cold]
#[inline(never)]
fn dbus_error(e: Error) -> ShortcutError {
    if matches!(e, Error::TimedOut) { return timed_out(); }
    if matches!(e, Error::Cancelled) { return ShortcutError::NotRunning; }
    if portal::is_unavailable(&e) { return ShortcutError::Unsupported; }
    if let Some(name) = e.error_name() {
        return match name {
            "org.freedesktop.portal.Error.Exist" => ShortcutError::Conflict,
            "org.freedesktop.portal.Error.NotAllowed" | "org.freedesktop.portal.Error.Cancelled" => {
                ShortcutError::PermissionDenied
            }
            "org.freedesktop.portal.Error.InvalidArgument" => {
                ShortcutError::InvalidAccelerator(e.to_string())
            }
            _ => ShortcutError::Backend(e.to_string()),
        };
    }
    ShortcutError::Backend(e.to_string())
}

fn response_status(status: u32) -> Result<(), ShortcutError> {
    match status {
        0 => Ok(()),
        1 => Err(ShortcutError::PermissionDenied),
        n => Err(ShortcutError::Backend(format!("portal response {n}"))),
    }
}

fn timed_out() -> ShortcutError {
    ShortcutError::Backend("portal request timed out".into())
}

fn response_rule(req_path: &str) -> MatchRule {
    MatchRule::signal().sender(DEST).path(req_path).interface(REQUEST_INTERFACE).member("Response")
}

fn close_request(conn: &Connection, req_path: &str) {
    conn.call::<_, ()>(Some(DEST), req_path, Some(REQUEST_INTERFACE), "Close", &(), CLOSE_TIMEOUT).ok();
}

fn close_session(conn: &Connection, session: &ObjectPath) {
    conn.call::<_, ()>(Some(DEST), session.as_str(), Some(SESSION_INTERFACE), "Close", &(), CLOSE_TIMEOUT).ok();
}

fn cancel_in_flight(conn: &Connection, in_flight: &mut InFlightBind) -> bool {
    match std::mem::replace(in_flight, InFlightBind::Idle) {
        InFlightBind::Idle => false,
        InFlightBind::CreatingSession { request_path, sub_id, .. } => {
            conn.unsubscribe(sub_id);
            close_request(conn, &request_path);
            true
        }
        InFlightBind::BindingShortcuts { session, request_path, sub_id, .. } => {
            conn.unsubscribe(sub_id);
            close_request(conn, &request_path);
            close_session(conn, &session);
            true
        }
    }
}

fn start_request<B: rune_dbus::EncodeBody>(
    conn: &Connection,
    stop: &StopSignal,
    token: &str,
    method: &str,
    body: &B,
) -> Result<(String, SubscriptionId), ShortcutError> {
    if stop.is_stopped() {
        return Err(ShortcutError::NotRunning);
    }
    let unique = conn.unique_name().ok_or(ShortcutError::Unsupported)?;
    let mut req_path = portal::request_path(unique, token).ok_or(ShortcutError::Unsupported)?;
    let mut sub_id = conn.subscribe(response_rule(&req_path), RPC_TIMEOUT).map_err(dbus_error)?;
    if stop.is_stopped() {
        conn.unsubscribe(sub_id);
        return Err(ShortcutError::NotRunning);
    }
    let handle: ObjectPath = match conn.call_with_options(
        Some(DEST), PATH, Some(INTERFACE), method, body, RPC_TIMEOUT, Some(stop.cancel.as_fd()), false,
    ) {
        Ok(h) => h,
        Err(err @ (Error::TimedOut | Error::Cancelled)) => {
            conn.unsubscribe(sub_id);
            close_request(conn, &req_path);
            return Err(dbus_error(err));
        }
        Err(err) => {
            conn.unsubscribe(sub_id);
            return Err(dbus_error(err));
        }
    };
    if handle.as_str() != req_path {
        conn.unsubscribe(sub_id);
        req_path = handle.into_inner();
        if stop.is_stopped() {
            close_request(conn, &req_path);
            return Err(ShortcutError::NotRunning);
        }
        sub_id = match conn.subscribe(response_rule(&req_path), RPC_TIMEOUT) {
            Ok(sub) => sub,
            Err(err) => {
                close_request(conn, &req_path);
                return Err(dbus_error(err));
            }
        };
    }
    Ok((req_path, sub_id))
}

fn begin_create_session(
    conn: &Connection,
    stop: &StopSignal,
    attempt: Attempt,
    shortcuts: Vec<PortalShortcut>,
) -> Result<InFlightBind, ShortcutError> {
    let create = portal::next_token("shortcuts_create");
    let session_token = portal::next_token("shortcuts_session");
    let options = HashMap::from([
        ("handle_token", Value::from(create.as_str())),
        ("session_handle_token", Value::from(session_token.as_str())),
    ]);
    let (request_path, sub_id) = start_request(conn, stop, &create, "CreateSession", &(options,))?;
    Ok(InFlightBind::CreatingSession {
        attempt,
        shortcuts,
        request_path,
        sub_id,
        deadline: now() + CONSENT_TIMEOUT,
    })
}

fn begin_bind_shortcuts(
    conn: &Connection,
    stop: &StopSignal,
    attempt: Attempt,
    session: ObjectPath,
    shortcuts: &[PortalShortcut],
) -> Result<InFlightBind, ShortcutError> {
    let bind_token = portal::next_token("shortcuts_bind");
    let options = HashMap::from([("handle_token", Value::from(bind_token.as_str()))]);
    let entries: Vec<(&str, HashMap<&str, Value>)> = shortcuts
        .iter()
        .map(|s| {
            let info = HashMap::from([
                ("description", Value::from(s.description.as_str())),
                ("preferred_trigger", Value::from(s.preferred_trigger.as_str())),
            ]);
            (s.portal_id.as_str(), info)
        })
        .collect();
    match start_request(conn, stop, &bind_token, "BindShortcuts", &(&session, entries, "", options)) {
        Ok((request_path, sub_id)) => Ok(InFlightBind::BindingShortcuts {
            attempt,
            session,
            request_path,
            sub_id,
            deadline: now() + CONSENT_TIMEOUT,
        }),
        Err(err) => {
            close_session(conn, &session);
            Err(err)
        }
    }
}

fn extract_session_handle(response: &VarDict) -> Result<ObjectPath, ShortcutError> {
    let value = response
        .get("session_handle")
        .ok_or_else(|| ShortcutError::Backend("portal omitted session_handle".into()))?;
    match value.unwrap_variants() {
        Value::ObjectPath(p) => Ok(p.clone()),
        Value::Str(s) => ObjectPath::try_from(s.as_str()).map_err(|e| ShortcutError::Backend(e.to_string())),
        _ => Err(ShortcutError::Backend("portal returned invalid session_handle".into())),
    }
}

fn extract_bound_portal_ids(response: &VarDict) -> Vec<String> {
    let Some((_, items)) = response.get("shortcuts").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if let Some([Value::Str(key), _]) = item.as_struct() {
            out.push(key.clone());
        }
    }
    out
}

fn advance_bind_response(
    conn: &Connection,
    stop: &StopSignal,
    in_flight: &mut InFlightBind,
    status: u32,
    values: VarDict,
) -> Option<(Attempt, Result<BindOutcome<ObjectPath>, ShortcutError>)> {
    match std::mem::replace(in_flight, InFlightBind::Idle) {
        InFlightBind::Idle => None,
        InFlightBind::CreatingSession { attempt, shortcuts, sub_id, .. } => {
            conn.unsubscribe(sub_id);
            if let Err(err) = response_status(status) { return Some((attempt, Err(err))); }
            let session = match extract_session_handle(&values) { Ok(s) => s, Err(err) => return Some((attempt, Err(err))) };
            match begin_bind_shortcuts(conn, stop, attempt, session, &shortcuts) {
                Ok(next) => {
                    *in_flight = next;
                    None
                }
                Err(err) => Some((attempt, Err(err))),
            }
        }
        InFlightBind::BindingShortcuts { attempt, session, sub_id, .. } => {
            conn.unsubscribe(sub_id);
            if let Err(err) = response_status(status) {
                close_session(conn, &session);
                return Some((attempt, Err(err)));
            }
            Some((attempt, Ok(BindOutcome { session, bound_portal_ids: extract_bound_portal_ids(&values) })))
        }
    }
}

fn to_portal_shortcut(id: ShortcutId, shortcut: &Shortcut, details: &ShortcutDetails) -> PortalShortcut {
    PortalShortcut {
        id,
        portal_id: details.portal_id(shortcut),
        description: details.portal_description(shortcut),
        preferred_trigger: shortcut.portal_trigger(),
    }
}

struct WorkerCtx<'a> {
    seq: &'a mut Seq,
    state: &'a mut State<ObjectPath, BatchReply, UnitReply>,
    conn: &'a Connection,
    stop: &'a StopSignal,
    in_flight: &'a mut InFlightBind,
    sink: &'a Sink,
}

fn step_and_apply(ctx: &mut WorkerCtx<'_>, event: Event<ObjectPath, BatchReply, UnitReply>) -> bool {
    let mut queue = vec![event];
    let mut immediate_finishes = Vec::new();
    let mut did_rpc = false;
    while !queue.is_empty() {
        for ev in std::mem::take(&mut queue) {
            let effects: Effects<Effect<ObjectPath, BatchReply, UnitReply>> =
                wayland_session::step(ctx.seq, ctx.state, ev);
            for effect in effects {
                match effect {
                    Effect::CloseSession(session) => {
                        did_rpc = true;
                        close_session(ctx.conn, &session);
                    }
                    Effect::Bind { attempt, shortcuts } => {
                        did_rpc = true;
                        cancel_in_flight(ctx.conn, ctx.in_flight);
                        match begin_create_session(ctx.conn, ctx.stop, attempt, shortcuts) {
                            Ok(next) => *ctx.in_flight = next,
                            Err(err) => immediate_finishes.push((attempt, Err(err))),
                        }
                    }
                    Effect::CancelBind(attempt) => {
                        if ctx.in_flight.attempt() == Some(attempt) {
                            did_rpc |= cancel_in_flight(ctx.conn, ctx.in_flight);
                        }
                    }
                    Effect::ReplyRegister { reply, results } => { reply.send(results).ok(); }
                    Effect::ReplyUnregister { reply, result } => { reply.send(result).ok(); }
                    Effect::Activate { id, token } => (ctx.sink)(id, ShortcutPhase::Pressed, token),
                    Effect::Deactivate { id } => (ctx.sink)(id, ShortcutPhase::Released, None),
                }
            }
        }
        for (attempt, result) in immediate_finishes.drain(..) {
            queue.push(Event::BindFinished { attempt, result });
        }
    }
    did_rpc
}

fn watch_session_closed(
    conn: &Connection,
    state: &State<ObjectPath, BatchReply, UnitReply>,
    session_closed: &mut Option<(ObjectPath, SubscriptionId)>,
) -> bool {
    match state {
        State::Bound { session, .. } => {
            if session_closed.as_ref().is_some_and(|(path, _)| path == session) {
                return false;
            }
            if let Some((_, old_sub)) = session_closed.take() {
                conn.unsubscribe(old_sub);
            }
            let rule = MatchRule::signal()
                .sender(DEST)
                .path(session.as_str())
                .interface(SESSION_INTERFACE)
                .member("Closed");
            if let Ok(sub) = conn.subscribe(rule, RPC_TIMEOUT) {
                *session_closed = Some((session.clone(), sub));
            }
            true
        }
        _ => {
            if let Some((_, old_sub)) = session_closed.take() {
                conn.unsubscribe(old_sub);
            }
            false
        }
    }
}

fn setup_shortcuts(stop: &StopSignal) -> Result<(Connection, SubscriptionId), ShortcutError> {
    if stop.is_stopped() {
        return Err(ShortcutError::NotRunning);
    }
    // No session bus means this desktop cannot supply the portal.
    let conn = Connection::session_timeout(RPC_TIMEOUT).map_err(|_| ShortcutError::Unsupported)?;
    stop.attach_conn(&conn);
    if stop.is_stopped() {
        conn.close();
        return Err(ShortcutError::NotRunning);
    }
    portal::register_app_id(&conn);
    // Some portal frontends report InvalidArgs rather than UnknownInterface when a backend for
    // this interface is absent.
    let version = conn.call_with_options::<_, Value>(
        Some(DEST), PATH, Some(PROPS_INTERFACE), "Get", &(INTERFACE, "version"),
        RPC_TIMEOUT, Some(stop.cancel.as_fd()), false,
    );
    match version {
        Ok(val) if val.as_u32().is_some() => {}
        Err(Error::Cancelled) => { conn.close(); return Err(ShortcutError::NotRunning); }
        _ => { conn.close(); return Err(ShortcutError::Unsupported); }
    }
    // Single interface-wide subscription preserves exact wire FIFO order across `Activated` and
    // `Deactivated` signals (ignoring unrelated `ShortcutsChanged` messages).
    let rule = MatchRule::signal().sender(DEST).path(PATH).interface(INTERFACE);
    let events = conn.subscribe(rule, RPC_TIMEOUT).map_err(|e| { conn.close(); dbus_error(e) })?;
    Ok((conn, events))
}

fn run_worker(
    receiver: rune_dbus::WakeReceiver<Command>,
    sink: Sink,
    stop: Arc<StopSignal>,
    ready: mpsc::SyncSender<Result<(), ShortcutError>>,
    done: mpsc::SyncSender<()>,
) {
    let (conn, events) = match setup_shortcuts(&stop) {
        Ok(v) => {
            ready.send(Ok(())).ok();
            v
        }
        Err(e) => {
            ready.send(Err(e)).ok();
            done.send(()).ok();
            return;
        }
    };
    let mut seq = Seq::default();
    let mut state: State<ObjectPath, BatchReply, UnitReply> = State::default();
    let mut in_flight = InFlightBind::Idle;
    let mut session_closed: Option<(ObjectPath, SubscriptionId)> = None;

    'worker: while !stop.is_stopped() {
        let mut did_rpc = false;
        let mut ctx = WorkerCtx { seq: &mut seq, state: &mut state, conn: &conn, stop: &stop, in_flight: &mut in_flight, sink: &sink };

        // 1. Drain commands from the app.
        receiver.clear_wakeup();
        loop {
            match receiver.try_recv() {
                TryRecv::Item(Command::Register(items, reply)) => {
                    did_rpc |= step_and_apply(&mut ctx, Event::Register { items, reply });
                    did_rpc |= watch_session_closed(&conn, ctx.state, &mut session_closed);
                }
                TryRecv::Item(Command::Unregister(id, reply)) => {
                    did_rpc |= step_and_apply(&mut ctx, Event::Unregister { id, reply });
                    did_rpc |= watch_session_closed(&conn, ctx.state, &mut session_closed);
                }
                TryRecv::Empty => break,
                TryRecv::Closed => break 'worker,
            }
        }

        // 2. Drain any in-flight CreateSession / BindShortcuts response.
        while let Some(sub) = ctx.in_flight.sub_id() {
            let Some(msg) = conn.try_next_signal(sub) else { break };
            let Ok((status, values)) = msg.decode_body::<(u32, VarDict)>() else { continue };
            did_rpc = true;
            if let Some((attempt, res)) =
                advance_bind_response(&conn, &stop, ctx.in_flight, status, values)
            {
                step_and_apply(&mut ctx, Event::BindFinished { attempt, result: res });
                watch_session_closed(&conn, ctx.state, &mut session_closed);
            }
        }

        // 3. Check consent timeout for any active bind.
        if let Some(dl) = ctx.in_flight.deadline()
            && now() >= dl
            && let Some(attempt) = ctx.in_flight.attempt()
        {
            did_rpc |= cancel_in_flight(&conn, ctx.in_flight);
            did_rpc |= step_and_apply(&mut ctx, Event::BindFinished { attempt, result: Err(timed_out()) });
            did_rpc |= watch_session_closed(&conn, ctx.state, &mut session_closed);
        }

        // 4. Drain Activated / Deactivated signals in exact wire FIFO order.
        while let Some(msg) = conn.try_next_signal(events) {
            match decode_portal_signal(&msg) {
                Some(PortalSignal::Activated { session, portal_id, token }) => {
                    did_rpc |= step_and_apply(&mut ctx, Event::Activated { session, portal_id, token });
                }
                Some(PortalSignal::Deactivated { session, portal_id }) => {
                    did_rpc |= step_and_apply(&mut ctx, Event::Deactivated { session, portal_id });
                }
                None => {}
            }
        }
        if let Some((session, sub)) = session_closed.clone()
            && conn.try_next_signal(sub).is_some()
        {
            if let Some((_, old_sub)) = session_closed.take() {
                conn.unsubscribe(old_sub);
            }
            did_rpc |= step_and_apply(&mut ctx, Event::SessionClosed { session });
            did_rpc |= watch_session_closed(&conn, ctx.state, &mut session_closed);
        }

        if did_rpc {
            continue;
        }

        // 5. Block in `poll(2)` across `[conn, receiver, stop]` until work or consent deadline.
        let mut sources = [
            PollSource::read(conn.as_fd()),
            PollSource::read(receiver.as_fd()),
            PollSource::read(stop.cancel.as_fd()),
        ];
        if poll_until(&mut sources, ctx.in_flight.deadline()).is_err() || stop.is_stopped() {
            break 'worker;
        }
        if sources[0].is_readable() && conn.pump_incoming().is_err() {
            break 'worker;
        }
    }

    if let Some((_, old_sub)) = session_closed.take() {
        conn.unsubscribe(old_sub);
    }
    let mut ctx = WorkerCtx { seq: &mut seq, state: &mut state, conn: &conn, stop: &stop, in_flight: &mut in_flight, sink: &sink };
    step_and_apply(&mut ctx, Event::Shutdown);
    cancel_in_flight(&conn, ctx.in_flight);
    conn.close();
    done.send(()).ok();
}

impl Native {
    #[doc(hidden)] pub fn new(sink: Sink) -> Result<Self, ShortcutError> {
        let (commands, receiver) =
            wake_channel::<Command>().map_err(|e| ShortcutError::Backend(e.to_string()))?;
        let stop = Arc::new(StopSignal::new().map_err(|e| ShortcutError::Backend(e.to_string()))?);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        crate::sync::lock_unpoisoned(&LIVE).push((id, Arc::clone(&stop)));
        let worker_stop = Arc::clone(&stop);
        let (ready, result) = mpsc::sync_channel(1);
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let worker = match std::thread::Builder::new()
            .name("rune-shortcuts-portal".into())
            .spawn(move || run_worker(receiver, sink, worker_stop, ready, done_tx))
        {
            Ok(w) => w,
            Err(e) => {
                unregister_live(id);
                return Err(ShortcutError::Backend(e.to_string()));
            }
        };
        let mut native = Self {
            id,
            commands: Some(commands),
            stop: Some(stop),
            done: Some(done_rx),
            worker: Some(worker),
        };
        if let Err(e) = result.recv().unwrap_or(Err(ShortcutError::Unsupported)) {
            native.commands.take();
            return Err(e);
        }
        Ok(native)
    }

    fn send_batch(&self, items: Vec<PortalShortcut>) -> Vec<Result<(), ShortcutError>> {
        let count = items.len();
        let Some(commands) = self.commands.as_ref() else {
            return vec![Err(ShortcutError::NotRunning); count];
        };
        let (reply, result) = mpsc::sync_channel(1);
        if commands.try_send(Command::Register(items, reply)).is_err() {
            return vec![Err(ShortcutError::Backend("portal disconnected".into())); count];
        }
        result
            .recv()
            .unwrap_or_else(|_| vec![Err(ShortcutError::Backend("portal disconnected".into())); count])
    }

    fn send_unregister(&self, id: ShortcutId) -> Result<(), ShortcutError> {
        let (reply, result) = mpsc::sync_channel(1);
        self.commands
            .as_ref()
            .ok_or(ShortcutError::NotRunning)?
            .try_send(Command::Unregister(id, reply))
            .map_err(|_| ShortcutError::Backend("portal disconnected".into()))?;
        result.recv().unwrap_or_else(|_| Err(ShortcutError::Backend("portal disconnected".into())))
    }
}

impl Backend for Native {
    fn register(&mut self, id: ShortcutId, shortcut: &Shortcut) -> Result<(), ShortcutError> {
        self.register_with(id, shortcut, &ShortcutDetails::default())
    }
    fn register_with(
        &mut self,
        id: ShortcutId,
        shortcut: &Shortcut,
        details: &ShortcutDetails,
    ) -> Result<(), ShortcutError> {
        self.send_batch(vec![to_portal_shortcut(id, shortcut, details)])
            .into_iter()
            .next()
            .unwrap_or(Ok(()))
    }
    fn register_batch(
        &mut self,
        items: &[(ShortcutId, Shortcut, ShortcutDetails)],
    ) -> Vec<Result<(), ShortcutError>> {
        let shortcuts = items
            .iter()
            .map(|(id, shortcut, details)| to_portal_shortcut(*id, shortcut, details))
            .collect();
        self.send_batch(shortcuts)
    }
    fn unregister(&mut self, id: ShortcutId) -> Result<(), ShortcutError> {
        self.send_unregister(id)
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        unregister_live(self.id);
        let stop = self.stop.take();
        if let Some(ref stop) = stop {
            stop.stop();
        }
        self.commands.take();
        let exited = self.done.take().is_some_and(|rx| rx.recv_timeout(SHUTDOWN_JOIN_TIMEOUT).is_ok());
        if exited { if let Some(w) = self.worker.take() { w.join().ok(); } } else if let Some(stop) = stop { stop.close_conn(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_cancellation_is_not_a_conflict() {
        assert_eq!(response_status(1), Err(ShortcutError::PermissionDenied));
        assert!(matches!(response_status(2), Err(ShortcutError::Backend(_))));
    }

    #[test]
    fn missing_portal_is_unsupported() {
        let method_err = |name: &str| Error::MethodError {
            name: name.to_owned(),
            message: Some("portal".to_owned()),
        };
        assert_eq!(
            dbus_error(method_err("org.freedesktop.DBus.Error.ServiceUnknown")),
            ShortcutError::Unsupported
        );
        assert_eq!(
            dbus_error(method_err("org.freedesktop.DBus.Error.UnknownMethod")),
            ShortcutError::Unsupported
        );
        assert_eq!(
            dbus_error(method_err("org.freedesktop.DBus.Error.Spawn.ChildExited")),
            ShortcutError::Unsupported
        );
        assert_eq!(
            dbus_error(method_err("org.freedesktop.portal.Error.Exist")),
            ShortcutError::Conflict
        );
        assert_eq!(
            dbus_error(method_err("org.freedesktop.portal.Error.NotAllowed")),
            ShortcutError::PermissionDenied
        );
        assert!(matches!(
            dbus_error(method_err("org.freedesktop.DBus.Error.Failed")),
            ShortcutError::Backend(_)
        ));
    }

    #[test]
    fn single_interface_rule_preserves_interleaved_activated_and_deactivated_order() {
        let rule = MatchRule::signal().sender(DEST).path(PATH).interface(INTERFACE);
        let session = ObjectPath::from_static("/org/freedesktop/portal/desktop/session/1_1/s");
        let make = |serial: u32, member: &str, token: Option<&str>| {
            let mut opts = VarDict::new();
            if let Some(t) = token {
                opts.insert("activation_token".into(), Value::from(t));
            }
            let mut msg = Message::signal(
                serial,
                None,
                PATH,
                INTERFACE,
                member,
                &(session.clone(), "quick", u64::from(serial), opts),
            )
            .unwrap();
            msg.header.sender = Some(":1.7".into());
            msg
        };
        let stream = [
            make(1, "Activated", Some("tok-1")),
            make(2, "Deactivated", None),
            make(3, "Activated", None),
            make(4, "Deactivated", None),
        ];
        assert!(stream.iter().all(|m| rule.matches_with_owner(m, Some(":1.7"))));
        assert!(stream.iter().all(|m| !rule.matches(m)));
        let decoded: Vec<PortalSignal> = stream.iter().filter_map(decode_portal_signal).collect();
        assert_eq!(
            decoded,
            vec![
                PortalSignal::Activated { session: session.clone(), portal_id: "quick".into(), token: Some("tok-1".into()) },
                PortalSignal::Deactivated { session: session.clone(), portal_id: "quick".into() },
                PortalSignal::Activated { session: session.clone(), portal_id: "quick".into(), token: None },
                PortalSignal::Deactivated { session, portal_id: "quick".into() },
            ]
        );
    }
}
