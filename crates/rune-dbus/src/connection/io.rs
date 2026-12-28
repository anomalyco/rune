//! Non-blocking frame I/O, `SCM_RIGHTS` descriptor bounds, and signal fan-out for [`Connection`].

use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune_core::time::Instant;

use super::{
    Connection, DBUS_DEST, DBUS_IFACE, DBUS_PATH, FrameReadState, MAX_METHOD_CALL_BATCH,
    MAX_SUBSCRIPTION_QUEUE, ReaderState, SubscriptionEntry,
};
use crate::encode::wipe_bytes;
use crate::error::{Error, Result};
use crate::message::{FixedHeader, Message, MessageType};
use crate::poll::Wakeup;
use crate::sys::{self, POLLOUT, PollEntry};

/// Cap initial allocation for an incoming frame body until the peer transmits payload bytes.
const INITIAL_FRAME_BUF_CAP: usize = 64 * 1024;

/// Scratch chunk size for incrementally streaming an incoming frame body.
const FRAME_READ_CHUNK: usize = 16 * 1024;

/// Maximum number of in-flight `SCM_RIGHTS` file descriptors buffered for a single frame.
const MAX_FRAME_FDS: usize = 256;

enum ReadStep {
    NeedMore,
    WouldBlock,
    Frame(Vec<u8>, FixedHeader),
}

pub(super) fn closed_error() -> Error {
    Error::Io(io::Error::new(io::ErrorKind::BrokenPipe, "D-Bus connection closed"))
}

pub(super) fn wake_all(waiters: &[Arc<Wakeup>]) {
    for waiter in waiters {
        waiter.wake();
    }
}

pub(super) fn ensure_wakeup(slot: &mut Option<Arc<Wakeup>>) -> Result<Arc<Wakeup>> {
    if let Some(w) = slot.as_ref() {
        return Ok(Arc::clone(w));
    }
    let w = Arc::new(Wakeup::new()?);
    *slot = Some(Arc::clone(&w));
    Ok(w)
}

/// Unregisters a sleeping [`Connection::wait_signal`] caller's wakeup on exit or unwind.
pub(super) struct SignalWaitGuard<'a> {
    conn: &'a Connection,
    sub_id: u64,
    wakeup: Option<Arc<Wakeup>>,
}

impl<'a> SignalWaitGuard<'a> {
    pub(super) fn new(conn: &'a Connection, sub_id: u64) -> Self {
        Self { conn, sub_id, wakeup: None }
    }

    pub(super) fn ensure_wakeup(&mut self) -> Result<Arc<Wakeup>> {
        ensure_wakeup(&mut self.wakeup)
    }
}

impl Drop for SignalWaitGuard<'_> {
    fn drop(&mut self) {
        let Some(wake) = self.wakeup.as_ref() else {
            return;
        };
        let mut reader = self.conn.inner.reader.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = reader.subscriptions.get_mut(&self.sub_id) {
            entry.waiters.retain(|w| !Arc::ptr_eq(w, wake));
        }
    }
}

impl ReaderState {
    pub(super) fn collect_waiters(&self) -> Vec<Arc<Wakeup>> {
        let mut out = Vec::new();
        for waiter in self.in_flight.values().flatten() {
            out.push(Arc::clone(waiter));
        }
        for entry in self.subscriptions.values() {
            for waiter in &entry.waiters {
                out.push(Arc::clone(waiter));
            }
        }
        out
    }
}
impl Connection {
    pub(super) fn mark_closed_and_shutdown(&self) {
        self.inner.closed.store(true, Ordering::Release);
        drop(self.inner.stream.shutdown(std::net::Shutdown::Both));
    }

    pub(super) fn take_reply_or_arm(&self, serial: u32, wake: &Arc<Wakeup>) -> Option<Message> {
        let mut reader = self.inner.reader.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(reply) = reader.pending_replies.remove(&serial) {
            return Some(reply);
        }
        if let Some(slot) = reader.in_flight.get_mut(&serial) {
            *slot = Some(Arc::clone(wake));
        }
        None
    }

    pub(super) fn take_signal_or_arm(&self, sub_id: u64, wake: &Arc<Wakeup>) -> Option<Message> {
        let mut reader = self.inner.reader.lock().unwrap_or_else(|e| e.into_inner());
        let entry = reader.subscriptions.get_mut(&sub_id)?;
        if let Some(sig) = entry.queue.pop_front() {
            return Some(sig);
        }
        if !entry.waiters.iter().any(|w| Arc::ptr_eq(w, wake)) {
            entry.waiters.push(Arc::clone(wake));
        }
        None
    }

    pub(crate) fn send_message_deadline(
        &self,
        msg: &Message,
        deadline: Option<Instant>,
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
                    let ms = match sys::remaining_poll_ms(deadline) {
                        Ok(ms) => ms,
                        Err(err) => break Err(err),
                    };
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

    pub(super) fn read_and_route(
        &self,
        wait_serial: Option<u32>,
    ) -> Result<(Option<Message>, Vec<Message>)> {
        let mut reader = self.inner.reader.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rs) = wait_serial
            && let Some(reply) = reader.pending_replies.remove(&rs)
        {
            return Ok((Some(reply), Vec::new()));
        }
        if self.is_closed() {
            return Err(closed_error());
        }
        let mut matched_reply = None;
        let mut method_calls = Vec::new();
        let mut recv_fds = Vec::new();
        let mut scratch = [0u8; FRAME_READ_CHUNK];
        let mut to_wake: Vec<Arc<Wakeup>> = Vec::new();

        loop {
            if method_calls.len() >= MAX_METHOD_CALL_BATCH {
                break;
            }
            let step = {
                let ReaderState { frame, pending_fds, .. } = &mut *reader;
                self.read_frame_step(frame, pending_fds, &mut recv_fds, &mut scratch)
            };
            let (raw, fixed) = match step {
                Ok(ReadStep::NeedMore) => continue,
                Ok(ReadStep::WouldBlock) => break,
                Ok(ReadStep::Frame(raw, fixed)) => (raw, fixed),
                Err(err) => {
                    self.poison_reader(&mut reader, &mut to_wake);
                    drop(reader);
                    wake_all(&to_wake);
                    return Err(err);
                }
            };

            let parsed = match Message::parse_header_with_fixed(&raw, fixed) {
                Ok(parsed) => parsed,
                Err(err) => {
                    self.poison_reader(&mut reader, &mut to_wake);
                    drop(reader);
                    wake_all(&to_wake);
                    return Err(err);
                }
            };
            let need_fds = parsed.header.unix_fds as usize;
            let have_fds = reader.pending_fds.len();
            if have_fds != need_fds {
                self.poison_reader(&mut reader, &mut to_wake);
                drop(reader);
                wake_all(&to_wake);
                return Err(Error::Protocol(format!(
                    "D-Bus header declared {need_fds} Unix FDs, {have_fds} queued"
                )));
            }
            let msg_fds: Vec<OwnedFd> = reader.pending_fds.drain(..need_fds).collect();
            let msg = match Message::from_parsed_header(parsed, &raw, msg_fds, false) {
                Ok(msg) => msg,
                Err(err) => {
                    self.poison_reader(&mut reader, &mut to_wake);
                    drop(reader);
                    wake_all(&to_wake);
                    return Err(err);
                }
            };
            match msg.header.msg_type {
                MessageType::MethodCall => method_calls.push(msg),
                MessageType::MethodReturn | MessageType::Error => {
                    if let Some(rs) = msg.header.reply_serial {
                        if wait_serial == Some(rs) && matched_reply.is_none() {
                            matched_reply = Some(msg);
                            break;
                        } else if let Some(waiter_slot) = reader.in_flight.get_mut(&rs) {
                            let waiter = waiter_slot.take();
                            reader.pending_replies.insert(rs, msg);
                            if let Some(w) = waiter {
                                to_wake.push(w);
                            }
                        }
                    }
                }
                MessageType::Signal => {
                    let reader = &mut *reader;
                    update_name_owner(&mut reader.name_owners, &msg);
                    route_signal(&mut reader.subscriptions, &reader.name_owners, msg, &mut to_wake);
                }
            }
        }
        drop(reader);
        wake_all(&to_wake);
        Ok((matched_reply, method_calls))
    }

    fn read_frame_step(
        &self,
        frame: &mut FrameReadState,
        pending_fds: &mut VecDeque<OwnedFd>,
        recv_fds: &mut Vec<OwnedFd>,
        scratch: &mut [u8; FRAME_READ_CHUNK],
    ) -> Result<ReadStep> {
        recv_fds.clear();
        match frame {
            FrameReadState::HeaderPrefix { buf, filled } => {
                match sys::recv_with_fds(self.as_fd(), &mut buf[*filled..], recv_fds) {
                    Ok(0) => Err(Error::Io(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "D-Bus peer closed connection",
                    ))),
                    Ok(n) => {
                        ingest_fds(self.inner.unix_fd, pending_fds, recv_fds)?;
                        *filled += n;
                        if *filled < 16 {
                            return Ok(ReadStep::NeedMore);
                        }
                        let prefix = *buf;
                        let fixed = Message::parse_fixed_header(&prefix)?;
                        if fixed.total_len == 16 {
                            *frame = FrameReadState::HeaderPrefix { buf: [0u8; 16], filled: 0 };
                            Ok(ReadStep::Frame(prefix.to_vec(), fixed))
                        } else {
                            let mut full =
                                Vec::with_capacity(fixed.total_len.min(INITIAL_FRAME_BUF_CAP));
                            full.extend_from_slice(&prefix);
                            *frame = FrameReadState::FrameBody { buf: full, fixed };
                            Ok(ReadStep::NeedMore)
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(ReadStep::WouldBlock),
                    Err(e) => Err(Error::Io(e)),
                }
            }
            FrameReadState::FrameBody { buf, fixed } => {
                let total_len = fixed.total_len;
                let to_read = (total_len - buf.len()).min(scratch.len());
                match sys::recv_with_fds(self.as_fd(), &mut scratch[..to_read], recv_fds) {
                    Ok(0) => Err(Error::Io(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "D-Bus peer closed connection mid-frame",
                    ))),
                    Ok(n) => {
                        ingest_fds(self.inner.unix_fd, pending_fds, recv_fds)?;
                        buf.extend_from_slice(&scratch[..n]);
                        if buf.len() < total_len {
                            return Ok(ReadStep::NeedMore);
                        }
                        let raw = core::mem::take(buf);
                        let done_fixed = *fixed;
                        *frame = FrameReadState::HeaderPrefix { buf: [0u8; 16], filled: 0 };
                        Ok(ReadStep::Frame(raw, done_fixed))
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(ReadStep::WouldBlock),
                    Err(e) => Err(Error::Io(e)),
                }
            }
        }
    }

    fn poison_reader(&self, reader: &mut ReaderState, to_wake: &mut Vec<Arc<Wakeup>>) {
        reader.frame = FrameReadState::HeaderPrefix { buf: [0u8; 16], filled: 0 };
        reader.pending_fds.clear();
        self.mark_closed_and_shutdown();
        to_wake.extend(reader.collect_waiters());
    }
}

fn ingest_fds(
    unix_fd_enabled: bool,
    pending_fds: &mut VecDeque<OwnedFd>,
    recv_fds: &mut Vec<OwnedFd>,
) -> Result<()> {
    if recv_fds.is_empty() {
        return Ok(());
    }
    if !unix_fd_enabled {
        recv_fds.clear();
        return Err(Error::Protocol(
            "unexpected Unix file descriptor received without NEGOTIATE_UNIX_FD".into(),
        ));
    }
    if pending_fds.len().saturating_add(recv_fds.len()) > MAX_FRAME_FDS {
        recv_fds.clear();
        return Err(Error::Protocol(format!(
            "incoming D-Bus frame exceeded maximum of {MAX_FRAME_FDS} Unix file descriptors"
        )));
    }
    pending_fds.extend(recv_fds.drain(..));
    Ok(())
}

fn update_name_owner(name_owners: &mut HashMap<String, Option<String>>, msg: &Message) {
    if name_owners.is_empty()
        || msg.header.sender.as_deref() != Some(DBUS_DEST)
        || msg.header.path.as_deref() != Some(DBUS_PATH)
        || msg.header.interface.as_deref() != Some(DBUS_IFACE)
        || msg.header.member.as_deref() != Some("NameOwnerChanged")
    {
        return;
    }
    if let Ok((name, _old_owner, new_owner)) = msg.decode_body::<(String, String, String)>()
        && let Some(slot) = name_owners.get_mut(&name)
    {
        *slot = (!new_owner.is_empty()).then_some(new_owner);
    }
}

fn route_signal(
    subs: &mut HashMap<u64, SubscriptionEntry>,
    name_owners: &HashMap<String, Option<String>>,
    msg: Message,
    to_wake: &mut Vec<Arc<Wakeup>>,
) {
    let mut matching_ids = Vec::new();
    for (&id, entry) in subs.iter() {
        let owner = entry
            .rule
            .sender
            .as_deref()
            .and_then(|s| name_owners.get(s))
            .and_then(Option::as_deref);
        if entry.rule.matches_with_owner(&msg, owner) {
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
            && let Some(entry) = subs.get_mut(&id)
        {
            if entry.queue.len() >= MAX_SUBSCRIPTION_QUEUE {
                entry.queue.pop_front();
            }
            entry.queue.push_back(msg.clone_with_fds(fds));
            to_wake.append(&mut entry.waiters);
        }
    }
    if let Some(entry) = subs.get_mut(&last) {
        if entry.queue.len() >= MAX_SUBSCRIPTION_QUEUE {
            entry.queue.pop_front();
        }
        entry.queue.push_back(msg);
        to_wake.append(&mut entry.waiters);
    }
}
