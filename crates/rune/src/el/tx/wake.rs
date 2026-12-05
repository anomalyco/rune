//! Keyed, cancellable timer wakes on [`Tx`].

use super::Tx;

/// Fallback delay when a finite deadline exceeds [`std::time::Duration`]'s range: one year.
const MAX_WAKE_SECS: f64 = 31_536_000.0;

/// Caller-chosen token identifying a replaceable, cancellable wake within one window or
/// overlay's runtime ([`Tx::wake_at_key`], [`Tx::wake_after_key`], [`Tx::cancel_wake`]).
///
/// `WakeKey` is `Copy` (`u64`) with a `const fn` constructor so static constants and per-item
/// numeric identifiers can be re-requested from `poll` on every animated frame without
/// heap-allocating a key. Keys only need to be unique within one surface's runtime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WakeKey(u64);

impl WakeKey {
    /// Creates a wake key from a runtime-local `u64` identifier.
    #[inline]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Returns the raw `u64` identifier backing this wake key.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Pending mutation for a single [`WakeKey`] collected on [`TxCold`](super::TxCold).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum KeyedWakeOp {
    /// Arm or replace the key's wake with a normalized absolute deadline on the logical clock.
    At(f64),
    /// Arm or replace the key's wake with a duration relative to the scheduling clock.
    After(std::time::Duration),
    /// Remove any pending wake armed under this key.
    Cancel,
}

/// One coalesced keyed wake request stored in [`TxCold`](super::TxCold).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct KeyedWake {
    pub(crate) key: WakeKey,
    pub(crate) op: KeyedWakeOp,
}

/// Normalizes an absolute deadline onto the non-negative logical clock without losing precision
/// to relative `(due - clock) + now` round-tripping.
///
/// Returns `None` for non-finite values (`NaN`, `±INFINITY`), `Some(0.0)` for `due <= 0.0`
/// (collapsing `-0.0` to `+0.0`), the exact `due` when it fits in [`std::time::Duration`], and
/// `clock + 1y` when a finite deadline exceeds `Duration`'s range (matching [`Tx::wake_delay`]).
#[inline]
pub(crate) fn normalize_wake_deadline(due: f64, clock: f64) -> Option<f64> {
    if !due.is_finite() {
        return None;
    }
    if due <= 0.0 {
        return Some(0.0);
    }
    let base = if clock.is_finite() { clock.max(0.0) } else { 0.0 };
    if std::time::Duration::try_from_secs_f64(due).is_ok()
        && std::time::Duration::try_from_secs_f64((due - base).max(0.0)).is_ok()
    {
        Some(due)
    } else {
        Some(base + MAX_WAKE_SECS)
    }
}

impl Tx {
    /// Wake the app's `poll` hook once the logical clock reaches `due` (seconds on
    /// [`Tx::clock`]), replacing any earlier wake armed under `key`.
    ///
    /// Unlike [`Tx::wake_at`], `wake_at_key` preserves the exact absolute `f64` deadline so
    /// re-requesting the same `key` and `due` from `poll` across advancing frames is a no-op
    /// with no re-sort and no change to the host's wake. Updating `key` with a different
    /// deadline replaces the old entry in place without accumulating stale deadlines.
    ///
    /// A deadline already at or before the clock wakes the next frame (`due <= 0.0` normalizes
    /// to `0.0`). A finite deadline past [`std::time::Duration`]'s range is clamped to one year
    /// from [`Tx::clock`]. A non-finite deadline (`f64::INFINITY`, `f64::NEG_INFINITY`,
    /// `f64::NAN`) cancels any existing wake armed under `key`.
    #[cfg_attr(feature = "frame-profile", track_caller)]
    pub fn wake_at_key(&mut self, key: WakeKey, due: f64) {
        match normalize_wake_deadline(due, self.clock) {
            Some(deadline) => {
                #[cfg(feature = "frame-profile")]
                if let Some(wake) = Tx::wake_delay(deadline, self.clock) {
                    crate::frame::live_log::waker(std::panic::Location::caller(), wake);
                }
                self.cold_mut().set_keyed_wake(key, KeyedWakeOp::At(deadline));
            }
            None => self.cancel_wake(key),
        }
    }

    /// Wake the app's `poll` hook after an unscaled `duration`, replacing any earlier wake
    /// armed under `key`.
    ///
    /// Calling `wake_after_key` repeatedly with the same `key` replaces that key's deadline
    /// rather than accumulating earlier deadlines, making debounce and waiting-poll timers a
    /// single call. Call [`Tx::cancel_wake`] to disarm it before it fires.
    #[cfg_attr(feature = "frame-profile", track_caller)]
    pub fn wake_after_key(&mut self, key: WakeKey, duration: std::time::Duration) {
        #[cfg(feature = "frame-profile")]
        crate::frame::live_log::waker(std::panic::Location::caller(), duration);
        self.cold_mut().set_keyed_wake(key, KeyedWakeOp::After(duration));
    }

    /// Cancels any pending wake armed under `key` via [`Tx::wake_at_key`] or
    /// [`Tx::wake_after_key`].
    ///
    /// Cancelling a key that was never armed or has already fired is a no-op. Unkeyed wakes
    /// scheduled with [`Tx::wake_at`] or [`Tx::wake_after`] and wakes under other keys are
    /// unaffected. Within the same turn, the last call for `key` wins (`wake_at_key` then
    /// `cancel_wake` disarms; `cancel_wake` then `wake_at_key` arms).
    pub fn cancel_wake(&mut self, key: WakeKey) {
        self.cold_mut().set_keyed_wake(key, KeyedWakeOp::Cancel);
    }

    /// Whether this transaction requests an immediate next-frame wake at `clock` (either an
    /// unkeyed zero-duration wake or a coalesced keyed wake due at or before `clock`).
    pub(crate) fn has_immediate_wake(&self, clock: f64) -> bool {
        self.wakes.iter().any(std::time::Duration::is_zero)
            || self.cold().is_some_and(|cold| {
                cold.keyed_wakes.iter().any(|w| match w.op {
                    KeyedWakeOp::After(d) => d.is_zero(),
                    KeyedWakeOp::At(due) => due <= clock,
                    KeyedWakeOp::Cancel => false,
                })
            })
    }

    /// Whether this transaction carries at least one wake request that arms (rather than only
    /// cancels) a timer.
    pub(crate) fn has_arming_wakes(&self) -> bool {
        !self.wakes.is_empty()
            || self.cold().is_some_and(|cold| {
                cold.keyed_wakes
                    .iter()
                    .any(|w| !matches!(w.op, KeyedWakeOp::Cancel))
            })
    }
}
