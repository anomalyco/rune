//! Atomic per-script binary completion budget and RAII reservation guards.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::Completer;

/// Admission limits for queued binary async completions (`Data::Bytes`, including bytes nested
/// inside `Data::List` and `Data::Map` records such as HTTP responses).
///
/// Ordinary scalar and text completions without `Data::Bytes` carry zero binary charge and are not
/// blocked by these limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompletionLimits {
    max_entries: usize,
    max_bytes: usize,
}

impl CompletionLimits {
    /// Default maximum number of queued binary completions per script (`64`).
    pub const DEFAULT_MAX_ENTRIES: usize = 64;

    /// Default maximum total queued binary payload bytes per script (`256 MiB`).
    pub const DEFAULT_MAX_BYTES: usize = 256 << 20;

    /// Default admission limits (`64` entries / `256 MiB`).
    pub const DEFAULT: Self = Self {
        max_entries: Self::DEFAULT_MAX_ENTRIES,
        max_bytes: Self::DEFAULT_MAX_BYTES,
    };

    /// Creates explicit binary completion entry and byte limits.
    pub const fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries,
            max_bytes,
        }
    }

    /// Maximum number of queued binary completions allowed simultaneously.
    pub const fn max_entries(self) -> usize {
        self.max_entries
    }

    /// Maximum total binary payload bytes allowed simultaneously.
    pub const fn max_bytes(self) -> usize {
        self.max_bytes
    }
}

impl Default for CompletionLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Snapshot of currently retained binary async completions (queued or awaiting JS settlement).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompletionUsage {
    /// Number of retained completions containing at least one [`crate::Data::Bytes`] payload.
    pub entries: usize,
    /// Total length in bytes across all retained [`crate::Data::Bytes`] payloads.
    pub bytes: usize,
}

/// Reason a binary async completion was rejected by [`CompletionLimits`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetExceeded {
    /// Queued binary entry count is already at `limit`.
    Entries { limit: usize },
    /// Adding `requested` binary bytes to `used` would exceed `limit`.
    Bytes {
        requested: usize,
        used: usize,
        limit: usize,
    },
}

impl fmt::Display for BudgetExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            BudgetExceeded::Entries { limit } => {
                write!(f, "binary completion entry budget exceeded (limit {limit})")
            }
            BudgetExceeded::Bytes {
                requested,
                used,
                limit,
            } => write!(
                f,
                "binary completion byte budget exceeded (requested {requested}, used {used}, limit {limit})"
            ),
        }
    }
}

impl std::error::Error for BudgetExceeded {}

/// Error returned by [`Completer::try_complete`].
///
/// The rejected payload is dropped before returning in every variant so binary buffers are never
/// retained on failure.
#[derive(Debug)]
pub enum CompleteError {
    /// The owning VM generation was reloaded, stopped, or dropped; nothing was queued.
    Closed,
    /// The payload's binary bytes exceeded the owning script's [`CompletionLimits`].
    ///
    /// The unsettled [`Completer`] is returned so the caller can complete the JS Promise with a
    /// lightweight non-binary fallback (such as `Data::Nil` or a structured error object) or
    /// reject it. Dropping this error resolves the Promise with `null`.
    BudgetExceeded {
        completer: Completer,
        reason: BudgetExceeded,
    },
}

impl fmt::Display for CompleteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompleteError::Closed => write!(f, "completion queue closed or VM generation stale"),
            CompleteError::BudgetExceeded { reason, .. } => fmt::Display::fmt(reason, f),
        }
    }
}

impl std::error::Error for CompleteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CompleteError::Closed => None,
            CompleteError::BudgetExceeded { reason, .. } => Some(reason),
        }
    }
}

pub(super) struct AtomicBudget {
    limits: CompletionLimits,
    entries: AtomicUsize,
    bytes: AtomicUsize,
}

impl AtomicBudget {
    pub(super) fn new(limits: CompletionLimits) -> Self {
        Self {
            limits,
            entries: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
        }
    }

    #[cfg(test)]
    pub(super) fn limits(&self) -> CompletionLimits {
        self.limits
    }

    pub(super) fn usage(&self) -> CompletionUsage {
        CompletionUsage {
            entries: self.entries.load(Ordering::Acquire),
            bytes: self.bytes.load(Ordering::Acquire),
        }
    }

    /// Atomically reserves `(1 entry, payload_bytes)` before enqueue.
    ///
    /// Returns an RAII [`ChargeGuard`] that releases the exact reservation on drop (settlement,
    /// generation reap, cancellation, queue close, or unwind).
    pub(super) fn try_reserve(
        self: &Arc<Self>,
        payload_bytes: usize,
    ) -> Result<ChargeGuard, BudgetExceeded> {
        if self.limits.max_entries == 0 {
            return Err(BudgetExceeded::Entries { limit: 0 });
        }
        let observed_bytes = self.bytes.load(Ordering::Acquire);
        if observed_bytes
            .checked_add(payload_bytes)
            .is_none_or(|next| next > self.limits.max_bytes)
        {
            return Err(BudgetExceeded::Bytes {
                requested: payload_bytes,
                used: observed_bytes,
                limit: self.limits.max_bytes,
            });
        }

        let mut cur_entries = self.entries.load(Ordering::Acquire);
        loop {
            if cur_entries >= self.limits.max_entries {
                return Err(BudgetExceeded::Entries {
                    limit: self.limits.max_entries,
                });
            }
            match self.entries.compare_exchange_weak(
                cur_entries,
                cur_entries + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => cur_entries = actual,
            }
        }

        // Guard the reserved entry immediately so even an unexpected unwind releases it.
        let mut guard = ChargeGuard {
            budget: Arc::clone(self),
            bytes: 0,
        };

        if payload_bytes > 0 {
            let mut cur_bytes = self.bytes.load(Ordering::Acquire);
            loop {
                let Some(next) = cur_bytes.checked_add(payload_bytes) else {
                    return Err(BudgetExceeded::Bytes {
                        requested: payload_bytes,
                        used: cur_bytes,
                        limit: self.limits.max_bytes,
                    });
                };
                if next > self.limits.max_bytes {
                    return Err(BudgetExceeded::Bytes {
                        requested: payload_bytes,
                        used: cur_bytes,
                        limit: self.limits.max_bytes,
                    });
                }
                match self.bytes.compare_exchange_weak(
                    cur_bytes,
                    next,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(actual) => cur_bytes = actual,
                }
            }
            guard.bytes = payload_bytes;
        }

        Ok(guard)
    }
}

/// RAII binary budget reservation held by a queued completion until settled or dropped.
pub(super) struct ChargeGuard {
    budget: Arc<AtomicBudget>,
    bytes: usize,
}

impl Drop for ChargeGuard {
    fn drop(&mut self) {
        if self.bytes > 0 {
            let prev = self.budget.bytes.fetch_sub(self.bytes, Ordering::AcqRel);
            debug_assert!(
                prev >= self.bytes,
                "binary completion byte charge underflow"
            );
        }
        let prev = self.budget.entries.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(prev >= 1, "binary completion entry charge underflow");
    }
}
