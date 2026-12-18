use crate::runtime::{AppDriver, RuntimeCore};
use crate::{NetworkStatus, PanicPhase};

impl RuntimeCore {
    /// Current stored [`NetworkStatus`] for this runtime ([`NetworkStatus::UNKNOWN`] by default).
    #[inline]
    #[doc(hidden)] pub fn network_status(&self) -> NetworkStatus {
        self.host.network_status.get()
    }

    /// Whether this runtime wants live OS network path monitoring (either `App::on_network_change`
    /// is registered or the last committed view read `Cx::network_status`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn wants_network_watch(&self) -> bool {
        self.host.has_on_network_change || self.host.network_status_read
    }

    /// Updates the stored [`NetworkStatus`] (sanitized), marking the view dirty only when the
    /// value changed and the last committed view (or a reused `memo` / `region`) read
    /// [`Cx::network_status`]. Returns whether the stored value changed.
    #[inline]
    #[doc(hidden)] pub fn sync_network_status(&mut self, status: NetworkStatus) -> bool {
        let clean = status.sanitized();
        if self.host.network_status.get() == clean {
            return false;
        }
        self.host.network_status.set(clean);
        if self.host.network_status_read {
            self.commit.dirty = true;
        }
        true
    }

    /// Monotonic counter incremented on every network status or same-kind path transition.
    #[inline]
    #[doc(hidden)] pub fn network_path_generation(&self) -> u64 {
        self.host.network_path_generation
    }

    fn invoke_on_network_change(&mut self, app: &mut dyn AppDriver, status: NetworkStatus) {
        if !app.has_on_network_change() || self.is_panicked() {
            return;
        }
        let (mut one, stall) = self.begin_update(app);
        if self.panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(
                self.panic_location_capture_enabled(),
            );
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                app.on_network_change(status, &mut one);
            })) {
                Ok(()) => {
                    self.finish_update(app, stall, one, true, false);
                }
                Err(payload) => {
                    drop(one);
                    stall.end_named("on_network_change");
                    self.handle_caught_panic(app, PanicPhase::Handler, payload);
                }
            }
        } else {
            app.on_network_change(status, &mut one);
            self.finish_update(app, stall, one, true, false);
        }
    }

    /// Updates the stored [`NetworkStatus`] (sanitized) and, on a real transition, increments
    /// [`Self::network_path_generation`], marks the view dirty if [`Cx::network_status`] was read,
    /// and invokes [`App::on_network_change`] if registered. Returns whether the stored status
    /// changed.
    #[doc(hidden)] pub fn set_network_status(
        &mut self,
        app: &mut dyn AppDriver,
        status: NetworkStatus,
    ) -> bool {
        let clean = status.sanitized();
        if !self.sync_network_status(clean) {
            return false;
        }
        self.host.network_path_generation = self.host.network_path_generation.wrapping_add(1);
        self.invoke_on_network_change(app, clean);
        true
    }

    /// Signals a same-kind network path transition (for example Wi-Fi AP roaming, VPN toggle, or
    /// DHCP IP/gateway change): increments [`Self::network_path_generation`] and invokes
    /// [`App::on_network_change`] with the current [`NetworkStatus`] without dirtying views or
    /// memos that only read [`Cx::network_status`].
    #[doc(hidden)] pub fn notify_network_path_change_with_driver(&mut self, app: &mut dyn AppDriver) {
        let current = self.host.network_status.get();
        self.host.network_path_generation = self.host.network_path_generation.wrapping_add(1);
        self.invoke_on_network_change(app, current);
    }

    /// Applies a deduplicated desktop `NetworkWatch` snapshot tagged with monotonic `watch_gen`.
    /// Returns `true` when either the status or the path generation advanced and
    /// [`App::on_network_change`] was eligible to fire.
    #[doc(hidden)] pub fn apply_network_watch_snapshot(
        &mut self,
        app: &mut dyn AppDriver,
        status: NetworkStatus,
        watch_gen: u64,
    ) -> bool {
        if watch_gen == 0 {
            return self.set_network_status(app, status);
        }
        if watch_gen <= self.host.last_network_watch_gen {
            return false;
        }
        let prev_gen = std::mem::replace(&mut self.host.last_network_watch_gen, watch_gen);
        let clean = status.sanitized();
        let status_changed = self.sync_network_status(clean);
        if prev_gen == 0 && !status_changed {
            return false;
        }
        self.host.network_path_generation = self.host.network_path_generation.wrapping_add(1);
        self.invoke_on_network_change(app, clean);
        true
    }
}
