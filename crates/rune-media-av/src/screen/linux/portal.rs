//! Synchronous `org.freedesktop.portal.ScreenCast` client over `rune-dbus`.
//!
//! Runs strictly on the dedicated screen-capture worker thread. After connecting, it watches
//! `NameOwnerChanged`, resolves the portal's exact unique bus owner (activating via
//! `StartServiceByName` when absent), subscribes to the full `Request::Response` namespace for
//! that owner before each RPC (filtering buffered and incoming signals by exact sender and
//! returned request path), monitors `Session::Closed` throughout the handshake, and polls a
//! [`CancelToken`] wakeup FD so `ScreenCapture::stop` and `Drop` abort immediately.

#![forbid(unsafe_code)]

use super::{
    DBUS_NAME, DBUS_PATH, PORTAL_DEST, PORTAL_PATH, REQUEST_INTERFACE, REQUEST_PATH_NAMESPACE,
    SCREENCAST_INTERFACE, SESSION_INTERFACE, StreamTupleShape, classify_dbus_error,
    extract_first_stream_node_id, is_request_path_in_namespace, is_unavailable_error_name,
    is_unique_bus_name, is_valid_session_handle, map_response_code, matches_portal_signal,
    next_handle_token, portal_owner_lost, request_path, select_cursor_mode, select_source_types,
};
use crate::screen::ScreenCaptureError;
use rune_dbus::{
    Connection, EncodeBody, Error, MatchRule, Message, ObjectPath, PollSource, SubscriptionId,
    Value, VarDict, Wakeup, fdo, poll_until,
};
use std::collections::HashMap;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Thread-safe cancellation latch paired with a pollable [`Wakeup`] FD.
pub(super) struct CancelToken {
    cancelled: AtomicBool,
    wakeup: Wakeup,
}

impl CancelToken {
    pub(super) fn new() -> std::io::Result<Self> {
        Ok(Self {
            cancelled: AtomicBool::new(false),
            wakeup: Wakeup::new()?,
        })
    }

    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.wakeup.wake();
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(super) fn as_fd(&self) -> BorrowedFd<'_> {
        self.wakeup.as_fd()
    }
}

/// Active `org.freedesktop.portal.ScreenCast` session owned by the capture worker thread.
///
/// Dropping this handle unsubscribes signal watches and sends a best-effort `Session.Close` when
/// the portal connection is still open and the session was not already closed remotely.
pub(super) struct PortalSession {
    conn: Connection,
    portal_owner: String,
    session_path: ObjectPath,
    closed_sub: SubscriptionId,
    owner_sub: Option<SubscriptionId>,
    node_id: u32,
    remotely_closed: bool,
}

impl PortalSession {
    pub(super) const fn node_id(&self) -> u32 {
        self.node_id
    }

    /// Non-blockingly polls the D-Bus connection for `Session::Closed`, portal disappearance, or
    /// bus disconnect.
    pub(super) fn poll_closed(&mut self) -> Option<ScreenCaptureError> {
        if let Err(err) = self.conn.pump_incoming() {
            self.remotely_closed = true;
            return Some(if err.is_disconnect() {
                disconnected_error()
            } else {
                map_dbus_err(err)
            });
        }
        if next_matching_signal(
            &self.conn,
            self.closed_sub,
            &self.portal_owner,
            &self.session_path,
        )
        .is_some()
        {
            self.remotely_closed = true;
            return Some(session_closed_error());
        }
        if drain_owner_lost(&self.conn, self.owner_sub, &self.portal_owner) {
            self.remotely_closed = true;
            return Some(disconnected_error());
        }
        None
    }
}

impl Drop for PortalSession {
    fn drop(&mut self) {
        self.conn.unsubscribe(self.closed_sub);
        if let Some(sub) = self.owner_sub.take() {
            self.conn.unsubscribe(sub);
        }
        if !self.remotely_closed {
            close_handle(
                &self.conn,
                &self.portal_owner,
                self.session_path.as_str(),
                SESSION_INTERFACE,
            );
        }
    }
}

enum PortalErr {
    Capture(ScreenCaptureError),
    SessionClosed,
    Disconnected(ScreenCaptureError),
}

impl PortalErr {
    fn into_capture(self) -> ScreenCaptureError {
        match self {
            Self::Capture(err) | Self::Disconnected(err) => err,
            Self::SessionClosed => session_closed_error(),
        }
    }

    fn is_disconnected(&self) -> bool {
        matches!(self, Self::Disconnected(_))
    }

    fn skip_session_close(&self) -> bool {
        matches!(self, Self::SessionClosed | Self::Disconnected(_))
    }
}

#[derive(Clone, Copy)]
struct SessionWatch<'a> {
    sub: SubscriptionId,
    path: &'a str,
}

#[derive(Clone, Copy)]
struct PortalCtx<'a> {
    conn: &'a Connection,
    owner: &'a str,
    owner_sub: Option<SubscriptionId>,
    cancel: &'a CancelToken,
}

struct SubGuard<'a> {
    conn: &'a Connection,
    sub: Option<SubscriptionId>,
}

impl<'a> SubGuard<'a> {
    fn new(conn: &'a Connection, sub: SubscriptionId) -> Self {
        Self {
            conn,
            sub: Some(sub),
        }
    }

    fn id(&self) -> SubscriptionId {
        self.sub.expect("SubGuard holds an active subscription")
    }

    fn take(&mut self) -> SubscriptionId {
        self.sub
            .take()
            .expect("SubGuard holds an active subscription")
    }
}

impl Drop for SubGuard<'_> {
    fn drop(&mut self) {
        if let Some(sub) = self.sub.take() {
            self.conn.unsubscribe(sub);
        }
    }
}

struct SessionCloseGuard<'a> {
    conn: &'a Connection,
    owner: &'a str,
    path: Option<ObjectPath>,
    skip_close: bool,
}

impl SessionCloseGuard<'_> {
    fn disarm(&mut self) {
        self.path = None;
    }

    fn fail(&mut self, err: PortalErr) -> ScreenCaptureError {
        self.skip_close = err.skip_session_close();
        err.into_capture()
    }
}

impl Drop for SessionCloseGuard<'_> {
    fn drop(&mut self) {
        if let Some(path) = self.path.take()
            && !self.skip_close
        {
            close_handle(self.conn, self.owner, path.as_str(), SESSION_INTERFACE);
        }
    }
}

fn cancelled_error() -> ScreenCaptureError {
    ScreenCaptureError::Cancelled("screen capture was cancelled".into())
}
fn session_closed_error() -> ScreenCaptureError {
    ScreenCaptureError::Cancelled("screen capture was stopped by the system".into())
}
fn disconnected_error() -> ScreenCaptureError {
    ScreenCaptureError::Backend("screen cast portal disconnected".into())
}

fn map_dbus_err(err: Error) -> ScreenCaptureError {
    match err {
        Error::Cancelled => cancelled_error(),
        Error::TimedOut => {
            ScreenCaptureError::Backend("screen cast portal request timed out".into())
        }
        Error::MethodError { name, message } => {
            classify_dbus_error(Some(&name), message.as_deref().unwrap_or(""))
        }
        Error::Protocol(msg) => {
            ScreenCaptureError::Backend(format!("screen cast portal protocol error: {msg}"))
        }
        Error::Io(io_err) => {
            ScreenCaptureError::Backend(format!("session D-Bus I/O error: {io_err}"))
        }
    }
}

fn is_owner_missing_error(err: &Error) -> bool {
    matches!(
        err.error_name(),
        Some(fdo::ERR_SERVICE_UNKNOWN | fdo::ERR_NAME_HAS_NO_OWNER)
    )
}

fn map_pinned_err(err: Error) -> PortalErr {
    if err.is_disconnect() || is_owner_missing_error(&err) {
        PortalErr::Disconnected(disconnected_error())
    } else {
        PortalErr::Capture(map_dbus_err(err))
    }
}

pub(in crate::screen) fn response_rule(portal_owner: &str) -> MatchRule {
    MatchRule::signal()
        .sender(portal_owner)
        .path_namespace(REQUEST_PATH_NAMESPACE)
        .interface(REQUEST_INTERFACE)
        .member("Response")
}

pub(in crate::screen) fn session_closed_rule(portal_owner: &str, session_path: &str) -> MatchRule {
    MatchRule::signal()
        .sender(portal_owner)
        .path(session_path)
        .interface(SESSION_INTERFACE)
        .member("Closed")
}

fn owner_watch_rule() -> MatchRule {
    MatchRule::signal()
        .sender(DBUS_NAME)
        .path(DBUS_PATH)
        .interface(DBUS_NAME)
        .member("NameOwnerChanged")
        .arg(0, PORTAL_DEST)
}

fn close_handle(conn: &Connection, owner: &str, path: &str, interface: &str) {
    if !conn.is_closed() {
        conn.call::<_, ()>(
            Some(owner),
            path,
            Some(interface),
            "Close",
            &(),
            CLOSE_TIMEOUT,
        )
        .ok();
    }
}

fn call_dbus<A: EncodeBody, R: rune_dbus::DecodeBody>(
    conn: &Connection,
    member: &str,
    args: &A,
    cancel: &CancelToken,
) -> Result<R, Error> {
    conn.call_with_options(
        Some(DBUS_NAME),
        DBUS_PATH,
        Some(DBUS_NAME),
        member,
        args,
        RPC_TIMEOUT,
        Some(cancel.as_fd()),
        false,
    )
}

/// Resolves the portal's current unique D-Bus bus name (for example `:1.42`), activating
/// `org.freedesktop.portal.Desktop` via `StartServiceByName` if it is not yet running.
fn resolve_portal_owner(
    conn: &Connection,
    cancel: &CancelToken,
) -> Result<String, ScreenCaptureError> {
    if cancel.is_cancelled() {
        return Err(cancelled_error());
    }
    let owner: String = match call_dbus(conn, "GetNameOwner", &(PORTAL_DEST,), cancel) {
        Ok(owner) => owner,
        Err(err) if err.error_name() == Some(fdo::ERR_NAME_HAS_NO_OWNER) => {
            let _status: u32 = call_dbus(conn, "StartServiceByName", &(PORTAL_DEST, 0_u32), cancel)
                .map_err(map_dbus_err)?;
            call_dbus(conn, "GetNameOwner", &(PORTAL_DEST,), cancel).map_err(map_dbus_err)?
        }
        Err(err) => return Err(map_dbus_err(err)),
    };
    if !is_unique_bus_name(&owner) {
        return Err(ScreenCaptureError::Backend(
            "screen cast portal returned invalid unique bus name".into(),
        ));
    }
    Ok(owner)
}

fn subscribe_optional_owner(conn: &Connection) -> Result<Option<SubGuard<'_>>, PortalErr> {
    match conn.subscribe(owner_watch_rule(), RPC_TIMEOUT) {
        Ok(sub) => Ok(Some(SubGuard::new(conn, sub))),
        Err(err) if err.is_disconnect() => Err(PortalErr::Disconnected(disconnected_error())),
        Err(err)
            if err.error_name() == Some(fdo::ERR_ACCESS_DENIED)
                || err.error_name().is_some_and(is_unavailable_error_name) =>
        {
            Ok(None)
        }
        Err(err) => Err(PortalErr::Capture(map_dbus_err(err))),
    }
}

fn next_matching_signal(
    conn: &Connection,
    sub: SubscriptionId,
    owner: &str,
    expected_path: &str,
) -> Option<Message> {
    while let Some(msg) = conn.try_next_signal(sub) {
        if matches_portal_signal(
            msg.header.sender.as_deref(),
            msg.header.path.as_deref(),
            owner,
            expected_path,
        ) {
            return Some(msg);
        }
    }
    None
}

fn drain_owner_lost(conn: &Connection, owner_sub: Option<SubscriptionId>, owner: &str) -> bool {
    let Some(owner_sub) = owner_sub else {
        return false;
    };
    while let Some(msg) = conn.try_next_signal(owner_sub) {
        if let Ok((name, old_owner, new_owner)) = msg.decode_body::<(String, String, String)>()
            && portal_owner_lost(
                Some(owner),
                msg.header.sender.as_deref(),
                &name,
                &old_owner,
                &new_owner,
            )
        {
            return true;
        }
    }
    false
}

impl PortalCtx<'_> {
    fn call_raw<B: EncodeBody>(
        &self,
        interface: &str,
        member: &str,
        body: &B,
    ) -> Result<Message, Error> {
        self.conn.call_message_with_options(
            Some(self.owner),
            PORTAL_PATH,
            Some(interface),
            member,
            body,
            RPC_TIMEOUT,
            Some(self.cancel.as_fd()),
            false,
        )
    }

    fn drain_session_closed(&self, watch: Option<SessionWatch<'_>>) -> bool {
        watch.is_some_and(|w| next_matching_signal(self.conn, w.sub, self.owner, w.path).is_some())
    }

    fn drain_owner_lost(&self) -> bool {
        drain_owner_lost(self.conn, self.owner_sub, self.owner)
    }

    fn poll_wait(
        &self,
        response_sub: SubscriptionId,
        watch: Option<SessionWatch<'_>>,
        req_path: &str,
    ) -> Result<Option<(u32, VarDict)>, PortalErr> {
        if let Some(msg) = next_matching_signal(self.conn, response_sub, self.owner, req_path) {
            return msg
                .decode_body::<(u32, VarDict)>()
                .map(Some)
                .map_err(map_pinned_err);
        }
        if self.drain_session_closed(watch) {
            return Err(PortalErr::SessionClosed);
        }
        if self.drain_owner_lost() {
            return Err(PortalErr::Disconnected(disconnected_error()));
        }
        Ok(None)
    }

    fn wait_response(
        &self,
        response_sub: SubscriptionId,
        watch: Option<SessionWatch<'_>>,
        req_path: &str,
        timeout: Option<Duration>,
    ) -> Result<(u32, VarDict), PortalErr> {
        let deadline = timeout.and_then(|t| rune_core::time::now().checked_add(t));
        loop {
            if self.cancel.is_cancelled() {
                return Err(PortalErr::Capture(cancelled_error()));
            }
            if let Some(res) = self.poll_wait(response_sub, watch, req_path)? {
                return Ok(res);
            }
            self.conn.pump_incoming().map_err(map_pinned_err)?;
            if let Some(res) = self.poll_wait(response_sub, watch, req_path)? {
                return Ok(res);
            }
            if self.cancel.is_cancelled() {
                return Err(PortalErr::Capture(cancelled_error()));
            }
            let mut sources = [
                PollSource::read(self.conn.as_fd()),
                PollSource::read(self.cancel.as_fd()),
            ];
            if !poll_until(&mut sources, deadline).map_err(map_pinned_err)? {
                return Err(PortalErr::Capture(ScreenCaptureError::Backend(
                    "screen cast portal request timed out".into(),
                )));
            }
            if sources[1].is_readable() || self.cancel.is_cancelled() {
                return Err(PortalErr::Capture(cancelled_error()));
            }
        }
    }

    fn request<B: EncodeBody>(
        &self,
        watch: Option<SessionWatch<'_>>,
        token: &str,
        method: &str,
        body: &B,
        response_timeout: Option<Duration>,
    ) -> Result<VarDict, PortalErr> {
        if self.cancel.is_cancelled() {
            return Err(PortalErr::Capture(cancelled_error()));
        }
        let unique = self.conn.unique_name().ok_or_else(|| {
            PortalErr::Capture(ScreenCaptureError::Unsupported(
                "session D-Bus connection has no unique bus name".into(),
            ))
        })?;
        let predicted_path = request_path(unique, token).ok_or_else(|| {
            PortalErr::Capture(ScreenCaptureError::Unsupported(
                "session D-Bus unique name cannot form a portal request path".into(),
            ))
        })?;

        // Subscribe to the full `Request::Response` namespace for `self.owner` before invoking
        // `method` so fast responses — including on non-predicted paths returned by portals that
        // ignore `handle_token` — are buffered with no post-call subscription race.
        let response_sub = self
            .conn
            .subscribe(response_rule(self.owner), RPC_TIMEOUT)
            .map_err(map_pinned_err)?;
        let sub_guard = SubGuard::new(self.conn, response_sub);

        if self.cancel.is_cancelled() {
            return Err(PortalErr::Capture(cancelled_error()));
        }
        let reply = match self.call_raw(SCREENCAST_INTERFACE, method, body) {
            Ok(reply) => reply,
            Err(err @ (Error::Cancelled | Error::TimedOut)) => {
                drop(sub_guard);
                close_handle(self.conn, self.owner, &predicted_path, REQUEST_INTERFACE);
                return Err(map_pinned_err(err));
            }
            Err(err) => {
                if self.drain_session_closed(watch) {
                    return Err(PortalErr::SessionClosed);
                }
                if self.drain_owner_lost() {
                    return Err(PortalErr::Disconnected(disconnected_error()));
                }
                return Err(map_pinned_err(err));
            }
        };
        if reply.header.sender.as_deref() != Some(self.owner) {
            return Err(PortalErr::Disconnected(disconnected_error()));
        }
        let req_path = reply
            .decode_body::<ObjectPath>()
            .map_err(map_pinned_err)?
            .into_inner();
        if !is_request_path_in_namespace(&req_path) {
            drop(sub_guard);
            close_handle(self.conn, self.owner, &req_path, REQUEST_INTERFACE);
            return Err(PortalErr::Capture(ScreenCaptureError::Backend(
                "screen cast portal returned request path outside request namespace".into(),
            )));
        }

        let result = self.wait_response(sub_guard.id(), watch, &req_path, response_timeout);
        drop(sub_guard);
        match result {
            Ok((code, results)) => {
                map_response_code(code).map_err(PortalErr::Capture)?;
                Ok(results)
            }
            Err(err) => {
                if !err.is_disconnected() {
                    close_handle(self.conn, self.owner, &req_path, REQUEST_INTERFACE);
                }
                Err(err)
            }
        }
    }

    fn read_u32_prop(&self, prop: &str) -> Result<Option<u32>, ScreenCaptureError> {
        if self.cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        match self
            .call_raw(PROPERTIES_INTERFACE, "Get", &(SCREENCAST_INTERFACE, prop))
            .and_then(|msg| msg.decode_body::<Value>())
        {
            Ok(val) => Ok(val.as_u32()),
            Err(Error::Cancelled) => Err(cancelled_error()),
            Err(ref err) if err.is_disconnect() || is_owner_missing_error(err) => {
                Err(disconnected_error())
            }
            Err(ref err)
                if matches!(
                    err.error_name(),
                    Some(
                        fdo::ERR_UNKNOWN_PROPERTY | fdo::ERR_NOT_SUPPORTED | fdo::ERR_INVALID_ARGS
                    )
                ) =>
            {
                Ok(None)
            }
            Err(err) if err.error_name().is_some_and(is_unavailable_error_name) => {
                Err(map_dbus_err(err))
            }
            Err(_) => Ok(None),
        }
    }
}

/// Parses `session_handle` (`s` per spec, also accepting `o`) from `CreateSession`'s `results`.
pub(in crate::screen) fn parse_session_handle(
    results: &VarDict,
) -> Result<ObjectPath, ScreenCaptureError> {
    let value = results.get("session_handle").ok_or_else(|| {
        ScreenCaptureError::Backend(
            "screen cast portal CreateSession response missing session_handle".into(),
        )
    })?;
    let raw = value
        .as_str()
        .or_else(|| value.as_object_path().map(ObjectPath::as_str))
        .ok_or_else(|| {
            ScreenCaptureError::Backend(
                "screen cast portal session_handle had unexpected type".into(),
            )
        })?;
    if !is_valid_session_handle(raw) {
        return Err(ScreenCaptureError::Backend(
            "screen cast portal returned invalid session_handle".into(),
        ));
    }
    ObjectPath::new(raw).map_err(|_| {
        ScreenCaptureError::Backend("screen cast portal returned invalid session_handle".into())
    })
}

/// Parses the first PipeWire `node_id` from `Start`'s `streams: a(ua{sv})` response entry.
pub(in crate::screen) fn parse_streams_node_id(
    results: &VarDict,
) -> Result<u32, ScreenCaptureError> {
    let value = results.get("streams").ok_or_else(|| {
        ScreenCaptureError::Backend("screen cast portal Start response missing streams".into())
    })?;
    let (_sig, items) = value.as_array().ok_or_else(|| {
        ScreenCaptureError::Backend("screen cast portal streams had unexpected type".into())
    })?;
    let shapes: Vec<StreamTupleShape> = items
        .iter()
        .map(|item| match item.as_struct() {
            Some(fields) => match fields.first().and_then(Value::as_u32) {
                Some(id) => StreamTupleShape::NodeId(id),
                None => StreamTupleShape::MissingOrWrongField,
            },
            None => StreamTupleShape::NotAStruct,
        })
        .collect();
    extract_first_stream_node_id(&shapes)
}

/// Runs the full `org.freedesktop.portal.ScreenCast` handshake and returns the active session
/// alongside the owned PipeWire remote file descriptor (`F_DUPFD_CLOEXEC`).
pub(super) fn open(
    show_cursor: bool,
    cancel: &CancelToken,
) -> Result<(PortalSession, OwnedFd), ScreenCaptureError> {
    if cancel.is_cancelled() {
        return Err(cancelled_error());
    }
    let conn = Connection::session_timeout(RPC_TIMEOUT).map_err(|err| {
        ScreenCaptureError::Unsupported(format!("session D-Bus is unavailable: {err}"))
    })?;
    if !conn.unix_fd_supported() {
        return Err(ScreenCaptureError::Unsupported(
            "session D-Bus connection does not support Unix file descriptor passing".into(),
        ));
    }

    // Subscribe to `NameOwnerChanged` before resolving the portal's unique owner so an exit or
    // ownership transfer immediately after `GetNameOwner` is never missed.
    let mut owner_guard = subscribe_optional_owner(&conn).map_err(PortalErr::into_capture)?;
    let owner_sub = owner_guard.as_ref().map(SubGuard::id);
    let portal_owner = resolve_portal_owner(&conn, cancel)?;
    let ctx = PortalCtx {
        conn: &conn,
        owner: &portal_owner,
        owner_sub,
        cancel,
    };
    if ctx.drain_owner_lost() {
        return Err(disconnected_error());
    }

    let source_types = select_source_types(ctx.read_u32_prop("AvailableSourceTypes")?)?;
    let cursor_mode = select_cursor_mode(show_cursor, ctx.read_u32_prop("AvailableCursorModes")?);

    let (create_tok, session_tok) = (next_handle_token("create"), next_handle_token("session"));
    let create_opts = HashMap::from([
        ("handle_token", Value::from(create_tok.as_str())),
        ("session_handle_token", Value::from(session_tok.as_str())),
    ]);
    let create_results = ctx
        .request(
            None,
            &create_tok,
            "CreateSession",
            &(create_opts,),
            Some(RPC_TIMEOUT),
        )
        .map_err(PortalErr::into_capture)?;
    let session_path = parse_session_handle(&create_results)?;

    let mut session_guard = SessionCloseGuard {
        conn: &conn,
        owner: &portal_owner,
        path: Some(session_path.clone()),
        skip_close: false,
    };
    let mut closed_guard = SubGuard::new(
        &conn,
        conn.subscribe(
            session_closed_rule(&portal_owner, &session_path),
            RPC_TIMEOUT,
        )
        .map_err(|err| session_guard.fail(map_pinned_err(err)))?,
    );
    let watch = Some(SessionWatch {
        sub: closed_guard.id(),
        path: &session_path,
    });

    let select_token = next_handle_token("select");
    let mut select_opts = HashMap::from([
        ("handle_token", Value::from(select_token.as_str())),
        ("types", Value::from(source_types)),
        ("multiple", Value::from(false)),
    ]);
    if let Some(mode) = cursor_mode {
        select_opts.insert("cursor_mode", Value::from(mode));
    }
    ctx.request(
        watch,
        &select_token,
        "SelectSources",
        &(&session_path, select_opts),
        Some(RPC_TIMEOUT),
    )
    .map_err(|err| session_guard.fail(err))?;

    let start_tok = next_handle_token("start");
    let start_opts = HashMap::from([("handle_token", Value::from(start_tok.as_str()))]);
    let start_results = ctx
        .request(
            watch,
            &start_tok,
            "Start",
            &(&session_path, "", start_opts),
            None,
        )
        .map_err(|err| session_guard.fail(err))?;
    let node_id = parse_streams_node_id(&start_results)?;

    if cancel.is_cancelled() {
        return Err(cancelled_error());
    }
    if ctx.drain_session_closed(watch) {
        return Err(session_guard.fail(PortalErr::SessionClosed));
    }
    if ctx.drain_owner_lost() {
        return Err(session_guard.fail(PortalErr::Disconnected(disconnected_error())));
    }
    let remote_opts: HashMap<&str, Value> = HashMap::new();
    let fd: OwnedFd = ctx
        .call_raw(
            SCREENCAST_INTERFACE,
            "OpenPipeWireRemote",
            &(&session_path, remote_opts),
        )
        .and_then(|msg| msg.decode_body())
        .map_err(|err| {
            let mapped = if ctx.drain_session_closed(watch) {
                PortalErr::SessionClosed
            } else {
                map_pinned_err(err)
            };
            session_guard.fail(mapped)
        })?;

    let closed_sub = closed_guard.take();
    let owner_sub = owner_guard.as_mut().map(SubGuard::take);
    drop(owner_guard);
    drop(closed_guard);
    session_guard.disarm();
    drop(session_guard);

    Ok((
        PortalSession {
            conn,
            portal_owner,
            session_path,
            closed_sub,
            owner_sub,
            node_id,
            remotely_closed: false,
        },
        fd,
    ))
}
