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
#[doc(hidden)] pub enum KeyedWakeOp {
    /// Arm or replace the key's wake with a normalized absolute deadline on the logical clock.
    At(f64),
    /// Arm or replace the key's wake with a duration relative to the scheduling clock.
    After(std::time::Duration),
    /// Arm or replace the key's wake with a wall-clock deadline (nanoseconds since `UNIX_EPOCH`).
    AtWall(i128),
    /// Remove any pending wake armed under this key.
    Cancel,
}

/// One coalesced keyed wake request stored in [`TxCold`](super::TxCold).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct KeyedWake {
    pub key: WakeKey,
    #[doc(hidden)] pub op: KeyedWakeOp,
}

/// Normalizes an absolute deadline onto the non-negative logical clock without losing precision
/// to relative `(due - clock) + now` round-tripping.
///
/// Returns `None` for non-finite values (`NaN`, `±INFINITY`), `Some(0.0)` for `due <= 0.0`
/// (collapsing `-0.0` to `+0.0`), the exact `due` when it fits in [`std::time::Duration`], and
/// `clock + 1y` when a finite deadline exceeds `Duration`'s range (matching [`Tx::wake_delay`]).
#[inline]
#[doc(hidden)] pub fn normalize_wake_deadline(due: f64, clock: f64) -> Option<f64> {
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

    /// Wake the app's `poll` hook once the system wall clock reaches `at`.
    ///
    /// Unlike [`Tx::wake_at`] and [`Tx::wake_after`], which run on the monotonic logical clock,
    /// wall-clock deadlines automatically re-evaluate on sleep/wake, NTP steps, manual clock
    /// adjustments, and [`ClockChangeKind`](crate::ClockChangeKind) notifications without polling.
    /// A deadline already at or before the current wall time wakes on the next turn.
    pub fn wake_at_wall_time(&mut self, at: crate::time::SystemTime) {
        self.cold_mut()
            .wall_wakes
            .push(crate::clock::system_time_to_unix_ns(at));
    }

    /// Wake the app's `poll` hook once the system wall clock reaches `at`, replacing any earlier
    /// monotonic or wall-clock wake armed under `key`. Call [`Tx::cancel_wake`] to disarm it
    /// before it fires.
    pub fn wake_at_wall_time_key(&mut self, key: WakeKey, at: crate::time::SystemTime) {
        let deadline_ns = crate::clock::system_time_to_unix_ns(at);
        self.cold_mut()
            .set_keyed_wake(key, KeyedWakeOp::AtWall(deadline_ns));
    }

    /// Wake the app's `poll` hook once the system wall clock reaches `epoch_ms` (milliseconds
    /// since `UNIX_EPOCH`, matching [`LocalTime::at`](crate::time::LocalTime::at)).
    pub fn wake_at_unix(&mut self, epoch_ms: i64) {
        self.cold_mut()
            .wall_wakes
            .push(crate::clock::unix_ms_to_unix_ns(epoch_ms));
    }

    /// Wake the app's `poll` hook once the system wall clock reaches `epoch_ms` (milliseconds
    /// since `UNIX_EPOCH`), replacing any earlier wake armed under `key`.
    pub fn wake_at_unix_key(&mut self, key: WakeKey, epoch_ms: i64) {
        let deadline_ns = crate::clock::unix_ms_to_unix_ns(epoch_ms);
        self.cold_mut()
            .set_keyed_wake(key, KeyedWakeOp::AtWall(deadline_ns));
    }

    /// Cancels any pending wake armed under `key` via [`Tx::wake_at_key`],
    /// [`Tx::wake_after_key`], [`Tx::wake_at_wall_time_key`], or [`Tx::wake_at_unix_key`].
    ///
    /// Cancelling a key that was never armed or has already fired is a no-op. Unkeyed wakes
    /// scheduled with [`Tx::wake_at`], [`Tx::wake_after`], [`Tx::wake_at_wall_time`], or
    /// [`Tx::wake_at_unix`] and wakes under other keys are unaffected. Within the same turn, the
    /// last call for `key` wins.
    pub fn cancel_wake(&mut self, key: WakeKey) {
        self.cold_mut().set_keyed_wake(key, KeyedWakeOp::Cancel);
    }

    /// Whether this transaction requests an immediate next-frame wake at `clock`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn has_immediate_wake(&self, clock: f64) -> bool {
        let wall_ns = self.wall_time_ns.unwrap_or_else(|| {
            crate::clock::system_time_to_unix_ns(crate::time::system_now())
        });
        self.has_immediate_wake_at(clock, wall_ns)
    }

    /// Whether this transaction requests an immediate next-frame wake at `(clock, wall_ns)`
    /// (an unkeyed zero-duration wake, a due wall-clock wake, or a coalesced keyed wake due now).
    #[doc(hidden)] pub fn has_immediate_wake_at(&self, clock: f64, wall_ns: i128) -> bool {
        self.wakes.iter().any(std::time::Duration::is_zero)
            || self.cold().is_some_and(|cold| {
                cold.wall_wakes.iter().any(|&due_ns| due_ns <= wall_ns)
                    || cold.keyed_wakes.iter().any(|w| match w.op {
                        KeyedWakeOp::After(d) => d.is_zero(),
                        KeyedWakeOp::At(due) => due <= clock,
                        KeyedWakeOp::AtWall(due_ns) => due_ns <= wall_ns,
                        KeyedWakeOp::Cancel => false,
                    })
            })
    }

    /// Whether this transaction requests any wake (including a positive relative delay anchored at
    /// `polled_at`) that is already due at `(now, wall_now_ns)`.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn has_due_wake_at(
        &self,
        polled_at: f64,
        now: f64,
        wall_now_ns: i128,
    ) -> bool {
        if !polled_at.is_finite() || !now.is_finite() {
            return true;
        }
        let at_due = |due: f64| !due.is_finite() || due <= now;
        let rel_due = |d: &std::time::Duration| d.is_zero() || at_due(polled_at + d.as_secs_f64());
        self.wakes.iter().any(rel_due)
            || self.cold().is_some_and(|cold| {
                cold.wall_wakes.iter().any(|&due_ns| due_ns <= wall_now_ns)
                    || cold.keyed_wakes.iter().any(|w| match w.op {
                        KeyedWakeOp::After(d) => rel_due(&d),
                        KeyedWakeOp::At(due) => at_due(due),
                        KeyedWakeOp::AtWall(due_ns) => due_ns <= wall_now_ns,
                        KeyedWakeOp::Cancel => false,
                    })
            })
    }

    /// Whether `self` carries only optional wake scheduling entries (`wakes`, `wall_wakes`,
    /// `keyed_wakes`) with default [`super::Commit::Animate`] and zero other queued requests or
    /// local outputs. Reuses [`Self::is_clean_for_text_coalesce`] so exhaustive destructuring
    /// covers every `Tx` and `TxCold` field.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn is_timer_only(&mut self) -> bool {
        if self.commit != super::Commit::Animate || self.raw_pointer.is_some() {
            return false;
        }
        let wakes = std::mem::take(&mut self.wakes);
        let (wall, keyed) = match self.cold.as_deref_mut() {
            Some(cold) => (
                std::mem::take(&mut cold.wall_wakes),
                std::mem::take(&mut cold.keyed_wakes),
            ),
            None => (Vec::new(), Vec::new()),
        };
        let clean = self.is_clean_for_text_coalesce()
            && self.cold().is_none_or(|c| c.trace.is_none());
        self.wakes = wakes;
        if let Some(cold) = self.cold.as_deref_mut() {
            cold.wall_wakes = wall;
            cold.keyed_wakes = keyed;
        }
        clean
    }

    /// Moves only wake scheduling entries (`wakes`, `wall_wakes`, `keyed_wakes`) out of `self`
    /// into `dst`, leaving `dst.commit` and all non-wake fields untouched and avoiding allocating
    /// `dst.cold` when no wall or keyed wakes are present.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn move_wakes_into(&mut self, dst: &mut Tx) {
        dst.wakes.append(&mut self.wakes);
        if let Some(cold) = self.cold.as_deref_mut()
            && (!cold.wall_wakes.is_empty() || !cold.keyed_wakes.is_empty())
        {
            let dst_cold = dst.cold_mut();
            dst_cold.wall_wakes.append(&mut cold.wall_wakes);
            for wake in cold.keyed_wakes.drain(..) {
                dst_cold.set_keyed_wake(wake.key, wake.op);
            }
        }
    }

    /// Whether this transaction carries at least one wake request that arms (rather than only
    /// cancels) a timer.
    #[doc(hidden)] pub fn has_arming_wakes(&self) -> bool {
        !self.wakes.is_empty()
            || self.cold().is_some_and(|cold| {
                !cold.wall_wakes.is_empty()
                    || cold
                        .keyed_wakes
                        .iter()
                        .any(|w| !matches!(w.op, KeyedWakeOp::Cancel))
            })
    }
}
