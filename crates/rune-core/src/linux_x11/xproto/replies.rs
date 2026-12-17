//! Core X11 `xproto` reply structs and wire parsers.

use super::super::errors::ParseError;
use super::super::wire::{rd_i16, rd_u8, rd_u16, rd_u32, rd_u32_vec};
use super::types::*;

// --- Core Replies ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GetWindowAttributesReply {
    pub backing_store: u8,
    pub visual: Visualid,
    pub class: WindowClass,
    pub map_state: MapState,
    pub override_redirect: bool,
    pub colormap: Colormap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GetGeometryReply {
    pub depth: u8,
    pub root: Window,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub border_width: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryTreeReply {
    pub root: Window,
    pub parent: Window,
    pub children: Vec<Window>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InternAtomReply {
    pub atom: Atom,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetAtomNameReply {
    pub name: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetPropertyReply {
    pub format: u8,
    pub sequence: u16,
    pub length: u32,
    pub type_: Atom,
    pub bytes_after: u32,
    pub value_len: u32,
    pub value: Vec<u8>,
}

impl GetPropertyReply {
    /// Iterates over 32-bit values if `self.format == 32`, else returns `None`.
    pub fn value32(&self) -> Option<impl Iterator<Item = u32> + '_> {
        if self.format != 32 {
            return None;
        }
        Some(self.value.chunks_exact(4).map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]])))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GetSelectionOwnerReply {
    pub owner: Window,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrabPointerReply {
    pub status: GrabStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrabKeyboardReply {
    pub status: GrabStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryPointerReply {
    pub same_screen: bool,
    pub root: Window,
    pub child: Window,
    pub root_x: i16,
    pub root_y: i16,
    pub win_x: i16,
    pub win_y: i16,
    pub mask: KeyButMask,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TranslateCoordinatesReply {
    pub same_screen: bool,
    pub child: Window,
    pub dst_x: i16,
    pub dst_y: i16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GetInputFocusReply {
    pub revert_to: InputFocus,
    pub focus: Window,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryExtensionReply {
    pub present: bool,
    pub major_opcode: u8,
    pub first_event: u8,
    pub first_error: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetKeyboardMappingReply {
    pub keysyms_per_keycode: u8,
    pub keysyms: Vec<Keysym>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetModifierMappingReply {
    pub keycodes_per_modifier: u8,
    pub keycodes: Vec<Keycode>,
}

impl GetModifierMappingReply {
    #[inline]
    pub const fn keycodes_per_modifier(&self) -> u8 {
        self.keycodes_per_modifier
    }
}
// --- Core Reply Parsers ---

pub(super) fn parse_get_window_attributes(buf: &[u8]) -> Result<GetWindowAttributesReply, ParseError> {
    if buf.len() < 44 {
        return Err(ParseError::InsufficientData);
    }
    Ok(GetWindowAttributesReply {
        backing_store: rd_u8(buf, 1)?,
        visual: rd_u32(buf, 8)?,
        class: WindowClass(rd_u16(buf, 12)?),
        map_state: MapState(rd_u8(buf, 26)?),
        override_redirect: rd_u8(buf, 27)? != 0,
        colormap: rd_u32(buf, 28)?,
    })
}

pub(super) fn parse_get_geometry(buf: &[u8]) -> Result<GetGeometryReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(GetGeometryReply {
        depth: rd_u8(buf, 1)?,
        root: rd_u32(buf, 8)?,
        x: rd_i16(buf, 12)?,
        y: rd_i16(buf, 14)?,
        width: rd_u16(buf, 16)?,
        height: rd_u16(buf, 18)?,
        border_width: rd_u16(buf, 20)?,
    })
}

pub(super) fn parse_query_tree(buf: &[u8]) -> Result<QueryTreeReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    let root = rd_u32(buf, 8)?;
    let parent = rd_u32(buf, 12)?;
    let children_len = usize::from(rd_u16(buf, 16)?);
    let (children, _) = rd_u32_vec(buf, 32, children_len)?;
    Ok(QueryTreeReply { root, parent, children })
}

pub(super) fn parse_intern_atom(buf: &[u8]) -> Result<InternAtomReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(InternAtomReply { atom: rd_u32(buf, 8)? })
}

pub(super) fn parse_get_atom_name(buf: &[u8]) -> Result<GetAtomNameReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    let name_len = usize::from(rd_u16(buf, 8)?);
    let end = 32usize.checked_add(name_len).ok_or(ParseError::InsufficientData)?;
    let name = buf.get(32..end).ok_or(ParseError::InsufficientData)?.to_vec();
    Ok(GetAtomNameReply { name })
}

pub(crate) fn parse_get_property(buf: &[u8]) -> Result<GetPropertyReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    let format = rd_u8(buf, 1)?;
    let sequence = rd_u16(buf, 2)?;
    let length = rd_u32(buf, 4)?;
    let type_ = rd_u32(buf, 8)?;
    let bytes_after = rd_u32(buf, 12)?;
    let value_len = rd_u32(buf, 16)?;
    let elem_bytes = match format {
        0 => 0usize,
        8 => 1,
        16 => 2,
        32 => 4,
        _ => return Err(ParseError::InvalidValue),
    };
    let total_bytes = (value_len as usize)
        .checked_mul(elem_bytes)
        .ok_or(ParseError::InsufficientData)?;
    let end = 32usize.checked_add(total_bytes).ok_or(ParseError::InsufficientData)?;
    let value = buf.get(32..end).ok_or(ParseError::InsufficientData)?.to_vec();
    Ok(GetPropertyReply { format, sequence, length, type_, bytes_after, value_len, value })
}

pub(super) fn parse_get_selection_owner(buf: &[u8]) -> Result<GetSelectionOwnerReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(GetSelectionOwnerReply { owner: rd_u32(buf, 8)? })
}

pub(super) fn parse_grab_pointer(buf: &[u8]) -> Result<GrabPointerReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(GrabPointerReply { status: GrabStatus(rd_u8(buf, 1)?) })
}

pub(super) fn parse_grab_keyboard(buf: &[u8]) -> Result<GrabKeyboardReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(GrabKeyboardReply { status: GrabStatus(rd_u8(buf, 1)?) })
}

pub(super) fn parse_query_pointer(buf: &[u8]) -> Result<QueryPointerReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(QueryPointerReply {
        same_screen: rd_u8(buf, 1)? != 0,
        root: rd_u32(buf, 8)?,
        child: rd_u32(buf, 12)?,
        root_x: rd_i16(buf, 16)?,
        root_y: rd_i16(buf, 18)?,
        win_x: rd_i16(buf, 20)?,
        win_y: rd_i16(buf, 22)?,
        mask: KeyButMask(rd_u16(buf, 24)?),
    })
}

pub(super) fn parse_translate_coordinates(buf: &[u8]) -> Result<TranslateCoordinatesReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(TranslateCoordinatesReply {
        same_screen: rd_u8(buf, 1)? != 0,
        child: rd_u32(buf, 8)?,
        dst_x: rd_i16(buf, 12)?,
        dst_y: rd_i16(buf, 14)?,
    })
}

pub(super) fn parse_get_input_focus(buf: &[u8]) -> Result<GetInputFocusReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(GetInputFocusReply { revert_to: InputFocus(rd_u8(buf, 1)?), focus: rd_u32(buf, 8)? })
}

pub(super) fn parse_query_extension(buf: &[u8]) -> Result<QueryExtensionReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(QueryExtensionReply {
        present: rd_u8(buf, 8)? != 0,
        major_opcode: rd_u8(buf, 9)?,
        first_event: rd_u8(buf, 10)?,
        first_error: rd_u8(buf, 11)?,
    })
}

pub(super) fn parse_get_keyboard_mapping(buf: &[u8]) -> Result<GetKeyboardMappingReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    let keysyms_per_keycode = rd_u8(buf, 1)?;
    let count = rd_u32(buf, 4)? as usize;
    let (keysyms, _) = rd_u32_vec(buf, 32, count)?;
    Ok(GetKeyboardMappingReply { keysyms_per_keycode, keysyms })
}

pub(super) fn parse_get_modifier_mapping(buf: &[u8]) -> Result<GetModifierMappingReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    let keycodes_per_modifier = rd_u8(buf, 1)?;
    let count = usize::from(keycodes_per_modifier) * 8;
    let end = 32usize.checked_add(count).ok_or(ParseError::InsufficientData)?;
    let keycodes = buf.get(32..end).ok_or(ParseError::InsufficientData)?.to_vec();
    Ok(GetModifierMappingReply { keycodes_per_modifier, keycodes })
}