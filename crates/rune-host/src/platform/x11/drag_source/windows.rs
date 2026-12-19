//! Process-wide registry of Rune's live X11 windows used for `DragItem::within_app` muting,
//! automatic drag cancellation on origin-window close, and opting windows into explicit XDND
//! drop-feedback gating.

use std::sync::{Arc, Mutex, OnceLock, Weak};

use rune_core::fx::FxHashSet;
use winit::platform::x11::WindowExtX11;

fn own_windows() -> &'static Mutex<FxHashSet<u32>> {
    static OWN: OnceLock<Mutex<FxHashSet<u32>>> = OnceLock::new();
    OWN.get_or_init(|| Mutex::new(FxHashSet::default()))
}

pub(super) fn is_own_window(xid: u32) -> bool {
    own_windows().lock().unwrap_or_else(|e| e.into_inner()).contains(&xid)
}

/// RAII guard registering one Rune X11 window for `DragItem::within_app` muting, explicit XDND
/// feedback management, and automatic drag cancellation if the origin window closes mid-drag.
#[doc(hidden)]
pub struct WindowGuard {
    xid: u32,
    window: Weak<winit::window::Window>,
}

impl WindowGuard {
    /// Registers `window`'s X11 XID, returning `None` off X11 (e.g. Wayland).
    #[doc(hidden)]
    pub fn register(window: &Arc<winit::window::Window>) -> Option<Self> {
        let (xid, _) = crate::platform::x11::window_ids(window)?;
        window.set_x11_dnd_feedback_managed(true);
        own_windows().lock().unwrap_or_else(|e| e.into_inner()).insert(xid);
        Some(Self { xid, window: Arc::downgrade(window) })
    }
}

impl Drop for WindowGuard {
    fn drop(&mut self) {
        if let Some(window) = self.window.upgrade() {
            window.set_x11_dnd_feedback_managed(false);
        }
        own_windows().lock().unwrap_or_else(|e| e.into_inner()).remove(&self.xid);
        super::wire::cancel_for_window(self.xid);
    }
}
