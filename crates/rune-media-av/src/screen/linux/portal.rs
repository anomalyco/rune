//! Synchronous `org.freedesktop.portal.ScreenCast` client over `rune-dbus`.
//!
//! Runs strictly on the dedicated screen-capture worker thread. Every `Request` method subscribes
//! to its predicted `org.freedesktop.portal.Request::Response` signal (and `NameOwnerChanged` for
//! the portal name) before issuing the RPC so fast responses are never missed, and listens to a
//! pollable [`CancelToken`] wakeup FD so `ScreenCapture::stop` and `Drop` abort immediately
//! without blocking the caller thread.

#![forbid(unsafe_code)]

use super::{
    DBUS_NAME, DBUS_PATH, PORTAL_DEST, PORTAL_PATH, REQUEST_INTERFACE, SCREENCAST_INTERFACE,
    SESSION_INTERFACE, StreamTupleShape, classify_dbus_error, extract_first_stream_node_id,
    is_unavailable_error_name, is_valid_session_handle, map_response_code, next_handle_token,
    portal_owner_lost, request_path, select_cursor_mode, select_source_types,
};
use crate::screen::ScreenCaptureError;
use rune_dbus::{
    Connection, EncodeBody, Error, MatchRule, ObjectPath, PollSource, SubscriptionId, Value,
    VarDict, Wakeup, fdo, poll_until,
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
    session_path: ObjectPath,
    closed_sub: Option<SubscriptionId>,
    owner_sub: Option<SubscriptionId>,
    active_owner: Option<String>,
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
        if let Some(sub) = self.closed_sub
            && self.conn.try_next_signal(sub).is_some()
        {
            self.remotely_closed = true;
            return Some(ScreenCaptureError::Cancelled(
                "screen capture was stopped by the system".into(),
            ));
        }
        if drain_owner_lost(&self.conn, self.owner_sub, self.active_owner.as_deref()) {
            self.remotely_closed = true;
            return Some(disconnected_error());
        }
        None
    }
}

impl Drop for PortalSession {
    fn drop(&mut self) {
        if let Some(sub) = self.closed_sub.take() {
            self.conn.unsubscribe(sub);
        }
        if let Some(sub) = self.owner_sub.take() {
            self.conn.unsubscribe(sub);
        }
        if !self.remotely_closed && !self.conn.is_closed() {
            close_session(&self.conn, &self.session_path);
        }
    }
}

enum PortalErr {
    Capture(ScreenCaptureError),
    Disconnected(ScreenCaptureError),
}

impl PortalErr {
    fn into_capture(self) -> ScreenCaptureError {
        match self {
            Self::Capture(err) | Self::Disconnected(err) => err,
        }
    }

    fn is_disconnected(&self) -> bool {
        matches!(self, Self::Disconnected(_))
    }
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

    fn replace(&mut self, next: SubscriptionId) {
        if let Some(prev) = self.sub.replace(next) {
            self.conn.unsubscribe(prev);
        }
    }

    fn take(&mut self) -> Option<SubscriptionId> {
        self.sub.take()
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
    path: Option<ObjectPath>,
    disconnected: bool,
}

impl SessionCloseGuard<'_> {
    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for SessionCloseGuard<'_> {
    fn drop(&mut self) {
        if let Some(path) = self.path.take()
            && !self.disconnected
            && !self.conn.is_closed()
        {
            close_session(self.conn, &path);
        }
    }
}

fn cancelled_error() -> ScreenCaptureError {
    ScreenCaptureError::Cancelled("screen capture was cancelled".into())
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

fn map_portal_err(err: Error) -> PortalErr {
    if err.is_disconnect() {
        PortalErr::Disconnected(disconnected_error())
    } else {
        PortalErr::Capture(map_dbus_err(err))
    }
}

fn response_rule(req_path: &str) -> MatchRule {
    MatchRule::signal()
        .sender(PORTAL_DEST)
        .path(req_path)
        .interface(REQUEST_INTERFACE)
        .member("Response")
}

fn session_closed_rule(session_path: &str) -> MatchRule {
    MatchRule::signal()
        .sender(PORTAL_DEST)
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

fn close_request(conn: &Connection, req_path: &str) {
    if conn.is_closed() {
        return;
    }
    conn.call::<_, ()>(
        Some(PORTAL_DEST),
        req_path,
        Some(REQUEST_INTERFACE),
        "Close",
        &(),
        CLOSE_TIMEOUT,
    )
    .ok();
}

fn close_session(conn: &Connection, session_path: &ObjectPath) {
    if conn.is_closed() {
        return;
    }
    conn.call::<_, ()>(
        Some(PORTAL_DEST),
        session_path.as_str(),
        Some(SESSION_INTERFACE),
        "Close",
        &(),
        CLOSE_TIMEOUT,
    )
    .ok();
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

fn drain_owner_lost(
    conn: &Connection,
    owner_sub: Option<SubscriptionId>,
    active_owner: Option<&str>,
) -> bool {
    let Some(owner_sub) = owner_sub else {
        return false;
    };
    while let Some(msg) = conn.try_next_signal(owner_sub) {
        if let Ok((name, old_owner, new_owner)) = msg.decode_body::<(String, String, String)>()
            && portal_owner_lost(
                active_owner,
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

fn wait_response(
    conn: &Connection,
    response_sub: SubscriptionId,
    owner_sub: Option<SubscriptionId>,
    active_owner: Option<&str>,
    timeout: Option<Duration>,
    cancel: &CancelToken,
) -> Result<(u32, VarDict), PortalErr> {
    let deadline = timeout.and_then(|t| rune_core::time::now().checked_add(t));
    loop {
        if cancel.is_cancelled() {
            return Err(PortalErr::Capture(cancelled_error()));
        }
        if let Some(message) = conn.try_next_signal(response_sub) {
            return message
                .decode_body::<(u32, VarDict)>()
                .map_err(map_portal_err);
        }
        if drain_owner_lost(conn, owner_sub, active_owner) {
            return Err(PortalErr::Disconnected(disconnected_error()));
        }
        conn.pump_incoming().map_err(map_portal_err)?;
        if let Some(message) = conn.try_next_signal(response_sub) {
            return message
                .decode_body::<(u32, VarDict)>()
                .map_err(map_portal_err);
        }
        if drain_owner_lost(conn, owner_sub, active_owner) {
            return Err(PortalErr::Disconnected(disconnected_error()));
        }
        if cancel.is_cancelled() {
            return Err(PortalErr::Capture(cancelled_error()));
        }
        let mut sources = [
            PollSource::read(conn.as_fd()),
            PollSource::read(cancel.as_fd()),
        ];
        let ready = poll_until(&mut sources, deadline).map_err(map_portal_err)?;
        if !ready {
            return Err(PortalErr::Capture(ScreenCaptureError::Backend(
                "screen cast portal request timed out".into(),
            )));
        }
        if sources[1].is_readable() || cancel.is_cancelled() {
            return Err(PortalErr::Capture(cancelled_error()));
        }
    }
}

fn portal_request<B: EncodeBody>(
    conn: &Connection,
    token: &str,
    method: &str,
    body: &B,
    response_timeout: Option<Duration>,
    cancel: &CancelToken,
) -> Result<(VarDict, Option<String>), PortalErr> {
    if cancel.is_cancelled() {
        return Err(PortalErr::Capture(cancelled_error()));
    }
    let unique = conn.unique_name().ok_or_else(|| {
        PortalErr::Capture(ScreenCaptureError::Unsupported(
            "session D-Bus connection has no unique bus name".into(),
        ))
    })?;
    let mut req_path = request_path(unique, token).ok_or_else(|| {
        PortalErr::Capture(ScreenCaptureError::Unsupported(
            "session D-Bus unique name cannot form a portal request path".into(),
        ))
    })?;

    // Subscribe to `Request::Response` and `NameOwnerChanged` before invoking `method` so fast
    // responses or portal crashes emitted before the method reply returns are never lost.
    let initial_sub = conn
        .subscribe(response_rule(&req_path), RPC_TIMEOUT)
        .map_err(map_portal_err)?;
    let mut sub_guard = SubGuard::new(conn, initial_sub);
    let owner_guard = subscribe_optional_owner(conn)?;

    if cancel.is_cancelled() {
        return Err(PortalErr::Capture(cancelled_error()));
    }
    let reply = match conn.call_message_with_options(
        Some(PORTAL_DEST),
        PORTAL_PATH,
        Some(SCREENCAST_INTERFACE),
        method,
        body,
        RPC_TIMEOUT,
        Some(cancel.as_fd()),
        false,
    ) {
        Ok(reply) => reply,
        Err(err @ (Error::Cancelled | Error::TimedOut)) => {
            drop(owner_guard);
            drop(sub_guard);
            close_request(conn, &req_path);
            return Err(map_portal_err(err));
        }
        Err(err) => return Err(map_portal_err(err)),
    };
    let handle: ObjectPath = reply.decode_body().map_err(map_portal_err)?;
    let active_owner = reply.header.sender.clone();

    if handle.as_str() != req_path {
        req_path = handle.into_inner();
        if cancel.is_cancelled() {
            drop(owner_guard);
            drop(sub_guard);
            close_request(conn, &req_path);
            return Err(PortalErr::Capture(cancelled_error()));
        }
        let fallback_sub = match conn.subscribe(response_rule(&req_path), RPC_TIMEOUT) {
            Ok(sub) => sub,
            Err(err) => {
                drop(owner_guard);
                drop(sub_guard);
                let mapped = map_portal_err(err);
                if !mapped.is_disconnected() {
                    close_request(conn, &req_path);
                }
                return Err(mapped);
            }
        };
        sub_guard.replace(fallback_sub);
    }

    let result = wait_response(
        conn,
        sub_guard.id(),
        owner_guard.as_ref().map(SubGuard::id),
        active_owner.as_deref(),
        response_timeout,
        cancel,
    );
    drop(sub_guard);
    drop(owner_guard);
    match result {
        Ok((code, results)) => {
            map_response_code(code).map_err(PortalErr::Capture)?;
            Ok((results, active_owner))
        }
        Err(err) => {
            if !err.is_disconnected() {
                close_request(conn, &req_path);
            }
            Err(err)
        }
    }
}

fn read_optional_u32_prop(
    conn: &Connection,
    prop: &str,
    cancel: &CancelToken,
) -> Result<Option<u32>, ScreenCaptureError> {
    if cancel.is_cancelled() {
        return Err(cancelled_error());
    }
    match conn.call_with_options::<_, Value>(
        Some(PORTAL_DEST),
        PORTAL_PATH,
        Some(PROPERTIES_INTERFACE),
        "Get",
        &(SCREENCAST_INTERFACE, prop),
        RPC_TIMEOUT,
        Some(cancel.as_fd()),
        false,
    ) {
        Ok(val) => Ok(val.as_u32()),
        Err(Error::Cancelled) => Err(cancelled_error()),
        Err(ref err)
            if matches!(
                err.error_name(),
                Some(fdo::ERR_UNKNOWN_PROPERTY | fdo::ERR_NOT_SUPPORTED | fdo::ERR_INVALID_ARGS)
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

    let available_types = read_optional_u32_prop(&conn, "AvailableSourceTypes", cancel)?;
    let source_types = select_source_types(available_types)?;
    let available_cursors = read_optional_u32_prop(&conn, "AvailableCursorModes", cancel)?;
    let cursor_mode = select_cursor_mode(show_cursor, available_cursors);

    let create_token = next_handle_token("create");
    let session_token = next_handle_token("session");
    let mut create_opts: HashMap<&str, Value> = HashMap::new();
    create_opts.insert("handle_token", Value::from(create_token.as_str()));
    create_opts.insert("session_handle_token", Value::from(session_token.as_str()));
    let (create_results, create_owner) = portal_request(
        &conn,
        &create_token,
        "CreateSession",
        &(create_opts,),
        Some(RPC_TIMEOUT),
        cancel,
    )
    .map_err(PortalErr::into_capture)?;
    let session_path = parse_session_handle(&create_results)?;

    let mut session_guard = SessionCloseGuard {
        conn: &conn,
        path: Some(session_path.clone()),
        disconnected: false,
    };
    let mut closed_guard = conn
        .subscribe(session_closed_rule(session_path.as_str()), RPC_TIMEOUT)
        .ok()
        .map(|sub| SubGuard::new(&conn, sub));
    let mut owner_guard = match subscribe_optional_owner(&conn) {
        Ok(guard) => guard,
        Err(err) => {
            session_guard.disconnected = err.is_disconnected();
            return Err(err.into_capture());
        }
    };

    let select_token = next_handle_token("select");
    let mut select_opts: HashMap<&str, Value> = HashMap::new();
    select_opts.insert("handle_token", Value::from(select_token.as_str()));
    select_opts.insert("types", Value::from(source_types));
    select_opts.insert("multiple", Value::from(false));
    if let Some(mode) = cursor_mode {
        select_opts.insert("cursor_mode", Value::from(mode));
    }
    if let Err(err) = portal_request(
        &conn,
        &select_token,
        "SelectSources",
        &(&session_path, select_opts),
        Some(RPC_TIMEOUT),
        cancel,
    ) {
        session_guard.disconnected = err.is_disconnected();
        return Err(err.into_capture());
    }

    let start_token = next_handle_token("start");
    let mut start_opts: HashMap<&str, Value> = HashMap::new();
    start_opts.insert("handle_token", Value::from(start_token.as_str()));
    let (start_results, start_owner) = match portal_request(
        &conn,
        &start_token,
        "Start",
        &(&session_path, "", start_opts),
        None,
        cancel,
    ) {
        Ok(pair) => pair,
        Err(err) => {
            session_guard.disconnected = err.is_disconnected();
            return Err(err.into_capture());
        }
    };
    let node_id = parse_streams_node_id(&start_results)?;

    if cancel.is_cancelled() {
        return Err(cancelled_error());
    }
    let remote_opts: HashMap<&str, Value> = HashMap::new();
    let fd: OwnedFd = conn
        .call_with_options(
            Some(PORTAL_DEST),
            PORTAL_PATH,
            Some(SCREENCAST_INTERFACE),
            "OpenPipeWireRemote",
            &(&session_path, remote_opts),
            RPC_TIMEOUT,
            Some(cancel.as_fd()),
            false,
        )
        .map_err(|err| {
            session_guard.disconnected = err.is_disconnect();
            map_dbus_err(err)
        })?;

    let closed_sub = closed_guard.as_mut().and_then(SubGuard::take);
    let owner_sub = owner_guard.as_mut().and_then(SubGuard::take);
    drop(owner_guard);
    drop(closed_guard);
    session_guard.disarm();
    drop(session_guard);

    Ok((
        PortalSession {
            conn,
            session_path,
            closed_sub,
            owner_sub,
            active_owner: start_owner.or(create_owner),
            node_id,
            remotely_closed: false,
        },
        fd,
    ))
}
