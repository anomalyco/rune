impl crate::runtime::RuntimeCore {
    /// Whether the committed view or any mounted `RetainedRegion` (or reused `memo` / `region`)
    /// read `Cx::clock_generation`.
    #[inline]
    #[doc(hidden)] pub fn clock_generation_read(&self) -> bool {
        self.host.clock_generation_read || self.commit.retained.clock_generation_read()
    }

    /// Recomputes the effective view-owned wall-clock wake from the non-retained base view and
    /// all currently mounted `RetainedRegion`s.
    #[inline]
    #[doc(hidden)] pub fn sync_effective_view_wall_wake(&mut self) {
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
    #[doc(hidden)] pub fn wants_clock_watch(&self) -> bool {
        self.host.has_on_clock_change
            || self.clock_generation_read()
            || self.frame.has_wall_wakes()
    }

    /// Quietly invalidates dormant cached memos/regions that recorded an older
    /// `Cx::clock_generation` when desktop clock monitoring stops so returning views do not
    /// display stale local times after an unmonitored gap. Does **not** dirty active views or
    /// invoke `App::on_clock_change`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn invalidate_dormant_clock_memos(&mut self) {
        if !self.clock_generation_read() && self.host.clock_generation_cached {
            let next = self.host.clock_generation.get().wrapping_add(1);
            self.host.clock_generation.set(next);
            self.host.clock_generation_cached = false;
        }
    }
}