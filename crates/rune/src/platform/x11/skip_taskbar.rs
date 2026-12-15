//! X11 `_NET_WM_STATE_SKIP_TASKBAR` hint for ordinary windows.
//!
//! Atom-list updates and EWMH `_NET_WM_STATE` client-message payloads live in pure cross-platform
//! helpers tested on every host; the `x11rb` property writes and root client-message delivery run
//! on Unix X11 targets (`#[cfg(x11)]`).

/// EWMH `_NET_WM_STATE` `data.l[0]` action: remove/unset property (`_NET_WM_STATE_REMOVE`).
#[cfg_attr(not(any(test, x11)), allow(dead_code))]
pub(crate) const NET_WM_STATE_REMOVE: u32 = 0;

/// EWMH `_NET_WM_STATE` `data.l[0]` action: add/set property (`_NET_WM_STATE_ADD`).
#[cfg_attr(not(any(test, x11)), allow(dead_code))]
pub(crate) const NET_WM_STATE_ADD: u32 = 1;

/// EWMH `_NET_WM_STATE` `data.l[3]` source indication: `1` = normal application.
#[cfg_attr(not(any(test, x11)), allow(dead_code))]
pub(crate) const NET_WM_STATE_SOURCE_APPLICATION: u32 = 1;

/// Returns the EWMH `_NET_WM_STATE` action word (`1` = `_NET_WM_STATE_ADD`,
/// `0` = `_NET_WM_STATE_REMOVE`) for `skip`.
#[cfg_attr(not(any(test, x11)), allow(dead_code))]
pub(crate) const fn client_message_action(skip: bool) -> u32 {
    if skip { NET_WM_STATE_ADD } else { NET_WM_STATE_REMOVE }
}

/// Computes the updated `_NET_WM_STATE` atom list for `skip_atom` when `skip` is requested.
///
/// - Returns `None` when `skip_atom == 0`.
/// - When `skip == true`, delegates to [`super::transient::merge_atom_property`] to append
///   `skip_atom` without duplicates while preserving order and stripping `0` entries.
/// - When `skip == false`, filters out `skip_atom` and `0` entries while preserving order and
///   deduplicating remaining atoms.
#[cfg_attr(not(any(test, x11)), allow(dead_code))]
pub(crate) fn update_skip_taskbar_atoms(
    existing: &[u32],
    skip_atom: u32,
    skip: bool,
) -> Option<Vec<u32>> {
    if skip_atom == 0 {
        return None;
    }
    if skip {
        return super::transient::merge_atom_property(existing, skip_atom);
    }
    let mut out = Vec::with_capacity(existing.len());
    for &item in existing {
        if item != 0 && item != skip_atom && !out.contains(&item) {
            out.push(item);
        }
    }
    Some(out)
}

/// Builds the five 32-bit words (`data.l[0..5]`) of an EWMH `_NET_WM_STATE` `ClientMessage` for
/// `_NET_WM_STATE_SKIP_TASKBAR`:
/// - `data.l[0]`: action (`1` = `_NET_WM_STATE_ADD`, `0` = `_NET_WM_STATE_REMOVE`)
/// - `data.l[1]`: `_NET_WM_STATE_SKIP_TASKBAR` atom
/// - `data.l[2]`: second property (`0` = none)
/// - `data.l[3]`: source indication (`1` = normal application)
/// - `data.l[4]`: `0`
///
/// Returns `None` when `skip_atom == 0`.
#[cfg_attr(not(any(test, x11)), allow(dead_code))]
pub(crate) const fn client_message_data(skip_atom: u32, skip: bool) -> Option<[u32; 5]> {
    if skip_atom == 0 {
        return None;
    }
    Some([
        client_message_action(skip),
        skip_atom,
        0,
        NET_WM_STATE_SOURCE_APPLICATION,
        0,
    ])
}

#[cfg(x11)]
mod native {
    use x11rb::errors::ReplyError;
    use x11rb::protocol::xproto::{
        AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, MapState, PropMode,
    };
    use x11rb::wrapper::ConnectionExt as _;

    use super::{client_message_data, update_skip_taskbar_atoms};
    use crate::platform::x11::query::{classify_reply, with_connection};
    use crate::platform::x11::window_ids;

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

    fn intern_atoms(
        conn: &x11rb::rust_connection::RustConnection,
    ) -> Result<(u32, u32), ReplyError> {
        let c_state = conn.intern_atom(false, b"_NET_WM_STATE")?;
        let c_skip = conn.intern_atom(false, b"_NET_WM_STATE_SKIP_TASKBAR")?;
        Ok((c_state.reply()?.atom, c_skip.reply()?.atom))
    }

    /// Updates `_NET_WM_STATE` on an unmapped X11 `window` before mapping, syncing with the X
    /// server (`.check()`) so a subsequent `set_visible(true)` maps with
    /// `_NET_WM_STATE_SKIP_TASKBAR` already visible to the window manager. No-op off X11.
    pub(crate) fn apply_before_map(window: &winit::window::Window, skip: bool) {
        let Some((xwindow, _)) = window_ids(window) else { return };
        with_connection(|q| {
            classify_reply((|| -> Result<Option<()>, ReplyError> {
                let conn = &q.connection;
                let (a_state, a_skip) = intern_atoms(conn)?;
                if a_state == 0 || a_skip == 0 {
                    return Ok(None);
                }
                let current = existing_atoms(conn, xwindow, a_state)?;
                let Some(updated) = update_skip_taskbar_atoms(&current, a_skip, skip) else {
                    return Ok(None);
                };
                conn.change_property32(
                    PropMode::REPLACE,
                    xwindow,
                    a_state,
                    AtomEnum::ATOM,
                    &updated,
                )?
                .check()?;
                Ok(Some(()))
            })())
        });
    }

    /// Re-applies `_NET_WM_STATE_SKIP_TASKBAR` before re-showing `window` on X11.
    ///
    /// First updates the window's `_NET_WM_STATE` property (synced with `.check()`) for the
    /// withdrawn/unmapped case (`MapState::UNMAPPED`), where window managers clear `_NET_WM_STATE`
    /// on withdraw and re-read it on `MapWindow`. If the window is already mapped, also sends an
    /// EWMH `_NET_WM_STATE` `ClientMessage` to the screen's root window so the window manager
    /// updates its live state. No-op off X11.
    pub(crate) fn apply_before_remap(window: &winit::window::Window, skip: bool) {
        apply_before_map(window, skip);
        let Some((xwindow, screen)) = window_ids(window) else { return };
        with_connection(|q| {
            classify_reply((|| -> Result<Option<()>, ReplyError> {
                let Some(root) = q.screen_info(screen).map(|s| s.root) else {
                    return Ok(None);
                };
                let conn = &q.connection;
                let attrs = conn.get_window_attributes(xwindow)?.reply()?;
                if attrs.map_state == MapState::UNMAPPED {
                    return Ok(Some(()));
                }
                let (a_state, a_skip) = intern_atoms(conn)?;
                if a_state == 0 {
                    return Ok(None);
                }
                let Some(data) = client_message_data(a_skip, skip) else {
                    return Ok(None);
                };
                let event = ClientMessageEvent::new(32, xwindow, a_state, data);
                conn.send_event(
                    false,
                    root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    event,
                )?
                .check()?;
                Ok(Some(()))
            })())
        });
    }
}

#[cfg(x11)]
pub(crate) use native::{apply_before_map, apply_before_remap};

#[cfg(test)]
#[path = "skip_taskbar_tests.rs"]
mod tests;
