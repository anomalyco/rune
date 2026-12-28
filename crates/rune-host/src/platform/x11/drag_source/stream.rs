#![forbid(unsafe_code)]

//! Bounded, cancellable streaming custom MIME transfers for X11 XDND `SelectionRequest`s.
//!
//! Each requested [`LazyDragData`] offer runs on a dedicated worker thread writing into a
//! single-slot `sync_channel` of `chunk_size` (the session's `max_direct_bytes`, at most 256 KiB).
//! Payloads that fit in one chunk complete as a single direct `SelectionNotify` reply (and failures
//! before exceeding one chunk refuse cleanly with zero bytes sent). Larger payloads stream via
//! ICCCM `INCR` with one-chunk backpressure driven by `PropertyNotify(Delete)`; mid-stream failures
//! omit the 0-byte `INCR` terminator and mark the session failed so truncated output is never
//! reported as a successful drop.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use rune_transfer::drag_out::{DragOutcome, LazyDragData};

use super::machine::{Effect, MAX_CONCURRENT_INCR};

/// Upper bound when joining a cancelled or finished producer thread on teardown.
const JOIN_BOUND: Duration = Duration::from_millis(250);

/// Metadata identifying one incoming X11 `SelectionRequest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct StreamRequest {
    pub requestor: u32,
    pub selection: u32,
    pub target_atom: u32,
    pub property: u32,
    pub time: u32,
}

enum StreamMsg {
    /// Entire payload completed within a single `chunk_size` buffer (direct reply).
    Complete(Vec<u8>),
    /// One non-empty `INCR` chunk (`len <= chunk_size`).
    Chunk(Vec<u8>),
    /// Producer finished cleanly after at least one `Chunk`.
    Done,
    /// Producer failed, panicked, or exceeded its byte limit (`on_error` already invoked).
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FailKind {
    Cancelled,
    TooLarge,
}

#[cold]
#[inline(never)]
fn too_large_error(limit: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::FileTooLarge,
        format!("lazy drag MIME payload exceeded {limit}-byte limit"),
    )
}

#[cold]
#[inline(never)]
fn cancelled_error() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "X11 drag stream cancelled")
}

struct ChunkChannelWriter {
    tx: SyncSender<StreamMsg>,
    wake: Arc<dyn Fn() + Send + Sync>,
    cancel: Arc<AtomicBool>,
    chunk_size: usize,
    max_bytes: usize,
    total: usize,
    buf: Vec<u8>,
    sent_any: bool,
    failed: Option<FailKind>,
}

impl ChunkChannelWriter {
    fn fail_err(&self, kind: FailKind) -> io::Error {
        match kind {
            FailKind::Cancelled => cancelled_error(),
            FailKind::TooLarge => too_large_error(self.max_bytes),
        }
    }

    fn send(&mut self, msg: StreamMsg) -> bool {
        if self.cancel.load(Ordering::Acquire) {
            self.failed = Some(FailKind::Cancelled);
            return false;
        }
        if self.tx.send(msg).is_err() {
            self.failed = Some(FailKind::Cancelled);
            return false;
        }
        (self.wake)();
        true
    }
}

impl Write for ChunkChannelWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if let Some(kind) = self.failed {
            return Err(self.fail_err(kind));
        }
        if self.cancel.load(Ordering::Acquire) {
            self.failed = Some(FailKind::Cancelled);
            return Err(cancelled_error());
        }
        if data.is_empty() {
            return Ok(0);
        }
        let Some(next_total) = self.total.checked_add(data.len()) else {
            self.failed = Some(FailKind::TooLarge);
            return Err(too_large_error(self.max_bytes));
        };
        if next_total > self.max_bytes {
            self.failed = Some(FailKind::TooLarge);
            return Err(too_large_error(self.max_bytes));
        }
        self.total = next_total;

        let mut rem = data;
        while !rem.is_empty() {
            if self.buf.len() + rem.len() <= self.chunk_size {
                self.buf.extend_from_slice(rem);
                break;
            }
            let take = self.chunk_size - self.buf.len();
            self.buf.extend_from_slice(&rem[..take]);
            rem = &rem[take..];
            let full = std::mem::take(&mut self.buf);
            self.sent_any = true;
            if !self.send(StreamMsg::Chunk(full)) {
                return Err(cancelled_error());
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(kind) = self.failed {
            return Err(self.fail_err(kind));
        }
        if self.cancel.load(Ordering::Acquire) {
            self.failed = Some(FailKind::Cancelled);
            return Err(cancelled_error());
        }
        Ok(())
    }
}

#[derive(Clone)]
struct DoneSignal(Arc<(Mutex<bool>, Condvar)>);

impl DoneSignal {
    fn new() -> Self {
        Self(Arc::new((Mutex::new(false), Condvar::new())))
    }

    fn mark(&self) {
        let (lock, cv) = &*self.0;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }

    fn wait_bound(&self, bound: Duration) -> bool {
        let (lock, cv) = &*self.0;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = cv
            .wait_timeout_while(guard, bound, |done| !*done)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }
}

struct MarkDoneOnDrop(DoneSignal);

impl Drop for MarkDoneOnDrop {
    fn drop(&mut self) {
        self.0.mark();
    }
}

enum Phase {
    Pending { selection: u32, time: u32 },
    Incr { ready_chunk: Option<Vec<u8>>, awaiting_delete: bool },
}

struct ActiveStream {
    requestor: u32,
    property: u32,
    target_atom: u32,
    phase: Phase,
    rx: Option<Receiver<StreamMsg>>,
    cancel: Arc<AtomicBool>,
    done: DoneSignal,
    thread: Option<JoinHandle<()>>,
}

impl ActiveStream {
    fn signal_cancel(&mut self) {
        self.cancel.store(true, Ordering::Release);
        // Dropping the receiver immediately unblocks a producer parked in `sync_channel::send`.
        self.rx.take();
    }

    fn join_bounded(mut self) {
        self.signal_cancel();
        if let Some(handle) = self.thread.take()
            && self.done.wait_bound(JOIN_BOUND)
        {
            handle.join().ok();
        }
    }
}

/// Manages concurrent streaming custom MIME transfers for one X11 XDND drag session.
#[doc(hidden)]
pub struct StreamManager {
    active: Vec<ActiveStream>,
    wake: Arc<dyn Fn() + Send + Sync>,
    failed: bool,
}

impl StreamManager {
    #[doc(hidden)]
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { active: Vec::new(), wake, failed: false }
    }

    /// Whether any streaming transfer failed (producer error, panic, overflow, or spawn failure).
    #[inline]
    #[doc(hidden)]
    pub fn has_failed(&self) -> bool {
        self.failed
    }

    /// Number of currently active streaming transfers.
    #[inline]
    #[doc(hidden)]
    pub fn active_len(&self) -> usize {
        self.active.len()
    }

    /// Starts a bounded streaming producer for `req`. Returns immediate refusal effects when the
    /// concurrent transfer cap is reached or spawning fails.
    #[doc(hidden)]
    pub fn start(
        &mut self,
        req: StreamRequest,
        producer: LazyDragData,
        chunk_size: usize,
    ) -> Vec<Effect> {
        let dest_prop = if req.property == 0 { req.target_atom } else { req.property };
        if let Some(pos) =
            self.active.iter().position(|s| s.requestor == req.requestor && s.property == dest_prop)
        {
            self.active.swap_remove(pos).join_bounded();
        }
        if self.active.len() >= MAX_CONCURRENT_INCR {
            return vec![refuse(req), Effect::Flush];
        }

        let (tx, rx) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let done = DoneSignal::new();
        let worker_cancel = Arc::clone(&cancel);
        let worker_done = done.clone();
        let worker_wake = Arc::clone(&self.wake);
        let chunk_size = chunk_size.max(1);
        let max_bytes = producer.byte_limit();

        let spawned = std::thread::Builder::new()
            .name("rune-x11-drag-stream".into())
            .spawn(move || {
                let _mark = MarkDoneOnDrop(worker_done);
                let mut writer = ChunkChannelWriter {
                    tx,
                    wake: worker_wake,
                    cancel: Arc::clone(&worker_cancel),
                    chunk_size,
                    max_bytes,
                    total: 0,
                    buf: Vec::new(),
                    sent_any: false,
                    failed: None,
                };
                if worker_cancel.load(Ordering::Acquire) {
                    return;
                }
                let res = producer.write_to(&mut writer);
                if writer.failed == Some(FailKind::Cancelled)
                    || worker_cancel.load(Ordering::Acquire)
                {
                    return;
                }
                if writer.failed == Some(FailKind::TooLarge) {
                    producer.report_error(&too_large_error(max_bytes));
                    let _ = writer.send(StreamMsg::Failed);
                    return;
                }
                match res {
                    Err(err) => {
                        producer.report_error(&err);
                        let _ = writer.send(StreamMsg::Failed);
                    }
                    Ok(()) if !writer.sent_any => {
                        let bytes = std::mem::take(&mut writer.buf);
                        let _ = writer.send(StreamMsg::Complete(bytes));
                    }
                    Ok(()) => {
                        if !writer.buf.is_empty() {
                            let tail = std::mem::take(&mut writer.buf);
                            if !writer.send(StreamMsg::Chunk(tail)) {
                                return;
                            }
                        }
                        let _ = writer.send(StreamMsg::Done);
                    }
                }
            });

        let Ok(handle) = spawned else {
            self.failed = true;
            return vec![refuse(req), Effect::Flush];
        };

        self.active.push(ActiveStream {
            requestor: req.requestor,
            property: dest_prop,
            target_atom: req.target_atom,
            phase: Phase::Pending { selection: req.selection, time: req.time },
            rx: Some(rx),
            cancel,
            done,
            thread: Some(handle),
        });
        Vec::new()
    }

    /// Advances every stream that is either awaiting its first message or ready for its next
    /// `INCR` chunk (never pulling ahead while a requestor has not deleted the previous chunk).
    #[doc(hidden)]
    pub fn pump(&mut self) -> Vec<Effect> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.active.len() {
            let (finished, failed) = step_stream(&mut self.active[i], &mut out);
            if failed {
                self.failed = true;
            }
            if finished {
                self.active.swap_remove(i).join_bounded();
            } else {
                i += 1;
            }
        }
        if !out.is_empty() {
            out.push(Effect::Flush);
        }
        out
    }

    /// Handles `PropertyNotify(Delete)` for a streaming `INCR` transfer, returning `None` when
    /// `(window, property)` is not owned by an active streaming `INCR` transfer.
    #[doc(hidden)]
    pub fn on_property_deleted(&mut self, window: u32, property: u32) -> Option<Vec<Effect>> {
        let pos = self.active.iter().position(|s| {
            s.requestor == window && s.property == property && matches!(s.phase, Phase::Incr { .. })
        })?;
        if let Phase::Incr { awaiting_delete, .. } = &mut self.active[pos].phase {
            *awaiting_delete = false;
        }
        let mut out = Vec::new();
        let (finished, failed) = step_stream(&mut self.active[pos], &mut out);
        if failed {
            self.failed = true;
        }
        if finished {
            self.active.swap_remove(pos).join_bounded();
        }
        if !out.is_empty() {
            out.push(Effect::Flush);
        }
        Some(out)
    }

    /// Cancels and joins any active streams targeting a destroyed requestor window.
    #[doc(hidden)]
    pub fn cancel_window(&mut self, window: u32) {
        let mut removed = Vec::new();
        let mut i = 0;
        while i < self.active.len() {
            if self.active[i].requestor == window {
                let mut s = self.active.swap_remove(i);
                s.signal_cancel();
                removed.push(s);
            } else {
                i += 1;
            }
        }
        for s in removed {
            s.join_bounded();
        }
    }

    /// Cancels and bounded-joins all active streaming transfers.
    #[doc(hidden)]
    pub fn cancel_all(&mut self) {
        for s in &mut self.active {
            s.signal_cancel();
        }
        for s in self.active.drain(..) {
            s.join_bounded();
        }
    }

    /// Drains any pending failure notifications, cancels remaining streams, and downgrades a
    /// successful [`DragOutcome`] to [`DragOutcome::Cancelled`] if a streaming transfer failed.
    #[doc(hidden)]
    pub fn finalize_outcome(&mut self, outcome: DragOutcome) -> DragOutcome {
        let _ = self.pump();
        self.cancel_all();
        if self.failed
            && matches!(
                outcome,
                DragOutcome::Copied
                    | DragOutcome::Moved
                    | DragOutcome::MovedInferred
                    | DragOutcome::Linked
            )
        {
            DragOutcome::Cancelled
        } else {
            outcome
        }
    }
}

impl Drop for StreamManager {
    fn drop(&mut self) {
        self.cancel_all();
    }
}

fn refuse(req: StreamRequest) -> Effect {
    Effect::RefuseSelection {
        requestor: req.requestor,
        selection: req.selection,
        target_atom: req.target_atom,
        time: req.time,
    }
}

/// Returns `(finished, failed)`.
fn step_stream(stream: &mut ActiveStream, out: &mut Vec<Effect>) -> (bool, bool) {
    let Some(rx) = stream.rx.as_ref() else {
        return (true, false);
    };
    match &mut stream.phase {
        Phase::Pending { selection, time } => {
            let (selection, time) = (*selection, *time);
            match rx.try_recv() {
                Ok(StreamMsg::Complete(bytes)) => {
                    out.push(Effect::ReplySelectionDirect {
                        requestor: stream.requestor,
                        selection,
                        target_atom: stream.target_atom,
                        property: stream.property,
                        time,
                        format: 8,
                        data_type: stream.target_atom,
                        bytes,
                    });
                    (true, false)
                }
                Ok(StreamMsg::Done) => {
                    out.push(Effect::ReplySelectionDirect {
                        requestor: stream.requestor,
                        selection,
                        target_atom: stream.target_atom,
                        property: stream.property,
                        time,
                        format: 8,
                        data_type: stream.target_atom,
                        bytes: Vec::new(),
                    });
                    (true, false)
                }
                Ok(StreamMsg::Chunk(first)) => {
                    // ICCCM 2.7.2: the `INCR` value is a lower bound on total selection bytes.
                    let total_len = u32::try_from(first.len()).unwrap_or(u32::MAX);
                    stream.phase = Phase::Incr { ready_chunk: Some(first), awaiting_delete: true };
                    out.push(Effect::StartSelectionIncr {
                        requestor: stream.requestor,
                        selection,
                        target_atom: stream.target_atom,
                        property: stream.property,
                        time,
                        total_len,
                    });
                    (false, false)
                }
                Ok(StreamMsg::Failed) | Err(TryRecvError::Disconnected) => {
                    out.push(Effect::RefuseSelection {
                        requestor: stream.requestor,
                        selection,
                        target_atom: stream.target_atom,
                        time,
                    });
                    (true, true)
                }
                Err(TryRecvError::Empty) => (false, false),
            }
        }
        Phase::Incr { ready_chunk, awaiting_delete } => {
            if *awaiting_delete {
                return (false, false);
            }
            if let Some(chunk) = ready_chunk.take() {
                *awaiting_delete = true;
                out.push(Effect::WriteIncrChunk {
                    requestor: stream.requestor,
                    property: stream.property,
                    target_atom: stream.target_atom,
                    bytes: chunk,
                });
                return (false, false);
            }
            match rx.try_recv() {
                Ok(StreamMsg::Chunk(chunk) | StreamMsg::Complete(chunk)) => {
                    *awaiting_delete = true;
                    out.push(Effect::WriteIncrChunk {
                        requestor: stream.requestor,
                        property: stream.property,
                        target_atom: stream.target_atom,
                        bytes: chunk,
                    });
                    (false, false)
                }
                Ok(StreamMsg::Done) => {
                    out.push(Effect::WriteIncrChunk {
                        requestor: stream.requestor,
                        property: stream.property,
                        target_atom: stream.target_atom,
                        bytes: Vec::new(),
                    });
                    (true, false)
                }
                // Abort without sending the 0-byte terminator so the peer never treats truncated
                // output as a complete ICCCM `INCR` transfer.
                Ok(StreamMsg::Failed) | Err(TryRecvError::Disconnected) => (true, true),
                Err(TryRecvError::Empty) => (false, false),
            }
        }
    }
}

/// Dispatches an X11 `SelectionRequest` across XDS, streaming custom MIME offers, buffered lazy
/// promised-file offers, and the eager XDND state machine.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
pub(super) fn handle_selection_request(
    state: &mut super::machine::State,
    setup: &super::x11_ops::SessionSetup,
    streams: &mut StreamManager,
    sr: &rune_x11::xproto::SelectionRequestEvent,
) -> Vec<Effect> {
    use super::machine::{self, Event};
    use super::x11_ops::{handle_xds_selection, resolve_lazy_offer};

    if handle_xds_selection(setup, sr) {
        return if state.dropped_target_version().is_some() {
            vec![Effect::ScheduleTimeout(machine::DROP_FINISH_TIMEOUT)]
        } else {
            Vec::new()
        };
    }
    if sr.selection == setup.atoms.selection
        && let Some((_, producer)) = setup.stream_offers.iter().find(|(a, _)| *a == sr.target)
    {
        let mut out = streams.start(
            StreamRequest {
                requestor: sr.requestor,
                selection: sr.selection,
                target_atom: sr.target,
                property: sr.property,
                time: sr.time,
            },
            producer.clone(),
            setup.max_direct_bytes,
        );
        if state.dropped_target_version().is_some() {
            out.push(Effect::ScheduleTimeout(machine::DROP_FINISH_TIMEOUT));
        }
        return out;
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
