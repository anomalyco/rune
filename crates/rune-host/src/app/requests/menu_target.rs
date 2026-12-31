//! Focused-window routing and peer wake fan-out for native menus on shared multi-window apps.

use std::sync::{Arc, Weak};

use super::SharedCore;
use super::shared::Shared;

/// Per-app native menu routing state: the currently focused shared window (if any) and the live
/// peer window cores whose per-window native menu bars share this app's menu hub.
pub(super) struct MenuRouting<S: 'static> {
    focused: Option<Weak<Shared<S>>>,
    peers: Vec<Weak<SharedCore>>,
}

impl<S: 'static> Default for MenuRouting<S> {
    fn default() -> Self {
        Self { focused: None, peers: Vec::new() }
    }
}

impl<S: 'static> Shared<S> {
    /// Records which window's `Shared<S>` menu picks and key equivalents should run on.
    #[doc(hidden)] pub fn set_focused_menu_target(&self, target: Option<&Arc<Shared<S>>>) {
        let next = target.map(Arc::downgrade);
        let previous = std::mem::replace(
            &mut crate::sync::lock_unpoisoned(&self.menu_routing).focused,
            next,
        );
        drop(previous);
    }

    /// Clears the focused-menu target when it still points at `target`.
    #[doc(hidden)] pub fn clear_focused_menu_target_if(&self, target: &Arc<Shared<S>>) {
        let previous = {
            let mut routing = crate::sync::lock_unpoisoned(&self.menu_routing);
            let same = routing.focused.as_ref().is_some_and(|weak| {
                std::ptr::eq(weak.as_ptr(), Arc::as_ptr(target))
            });
            if same { routing.focused.take() } else { None }
        };
        drop(previous);
    }

    /// The focused peer's `Shared<S>` when live, otherwise the owner that holds the menus.
    #[doc(hidden)] pub fn menu_dispatch_target(self: &Arc<Self>) -> Arc<Shared<S>> {
        let weak = crate::sync::lock_unpoisoned(&self.menu_routing).focused.clone();
        if let Some(target) = weak.and_then(|weak| weak.upgrade())
            && !target.core.is_closed()
        {
            return target;
        }
        Arc::clone(self)
    }

    /// Registers a peer window's `SharedCore` so `AppHandle::set_menu` and
    /// `AppHandle::set_app_menu_title` wake it to drain updated per-window native menu bars.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn register_menu_peer(&self, peer: &Arc<SharedCore>) {
        if self.core.is_closed() || Arc::ptr_eq(&self.core, peer) {
            return;
        }
        let mut routing = crate::sync::lock_unpoisoned(&self.menu_routing);
        routing.peers.retain(|weak| weak.upgrade().is_some_and(|core| !core.is_closed()));
        if !routing.peers.iter().any(|weak| std::ptr::eq(weak.as_ptr(), Arc::as_ptr(peer))) {
            routing.peers.push(Arc::downgrade(peer));
        }
    }

    /// Wakes this owner and every live peer sharing its menu hub (outside the lock).
    #[doc(hidden)] pub fn wake_menu_peers(&self) {
        self.core.wake();
        let live: Vec<Arc<SharedCore>> = {
            let mut routing = crate::sync::lock_unpoisoned(&self.menu_routing);
            let mut live = Vec::with_capacity(routing.peers.len());
            routing.peers.retain(|weak| match weak.upgrade() {
                Some(core) if !core.is_closed() => {
                    live.push(core);
                    true
                }
                _ => false,
            });
            live
        };
        for core in live {
            core.wake();
        }
    }

    /// Clears focused menu routing and registered peer wakers when this owner host closes.
    pub(super) fn clear_menu_routing(&self) {
        let previous = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.menu_routing));
        drop(previous);
    }
}
