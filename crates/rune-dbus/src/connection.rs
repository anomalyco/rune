//! Synchronous D-Bus [`Connection`] with signal subscriptions, bidirectional `SCM_RIGHTS` FD
//! transfer, and bounded re-entrant [`ObjectServer`] dispatch during [`Connection::call`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_core::time::{Instant, now};

use crate::address::Address;
use crate::auth;
use crate::decode::DecodeBody;
use crate::encode::{EncodeBody, EncodedBody, wipe_bytes};
use crate::error::{Error, MethodError, Result};
use crate::match_rule::MatchRule;
use crate::message::{Message, MessageFlags, MessageType};
use crate::poll::{PollSource, Wakeup, poll_until};
use crate::server::{Interface, ObjectServer, dispatch_method_call};
use crate::sys::{self, POLLOUT, PollEntry};
use crate::value::{Value, VarDict};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SUBSCRIPTION_QUEUE: usize = 1024;
const MAX_DISPATCH_DEPTH: usize = 16;
const MAX_METHOD_CALL_BATCH: usize = 64;
const DBUS_DEST: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const DBUS_IFACE: &str = "org.freedesktop.DBus";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";

/// Opaque handle returned by [`Connection::subscribe`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SubscriptionId(u64);

/// Explicit incremental frame reader state machine (zero over-read across message boundaries).
enum FrameReadState {
    HeaderPrefix { buf: [u8; 16], filled: usize },
    FrameBody { buf: Vec<u8>, filled: usize, total_len: usize },
}

struct SubscriptionEntry {
    rule: MatchRule,
    queue: VecDeque<Message>,
}

struct ReaderState {
    frame: FrameReadState,
    pending_fds: VecDeque<OwnedFd>,
    in_flight: HashSet<u32>,
    pending_replies: HashMap<u32, Message>,
    subscriptions: HashMap<u64, SubscriptionEntry>,
    next_sub_id: u64,
}

impl ReaderState {
    fn new() -> Self {
        Self {
            frame: FrameReadState::HeaderPrefix { buf: [0u8; 16], filled: 0 },
            pending_fds: VecDeque::new(),
            in_flight: HashSet::new(),
            pending_replies: HashMap::new(),
            subscriptions: HashMap::new(),
            next_sub_id: 1,
        }
    }
}

struct ConnectionInner {
    stream: UnixStream,
    unique_name: Option<String>,
    unix_fd: bool,
    next_serial: AtomicU32,
    closed: AtomicBool,
    dispatch_depth: AtomicUsize,
    reply_wakeup: Wakeup,
    write_lock: Mutex<()>,
    reader: Mutex<ReaderState>,
    object_server: Mutex<ObjectServer>,
}

/// Cloneable synchronous D-Bus connection with zero hidden background threads.
#[derive(Clone)]
pub struct Connection {
    inner: Arc<ConnectionInner>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("unique_name", &self.inner.unique_name)
            .field("unix_fd", &self.inner.unix_fd)
            .finish_non_exhaustive()
    }
}

struct InFlightGuard<'a> {
    conn: &'a Connection,
    serial: u32,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let mut reader = self.conn.inner.reader.lock().unwrap();
        reader.in_flight.remove(&self.serial);
        reader.pending_replies.remove(&self.serial);
    }
}

struct DispatchDepthGuard<'a> {
    depth: &'a AtomicUsize,
}

impl Drop for DispatchDepthGuard<'_> {
    fn drop(&mut self) {
        self.depth.fetch_sub(1, Ordering::Release);
    }
}

impl Connection {
    pub fn session() -> Result<Self> {
        Self::session_timeout(DEFAULT_TIMEOUT)
    }

    pub fn session_timeout(timeout: Duration) -> Result<Self> {
        let addr = Address::session()?;
        Self::connect_addr(&addr, timeout)
    }

    pub fn system() -> Result<Self> {
        Self::system_timeout(DEFAULT_TIMEOUT)
    }

    pub fn system_timeout(timeout: Duration) -> Result<Self> {
        let addr = Address::system()?;
        Self::connect_addr(&addr, timeout)
    }

    pub fn connect_address(address: &str, timeout: Duration) -> Result<Self> {
        let addr = Address::parse(address)?;
        Self::connect_addr(&addr, timeout)
    }

    fn connect_addr(addr: &Address, timeout: Duration) -> Result<Self> {
        let deadline = now() + timeout;
        let stream = addr.connect(deadline)?;
        let auth_res = auth::authenticate(stream.as_fd(), sys::geteuid(), deadline)?;
        let conn = Self::from_parts(stream, None, auth_res.unix_fd)?;
        let rem = deadline.saturating_duration_since(now());
        let unique: String = conn.call(
            Some(DBUS_DEST),
            DBUS_PATH,
            Some(DBUS_IFACE),
            "Hello",
            &(),
            rem,
        )?;
        Ok(Self::with_unique_name(conn, unique))
    }

    /// Wraps an already-authenticated `UnixStream` (peer-to-peer or test socketpair).
    #[cfg(test)]
    pub(crate) fn from_test_stream(
        stream: UnixStream,
        unique_name: Option<String>,
        unix_fd: bool,
    ) -> Result<Self> {
        stream.set_nonblocking(true)?;
        Self::from_parts(stream, unique_name, unix_fd)
    }

    fn from_parts(stream: UnixStream, unique_name: Option<String>, unix_fd: bool) -> Result<Self> {
        Ok(Self {
            inner: Arc::new(ConnectionInner {
                stream,
                unique_name,
                unix_fd,
                next_serial: AtomicU32::new(1),
                closed: AtomicBool::new(false),
                dispatch_depth: AtomicUsize::new(0),
                reply_wakeup: Wakeup::new()?,
                write_lock: Mutex::new(()),
                reader: Mutex::new(ReaderState::new()),
                object_server: Mutex::new(ObjectServer::new()),
            }),
        })
    }

    fn with_unique_name(conn: Self, unique_name: String) -> Self {
        let inner = Arc::try_unwrap(conn.inner).ok().expect("unique connection during Hello");
        Self {
            inner: Arc::new(ConnectionInner {
                unique_name: Some(unique_name),
                ..inner
            }),
        }
    }

    pub fn unique_name(&self) -> Option<&str> {
        self.inner.unique_name.as_deref()
    }

    pub fn unix_fd_supported(&self) -> bool {
        self.inner.unix_fd
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.inner.stream.as_fd()
    }

    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        self.inner.reply_wakeup.wake();
        drop(self.inner.stream.shutdown(std::net::Shutdown::Both));
    }

    pub(crate) fn next_serial(&self) -> u32 {
        loop {
            let s = self.inner.next_serial.fetch_add(1, Ordering::Relaxed);
            if s != 0 {
                return s;
            }
        }
    }

    /// Synchronous RPC call with timeout. While waiting for `reply_serial`, incoming signals are
    /// buffered into matching subscriptions and incoming `METHOD_CALL`s are dispatched through the
    /// connection's [`ObjectServer`] (up to `MAX_DISPATCH_DEPTH`) to prevent re-entrant deadlocks.
    pub fn call<Args: EncodeBody, Reply: DecodeBody>(
        &self,
        destination: Option<&str>,
        path: &str,
        interface: Option<&str>,
        member: &str,
        args: &Args,
        timeout: Duration,
    ) -> Result<Reply> {
        self.call_with_options(destination, path, interface, member, args, timeout, None, false)
    }

    /// Like [`Self::call`], with an optional cancellation wakeup FD and zeroize-on-drop buffers
    /// for sensitive payloads such as Secret Service credentials.
    pub fn call_with_options<Args: EncodeBody, Reply: DecodeBody>(
        &self,
        destination: Option<&str>,
        path: &str,
        interface: Option<&str>,
        member: &str,
        args: &Args,
        timeout: Duration,
        cancel_fd: Option<BorrowedFd<'_>>,
        zeroize_buffers: bool,
    ) -> Result<Reply> {
        let encoded = if zeroize_buffers {
            EncodedBody::encode_sensitive(args)?
        } else {
            EncodedBody::encode(args)?
        };
        let serial = self.next_serial();
        let msg = Message::method_call_encoded(
            serial,
            destination,
            path,
            interface,
            member,
            MessageFlags::NONE,
            encoded,
        )?;
        let _guard = {
            let mut reader = self.inner.reader.lock().unwrap();
            reader.in_flight.insert(serial);
            InFlightGuard { conn: self, serial }
        };
        let deadline = now() + timeout;
        self.send_message_deadline(&msg, deadline, zeroize_buffers)?;

        let mut reply = loop {
            if let Some(reply) = self.take_reply(serial) {
                break reply;
            }
            let (found, method_calls) = self.read_and_route(Some(serial))?;
            if let Some(reply) = found {
                for call_msg in method_calls {
                    self.dispatch_incoming_call(&call_msg);
                }
                break reply;
            }
            if !method_calls.is_empty() {
                for call_msg in method_calls {
                    self.dispatch_incoming_call(&call_msg);
                }
                // Re-check `pending_replies` immediately before polling: a nested `Connection::call`
                // inside the re-entrant handler may already have read our reply from the socket.
                if let Some(reply) = self.take_reply(serial) {
                    break reply;
                }
                continue;
            }
            // Clear `reply_wakeup` BEFORE final `pending_replies` check to prevent lost wakeups
            // when another thread routes our reply concurrently.
            self.inner.reply_wakeup.clear();
            if let Some(reply) = self.take_reply(serial) {
                break reply;
            }
            if self.is_closed() {
                return Err(Error::Io(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "D-Bus connection closed",
                )));
            }
            let mut sources = [
                PollSource::read(self.as_fd()),
                PollSource::read(self.inner.reply_wakeup.as_fd()),
                PollSource::optional_read(cancel_fd),
            ];
            let active = if cancel_fd.is_some() { 3 } else { 2 };
            let ready = poll_until(&mut sources[..active], Some(deadline))?;
            if !ready {
                return Err(Error::TimedOut);
            }
            if active == 3 && sources[2].is_readable() {
                return Err(Error::Cancelled);
            }
            if sources[1].is_readable() && !self.inner.reader.lock().unwrap().pending_replies.is_empty() {
                self.inner.reply_wakeup.wake();
            }
        };

        if zeroize_buffers {
            reply.set_zeroize(true);
        }
        if reply.header.msg_type == MessageType::Error {
            return Err(reply.into_method_error());
        }
        reply.decode_body()
    }

    /// Sends a one-way `METHOD_CALL` with `NO_REPLY_EXPECTED`.
    pub fn call_noreply<Args: EncodeBody>(
        &self,
        destination: Option<&str>,
        path: &str,
        interface: Option<&str>,
        member: &str,
        args: &Args,
    ) -> Result<()> {
        let serial = self.next_serial();
        let msg = Message::method_call(
            serial,
            destination,
            path,
            interface,
            member,
            MessageFlags::NO_REPLY_EXPECTED,
            args,
        )?;
        self.send_message(&msg)
    }

    /// Reads a property via `org.freedesktop.DBus.Properties.Get(interface, property)`.
    pub fn get_property<T: TryFrom<Value>>(
        &self,
        destination: &str,
        path: &str,
        interface: &str,
        property: &str,
        timeout: Duration,
    ) -> Result<T> {
        let val: Value = self.call(
            Some(destination),
            path,
            Some(PROPERTIES_IFACE),
            "Get",
            &(interface, property),
            timeout,
        )?;
        T::try_from(val).map_err(|_| {
            Error::Protocol(format!("property {interface}.{property} had unexpected type"))
        })
    }

    /// Sets a property via `org.freedesktop.DBus.Properties.Set(interface, property, value)`.
    pub fn set_property(
        &self,
        destination: &str,
        path: &str,
        interface: &str,
        property: &str,
        value: Value,
        timeout: Duration,
    ) -> Result<()> {
        self.call(
            Some(destination),
            path,
            Some(PROPERTIES_IFACE),
            "Set",
            &(interface, property, value),
            timeout,
        )
    }

    /// Emits a D-Bus `SIGNAL` message.
    pub fn emit_signal<Args: EncodeBody>(
        &self,
        destination: Option<&str>,
        path: &str,
        interface: &str,
        member: &str,
        args: &Args,
    ) -> Result<()> {
        let serial = self.next_serial();
        let msg = Message::signal(serial, destination, path, interface, member, args)?;
        self.send_message(&msg)
    }

    /// Emits `org.freedesktop.DBus.Properties::PropertiesChanged`.
    pub fn emit_properties_changed(
        &self,
        path: &str,
        interface: &str,
        changed: VarDict,
        invalidated: &[&str],
    ) -> Result<()> {
        self.emit_signal(
            None,
            path,
            PROPERTIES_IFACE,
            "PropertiesChanged",
            &(interface, changed, invalidated),
        )
    }

    /// Calls `org.freedesktop.DBus.RequestName(name, flags)`.
    pub fn request_name(&self, name: &str, flags: u32, timeout: Duration) -> Result<u32> {
        self.call(Some(DBUS_DEST), DBUS_PATH, Some(DBUS_IFACE), "RequestName", &(name, flags), timeout)
    }

    /// Calls `org.freedesktop.DBus.ReleaseName(name)`.
    pub fn release_name(&self, name: &str, timeout: Duration) -> Result<u32> {
        self.call(Some(DBUS_DEST), DBUS_PATH, Some(DBUS_IFACE), "ReleaseName", &(name,), timeout)
    }

    /// Calls `org.freedesktop.DBus.NameHasOwner(name)`.
    pub fn name_has_owner(&self, name: &str, timeout: Duration) -> Result<bool> {
        self.call(Some(DBUS_DEST), DBUS_PATH, Some(DBUS_IFACE), "NameHasOwner", &(name,), timeout)
    }

    /// Subscribes to signals matching `rule`, calling `AddMatch` on bus daemon connections.
    pub fn subscribe(&self, rule: MatchRule, timeout: Duration) -> Result<SubscriptionId> {
        let rule_str = rule.to_rule_string();
        let id = {
            let mut reader = self.inner.reader.lock().unwrap();
            let id = reader.next_sub_id;
            reader.next_sub_id += 1;
            reader.subscriptions.insert(id, SubscriptionEntry { rule, queue: VecDeque::new() });
            id
        };
        if self.inner.unique_name.is_some()
            && let Err(err) = self.call::<_, ()>(
                Some(DBUS_DEST),
                DBUS_PATH,
                Some(DBUS_IFACE),
                "AddMatch",
                &(rule_str,),
                timeout,
            )
        {
            self.inner.reader.lock().unwrap().subscriptions.remove(&id);
            return Err(err);
        }
        Ok(SubscriptionId(id))
    }

    /// Removes a signal subscription and sends best-effort `RemoveMatch` on bus connections.
    pub fn unsubscribe(&self, id: SubscriptionId) {
        let removed = self.inner.reader.lock().unwrap().subscriptions.remove(&id.0);
        if let Some(entry) = removed && self.inner.unique_name.is_some() {
            drop(self.call_noreply(
                Some(DBUS_DEST),
                DBUS_PATH,
                Some(DBUS_IFACE),
                "RemoveMatch",
                &(entry.rule.to_rule_string(),),
            ));
        }
    }

    /// Pops the next already-buffered signal for `id`, without blocking.
    pub fn try_next_signal(&self, id: SubscriptionId) -> Option<Message> {
        let mut reader = self.inner.reader.lock().unwrap();
        reader.subscriptions.get_mut(&id.0)?.queue.pop_front()
    }

    /// Waits for the next signal matching `id`, dispatching incoming `METHOD_CALL`s while waiting.
    pub fn wait_signal(
        &self,
        id: SubscriptionId,
        timeout: Option<Duration>,
        cancel_fd: Option<BorrowedFd<'_>>,
    ) -> Result<Message> {
        let deadline = timeout.map(|t| now() + t);
        loop {
            if let Some(sig) = self.try_next_signal(id) {
                return Ok(sig);
            }
            self.pump_incoming()?;
            if let Some(sig) = self.try_next_signal(id) {
                return Ok(sig);
            }
            let mut sources = [
                PollSource::read(self.as_fd()),
                PollSource::optional_read(cancel_fd),
            ];
            let active = if cancel_fd.is_some() { 2 } else { 1 };
            let ready = poll_until(&mut sources[..active], deadline)?;
            if !ready {
                return Err(Error::TimedOut);
            }
            if active == 2 && sources[1].is_readable() {
                return Err(Error::Cancelled);
            }
        }
    }

    /// Non-blocking drain after `poll_until` marks `self.as_fd()` readable: reads up to
    /// `MAX_METHOD_CALL_BATCH` incoming method calls, buffers signals, and dispatches calls.
    pub fn pump_incoming(&self) -> Result<()> {
        let (_, method_calls) = self.read_and_route(None)?;
        for call_msg in method_calls {
            self.dispatch_incoming_call(&call_msg);
        }
        Ok(())
    }

    /// Registers an [`Interface`] on the connection's [`ObjectServer`].
    pub fn serve_at<I: Interface>(&self, path: &str, iface: I) -> bool {
        self.inner.object_server.lock().unwrap().serve_at(path, iface)
    }

    /// Removes an interface registration from the connection's [`ObjectServer`].
    pub fn remove_interface(&self, path: &str, interface_name: &str) -> bool {
        self.inner
            .object_server
            .lock()
            .unwrap()
            .remove_interface(path, interface_name)
    }

    fn dispatch_incoming_call(&self, call_msg: &Message) {
        let prev = self.inner.dispatch_depth.fetch_add(1, Ordering::AcqRel);
        let _guard = DispatchDepthGuard { depth: &self.inner.dispatch_depth };
        if prev >= MAX_DISPATCH_DEPTH {
            if !call_msg.header.flags.contains(MessageFlags::NO_REPLY_EXPECTED) {
                let err = MethodError::limits_exceeded("maximum re-entrant dispatch depth exceeded");
                if let Ok(reply) = Message::error_reply(
                    self.next_serial(),
                    call_msg.header.serial,
                    call_msg.header.sender.as_deref(),
                    &err.name,
                    &err.message,
                ) {
                    drop(self.send_message(&reply));
                }
            }
            return;
        }
        dispatch_method_call(self, call_msg, &self.inner.object_server);
    }

    pub(crate) fn send_message(&self, msg: &Message) -> Result<()> {
        self.send_message_deadline(msg, now() + DEFAULT_TIMEOUT, false)
    }

    pub(crate) fn send_message_deadline(
        &self,
        msg: &Message,
        deadline: Instant,
        zeroize: bool,
    ) -> Result<()> {
        if self.is_closed() {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "D-Bus connection closed",
            )));
        }
        if !msg.fds().is_empty() && !self.inner.unix_fd {
            return Err(Error::Protocol("peer did not negotiate Unix FD passing".into()));
        }
        let mut wire = msg.to_wire_bytes()?;
        let borrowed_fds: Vec<BorrowedFd<'_>> = msg.fds().iter().map(AsFd::as_fd).collect();
        let _write_guard = self.inner.write_lock.lock().unwrap();
        let mut offset = 0usize;
        let mut fds_sent = false;
        let res = loop {
            if offset >= wire.len() {
                break Ok(());
            }
            let fds_slice: &[BorrowedFd<'_>] = if fds_sent { &[] } else { &borrowed_fds };
            match sys::send_with_fds(self.as_fd(), &wire[offset..], fds_slice) {
                Ok(0) => {
                    break Err(Error::Io(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "D-Bus socket closed on write",
                    )));
                }
                Ok(n) => {
                    offset += n;
                    fds_sent = true;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let cur = now();
                    if cur >= deadline {
                        break Err(Error::TimedOut);
                    }
                    let ms = deadline
                        .saturating_duration_since(cur)
                        .as_millis()
                        .clamp(1, i32::MAX as u128) as i32;
                    let mut entry = [PollEntry {
                        fd: self.as_fd().as_raw_fd(),
                        events: POLLOUT,
                        revents: 0,
                    }];
                    match sys::poll_fds(&mut entry, ms) {
                        Ok(0) => break Err(Error::TimedOut),
                        Ok(_) => {}
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                        Err(err) => break Err(Error::Io(err)),
                    }
                }
                Err(e) => break Err(Error::Io(e)),
            }
        };
        if res.is_err() && offset > 0 {
            // A partial frame was already written to the byte stream; poison the connection so
            // subsequent messages can never interleave onto a desynchronized stream.
            self.close();
        }
        if zeroize {
            wipe_bytes(&mut wire);
        }
        res
    }

    fn take_reply(&self, serial: u32) -> Option<Message> {
        self.inner.reader.lock().unwrap().pending_replies.remove(&serial)
    }

    fn read_and_route(&self, wait_serial: Option<u32>) -> Result<(Option<Message>, Vec<Message>)> {
        if self.is_closed() {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "D-Bus connection closed",
            )));
        }
        let mut reader = self.inner.reader.lock().unwrap();
        let mut matched_reply = None;
        let mut method_calls = Vec::new();
        let mut recv_fds = Vec::new();
        let mut wake_other_waiters = false;

        loop {
            if method_calls.len() >= MAX_METHOD_CALL_BATCH {
                break;
            }
            let ReaderState { frame, pending_fds, .. } = &mut *reader;
            let complete_raw = match frame {
                FrameReadState::HeaderPrefix { buf, filled } => {
                    recv_fds.clear();
                    match sys::recv_with_fds(self.as_fd(), &mut buf[*filled..], &mut recv_fds) {
                        Ok(0) => {
                            self.inner.closed.store(true, Ordering::Release);
                            self.inner.reply_wakeup.wake();
                            return Err(Error::Io(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "D-Bus peer closed connection",
                            )));
                        }
                        Ok(n) => {
                            pending_fds.extend(recv_fds.drain(..));
                            *filled += n;
                            if *filled < 16 {
                                continue;
                            }
                            let prefix = *buf;
                            let (_hdr_len, total_len) = Message::parse_frame_lengths(&prefix)?;
                            if total_len == 16 {
                                *frame = FrameReadState::HeaderPrefix { buf: [0u8; 16], filled: 0 };
                                Some(prefix.to_vec())
                            } else {
                                let mut full = vec![0u8; total_len];
                                full[..16].copy_from_slice(&prefix);
                                *frame = FrameReadState::FrameBody { buf: full, filled: 16, total_len };
                                None
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) => return Err(Error::Io(e)),
                    }
                }
                FrameReadState::FrameBody { buf, filled, total_len } => {
                    recv_fds.clear();
                    match sys::recv_with_fds(self.as_fd(), &mut buf[*filled..*total_len], &mut recv_fds) {
                        Ok(0) => {
                            self.inner.closed.store(true, Ordering::Release);
                            self.inner.reply_wakeup.wake();
                            return Err(Error::Io(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "D-Bus peer closed connection mid-frame",
                            )));
                        }
                        Ok(n) => {
                            pending_fds.extend(recv_fds.drain(..));
                            *filled += n;
                            if *filled < *total_len {
                                continue;
                            }
                            let raw = core::mem::take(buf);
                            *frame = FrameReadState::HeaderPrefix { buf: [0u8; 16], filled: 0 };
                            Some(raw)
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) => return Err(Error::Io(e)),
                    }
                }
            };

            if let Some(raw) = complete_raw {
                let (hdr, _, _) = Message::parse_header(&raw)?;
                let need_fds = hdr.unix_fds as usize;
                if reader.pending_fds.len() < need_fds {
                    return Err(Error::Protocol(format!(
                        "D-Bus header declared {need_fds} Unix FDs, only {} queued",
                        reader.pending_fds.len()
                    )));
                }
                let msg_fds: Vec<OwnedFd> = reader.pending_fds.drain(..need_fds).collect();
                let msg = Message::from_wire(&raw, msg_fds, false)?;
                match msg.header.msg_type {
                    MessageType::MethodCall => method_calls.push(msg),
                    MessageType::MethodReturn | MessageType::Error => {
                        if let Some(rs) = msg.header.reply_serial {
                            if wait_serial == Some(rs) && matched_reply.is_none() {
                                matched_reply = Some(msg);
                                break;
                            } else if reader.in_flight.contains(&rs) {
                                reader.pending_replies.insert(rs, msg);
                                wake_other_waiters = true;
                            }
                        }
                    }
                    MessageType::Signal => route_signal(&mut reader.subscriptions, &raw, msg),
                }
            }
        }
        drop(reader);
        if wake_other_waiters {
            self.inner.reply_wakeup.wake();
        }
        Ok((matched_reply, method_calls))
    }
}

fn route_signal(subs: &mut HashMap<u64, SubscriptionEntry>, raw: &[u8], msg: Message) {
    let mut matching_ids = Vec::new();
    for (&id, entry) in subs.iter() {
        if entry.rule.matches(&msg) {
            matching_ids.push(id);
        }
    }
    if matching_ids.is_empty() {
        return;
    }
    // Deliver original `msg` to the last subscriber; clone each attached `OwnedFd` via
    // `try_clone()` (`F_DUPFD_CLOEXEC`) for every additional subscriber so FD-bearing signals
    // work identically across all matching subscribers.
    let last = matching_ids.pop().unwrap();
    for id in matching_ids {
        let dup_fds: io::Result<Vec<OwnedFd>> = msg.fds().iter().map(OwnedFd::try_clone).collect();
        if let Ok(fds) = dup_fds
            && let Ok(cloned) = Message::from_wire(raw, fds, false)
            && let Some(entry) = subs.get_mut(&id)
        {
            if entry.queue.len() >= MAX_SUBSCRIPTION_QUEUE {
                entry.queue.pop_front();
            }
            entry.queue.push_back(cloned);
        }
    }
    if let Some(entry) = subs.get_mut(&last) {
        if entry.queue.len() >= MAX_SUBSCRIPTION_QUEUE {
            entry.queue.pop_front();
        }
        entry.queue.push_back(msg);
    }
}