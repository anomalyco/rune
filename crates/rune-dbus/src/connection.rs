//! Synchronous D-Bus [`Connection`] with signal subscriptions, bidirectional `SCM_RIGHTS` FD
//! transfer, and bounded re-entrant [`ObjectServer`] dispatch during [`Connection::call`].

use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_core::time::now;

use crate::address::Address;
use crate::auth;
use crate::decode::DecodeBody;
use crate::encode::{EncodeBody, EncodedBody};
use crate::error::{Error, MethodError, Result};
use crate::match_rule::MatchRule;
use crate::message::{FixedHeader, Message, MessageFlags, MessageType};
use crate::poll::{PollSource, Wakeup, poll_until};
use crate::server::{Interface, ObjectServer, dispatch_method_call};
use crate::sys;
use crate::value::{Value, VarDict};

mod io;
#[cfg(test)]
mod tests;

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
    FrameBody { buf: Vec<u8>, fixed: FixedHeader },
}

struct SubscriptionEntry {
    rule: MatchRule,
    queue: VecDeque<Message>,
    waiters: Vec<Arc<Wakeup>>,
}

struct ReaderState {
    frame: FrameReadState,
    pending_fds: VecDeque<OwnedFd>,
    in_flight: HashMap<u32, Option<Arc<Wakeup>>>,
    pending_replies: HashMap<u32, Message>,
    subscriptions: HashMap<u64, SubscriptionEntry>,
    /// Resolved unique-name owner for each subscribed well-known `sender` (`None` while unowned).
    name_owners: HashMap<String, Option<String>>,
    /// Active subscription count referencing each tracked well-known `sender`.
    name_owner_refs: HashMap<String, usize>,
    next_sub_id: u64,
}

impl ReaderState {
    fn new() -> Self {
        Self {
            frame: FrameReadState::HeaderPrefix { buf: [0u8; 16], filled: 0 },
            pending_fds: VecDeque::new(),
            in_flight: HashMap::new(),
            pending_replies: HashMap::new(),
            subscriptions: HashMap::new(),
            name_owners: HashMap::new(),
            name_owner_refs: HashMap::new(),
            next_sub_id: 1,
        }
    }

    /// Decrements the watch count for `name`, returning `true` when the last watcher was removed.
    fn release_name_owner(&mut self, name: &str) -> bool {
        let Some(count) = self.name_owner_refs.get_mut(name) else {
            return false;
        };
        if *count > 1 {
            *count -= 1;
            return false;
        }
        self.name_owner_refs.remove(name);
        self.name_owners.remove(name);
        true
    }
}

fn is_tracked_well_known_sender(sender: &str) -> bool {
    !sender.is_empty() && !sender.starts_with(':') && sender != DBUS_DEST
}

fn name_owner_match_rule(name: &str) -> String {
    MatchRule::signal()
        .sender(DBUS_DEST)
        .path(DBUS_PATH)
        .interface(DBUS_IFACE)
        .member("NameOwnerChanged")
        .arg(0, name)
        .to_rule_string()
}

struct ConnectionInner {
    stream: UnixStream,
    unique_name: Option<String>,
    unix_fd: bool,
    next_serial: AtomicU32,
    closed: AtomicBool,
    dispatch_depth: AtomicUsize,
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
        let mut reader = self.conn.inner.reader.lock().unwrap_or_else(|e| e.into_inner());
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
        let deadline = now().checked_add(timeout);
        let stream = addr.connect_until(deadline)?;
        let auth_res = auth::authenticate(stream.as_fd(), sys::geteuid(), deadline)?;
        let conn = Self::from_parts(stream, None, auth_res.unix_fd)?;
        let rem = deadline.map_or(timeout, |dl| dl.saturating_duration_since(now()));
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

    #[cfg(test)]
    pub(crate) fn frame_buffer_capacity(&self) -> Option<usize> {
        match &self.inner.reader.lock().unwrap().frame {
            FrameReadState::HeaderPrefix { .. } => None,
            FrameReadState::FrameBody { buf, .. } => Some(buf.capacity()),
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_fd_count(&self) -> usize {
        self.inner.reader.lock().unwrap().pending_fds.len()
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
        self.mark_closed_and_shutdown();
        let waiters = {
            let reader = self.inner.reader.lock().unwrap_or_else(|e| e.into_inner());
            reader.collect_waiters()
        };
        io::wake_all(&waiters);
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
        self.call_message_with_options(
            destination,
            path,
            interface,
            member,
            args,
            timeout,
            cancel_fd,
            zeroize_buffers,
        )?
        .decode_body()
    }

    /// Like [`Self::call_with_options`], returning the raw reply [`Message`] so callers can inspect
    /// headers such as the serving peer's unique `sender` name before decoding the body.
    pub fn call_message_with_options<Args: EncodeBody>(
        &self,
        destination: Option<&str>,
        path: &str,
        interface: Option<&str>,
        member: &str,
        args: &Args,
        timeout: Duration,
        cancel_fd: Option<BorrowedFd<'_>>,
        zeroize_buffers: bool,
    ) -> Result<Message> {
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
            let mut reader = self.inner.reader.lock().unwrap_or_else(|e| e.into_inner());
            reader.in_flight.insert(serial, None);
            InFlightGuard { conn: self, serial }
        };
        let deadline = now().checked_add(timeout);
        self.send_message_deadline(&msg, deadline, zeroize_buffers)?;

        let mut wakeup: Option<Arc<Wakeup>> = None;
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
            // Each sleeping call owns its own wakeup so another caller cannot drain it. Clear
            // before checking and arming under the reader lock to avoid lost wakeups.
            let wake = io::ensure_wakeup(&mut wakeup)?;
            wake.clear();
            if let Some(reply) = self.take_reply_or_arm(serial, &wake) {
                break reply;
            }
            if self.is_closed() {
                return Err(io::closed_error());
            }
            let mut sources = [
                PollSource::read(self.as_fd()),
                PollSource::read(wake.as_fd()),
                PollSource::optional_read(cancel_fd),
            ];
            let active = if cancel_fd.is_some() { 3 } else { 2 };
            let ready = poll_until(&mut sources[..active], deadline)?;
            if !ready {
                return Err(Error::TimedOut);
            }
            if active == 3 && sources[2].is_readable() {
                return Err(Error::Cancelled);
            }
        };

        if zeroize_buffers {
            reply.set_zeroize(true);
        }
        if reply.header.msg_type == MessageType::Error {
            return Err(reply.into_method_error());
        }
        Ok(reply)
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
    ///
    /// When `rule.sender` is a well-known bus name (other than `org.freedesktop.DBus`), bus
    /// connections also watch `NameOwnerChanged` and resolve the current unique owner via
    /// `GetNameOwner` so client-side routing cannot be spoofed by unrelated peers.
    pub fn subscribe(&self, rule: MatchRule, timeout: Duration) -> Result<SubscriptionId> {
        let rule_str = rule.to_rule_string();
        let tracked_sender = rule
            .sender
            .as_deref()
            .filter(|s| is_tracked_well_known_sender(s))
            .map(str::to_owned);
        let (id, need_owner_watch) = {
            let mut reader = self.inner.reader.lock().unwrap_or_else(|e| e.into_inner());
            let id = reader.next_sub_id;
            reader.next_sub_id += 1;
            reader.subscriptions.insert(
                id,
                SubscriptionEntry { rule, queue: VecDeque::new(), waiters: Vec::new() },
            );
            let first = if let Some(name) = &tracked_sender {
                let count = reader.name_owner_refs.entry(name.clone()).or_insert(0);
                let is_first = *count == 0;
                *count += 1;
                if is_first {
                    reader.name_owners.insert(name.clone(), None);
                }
                is_first
            } else {
                false
            };
            (id, first)
        };
        if self.inner.unique_name.is_some() {
            let mut owner_match_added = false;
            if let Some(name) = &tracked_sender
                && need_owner_watch
            {
                let owner_rule = name_owner_match_rule(name);
                if let Err(err) = self.call::<_, ()>(
                    Some(DBUS_DEST),
                    DBUS_PATH,
                    Some(DBUS_IFACE),
                    "AddMatch",
                    &(owner_rule,),
                    timeout,
                ) {
                    self.rollback_subscription(id, tracked_sender.as_deref(), false);
                    return Err(err);
                }
                owner_match_added = true;
                match self.call::<_, String>(
                    Some(DBUS_DEST),
                    DBUS_PATH,
                    Some(DBUS_IFACE),
                    "GetNameOwner",
                    &(name.as_str(),),
                    timeout,
                ) {
                    Ok(owner) => {
                        let mut reader =
                            self.inner.reader.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(slot) = reader.name_owners.get_mut(name) {
                            *slot = (!owner.is_empty()).then_some(owner);
                        }
                    }
                    Err(err)
                        if err.error_name() == Some(crate::error::fdo::ERR_NAME_HAS_NO_OWNER) => {}
                    Err(err) => {
                        self.rollback_subscription(id, tracked_sender.as_deref(), true);
                        return Err(err);
                    }
                }
            }
            if let Err(err) = self.call::<_, ()>(
                Some(DBUS_DEST),
                DBUS_PATH,
                Some(DBUS_IFACE),
                "AddMatch",
                &(rule_str,),
                timeout,
            ) {
                self.rollback_subscription(
                    id,
                    tracked_sender.as_deref(),
                    owner_match_added || !need_owner_watch,
                );
                return Err(err);
            }
        }
        Ok(SubscriptionId(id))
    }

    fn rollback_subscription(&self, id: u64, tracked_sender: Option<&str>, remove_owner_rule: bool) {
        let drop_watch = {
            let mut reader = self.inner.reader.lock().unwrap_or_else(|e| e.into_inner());
            reader.subscriptions.remove(&id);
            tracked_sender.is_some_and(|name| reader.release_name_owner(name))
        };
        if drop_watch
            && remove_owner_rule
            && let Some(name) = tracked_sender
        {
            drop(self.call_noreply(
                Some(DBUS_DEST),
                DBUS_PATH,
                Some(DBUS_IFACE),
                "RemoveMatch",
                &(name_owner_match_rule(name),),
            ));
        }
    }

    /// Removes a signal subscription and sends best-effort `RemoveMatch` on bus connections.
    pub fn unsubscribe(&self, id: SubscriptionId) {
        let (removed, drop_owner_name) = {
            let mut reader = self.inner.reader.lock().unwrap_or_else(|e| e.into_inner());
            let removed = reader.subscriptions.remove(&id.0);
            let drop_name = removed
                .as_ref()
                .and_then(|e| e.rule.sender.as_deref())
                .filter(|s| is_tracked_well_known_sender(s))
                .filter(|s| reader.release_name_owner(s))
                .map(str::to_owned);
            (removed, drop_name)
        };
        if let Some(entry) = removed && self.inner.unique_name.is_some() {
            drop(self.call_noreply(
                Some(DBUS_DEST),
                DBUS_PATH,
                Some(DBUS_IFACE),
                "RemoveMatch",
                &(entry.rule.to_rule_string(),),
            ));
            if let Some(name) = drop_owner_name {
                drop(self.call_noreply(
                    Some(DBUS_DEST),
                    DBUS_PATH,
                    Some(DBUS_IFACE),
                    "RemoveMatch",
                    &(name_owner_match_rule(&name),),
                ));
            }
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
        let deadline = timeout.and_then(|t| now().checked_add(t));
        let mut wait_guard = io::SignalWaitGuard::new(self, id.0);
        loop {
            if let Some(sig) = self.try_next_signal(id) {
                return Ok(sig);
            }
            if let Err(err) = self.pump_incoming() {
                return self.try_next_signal(id).ok_or(err);
            }
            if let Some(sig) = self.try_next_signal(id) {
                return Ok(sig);
            }
            let wake = wait_guard.ensure_wakeup()?;
            wake.clear();
            if let Some(sig) = self.take_signal_or_arm(id.0, &wake) {
                return Ok(sig);
            }
            if self.is_closed() {
                return Err(io::closed_error());
            }
            let mut sources = [
                PollSource::read(self.as_fd()),
                PollSource::read(wake.as_fd()),
                PollSource::optional_read(cancel_fd),
            ];
            let active = if cancel_fd.is_some() { 3 } else { 2 };
            let ready = poll_until(&mut sources[..active], deadline)?;
            if !ready {
                return Err(Error::TimedOut);
            }
            if active == 3 && sources[2].is_readable() {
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
        self.send_message_deadline(msg, now().checked_add(DEFAULT_TIMEOUT), false)
    }

    fn take_reply(&self, serial: u32) -> Option<Message> {
        self.inner.reader.lock().unwrap().pending_replies.remove(&serial)
    }
}
