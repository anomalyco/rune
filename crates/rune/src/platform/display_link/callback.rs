//! Atomic sequence-locked tick snapshot, coasting counter, and CoreVideo timestamp helpers for
//! `DisplayLink`.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::Duration;
use objc2_core_video::{CVTime, CVTimeFlags};

use crate::time::Instant;

pub(super) const INITIAL_PERIOD_NS: u64 = 1_000_000_000 / 60;
pub(super) const MODE_ACTIVE: u8 = 0;
const MODE_EXPIRED: u8 = 1;

fn coast_code(ticks_left: u8) -> u8 {
    ticks_left.saturating_add(MODE_EXPIRED)
}

pub(super) struct Callback {
    /// Even-odd sequence lock protecting `(target, fired_at)` for wait-free single-writer
    /// CoreVideo updates and coherent single-reader consumption on the main thread.
    pub(super) seq: AtomicU64,
    pub(super) consumed_seq: AtomicU64,
    pub(super) target: AtomicU64,
    pub(super) fired_at: AtomicU64,
    pub(super) period_ns: AtomicU64,
    /// `MODE_ACTIVE` (0) = active wakes; `MODE_EXPIRED` (1) = coasting expired, stop pending;
    /// `n + 1` = coasting with `n` ticks left.
    pub(super) coast: AtomicU8,
    /// Coalesces active-mode wakes until the main thread consumes `target`.
    pub(super) wake_pending: AtomicBool,
    pub(super) wake: crate::runtime::Waker,
    pub(super) host_frequency: f64,
}

impl Callback {
    pub(super) fn arm_active(&self) {
        self.coast.store(MODE_ACTIVE, Ordering::SeqCst);
        self.wake_pending.store(false, Ordering::SeqCst);
    }

    pub(super) fn arm_coast(&self, ticks_left: u8) {
        self.coast.store(coast_code(ticks_left), Ordering::SeqCst);
        self.wake_pending.store(false, Ordering::SeqCst);
    }

    pub(super) fn coast_expired(&self) -> bool {
        self.coast.load(Ordering::Acquire) == MODE_EXPIRED
    }

    /// Clears `wake_pending` before reading a coherent `(target, fired_at)` snapshot so a tick
    /// arriving after this read is guaranteed to wake the main thread and never pairs a stale
    /// target with a newer fire timestamp.
    #[cfg(test)]
    pub(super) fn take_target(&self) -> (u64, u64) {
        let (target, fired_at, _) = self.take_target_seq();
        (target, fired_at)
    }

    /// Like `take_target`, also returning `Some((consumed_seq, prev_consumed_seq))` so an
    /// unchanged quiet display tick can restore the tick if no newer tick has arrived.
    pub(super) fn take_target_seq(&self) -> (u64, u64, Option<(u64, u64)>) {
        self.wake_pending.store(false, Ordering::SeqCst);
        loop {
            let s1 = self.seq.load(Ordering::SeqCst);
            let prev = self.consumed_seq.load(Ordering::Relaxed);
            if s1 == prev {
                return (0, 0, None);
            }
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let target = self.target.load(Ordering::Relaxed);
            let fired_at = self.fired_at.load(Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::SeqCst);
            if s1 == s2 {
                self.consumed_seq.store(s1, Ordering::Relaxed);
                return (target, fired_at, Some((s1, prev)));
            }
        }
    }

    /// Restores `consumed_seq` back to `prev` if no newer tick has overwritten `consumed`.
    pub(super) fn unconsume(&self, consumed: u64, prev: u64) {
        if self.seq.load(Ordering::Acquire) == consumed {
            match self.consumed_seq.compare_exchange(consumed, prev, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) | Err(_) => {}
            }
        }
    }

    pub(super) fn reset(&self) {
        self.coast.store(MODE_ACTIVE, Ordering::Relaxed);
        self.wake_pending.store(false, Ordering::Relaxed);
        let cur = self.seq.load(Ordering::Relaxed);
        self.consumed_seq.store(cur, Ordering::Relaxed);
        self.target.store(0, Ordering::Relaxed);
        self.fired_at.store(0, Ordering::Relaxed);
    }

    /// Handles one CoreVideo tick on the callback thread; returns whether to wake the main thread.
    pub(super) fn on_tick(&self, target: u64, fired_at: u64) -> bool {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Release);
        self.target.store(target, Ordering::Relaxed);
        self.fired_at.store(fired_at, Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::SeqCst);
        let prev = self.coast.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |m| {
            (m > MODE_EXPIRED).then(|| m - 1)
        });
        match prev {
            Ok(m) => m - 1 == MODE_EXPIRED,
            Err(MODE_ACTIVE) => !self.wake_pending.swap(true, Ordering::SeqCst),
            Err(_) => false,
        }
    }
}

pub(super) fn cv_period_ns(value: i64, scale: i32) -> Option<u64> {
    if value <= 0 || scale <= 0 {
        return None;
    }
    let period = Duration::try_from_secs_f64(value as f64 / scale as f64).ok()?;
    u64::try_from(period.as_nanos()).ok().filter(|&ns| ns > 0)
}

pub(super) fn nominal_period_ns(time: CVTime) -> Option<u64> {
    if time.flags & CVTimeFlags::IsIndefinite.0 != 0 {
        return None;
    }
    cv_period_ns(time.timeValue, time.timeScale)
}

pub(super) fn millihertz_period_ns(mhz: u32) -> Option<u64> {
    if mhz == 0 {
        return None;
    }
    let period = Duration::try_from_secs_f64(1000.0 / f64::from(mhz)).ok()?;
    u64::try_from(period.as_nanos()).ok().filter(|&ns| ns > 0)
}

pub(super) fn target_time(now: Instant, host_now: u64, host_target: u64, frequency: f64) -> Instant {
    let delta = Duration::from_secs_f64(host_target.abs_diff(host_now) as f64 / frequency);
    if host_target >= host_now { now + delta } else { now - delta }
}