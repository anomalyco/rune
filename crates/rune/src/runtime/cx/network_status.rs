//! Cross-platform network reachability reported on [`Cx::network_status`] and
//! [`Runtime::network_status`](crate::Runtime::network_status), and driven on transitions to
//! [`App::on_network_change`](crate::App::on_network_change).

use super::*;
use crate::{NetworkStatus, PanicPhase};

impl CxCore {
    /// Current host [`NetworkStatus`], recording a lazy read for the view and any enclosing
    /// `memo` / `region` scope.
    #[inline]
    pub(crate) fn network_status(&self) -> NetworkStatus {
        let value = self.network_status.get();
        self.network_status_read.set(true);
        crate::memo::read_network_status(&self.network_status, value);
        value
    }
}

impl<S> Cx<S> {
    /// Current network reachability and active path characteristics reported by the host OS or
    /// browser ([`NetworkStatus::UNKNOWN`] before the platform monitor reports or in headless
    /// runs until overridden via [`Runtime::set_network_status`](crate::Runtime::set_network_status)).
    ///
    /// Lazy read-tracked: views, `memo`, and `region` scopes that read this rebuild automatically
    /// when connectivity or path properties change (such as offline/online transitions, Wi-Fi <->
    /// Cellular handoffs, or metered/Low Data Mode changes), while unrelated memos and views that
    /// never call this stay cached.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, NetworkKind, NetworkStatus, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let net = cx.network_status();
    ///     el().key(if net.is_online() { "online" } else { "offline" }).size(10.0, 10.0)
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.frame(0.0);
    /// assert!(rt.find("online").is_some());
    /// rt.set_network_status(NetworkStatus::OFFLINE);
    /// rt.frame(1.0 / 60.0);
    /// assert!(rt.find("offline").is_some());
    /// rt.set_network_status(NetworkStatus::online_with(NetworkKind::Wifi));
    /// rt.frame(2.0 / 60.0);
    /// assert!(rt.find("online").is_some());
    /// ```
    #[inline(always)]
    pub fn network_status(&self) -> NetworkStatus {
        self.core.network_status()
    }
}

impl RuntimeCore {
    /// Current stored [`NetworkStatus`] for this runtime ([`NetworkStatus::UNKNOWN`] by default).
    #[inline]
    pub(crate) fn network_status(&self) -> NetworkStatus {
        self.host.network_status.get()
    }

    /// Whether this runtime wants live OS network path monitoring (either `App::on_network_change`
    /// is registered or the last committed view read `Cx::network_status`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn wants_network_watch(&self) -> bool {
        self.host.has_on_network_change || self.host.network_status_read
    }

    /// Updates the stored [`NetworkStatus`] (sanitized), marking the view dirty only when the
    /// value changed and the last committed view (or a reused `memo` / `region`) read
    /// [`Cx::network_status`]. Returns whether the stored value changed.
    #[inline]
    pub(crate) fn sync_network_status(&mut self, status: NetworkStatus) -> bool {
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

    /// Updates the stored [`NetworkStatus`] (sanitized) and, on a real transition, marks the view
    /// dirty if [`Cx::network_status`] was read and invokes [`App::on_network_change`] if
    /// registered. Returns whether the stored status changed.
    pub(crate) fn set_network_status(
        &mut self,
        app: &mut dyn AppDriver,
        status: NetworkStatus,
    ) -> bool {
        let clean = status.sanitized();
        if !self.sync_network_status(clean) {
            return false;
        }
        if app.has_on_network_change() {
            let (mut one, stall) = self.begin_update(app);
            if self.panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled());
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    app.on_network_change(clean, &mut one);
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
                app.on_network_change(clean, &mut one);
                self.finish_update(app, stall, one, true, false);
            }
        }
        true
    }
}

#[cfg(test)]
#[path = "network_status_tests.rs"]
mod tests;
