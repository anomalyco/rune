//! Bounded, appendable, sequential byte stream for app-fed live media ([`MediaStream::live`]).

use super::source::{ByteStream, ReadCancel};
use crate::lock::lock;
use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::sync::{Arc, Condvar, Mutex};

/// Default ring capacity in bytes for [`MediaStream::live`](super::MediaStream::live) (4 MiB).
pub(super) const DEFAULT_LIVE_CAPACITY: usize = 4 * 1024 * 1024;

/// Initial heap reservation cap so idle live streams do not pre-allocate megabytes up front.
const INITIAL_RESERVE_CAP: usize = 64 * 1024;

/// Error returned when writing to a [`LiveStreamWriter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveStreamError {
    /// The bounded buffer is full (returned only by [`LiveStreamWriter::try_push`]).
    Full,
    /// The stream was finished, cancelled, or every [`MediaStream`](super::MediaStream) reader
    /// handle was dropped.
    Closed,
}

impl fmt::Display for LiveStreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => f.write_str("live media stream buffer is full"),
            Self::Closed => f.write_str("live media stream is closed"),
        }
    }
}

impl std::error::Error for LiveStreamError {}

struct LiveState {
    buf: VecDeque<u8>,
    consumed: u64,
    finished: bool,
    cancelled: bool,
    readers: usize,
}

impl LiveState {
    fn is_write_closed(&self) -> bool {
        self.finished || self.cancelled || self.readers == 0
    }

    fn pop_into(&mut self, dst: &mut [u8]) -> usize {
        let take = dst.len().min(self.buf.len());
        if take == 0 {
            return 0;
        }
        let (first, second) = self.buf.as_slices();
        let first_len = take.min(first.len());
        dst[..first_len].copy_from_slice(&first[..first_len]);
        if take > first_len {
            let second_len = take - first_len;
            dst[first_len..take].copy_from_slice(&second[..second_len]);
        }
        self.buf.drain(..take);
        self.consumed = self.consumed.saturating_add(take as u64);
        take
    }
}

pub(super) struct LiveBuffer {
    state: Mutex<LiveState>,
    not_empty: Condvar,
    not_full: Condvar,
    capacity: usize,
    mime: String,
    ext: String,
}

impl LiveBuffer {
    pub(super) fn new(mime: String, ext: String, capacity: usize) -> Arc<Self> {
        let capacity = capacity.max(1);
        Arc::new(Self {
            state: Mutex::new(LiveState {
                buf: VecDeque::with_capacity(capacity.min(INITIAL_RESERVE_CAP)),
                consumed: 0,
                finished: false,
                cancelled: false,
                readers: 1,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            capacity,
            mime,
            ext,
        })
    }

    fn read(self: &Arc<Self>, dst: &mut [u8], cancel: &ReadCancel) -> io::Result<usize> {
        if dst.is_empty() {
            return Ok(0);
        }
        // Register before locking `state` so an already-cancelled token never deadlocks when
        // running its callback inline, and acquire `state` inside the callback to avoid a lost
        // wakeup between checking `is_cancelled()` and waiting on `not_empty`.
        let wake = Arc::clone(self);
        let _guard = cancel.on_cancel(move || {
            let _state = lock(&wake.state);
            wake.not_empty.notify_all();
        });
        let mut state = lock(&self.state);
        loop {
            if cancel.is_cancelled() {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            if state.cancelled {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "live media stream was cancelled",
                ));
            }
            if !state.buf.is_empty() {
                let n = state.pop_into(dst);
                drop(state);
                self.not_full.notify_all();
                return Ok(n);
            }
            if state.finished {
                return Ok(0);
            }
            state = self.not_empty.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn try_read(&self, dst: &mut [u8]) -> io::Result<usize> {
        if dst.is_empty() {
            return Ok(0);
        }
        let mut state = lock(&self.state);
        if state.cancelled {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "live media stream was cancelled",
            ));
        }
        if state.buf.is_empty() {
            return Ok(0);
        }
        let n = state.pop_into(dst);
        drop(state);
        self.not_full.notify_all();
        Ok(n)
    }

    fn is_eof(&self) -> bool {
        let state = lock(&self.state);
        (state.finished && state.buf.is_empty()) || state.cancelled
    }

    fn finish(&self) {
        let mut state = lock(&self.state);
        if state.finished {
            return;
        }
        state.finished = true;
        drop(state);
        self.not_empty.notify_all();
        self.not_full.notify_all();
    }

    fn cancel(&self) {
        let mut state = lock(&self.state);
        if state.cancelled {
            return;
        }
        state.cancelled = true;
        state.buf.clear();
        drop(state);
        self.not_empty.notify_all();
        self.not_full.notify_all();
    }
}

/// Reader-side reference count guard attached to a live [`MediaStream`](super::MediaStream).
///
/// When the last cloned reader drops (for example after the [`Player`](super::Player) closes),
/// buffered bytes are cleared and any blocked [`LiveStreamWriter::push`] wakes with
/// [`LiveStreamError::Closed`].
pub(super) struct LiveStreamReader {
    inner: Arc<LiveBuffer>,
}

impl LiveStreamReader {
    pub(super) fn new(inner: Arc<LiveBuffer>) -> Self {
        Self { inner }
    }

    pub(super) fn read(&self, dst: &mut [u8], cancel: &ReadCancel) -> io::Result<usize> {
        self.inner.read(dst, cancel)
    }

    pub(super) fn try_read(&self, dst: &mut [u8]) -> io::Result<usize> {
        self.inner.try_read(dst)
    }

    pub(super) fn is_eof(&self) -> bool {
        self.inner.is_eof()
    }
}

impl Clone for LiveStreamReader {
    fn clone(&self) -> Self {
        let mut state = lock(&self.inner.state);
        state.readers = state.readers.saturating_add(1);
        drop(state);
        Self { inner: Arc::clone(&self.inner) }
    }
}

impl Drop for LiveStreamReader {
    fn drop(&mut self) {
        let mut state = lock(&self.inner.state);
        state.readers = state.readers.saturating_sub(1);
        let closed = state.readers == 0;
        if closed {
            state.buf.clear();
        }
        drop(state);
        if closed {
            self.inner.not_full.notify_all();
        }
    }
}

/// [`ByteStream`] adapter backing a live [`MediaStream`](super::MediaStream).
pub(super) struct LiveByteStream {
    inner: Arc<LiveBuffer>,
}

impl LiveByteStream {
    pub(super) fn new(inner: Arc<LiveBuffer>) -> Self {
        Self { inner }
    }
}

impl ByteStream for LiveByteStream {
    fn len(&self) -> u64 {
        0
    }

    fn is_empty(&self) -> bool {
        false
    }

    fn mime(&self) -> &str {
        &self.inner.mime
    }

    fn ext(&self) -> &str {
        &self.inner.ext
    }

    fn read_at(&self, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        self.read_at_cancellable(offset, dst, &ReadCancel::new())
    }

    fn read_at_cancellable(
        &self,
        offset: u64,
        dst: &mut [u8],
        cancel: &ReadCancel,
    ) -> io::Result<usize> {
        if lock(&self.inner.state).consumed != offset {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "live media streams only support sequential reads",
            ));
        }
        self.inner.read(dst, cancel)
    }
}

/// Producer handle returned by [`MediaStream::live`](super::MediaStream::live) and
/// [`MediaStream::live_with_capacity`](super::MediaStream::live_with_capacity).
///
/// Push container bytes sequentially as they arrive from an app-owned demuxer, transmuxer, or
/// network transport. Dropping the writer cleanly signals end-of-stream (equivalent to
/// [`finish`](Self::finish)) while keeping already-buffered bytes readable.
pub struct LiveStreamWriter {
    inner: Arc<LiveBuffer>,
}

impl LiveStreamWriter {
    pub(super) fn new(inner: Arc<LiveBuffer>) -> Self {
        Self { inner }
    }

    /// Appends all of `bytes` to the stream, blocking when the bounded buffer is full until the
    /// reader drains space or the stream closes.
    ///
    /// Slices larger than [`capacity`](Self::capacity) are copied across multiple wakeups.
    pub fn push(&self, mut bytes: &[u8]) -> Result<(), LiveStreamError> {
        if bytes.is_empty() {
            return if lock(&self.inner.state).is_write_closed() {
                Err(LiveStreamError::Closed)
            } else {
                Ok(())
            };
        }
        while !bytes.is_empty() {
            let mut state = lock(&self.inner.state);
            while state.buf.len() >= self.inner.capacity && !state.is_write_closed() {
                state = self.inner.not_full.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            if state.is_write_closed() {
                return Err(LiveStreamError::Closed);
            }
            let space = self.inner.capacity - state.buf.len();
            let take = bytes.len().min(space);
            state.buf.extend(&bytes[..take]);
            bytes = &bytes[take..];
            drop(state);
            self.inner.not_empty.notify_all();
        }
        Ok(())
    }

    /// Appends as many bytes of `bytes` as currently fit without blocking, returning the number of
    /// bytes written.
    ///
    /// Returns [`LiveStreamError::Full`] when `bytes` is non-empty and the buffer has no free
    /// space, and [`LiveStreamError::Closed`] once the stream is finished, cancelled, or has no
    /// remaining readers.
    pub fn try_push(&self, bytes: &[u8]) -> Result<usize, LiveStreamError> {
        let mut state = lock(&self.inner.state);
        if state.is_write_closed() {
            return Err(LiveStreamError::Closed);
        }
        if bytes.is_empty() {
            return Ok(0);
        }
        let space = self.inner.capacity.saturating_sub(state.buf.len());
        if space == 0 {
            return Err(LiveStreamError::Full);
        }
        let take = bytes.len().min(space);
        state.buf.extend(&bytes[..take]);
        drop(state);
        self.inner.not_empty.notify_all();
        Ok(take)
    }

    /// Signals clean end-of-stream. Already-buffered bytes remain readable; subsequent reads after
    /// draining return EOF, and subsequent writes return [`LiveStreamError::Closed`].
    pub fn finish(&self) {
        self.inner.finish();
    }

    /// Aborts the stream immediately, discarding buffered bytes and waking any blocked reader or
    /// writer with an error.
    pub fn cancel(&self) {
        self.inner.cancel();
    }

    /// Whether the stream is finished, cancelled, or has no remaining readers.
    pub fn is_closed(&self) -> bool {
        lock(&self.inner.state).is_write_closed()
    }

    /// Number of unread bytes currently buffered.
    pub fn buffered_len(&self) -> usize {
        lock(&self.inner.state).buf.len()
    }

    /// Maximum number of unread bytes retained before [`push`](Self::push) blocks.
    pub fn capacity(&self) -> usize {
        self.inner.capacity
    }
}

impl Drop for LiveStreamWriter {
    fn drop(&mut self) {
        self.inner.finish();
    }
}

impl fmt::Debug for LiveStreamWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = lock(&self.inner.state);
        f.debug_struct("LiveStreamWriter")
            .field("buffered_len", &state.buf.len())
            .field("capacity", &self.inner.capacity)
            .field("closed", &state.is_write_closed())
            .finish()
    }
}
