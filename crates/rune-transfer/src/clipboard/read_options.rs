//! Per-read byte limits, idle timeouts, cancellation handles, and typed errors for clipboard MIME
//! reads.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use super::MAX_FORMAT_BYTES;
use crate::pipe::ReadOutcome;

/// Poll slice used while waiting on a cancellable clipboard read.
const CANCEL_POLL_SLICE: Duration = Duration::from_millis(50);

/// Why a bounded clipboard or primary-selection MIME read did not return bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClipboardReadError {
    /// The requested MIME format is not offered, the clipboard is empty, or the platform does not
    /// support this selection (for example, Linux `PRIMARY` on non-Linux targets).
    Unavailable,
    /// The payload exceeded the requested (or backend) byte limit; streaming backends stop reading
    /// early as soon as the limit is crossed.
    TooLarge,
    /// No data arrived within the configured idle timeout (before the first byte or between
    /// chunks), or the backend's hard transfer timeout elapsed.
    TimedOut,
    /// The read was cancelled via its [`ClipboardReadCancel`] handle.
    Cancelled,
    /// The underlying OS transport, pipe, or clipboard worker failed.
    Failed,
}

impl ClipboardReadError {
    /// Converts a bounded pipe read outcome into a typed clipboard read result.
    #[doc(hidden)]
    pub fn from_pipe_outcome(outcome: Option<ReadOutcome>) -> Result<Vec<u8>, Self> {
        match outcome {
            Some(ReadOutcome::Bytes(bytes)) => Ok(bytes),
            Some(ReadOutcome::TooLarge) => Err(Self::TooLarge),
            Some(ReadOutcome::TimedOut) => Err(Self::TimedOut),
            Some(ReadOutcome::Error) => Err(Self::Failed),
            None => Err(Self::Cancelled),
        }
    }
}

impl fmt::Display for ClipboardReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("clipboard format unavailable"),
            Self::TooLarge => f.write_str("clipboard payload exceeded byte limit"),
            Self::TimedOut => f.write_str("clipboard read timed out"),
            Self::Cancelled => f.write_str("clipboard read cancelled"),
            Self::Failed => f.write_str("clipboard read failed"),
        }
    }
}

impl std::error::Error for ClipboardReadError {}

/// Cooperative cancellation handle for an in-flight bounded clipboard MIME read.
///
/// Clone and pass it to [`ClipboardReadOptions::cancel_token`], then call [`Self::cancel`] when a
/// newer selection replaces the one being probed or the caller no longer needs the payload.
#[derive(Clone, Debug, Default)]
pub struct ClipboardReadCancel(Arc<AtomicBool>);

impl ClipboardReadCancel {
    /// Creates a new uncancelled handle.
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation of any clipboard read sharing this handle.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Returns `true` once [`Self::cancel`] has been called on any clone of this handle.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    #[doc(hidden)]
    pub fn as_atomic(&self) -> &AtomicBool {
        &self.0
    }
}

impl PartialEq for ClipboardReadCancel {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ClipboardReadCancel {}

/// Options for a bounded clipboard or Linux primary-selection MIME read.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ClipboardReadOptions {
    /// Maximum number of payload bytes to accept (clamped to [`MAX_FORMAT_BYTES`]).
    pub max_bytes: usize,
    /// Optional idle timeout before the first byte and between chunks on streaming backends
    /// (Wayland and X11). `None` uses the backend's default timeout.
    pub idle_timeout: Option<Duration>,
    cancel: Option<ClipboardReadCancel>,
}

impl Default for ClipboardReadOptions {
    fn default() -> Self {
        Self {
            max_bytes: MAX_FORMAT_BYTES,
            idle_timeout: None,
            cancel: None,
        }
    }
}

impl ClipboardReadOptions {
    /// Default options: [`MAX_FORMAT_BYTES`] cap, backend default timeout, and no cancel handle.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the maximum payload size in bytes (always clamped to [`MAX_FORMAT_BYTES`]).
    pub fn max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Sets the idle timeout before the first byte and between chunks.
    pub fn idle_timeout(mut self, timeout: Duration) -> Self {
        self.idle_timeout = Some(timeout);
        self
    }

    /// Attaches a cooperative cancellation handle to this read.
    pub fn cancel_token(mut self, cancel: ClipboardReadCancel) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// Effective byte cap after clamping to [`MAX_FORMAT_BYTES`].
    #[inline]
    pub fn effective_max_bytes(&self) -> usize {
        self.max_bytes.min(MAX_FORMAT_BYTES)
    }

    /// Returns `true` if the attached cancellation handle has been triggered.
    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(ClipboardReadCancel::is_cancelled)
    }

    /// The attached cancellation handle, if any.
    #[inline]
    pub fn cancel(&self) -> Option<&ClipboardReadCancel> {
        self.cancel.as_ref()
    }

    #[doc(hidden)]
    #[inline]
    pub fn cancel_flag(&self) -> Option<&AtomicBool> {
        self.cancel.as_ref().map(ClipboardReadCancel::as_atomic)
    }

    /// Applies cancellation and `effective_max_bytes` to an already-materialized payload.
    #[doc(hidden)]
    pub fn apply_to_bytes(&self, data: Option<Vec<u8>>) -> Result<Vec<u8>, ClipboardReadError> {
        if self.is_cancelled() {
            return Err(ClipboardReadError::Cancelled);
        }
        match data {
            Some(bytes) if bytes.len() <= self.effective_max_bytes() => Ok(bytes),
            Some(_) => Err(ClipboardReadError::TooLarge),
            None => Err(ClipboardReadError::Unavailable),
        }
    }

    /// Waits for a worker reply up to `wait_cap`, returning early with
    /// [`ClipboardReadError::Cancelled`] when the attached handle is cancelled.
    #[doc(hidden)]
    pub fn recv_cancellable(
        &self,
        rx: &Receiver<Result<Vec<u8>, ClipboardReadError>>,
        wait_cap: Duration,
    ) -> Result<Vec<u8>, ClipboardReadError> {
        let deadline = rune_core::time::now().checked_add(wait_cap);
        loop {
            if self.is_cancelled() {
                return Err(ClipboardReadError::Cancelled);
            }
            let rem = match deadline {
                Some(dl) => {
                    let r = dl.saturating_duration_since(rune_core::time::now());
                    if r.is_zero() {
                        return Err(ClipboardReadError::TimedOut);
                    }
                    r
                }
                None => Duration::from_secs(60),
            };
            let slice = if self.cancel.is_some() { rem.min(CANCEL_POLL_SLICE) } else { rem };
            match rx.recv_timeout(slice) {
                Ok(res) => return res,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(ClipboardReadError::Failed),
            }
        }
    }
}
