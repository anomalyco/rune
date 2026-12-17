//! X11 `WM_TRANSIENT_FOR` and `_NET_WM_STATE_MODAL` attachment before mapping.
//!
//! Property-list helpers and parent XID validation live in cross-platform functions tested on
//! every host; the `x11rb` roundtrip runs on Unix X11 targets (`#[cfg(x11)]`) while the window
//! is still unmapped so the window manager observes `WM_TRANSIENT_FOR` and `_NET_WM_STATE_MODAL`
//! on initial `MapWindow`.

use crate::window::spec::TransientOutcome;

/// Validates a child/parent X11 window ID pair before talking to the X server.
/// Rejects XID `0` (`NONE`) and self-parenting.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub const fn validate_parent_xid(child_xid: u32, parent_xid: u32) -> Result<u32, TransientOutcome> {
    if parent_xid == 0 || parent_xid == child_xid {
        Err(TransientOutcome::ParentGone)
    } else {
        Ok(parent_xid)
    }
}

/// Appends `atom` to an existing `_NET_WM_STATE` atom list without duplicating it (preserving
/// order). Returns `None` if `atom` is `0`.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn merge_atom_property(existing: &[u32], atom: u32) -> Option<Vec<u32>> {
    if atom == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(existing.len() + 1);
    let mut seen = false;
    for &item in existing {
        if item != 0 && !out.contains(&item) {
            if item == atom {
                seen = true;
            }
            out.push(item);
        }
    }
    if !seen {
        out.push(atom);
    }
    Some(out)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
mod native {
    use winit::platform::x11::WindowExtX11;

    use super::validate_parent_xid;
    use crate::window::spec::{TransientOutcome, TransientParent};

    fn apply_xids(window: &winit::window::Window, child_xid: u32, parent_xid: u32, modal: bool) -> TransientOutcome {
        let Ok(parent_xid) = validate_parent_xid(child_xid, parent_xid) else {
            return TransientOutcome::ParentGone;
        };
        match window.set_x11_transient_for(parent_xid, modal) {
            Ok(()) => TransientOutcome::Applied,
            Err(true) => TransientOutcome::ParentGone,
            Err(false) => TransientOutcome::Unsupported,
        }
    }

    /// Sets `WM_TRANSIENT_FOR` (and `_NET_WM_STATE_MODAL` when `modal` is true) on an unmapped
    /// X11 `window` directly on `rune-window`'s primary X11 connection.
    #[doc(hidden)] pub fn apply(
        window: &winit::window::Window,
        parent: &TransientParent,
        modal: bool,
    ) -> TransientOutcome {
        let Some(child_xid) = window.x11_window_id() else {
            return TransientOutcome::Unsupported;
        };
        match parent {
            TransientParent::X11Window(parent_xid) => apply_xids(window, child_xid, *parent_xid, modal),
            TransientParent::WaylandXdgForeign(_) => TransientOutcome::Unsupported,
            TransientParent::Window(parent_handle) => {
                let Some(parent_window) = parent_handle.native_window() else {
                    return TransientOutcome::ParentGone;
                };
                let Some(parent_xid) = parent_window.x11_window_id() else {
                    return TransientOutcome::Unsupported;
                };
                apply_xids(window, child_xid, parent_xid, modal)
            }
        }
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub use native::apply;
