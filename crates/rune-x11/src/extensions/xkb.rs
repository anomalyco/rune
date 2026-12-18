//! XKEYBOARD extension (`"XKEYBOARD"`, 3 requests + 3 multiplexed event types).

use core::ops::{BitOr, BitOrAssign};

use super::super::conn::{ReplyCookie, VoidCookie, XcbConn};
use super::super::errors::{ConnectionError, ParseError};
use super::super::wire::{rd_u8, rd_u16, rd_u32, wr_u16, wr_u32};
use super::super::xproto::{ModMask, Timestamp};

pub const X11_EXTENSION_NAME: &str = "XKEYBOARD";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ID(pub u16);

impl ID {
    pub const USE_CORE_KBD: Self = Self(0x0100);
}

impl From<ID> for u16 {
    #[inline]
    fn from(id: ID) -> Self {
        id.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PerClientFlag(pub u32);

impl PerClientFlag {
    pub const DETECTABLE_AUTO_REPEAT: Self = Self(1 << 0);
}

impl BitOr for PerClientFlag {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BoolCtrl(pub u32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventType(pub u16);

impl EventType {
    pub const NEW_KEYBOARD_NOTIFY: Self = Self(1 << 0);
    pub const MAP_NOTIFY: Self = Self(1 << 1);
    pub const STATE_NOTIFY: Self = Self(1 << 2);
}

impl BitOr for EventType {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for EventType {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MapPart(pub u16);

impl MapPart {
    pub const KEY_TYPES: Self = Self(1 << 0);
    pub const KEY_SYMS: Self = Self(1 << 1);
    pub const MODIFIER_MAP: Self = Self(1 << 2);
    pub const EXPLICIT_COMPONENTS: Self = Self(1 << 3);
    pub const KEY_ACTIONS: Self = Self(1 << 4);
    pub const KEY_BEHAVIORS: Self = Self(1 << 5);
    pub const VIRTUAL_MODS: Self = Self(1 << 6);
    pub const VIRTUAL_MOD_MAP: Self = Self(1 << 7);
    /// All eight XKB map component bits (`XkbAllMapComponentsMask`, `0x00ff`).
    pub const ALL: Self = Self(
        Self::KEY_TYPES.0
            | Self::KEY_SYMS.0
            | Self::MODIFIER_MAP.0
            | Self::EXPLICIT_COMPONENTS.0
            | Self::KEY_ACTIONS.0
            | Self::KEY_BEHAVIORS.0
            | Self::VIRTUAL_MODS.0
            | Self::VIRTUAL_MOD_MAP.0,
    );
}

impl BitOr for MapPart {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for MapPart {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SelectEventsAux;

impl SelectEventsAux {
    #[inline]
    pub const fn new() -> Self {
        Self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UseExtensionReply {
    pub supported: bool,
    pub server_major: u16,
    pub server_minor: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PerClientFlagsReply {
    pub device_id: u8,
    pub supported: u32,
    pub value: u32,
    pub auto_ctrls: u32,
    pub auto_ctrls_values: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NewKeyboardNotifyEvent {
    pub sequence: u16,
    pub time: Timestamp,
    pub device_id: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MapNotifyEvent {
    pub sequence: u16,
    pub time: Timestamp,
    pub device_id: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StateNotifyEvent {
    pub sequence: u16,
    pub time: Timestamp,
    pub device_id: u8,
    pub mods: ModMask,
    pub base_mods: ModMask,
    pub latched_mods: ModMask,
    pub locked_mods: ModMask,
    pub group: u8,
    pub base_group: i16,
    pub latched_group: i16,
    pub locked_group: u8,
}

impl XcbConn {
    /// XKEYBOARD minor 0: `UseExtension`.
    pub fn xkb_use_extension(
        &self,
        wanted_major: u16,
        wanted_minor: u16,
    ) -> Result<ReplyCookie<'_, UseExtensionReply>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 8];
        hdr[0] = maj;
        hdr[1] = 0;
        wr_u16(&mut hdr, 4, wanted_major);
        wr_u16(&mut hdr, 6, wanted_minor);
        self.send_reply(&hdr, &[], parse_use_extension)
    }

    /// XKEYBOARD minor 1: `SelectEvents`.
    pub fn xkb_select_events(
        &self,
        device_spec: u16,
        clear: EventType,
        select_all: EventType,
        affect_map: MapPart,
        map: MapPart,
        _details: &SelectEventsAux,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let hdr = encode_select_events_header(maj, device_spec, clear, select_all, affect_map, map);
        self.send_void_checked(&hdr, &[])
    }

    /// XKEYBOARD minor 21: `PerClientFlags`.
    pub fn xkb_per_client_flags(
        &self,
        device_spec: u16,
        change: PerClientFlag,
        value: PerClientFlag,
        ctrls_to_change: BoolCtrl,
        auto_ctrls: BoolCtrl,
        auto_ctrls_values: BoolCtrl,
    ) -> Result<ReplyCookie<'_, PerClientFlagsReply>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 28];
        hdr[0] = maj;
        hdr[1] = 21;
        wr_u16(&mut hdr, 4, device_spec);
        wr_u32(&mut hdr, 8, change.0);
        wr_u32(&mut hdr, 12, value.0);
        wr_u32(&mut hdr, 16, ctrls_to_change.0);
        wr_u32(&mut hdr, 20, auto_ctrls.0);
        wr_u32(&mut hdr, 24, auto_ctrls_values.0);
        self.send_reply(&hdr, &[], parse_per_client_flags)
    }
}

pub(crate) fn encode_select_events_header(
    major_opcode: u8,
    device_spec: u16,
    clear: EventType,
    select_all: EventType,
    affect_map: MapPart,
    map: MapPart,
) -> [u8; 16] {
    let affect_which = clear.0 | select_all.0;
    let mut hdr = [0u8; 16];
    hdr[0] = major_opcode;
    hdr[1] = 1;
    wr_u16(&mut hdr, 4, device_spec);
    wr_u16(&mut hdr, 6, affect_which);
    wr_u16(&mut hdr, 8, clear.0);
    wr_u16(&mut hdr, 10, select_all.0);
    wr_u16(&mut hdr, 12, affect_map.0);
    wr_u16(&mut hdr, 14, map.0);
    hdr
}

fn parse_use_extension(buf: &[u8]) -> Result<UseExtensionReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(UseExtensionReply {
        supported: rd_u8(buf, 1)? != 0,
        server_major: rd_u16(buf, 8)?,
        server_minor: rd_u16(buf, 10)?,
    })
}

fn parse_per_client_flags(buf: &[u8]) -> Result<PerClientFlagsReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(PerClientFlagsReply {
        device_id: rd_u8(buf, 1)?,
        supported: rd_u32(buf, 8)?,
        value: rd_u32(buf, 12)?,
        auto_ctrls: rd_u32(buf, 16)?,
        auto_ctrls_values: rd_u32(buf, 20)?,
    })
}