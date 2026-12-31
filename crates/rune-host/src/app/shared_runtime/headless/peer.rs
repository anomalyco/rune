//! Headless multi-window peer helpers: live-peer detection, menu-focus sync, and focus clearing.

use std::sync::Arc;

use super::{HeadlessSharedPriv, HeadlessSharedWindows};
use crate::runtime::Runtime;

impl<S: 'static> HeadlessSharedWindows<S> {
    #[inline]
    pub(super) fn has_live_peer_window(&self) -> bool {
        self.windows.iter().any(|w| w.keep_app_alive)
    }
}

/// Records the focused window key and points menu dispatch at that window's shared queue.
#[inline(never)]
pub(super) fn set_focused_window<S: 'static>(rt: &mut Runtime<S>, key: String) {
    let Some(host) = rt.headless_host_mut() else { return };
    let target = host
        .windows
        .iter()
        .find(|w| !w.hidden && w.key == key)
        .map(|w| Arc::clone(&w.shared));
    host.focused_window = Some(key);
    host.shared.set_focused_menu_target(target.as_ref());
}

/// Clears the focused window key when it matches and restores primary menu dispatch.
#[inline(never)]
pub(super) fn clear_focused_window_if<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let Some(host) = rt.headless_host_mut() else { return };
    if host.focused_window.as_deref() == Some(key) {
        host.focused_window = None;
        host.shared.set_focused_menu_target(None);
    }
}
