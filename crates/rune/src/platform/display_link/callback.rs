use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

pub(super) const INITIAL_PERIOD_NS: u64 = 1_000_000_000 / 60;
const MODE_ACTIVE: u8 = 0;
const MODE_STOPPED: u8 = 1;
const MODE_EXPIRED: u8 = 2;

fn coast_code(ticks_left: u8) -> u8 {
    ticks_left.saturating_add(MODE_EXPIRED)
}

pub(super) struct Callback {
    /// Even-odd sequence lock protecting `(target, fired_at, tick_epoch)` for wait-free
    /// single-writer display-link updates and coherent single-reader consumption on the main
    /// thread.
    seq: AtomicU64,
    consumed_seq: AtomicU64,
    target: AtomicU64,
    fired_at: AtomicU64,
    /// `epoch` observed by `on_tick` when the current snapshot began (protected by `seq`).
    tick_epoch: AtomicU64,
    /// Incremented by `reset()` so in-flight ticks from before a stop are discarded without
    /// racing `on_tick` on `target`, `fired_at`, or `consumed_seq`.
    epoch: AtomicU64,
    pub(super) period_ns: AtomicU64,
    /// `MODE_ACTIVE` (0) = active wakes; `MODE_STOPPED` (1) = link stopped/paused, ignore stray
    /// callbacks; `MODE_EXPIRED` (2) = coasting expired, stop pending; `n + 2` = coasting with
    /// `n` ticks left.
    coast: AtomicU8,
    /// Coalesces active-mode wakes until the main thread consumes `target`.
    wake_pending: AtomicBool,
    pub(super) wake: crate::runtime::Waker,
    pub(super) host_frequency: f64,
}

impl Callback {
    pub(super) fn new(wake: crate::runtime::Waker, host_frequency: f64) -> Self {
        Self {
            seq: AtomicU64::new(0),
            consumed_seq: AtomicU64::new(0),
            target: AtomicU64::new(0),
            fired_at: AtomicU64::new(0),
            tick_epoch: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
            period_ns: AtomicU64::new(INITIAL_PERIOD_NS),
            coast: AtomicU8::new(MODE_STOPPED),
            wake_pending: AtomicBool::new(false),
            wake,
            host_frequency,
        }
    }

    pub(super) fn arm_active(&self) {
        self.coast.store(MODE_ACTIVE, Ordering::SeqCst);
        self.wake_pending.store(false, Ordering::SeqCst);
    }

    pub(super) fn arm_coast(&self, ticks_left: u8) {
        self.coast.store(coast_code(ticks_left), Ordering::SeqCst);
        self.wake_pending.store(false, Ordering::SeqCst);
    }

    /// Whether the link is stopped/paused and any stray in-flight callbacks should be ignored.
    pub(super) fn is_stopped(&self) -> bool {
        self.coast.load(Ordering::Acquire) == MODE_STOPPED
    }

    #[cfg(test)]
    pub(super) fn is_wake_pending(&self) -> bool {
        self.wake_pending.load(Ordering::Acquire)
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
        let epoch = self.epoch.load(Ordering::Acquire);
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
            let tick_epoch = self.tick_epoch.load(Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Relaxed);
            if s1 == s2 {
                self.consumed_seq.store(s1, Ordering::Relaxed);
                if tick_epoch != epoch {
                    return (0, 0, None);
                }
                return (target, fired_at, Some((s1, prev)));
            }
        }
    }

    /// Restores `consumed_seq` back to `prev` if no newer tick has overwritten `consumed`.
    pub(super) fn unconsume(&self, consumed: u64, prev: u64) {
        if self.seq.load(Ordering::Acquire) == consumed {
            match self.consumed_seq.compare_exchange(
                consumed,
                prev,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) | Err(_) => {}
            }
        }
    }

    /// Disarms callbacks for an idle-paused `CaDisplayLink` while preserving any unclaimed fresh
    /// tick snapshot (`seq`/`consumed_seq`/`target`/`fired_at`).
    ///
    /// When an unchanged quiet `DisplayTick` calls `unclaim()` followed by `coast()`, input
    /// arriving before scanout can still consume that unclaimed tick; if the window stays idle
    /// longer, `resolve_tick`'s freshness check discards the aged snapshot cleanly.
    pub(super) fn pause_stopped(&self) {
        self.coast.store(MODE_STOPPED, Ordering::SeqCst);
        self.wake_pending.store(false, Ordering::SeqCst);
    }

    /// Disarms the callback for a hard-stopped or detached link so stray in-flight callbacks emit
    /// no wakes and no tick target survives across stop/detach boundaries.
    pub(super) fn reset(&self) {
        self.pause_stopped();
        // Keep `on_tick` the sole writer of `(seq, target, fired_at, tick_epoch)` so an in-flight
        // tick on `DisplayLinkThread` cannot tear with `reset()` or leak past a stop boundary.
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// Sets `wake_pending` if clear, returning `true` when the caller should wake the main thread.
    ///
    /// Loads `wake_pending` with `SeqCst` before attempting an atomic swap so coalesced ticks
    /// avoid dirtying the cache line while preserving Dekker ordering with [`Self::take_target_seq`].
    #[inline]
    fn try_arm_wake(&self) -> bool {
        !self.wake_pending.load(Ordering::SeqCst) && !self.wake_pending.swap(true, Ordering::SeqCst)
    }

    /// Records a display tick snapshot and returns whether to wake the main thread.
    ///
    /// Ignores callbacks while stopped (`MODE_STOPPED`), coalesces active wakes whenever
    /// `wake_pending` is already set (avoiding redundant `CFRunLoopSourceSignal` wakes and atomic
    /// RMWs), and preserves Dekker ordering with [`Self::take_target_seq`] so no active tick can
    /// miss waking an idle event loop.
    pub(super) fn on_tick(&self, target: u64, fired_at: u64) -> bool {
        // Load `epoch` before checking `coast`: `reset()` stores `MODE_STOPPED` before bumping
        // `epoch`, so any tick stamped with the new epoch observes `MODE_STOPPED` until re-armed.
        let epoch = self.epoch.load(Ordering::SeqCst);
        if self.coast.load(Ordering::SeqCst) == MODE_STOPPED {
            return false;
        }
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        // Pairs with the reader's `fence(Acquire)` so the relaxed payload stores below cannot
        // reorder above the odd `seq` store on ARM64.
        std::sync::atomic::fence(Ordering::Release);
        self.target.store(target, Ordering::Relaxed);
        self.fired_at.store(fired_at, Ordering::Relaxed);
        self.tick_epoch.store(epoch, Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::SeqCst);
        if self.epoch.load(Ordering::SeqCst) != epoch {
            return false;
        }
        match self.coast.load(Ordering::SeqCst) {
            MODE_ACTIVE => self.try_arm_wake(),
            MODE_STOPPED | MODE_EXPIRED => false,
            _ => {
                let prev = self
                    .coast
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |m| {
                        (m > MODE_EXPIRED).then(|| m - 1)
                    });
                match prev {
                    Ok(m) => m - 1 == MODE_EXPIRED,
                    Err(MODE_ACTIVE) => self.try_arm_wake(),
                    Err(_) => false,
                }
            }
        }
    }
}
