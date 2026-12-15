//! X11 `_NET_WM_STATE_SKIP_TASKBAR` hint (and deferred pre-map window-level state) for ordinary
//! windows.
//!
//! Atom-list updates, EWMH `_NET_WM_STATE` client-message payloads, and remap dispatch decisions
//! live in pure cross-platform helpers tested on every host; the `x11rb` property writes and root
//! client-message delivery run on Unix X11 targets (`#[cfg(x11)]`).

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

/// Returns the EWMH `_NET_WM_STATE_*` atom name for a non-normal [`winit::window::WindowLevel`],
/// or `None` for [`winit::window::WindowLevel::Normal`].
#[cfg_attr(not(any(test, x11)), allow(dead_code))]
pub(crate) const fn window_level_atom_name(
    level: winit::window::WindowLevel,
) -> Option<&'static [u8]> {
    match level {
        winit::window::WindowLevel::AlwaysOnTop => Some(b"_NET_WM_STATE_ABOVE"),
        winit::window::WindowLevel::AlwaysOnBottom => Some(b"_NET_WM_STATE_BELOW"),
        winit::window::WindowLevel::Normal => None,
    }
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

/// Computes the updated pre-map `_NET_WM_STATE` atom list, applying `_NET_WM_STATE_SKIP_TASKBAR`
/// (when `skip_atom != 0`) and merging an optional window-level atom (`_NET_WM_STATE_ABOVE` or
/// `_NET_WM_STATE_BELOW`, when `level_atom != 0`) while preserving existing atoms (such as
/// `_NET_WM_STATE_MODAL`), deduplicating, and stripping `0`.
///
/// Returns `None` when neither hint has a non-zero atom to apply.
#[cfg_attr(not(any(test, x11)), allow(dead_code))]
pub(crate) fn update_pre_map_state_atoms(
    existing: &[u32],
    skip_atom: u32,
    skip: bool,
    level_atom: u32,
) -> Option<Vec<u32>> {
    let mut out = if skip_atom != 0 {
        update_skip_taskbar_atoms(existing, skip_atom, skip)?
    } else if level_atom != 0 {
        let mut deduped = Vec::with_capacity(existing.len() + 1);
        for &item in existing {
            if item != 0 && !deduped.contains(&item) {
                deduped.push(item);
            }
        }
        deduped
    } else {
        return None;
    };
    if level_atom != 0 {
        out = super::transient::merge_atom_property(&out, level_atom)?;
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

/// How `apply_before_remap` updates `_NET_WM_STATE` given whether the X11 window is currently
/// unmapped (`MapState::UNMAPPED`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, x11)), allow(dead_code))]
pub(crate) enum RemapStrategy {
    /// Withdrawn/unmapped: update `_NET_WM_STATE` directly via `ChangeProperty` before
    /// `MapWindow` (no root `ClientMessage`).
    WritePropertyBeforeMap,
    /// Already mapped (`VIEWABLE` / `UNVIEWABLE`): send ONLY an EWMH `_NET_WM_STATE` root
    /// `ClientMessage` without directly overwriting the WM-owned `_NET_WM_STATE` property.
    SendRootClientMessage,
}

/// Selects the EWMH-compliant update path for an existing X11 window before re-showing it.
#[cfg_attr(not(any(test, x11)), allow(dead_code))]
pub(crate) const fn remap_strategy(is_unmapped: bool) -> RemapStrategy {
    if is_unmapped {
        RemapStrategy::WritePropertyBeforeMap
    } else {
        RemapStrategy::SendRootClientMessage
    }
}

#[cfg(x11)]
mod native {
    use winit::window::WindowLevel;
    use x11rb::errors::ReplyError;
    use x11rb::protocol::xproto::{
        AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, MapState, PropMode,
    };
    use x11rb::wrapper::ConnectionExt as _;

    use super::{
        RemapStrategy, client_message_data, remap_strategy, update_pre_map_state_atoms,
        window_level_atom_name,
    };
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

    fn write_pre_map_property(
        conn: &x11rb::rust_connection::RustConnection,
        xwindow: u32,
        skip: Option<bool>,
        level: WindowLevel,
    ) -> Result<Option<()>, ReplyError> {
        let level_name = window_level_atom_name(level);
        if skip.is_none() && level_name.is_none() {
            return Ok(None);
        }
        let c_state = conn.intern_atom(false, b"_NET_WM_STATE")?;
        let c_skip = skip
            .is_some()
            .then(|| conn.intern_atom(false, b"_NET_WM_STATE_SKIP_TASKBAR"))
            .transpose()?;
        let c_level = level_name
            .map(|name| conn.intern_atom(false, name))
            .transpose()?;
        let a_state = c_state.reply()?.atom;
        let a_skip = c_skip
            .map(|cookie| cookie.reply().map(|r| r.atom))
            .transpose()?
            .unwrap_or(0);
        let a_level = c_level
            .map(|cookie| cookie.reply().map(|r| r.atom))
            .transpose()?
            .unwrap_or(0);
        if a_state == 0 {
            return Ok(None);
        }
        let current = existing_atoms(conn, xwindow, a_state)?;
        let Some(updated) =
            update_pre_map_state_atoms(&current, a_skip, skip.unwrap_or(false), a_level)
        else {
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
    }

    /// Updates `_NET_WM_STATE` on an unmapped X11 `window` before mapping, syncing with the X
    /// server (`.check()`) so a subsequent `set_visible(true)` maps with
    /// `_NET_WM_STATE_SKIP_TASKBAR` and any non-normal `level` (`_NET_WM_STATE_ABOVE` /
    /// `_NET_WM_STATE_BELOW`) already visible to the window manager. No-op off X11.
    pub(crate) fn apply_before_map(
        window: &winit::window::Window,
        skip: Option<bool>,
        level: WindowLevel,
    ) {
        if skip.is_none() && window_level_atom_name(level).is_none() {
            return;
        }
        let Some((xwindow, _)) = window_ids(window) else { return };
        with_connection(|q| {
            classify_reply(write_pre_map_property(&q.connection, xwindow, skip, level))
        });
    }

    /// Re-applies `_NET_WM_STATE_SKIP_TASKBAR` before re-showing `window` on X11.
    ///
    /// Queries `GetWindowAttributes` first:
    /// - If `MapState::UNMAPPED` (withdrawn), updates `_NET_WM_STATE` directly via
    ///   `ChangeProperty` (synced with `.check()`, also preserving any non-normal `level`) before
    ///   `MapWindow`.
    /// - If already mapped (`VIEWABLE` / `UNVIEWABLE`), does not overwrite the WM-owned
    ///   `_NET_WM_STATE` property and instead sends only an EWMH `_NET_WM_STATE` root
    ///   `ClientMessage` (synced with `.check()`).
    pub(crate) fn apply_before_remap(
        window: &winit::window::Window,
        skip: bool,
        level: WindowLevel,
    ) {
        let Some((xwindow, screen)) = window_ids(window) else { return };
        with_connection(|q| {
            classify_reply((|| -> Result<Option<()>, ReplyError> {
                let conn = &q.connection;
                let attrs = conn.get_window_attributes(xwindow)?.reply()?;
                match remap_strategy(attrs.map_state == MapState::UNMAPPED) {
                    RemapStrategy::WritePropertyBeforeMap => {
                        write_pre_map_property(conn, xwindow, Some(skip), level)
                    }
                    RemapStrategy::SendRootClientMessage => {
                        let Some(root) = q.screen_info(screen).map(|s| s.root) else {
                            return Ok(None);
                        };
                        let c_state = conn.intern_atom(false, b"_NET_WM_STATE")?;
                        let c_skip = conn.intern_atom(false, b"_NET_WM_STATE_SKIP_TASKBAR")?;
                        let a_state = c_state.reply()?.atom;
                        let a_skip = c_skip.reply()?.atom;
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
                    }
                }
            })())
        });
    }
}

#[cfg(x11)]
pub(crate) use native::{apply_before_map, apply_before_remap};

#[cfg(test)]
#[path = "skip_taskbar_tests.rs"]
mod tests;
