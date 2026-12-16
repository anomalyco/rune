//! Cross-platform network reachability reported on [`Cx::network_status`] and
//! [`Runtime::network_status`](crate::Runtime::network_status), and driven on transitions to
//! [`App::on_network_change`](crate::App::on_network_change).

use super::*;
use crate::NetworkStatus;

impl CxCore {
    /// Current host [`NetworkStatus`], recording a lazy read for the view and any enclosing
    /// `memo` / `region` scope.
    #[inline]
    #[doc(hidden)] pub fn network_status(&self) -> NetworkStatus {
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
