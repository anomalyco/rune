//! X11 `WM_TRANSIENT_FOR` and `_NET_WM_STATE_MODAL` attachment before mapping.
//!
//! Property-list helpers and parent XID validation live in cross-platform functions tested on
//! every host; the `x11rb` roundtrip runs on Unix X11 targets (`#[cfg(x11)]`) while the window
//! is still unmapped so the window manager observes `WM_TRANSIENT_FOR` and `_NET_WM_STATE_MODAL`
//! on initial `MapWindow`.

use crate::window::spec::TransientOutcome;

/// Validates a child/parent X11 window ID pair before talking to the X server.
/// Rejects XID `0` (`NONE`) and self-parenting.
#[cfg_attr(not(any(test, x11)), allow(dead_code))]
pub(crate) const fn validate_parent_xid(child_xid: u32, parent_xid: u32) -> Result<u32, TransientOutcome> {
    if parent_xid == 0 || parent_xid == child_xid {
        Err(TransientOutcome::ParentGone)
    } else {
        Ok(parent_xid)
    }
}

/// Appends `atom` to an existing `_NET_WM_STATE` atom list without duplicating it (preserving
/// order). Returns `None` if `atom` is `0`.
#[cfg_attr(not(any(test, x11)), allow(dead_code))]
pub(crate) fn merge_atom_property(existing: &[u32], atom: u32) -> Option<Vec<u32>> {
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

#[cfg(x11)]
mod native {
    use x11rb::errors::ReplyError;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode};
    use x11rb::wrapper::ConnectionExt as _;

    use super::{merge_atom_property, validate_parent_xid};
    use crate::platform::x11::query::{QueryOutcome, with_connection};
    use crate::platform::x11::window_ids;
    use crate::window::spec::{TransientOutcome, TransientParent};

    fn existing_atoms(
        conn: &x11rb::rust_connection::RustConnection,
        xwindow: u32,
        property: u32,
    ) -> Result<Vec<u32>, ReplyError> {
        let reply = conn
            .get_property(false, xwindow, property, AtomEnum::ATOM, 0, 64)?
            .reply()?;
        if reply.format != 32 {
            return Ok(Vec::new());
        }
        Ok(reply.value32().map(|iter| iter.collect()).unwrap_or_default())
    }

    fn apply_xids(child_xid: u32, parent_xid: u32, modal: bool) -> TransientOutcome {
        let Ok(parent_xid) = validate_parent_xid(child_xid, parent_xid) else {
            return TransientOutcome::ParentGone;
        };
        with_connection(|q| {
            let conn = &q.connection;
            match conn.get_window_attributes(parent_xid) {
                Ok(cookie) => match cookie.reply() {
                    Ok(_) => {}
                    Err(ReplyError::X11Error(_)) => {
                        return QueryOutcome::Answer(TransientOutcome::ParentGone);
                    }
                    Err(ReplyError::ConnectionError(_)) => return QueryOutcome::Disconnected,
                },
                Err(_) => return QueryOutcome::Disconnected,
            }

            let set_res = (|| -> Result<TransientOutcome, ReplyError> {
                conn.change_property32(
                    PropMode::REPLACE,
                    child_xid,
                    AtomEnum::WM_TRANSIENT_FOR,
                    AtomEnum::WINDOW,
                    &[parent_xid],
                )?
                .check()?;

                if modal {
                    let c_state = conn.intern_atom(false, b"_NET_WM_STATE")?;
                    let c_modal = conn.intern_atom(false, b"_NET_WM_STATE_MODAL")?;
                    let a_state = c_state.reply()?.atom;
                    let a_modal = c_modal.reply()?.atom;
                    if a_state != 0 && a_modal != 0 {
                        let current = existing_atoms(conn, child_xid, a_state)?;
                        if let Some(updated) = merge_atom_property(&current, a_modal) {
                            conn.change_property32(
                                PropMode::REPLACE,
                                child_xid,
                                a_state,
                                AtomEnum::ATOM,
                                &updated,
                            )?
                            .check()?;
                        }
                    }
                }

                Ok(TransientOutcome::Applied)
            })();

            match set_res {
                Ok(outcome) => QueryOutcome::Answer(outcome),
                Err(ReplyError::X11Error(_)) => QueryOutcome::Answer(TransientOutcome::ParentGone),
                Err(ReplyError::ConnectionError(_)) => QueryOutcome::Disconnected,
            }
        })
        .unwrap_or(TransientOutcome::Unsupported)
    }

    /// Sets `WM_TRANSIENT_FOR` (and `_NET_WM_STATE_MODAL` when `modal` is true) on an unmapped
    /// X11 `window`, syncing with the X server before returning so a subsequent `set_visible(true)`
    /// maps with the hints already visible to the window manager.
    pub(crate) fn apply(
        window: &winit::window::Window,
        parent: &TransientParent,
        modal: bool,
    ) -> TransientOutcome {
        let Some((child_xid, _)) = window_ids(window) else {
            return TransientOutcome::Unsupported;
        };
        match parent {
            TransientParent::X11Window(parent_xid) => apply_xids(child_xid, *parent_xid, modal),
            TransientParent::WaylandXdgForeign(_) => TransientOutcome::Unsupported,
            TransientParent::Window(parent_handle) => {
                let Some(parent_window) = parent_handle.native_window() else {
                    return TransientOutcome::ParentGone;
                };
                let Some((parent_xid, _)) = window_ids(&parent_window) else {
                    return TransientOutcome::Unsupported;
                };
                apply_xids(child_xid, parent_xid, modal)
            }
        }
    }
}

#[cfg(x11)]
pub(crate) use native::apply;

#[cfg(test)]
#[path = "transient_tests.rs"]
mod tests;
