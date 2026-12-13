//! Wall-clock time, reactive clock/time-zone generation, and view-owned wall-clock wakes on
//! [`Cx`](super::Cx).

use super::{Cx, CxCore};
impl CxCore {
    pub(crate) fn clock_generation(&self) -> u64 {
        let generation = self.clock_generation.get();
        self.clock_generation_read.set(true);
        crate::memo::read_clock_generation(&self.clock_generation, generation);
        generation
    }

    pub(crate) fn wall_time(&self) -> crate::time::SystemTime {
        crate::clock::unix_ns_to_system_time(self.wall_now_ns.get())
    }

    pub(crate) fn unix_ms(&self) -> i64 {
        crate::clock::unix_ns_to_unix_ms(self.wall_now_ns.get())
    }

    pub(crate) fn wake_at_wall_ns(&self, deadline_ns: i128) {
        let merged = match self.wall_wake.get() {
            Some(cur) => cur.min(deadline_ns),
            None => deadline_ns,
        };
        self.wall_wake.set(Some(merged));
        crate::memo::read_wall_wake(&self.wall_now_ns, deadline_ns);
    }

    pub(crate) fn wake_at_wall_time(&self, at: crate::time::SystemTime) {
        self.wake_at_wall_ns(crate::clock::system_time_to_unix_ns(at));
    }

    pub(crate) fn wake_at_unix(&self, epoch_ms: i64) {
        self.wake_at_wall_ns(crate::clock::unix_ms_to_unix_ns(epoch_ms));
    }
}

impl<S> Cx<S> {
    /// Reactive generation counter incremented whenever the OS reports a time-zone,
    /// sleep/wake, or system wall-clock change (or when
    /// [`Runtime::notify_clock_change`](crate::Runtime::notify_clock_change) is called).
    /// Reading this inside a [`memo`](crate::memo) or [`region`](crate::region) records a
    /// dependency so the cached subtree automatically rebuilds on clock or time-zone changes.
    #[inline(always)]
    pub fn clock_generation(&self) -> u64 {
        self.core.clock_generation()
    }

    /// The current wall-clock time as this view builds (reflecting
    /// [`Runtime::set_wall_time`](crate::Runtime::set_wall_time) in headless tests, or
    /// [`rune::time::system_now`](crate::time::system_now) live).
    #[inline(always)]
    pub fn wall_time(&self) -> crate::time::SystemTime {
        self.core.wall_time()
    }

    /// The current wall-clock time in milliseconds since `UNIX_EPOCH` (matching
    /// [`LocalTime::at`](crate::time::LocalTime::at)).
    #[inline(always)]
    pub fn unix_ms(&self) -> i64 {
        self.core.unix_ms()
    }

    /// Requests a view rebuild once the system wall clock reaches `at`.
    ///
    /// Unlike monotonic timers, wall-clock wakes automatically re-evaluate on sleep/wake,
    /// NTP steps, and [`ClockChangeKind`](crate::ClockChangeKind) notifications without
    /// polling, and are automatically cleared when the view stops requesting them (for
    /// example when a clock or relative-time label unmounts). Safe to call inside a
    /// [`memo`](crate::memo): the memo stays cached until `at` arrives and replays the wake
    /// across unrelated commits.
    #[inline(always)]
    pub fn wake_at_wall_time(&self, at: crate::time::SystemTime) {
        self.core.wake_at_wall_time(at);
    }

    /// Requests a view rebuild once the system wall clock reaches `epoch_ms` (milliseconds
    /// since `UNIX_EPOCH`, matching [`LocalTime::at`](crate::time::LocalTime::at)).
    #[inline(always)]
    pub fn wake_at_unix(&self, epoch_ms: i64) {
        self.core.wake_at_unix(epoch_ms);
    }
}

impl crate::runtime::RuntimeCore {
    /// Whether the committed view or any mounted `RetainedRegion` (or reused `memo` / `region`)
    /// read `Cx::clock_generation`.
    #[inline]
    pub(crate) fn clock_generation_read(&self) -> bool {
        self.host.clock_generation_read || self.commit.retained.clock_generation_read()
    }

    /// Recomputes the effective view-owned wall-clock wake from the non-retained base view and
    /// all currently mounted `RetainedRegion`s.
    #[inline]
    pub(in crate::runtime) fn sync_effective_view_wall_wake(&mut self) {
        let effective = match (self.host.base_view_wall_wake, self.commit.retained.wall_wake()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.frame.set_view_wall_wake(effective);
    }

    /// Whether this runtime wants live OS wall-clock and time-zone monitoring (either
    /// `App::on_clock_change` is registered, the last committed view or a mounted `RetainedRegion`
    /// or reused `memo` / `region` read `Cx::clock_generation`, or at least one wall-clock wake
    /// is armed).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn wants_clock_watch(&self) -> bool {
        self.host.has_on_clock_change
            || self.clock_generation_read()
            || self.frame.has_wall_wakes()
    }

    /// Quietly invalidates dormant cached memos/regions that recorded an older
    /// `Cx::clock_generation` when desktop clock monitoring stops so returning views do not
    /// display stale local times after an unmonitored gap. Does **not** dirty active views or
    /// invoke `App::on_clock_change`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn invalidate_dormant_clock_memos(&mut self) {
        if !self.clock_generation_read() && self.host.clock_generation_cached {
            let next = self.host.clock_generation.get().wrapping_add(1);
            self.host.clock_generation.set(next);
            self.host.clock_generation_cached = false;
        }
    }
}