//! Cross-platform XDND v5 wire encoding, action atom mapping, and X11 MIME offer assembly.

use rune_transfer::drag_out::{DragItem, DragOperation, DragOperations, DragOutcome};
use crate::platform::wayland::drag_source::mime::{
    MIME_TEXT_PLAIN, MIME_TEXT_UTF8, OfferedMime, offers_from_item_without_portal,
};

/// Highest XDND protocol version spoken by Rune's X11 drag source.
#[doc(hidden)] pub const XDND_VERSION: u32 = 5;

/// X11 `UTF8_STRING` target name offered alongside `text/plain;charset=utf-8` for X11 apps.
#[doc(hidden)] pub const TARGET_UTF8_STRING: &str = "UTF8_STRING";

/// Interned X11 atom IDs required by an XDND v5 drag-out session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct XdndAtoms {
    pub aware: u32,
    pub selection: u32,
    pub enter: u32,
    pub position: u32,
    pub status: u32,
    pub type_list: u32,
    pub action_list: u32,
    pub action_description: u32,
    pub drop: u32,
    pub leave: u32,
    pub finished: u32,
    pub proxy: u32,
    pub action_copy: u32,
    pub action_move: u32,
    pub action_link: u32,
    pub action_ask: u32,
    pub action_private: u32,
    pub targets: u32,
    pub timestamp: u32,
    pub incr: u32,
}

/// XDND action atom abstraction independent of live X server atom numbering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum XdndAction {
    #[default]
    None,
    Copy,
    Move,
    Link,
    Ask,
    Private,
}

impl XdndAction {
    /// Converts this action to its interned X11 atom ID (`0` for `None`).
    #[inline]
    #[doc(hidden)] pub const fn to_atom(self, atoms: &XdndAtoms) -> u32 {
        match self {
            Self::None => 0,
            Self::Copy => atoms.action_copy,
            Self::Move => atoms.action_move,
            Self::Link => atoms.action_link,
            Self::Ask => atoms.action_ask,
            Self::Private => atoms.action_private,
        }
    }

    /// Maps this XDND action to the public [`DragOperation`], if any.
    #[inline]
    #[doc(hidden)] pub const fn to_drag_operation(self) -> Option<DragOperation> {
        match self {
            Self::Copy => Some(DragOperation::Copy),
            Self::Move => Some(DragOperation::Move),
            Self::Link => Some(DragOperation::Link),
            Self::Ask => Some(DragOperation::Ask),
            Self::None | Self::Private => None,
        }
    }

    /// Decodes an X11 atom ID into an [`XdndAction`]. Unknown atoms map to `None`.
    #[inline]
    #[doc(hidden)] pub const fn from_atom(atom: u32, atoms: &XdndAtoms) -> Self {
        if atom == 0 {
            Self::None
        } else if atom == atoms.action_copy {
            Self::Copy
        } else if atom == atoms.action_move {
            Self::Move
        } else if atom == atoms.action_link {
            Self::Link
        } else if atom == atoms.action_ask {
            Self::Ask
        } else if atom == atoms.action_private {
            Self::Private
        } else {
            Self::None
        }
    }

    /// Maps a Rune [`DragOperation`] to its XDND action.
    #[inline]
    #[doc(hidden)] pub const fn from_operation(op: DragOperation) -> Self {
        match op {
            DragOperation::Copy => Self::Copy,
            DragOperation::Move => Self::Move,
            DragOperation::Link => Self::Link,
            DragOperation::Ask => Self::Ask,
            _ => Self::Ask,
        }
    }

    /// Resolves the requested XDND action for the current keyboard modifiers among `offered`.
    #[inline]
    #[doc(hidden)] pub fn resolve_for_mods(offered: DragOperations, mods: crate::Mods) -> Self {
        offered.resolve(mods).map_or(Self::None, Self::from_operation)
    }

    /// Builds the `XdndActionList` (`ATOM[]`) and NUL-separated `XdndActionDescription`
    /// (`STRING`) properties placed on the source window for `XdndActionAsk` menus.
    ///
    /// If `offered` only contains `Ask` (no concrete operations), advertises `Copy`, `Move`,
    /// and `Link` so targets such as Dolphin/Nautilus still present a valid action menu.
    #[doc(hidden)] pub fn action_list(offered: DragOperations, atoms: &XdndAtoms) -> (Vec<u32>, Vec<u8>) {
        let mut action_atoms = Vec::with_capacity(3);
        let mut desc = Vec::new();
        let concrete = offered.intersection(DragOperations::ALL);
        let list = if concrete.is_empty() && offered.contains(DragOperation::Ask) {
            DragOperations::ALL
        } else {
            concrete
        };
        if list.contains(DragOperation::Copy) {
            action_atoms.push(atoms.action_copy);
            desc.extend_from_slice(b"Copy\0");
        }
        if list.contains(DragOperation::Move) {
            action_atoms.push(atoms.action_move);
            desc.extend_from_slice(b"Move\0");
        }
        if list.contains(DragOperation::Link) {
            action_atoms.push(atoms.action_link);
            desc.extend_from_slice(b"Link\0");
        }
        (action_atoms, desc)
    }

    /// Resolves the final [`DragOutcome`] when `XdndFinished` arrives.
    ///
    /// - Under XDND v5, `accepted == false` reports `DragOutcome::NotAccepted` (the user
    ///   released the drag over the target and the target declined the drop, including when
    ///   dismissing an `XdndActionAsk` popup menu).
    /// - Under XDND v3..=4, `XdndFinished` has no accepted bit or action field, so the action
    ///   from the last accepted `XdndStatus` is the protocol's answer and counts as confirmed.
    /// - Under XDND v5, if `XdndFinished` omits the final action (`None`) and falls back to an
    ///   earlier `XdndStatus` of `Move`, returns `DragOutcome::MovedInferred`.
    /// - When accepted with `Private` (winit's own X11 drop receiver sends `XdndActionPrivate`)
    ///   or an unresolved `None`/`Ask` action, falls back conservatively to `Copied` if `Copy`
    ///   was offered, else `MovedInferred` if only `Move`, else `Linked` if only `Link`, else
    ///   `Copied`.
    #[inline]
    #[doc(hidden)] pub const fn finished_outcome(
        accepted: bool,
        finished_action: Self,
        status_action: Self,
        offered: DragOperations,
        target_version: u32,
    ) -> DragOutcome {
        if target_version >= 5 && !accepted {
            return DragOutcome::NotAccepted;
        }
        let (chosen, confirmed) = if target_version >= 5 {
            if !matches!(finished_action, Self::None) {
                (finished_action, true)
            } else {
                (status_action, false)
            }
        } else {
            (status_action, true)
        };
        match chosen {
            Self::Copy => DragOutcome::Copied,
            Self::Move => if confirmed { DragOutcome::Moved } else { DragOutcome::MovedInferred },
            Self::Link => DragOutcome::Linked,
            Self::Private | Self::None | Self::Ask => {
                if offered.contains(DragOperation::Copy) {
                    DragOutcome::Copied
                } else if offered.contains(DragOperation::Move) {
                    DragOutcome::MovedInferred
                } else if offered.contains(DragOperation::Link) {
                    DragOutcome::Linked
                } else {
                    DragOutcome::Copied
                }
            }
        }
    }
}

/// Decoded `XdndStatus` client message sent by the drop target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct XdndStatusMsg {
    pub target: u32,
    pub accepted: bool,
    pub want_position: bool,
    /// Optional root-coordinate suppression rectangle `[x, y, w, h]` when `!want_position`
    /// and `w > 0 && h > 0`.
    pub suppress_rect: Option<[i32; 4]>,
    pub action: XdndAction,
}

/// Decoded `XdndFinished` client message sent by the drop target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct XdndFinishedMsg {
    pub target: u32,
    pub accepted: bool,
    pub action: XdndAction,
}

/// Parses an `XdndAware` `ATOM` property's 32-bit values into the negotiated XDND version
/// (clamped to [`XDND_VERSION`]), or `None` if the window is not XDND-aware (`version == 0`).
#[inline]
#[doc(hidden)] pub fn parse_xdnd_aware_version(values: &[u32]) -> Option<u32> {
    let raw = *values.first()?;
    (raw > 0).then(|| raw.min(XDND_VERSION))
}

/// Encodes `XdndEnter` `data.l[0..5]` per XDND v5:
/// - `l[0]`: source window XID
/// - `l[1]`: `(version << 24) | (types.len() > 3)`
/// - `l[2..5]`: first up to 3 offered target atoms (zero-padded)
#[inline]
#[doc(hidden)] pub fn encode_enter(source_window: u32, target_version: u32, type_atoms: &[u32]) -> [u32; 5] {
    let version = target_version.min(XDND_VERSION);
    let more_than_three = u32::from(type_atoms.len() > 3);
    [
        source_window,
        (version << 24) | more_than_three,
        type_atoms.first().copied().unwrap_or(0),
        type_atoms.get(1).copied().unwrap_or(0),
        type_atoms.get(2).copied().unwrap_or(0),
    ]
}

/// Decodes the `XdndEnter` flags word (`data.l[1]`) into `(version, more_than_three)`.
#[cfg(any(test, feature = "test-hooks"))]
#[inline]
#[doc(hidden)] pub const fn decode_enter_flags(flags: u32) -> (u32, bool) {
    (flags >> 24, (flags & 1) != 0)
}

/// Packs signed 16-bit X11 root coordinates into one 32-bit XDND word
/// (`((x as u16 as u32) << 16) | (y as u16 as u32)`), preserving negative coordinates without
/// clamping to zero or sign-extending `y` into `x`.
#[inline]
#[doc(hidden)] pub const fn pack_position_coords(x: i16, y: i16) -> u32 {
    ((x as u16 as u32) << 16) | (y as u16 as u32)
}

/// Encodes `XdndPosition` `data.l[0..5]` per XDND v5:
/// - `l[0]`: source window XID
/// - `l[1]`: 0 (reserved)
/// - `l[2]`: `((x as u16 as u32) << 16) | (y as u16 as u32)` in signed root coordinates
/// - `l[3]`: X server timestamp
/// - `l[4]`: requested action atom
#[inline]
#[doc(hidden)] pub const fn encode_position(
    source_window: u32,
    root_x: i16,
    root_y: i16,
    timestamp: u32,
    action_atom: u32,
) -> [u32; 5] {
    [source_window, 0, pack_position_coords(root_x, root_y), timestamp, action_atom]
}

/// Decodes packed signed 16-bit X11 root coordinates (`XdndPosition` or `XdndStatus` `data.l[2]`)
/// back into `(x, y)`.
#[inline]
#[doc(hidden)] pub const fn decode_position_coords(packed: u32) -> (i16, i16) {
    ((packed >> 16) as u16 as i16, packed as u16 as i16)
}

/// Decodes `XdndStatus` `data.l[0..5]` sent by a target window.
#[inline]
#[doc(hidden)] pub const fn decode_status(data: [u32; 5], atoms: &XdndAtoms) -> XdndStatusMsg {
    let target = data[0];
    let accepted = (data[1] & 1) != 0;
    let want_position = (data[1] & 2) != 0;
    let (rx, ry) = decode_position_coords(data[2]);
    let rx = rx as i32;
    let ry = ry as i32;
    let rw = ((data[3] >> 16) & 0xFFFF) as i32;
    let rh = (data[3] & 0xFFFF) as i32;
    let suppress_rect = if !want_position && rw > 0 && rh > 0 {
        Some([rx, ry, rw, rh])
    } else {
        None
    };
    let action = if accepted {
        XdndAction::from_atom(data[4], atoms)
    } else {
        XdndAction::None
    };
    XdndStatusMsg { target, accepted, want_position, suppress_rect, action }
}

/// Encodes `XdndLeave` `data.l[0..5]`.
#[inline]
#[doc(hidden)] pub const fn encode_leave(source_window: u32) -> [u32; 5] {
    [source_window, 0, 0, 0, 0]
}

/// Encodes `XdndDrop` `data.l[0..5]`.
#[inline]
#[doc(hidden)] pub const fn encode_drop(source_window: u32, timestamp: u32) -> [u32; 5] {
    [source_window, 0, timestamp, 0, 0]
}

/// Decodes `XdndFinished` `data.l[0..5]` per XDND v5 (and v3..=4 fallback).
#[inline]
#[doc(hidden)] pub const fn decode_finished(
    data: [u32; 5],
    target_version: u32,
    atoms: &XdndAtoms,
) -> XdndFinishedMsg {
    let target = data[0];
    let accepted = if target_version >= 5 { (data[1] & 1) != 0 } else { true };
    let action = if target_version >= 5 && accepted {
        XdndAction::from_atom(data[2], atoms)
    } else {
        XdndAction::None
    };
    XdndFinishedMsg { target, accepted, action }
}

/// Returns whether root point `(x, y)` lies inside `rect = [rx, ry, rw, rh]`.
#[inline]
#[doc(hidden)] pub const fn point_in_rect(x: i32, y: i32, rect: [i32; 4]) -> bool {
    x >= rect[0]
        && y >= rect[1]
        && x < rect[0].saturating_add(rect[2])
        && y < rect[1].saturating_add(rect[3])
}

/// X11 Direct Save (XDS v0) target and window property name for single promised files.
#[doc(hidden)] pub const TARGET_XDS: &str = "XdndDirectSave0";

/// Parses the destination URI written by an XDS receiver onto the source window's
/// `XdndDirectSave0` property into a local absolute file path.
///
/// Rejects empty, non-local, malformed, NUL-containing, or directory-only (trailing `/`) URIs so
/// the source responds with `'F'` (fallback to `text/uri-list`) rather than writing unsafely.
#[doc(hidden)] pub fn parse_xds_destination(raw: &[u8]) -> Option<std::path::PathBuf> {
    if raw.is_empty() || raw.contains(&0) {
        return None;
    }
    let text = std::str::from_utf8(raw).ok()?.trim();
    if text.is_empty()
        || text.ends_with('/')
        || text.contains(['\n', '\r', '?', '#'])
    {
        return None;
    }
    let path = rune_transfer::clipboard::uri_list::file_path(text.as_bytes())?;
    let has_parent_dir = path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir));
    if has_parent_dir || !path.has_root() || path.file_name().is_none() {
        return None;
    }
    Some(path)
}

/// Assembles X11 XDND offered MIME/target entries from a [`DragItem`].
///
/// Reuses the shared RFC 2483 `text/uri-list` (eager for local files, lazy for promised files)
/// and custom-MIME-precedence assembly from `platform::wayland::drag_source::mime`, inserts XDS
/// (`XdndDirectSave0`) ahead of `text/uri-list` when dragging a single promised file with no
/// local paths, and appends X11's `UTF8_STRING` target whenever plain text is offered (unless
/// already supplied explicitly via `DragItem::data`).
#[doc(hidden)] pub fn x11_offers_from_item(item: &DragItem) -> Vec<OfferedMime> {
    let mut offers = offers_from_item_without_portal(item);
    if item.promises().len() == 1
        && item.paths().is_empty()
        && !offers.iter().any(|o| o.mime == TARGET_XDS)
    {
        let insert_at = item.custom_mimes().len().min(offers.len());
        offers.insert(insert_at, OfferedMime::eager(TARGET_XDS.to_owned(), std::sync::Arc::from([])));
    }
    let has_utf8_string = offers.iter().any(|o| o.mime == TARGET_UTF8_STRING);
    if !has_utf8_string
        && let Some(text_offer) = offers
            .iter()
            .find(|o| o.mime == MIME_TEXT_UTF8 || o.mime == MIME_TEXT_PLAIN)
            .map(|o| o.with_mime(TARGET_UTF8_STRING.to_owned()))
    {
        offers.push(text_offer);
    }
    offers
}
