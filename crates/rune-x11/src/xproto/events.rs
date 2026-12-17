//! Core X11 `xproto` event structs, `ClientMessageData`, and `IntoRawEvent`.

use super::super::errors::ParseError;
use super::super::wire::{rd_i16, rd_u8, rd_u16, rd_u32, wr_i16, wr_u16, wr_u32};
use super::types::*;

/// 20-byte payload of a [`ClientMessageEvent`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientMessageData(pub [u8; 20]);

impl ClientMessageData {
    #[inline]
    pub const fn as_data8(&self) -> [u8; 20] {
        self.0
    }

    #[inline]
    pub fn as_data16(&self) -> [u16; 10] {
        let mut out = [0u16; 10];
        for (i, chunk) in self.0.chunks_exact(2).enumerate() {
            out[i] = u16::from_ne_bytes([chunk[0], chunk[1]]);
        }
        out
    }

    #[inline]
    pub fn as_data32(&self) -> [u32; 5] {
        let mut out = [0u32; 5];
        for (i, chunk) in self.0.chunks_exact(4).enumerate() {
            out[i] = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        out
    }
}

impl From<[u8; 20]> for ClientMessageData {
    #[inline]
    fn from(v: [u8; 20]) -> Self {
        Self(v)
    }
}

impl From<[u16; 10]> for ClientMessageData {
    #[inline]
    fn from(v: [u16; 10]) -> Self {
        let mut bytes = [0u8; 20];
        for (i, w) in v.into_iter().enumerate() {
            bytes[i * 2..i * 2 + 2].copy_from_slice(&w.to_ne_bytes());
        }
        Self(bytes)
    }
}

impl From<[u32; 5]> for ClientMessageData {
    #[inline]
    fn from(v: [u32; 5]) -> Self {
        let mut bytes = [0u8; 20];
        for (i, w) in v.into_iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_ne_bytes());
        }
        Self(bytes)
    }
}

/// Trait implemented by X11 event types that can be passed to `XcbConn::send_event`.
pub trait IntoRawEvent {
    fn into_raw_event(self) -> [u8; 32];
}

impl IntoRawEvent for [u8; 32] {
    #[inline]
    fn into_raw_event(self) -> [u8; 32] {
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyPressEvent {
    pub response_type: u8,
    pub detail: Keycode,
    pub sequence: u16,
    pub time: Timestamp,
    pub root: Window,
    pub event: Window,
    pub child: Window,
    pub root_x: i16,
    pub root_y: i16,
    pub event_x: i16,
    pub event_y: i16,
    pub state: KeyButMask,
    pub same_screen: bool,
}

pub type KeyReleaseEvent = KeyPressEvent;
pub type ButtonPressEvent = KeyPressEvent;
pub type ButtonReleaseEvent = KeyPressEvent;
pub type MotionNotifyEvent = KeyPressEvent;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EnterNotifyEvent {
    pub response_type: u8,
    pub detail: NotifyDetail,
    pub sequence: u16,
    pub time: Timestamp,
    pub root: Window,
    pub event: Window,
    pub child: Window,
    pub root_x: i16,
    pub root_y: i16,
    pub event_x: i16,
    pub event_y: i16,
    pub state: KeyButMask,
    pub mode: NotifyMode,
    pub same_screen_focus: u8,
}

pub type LeaveNotifyEvent = EnterNotifyEvent;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FocusInEvent {
    pub response_type: u8,
    pub detail: NotifyDetail,
    pub sequence: u16,
    pub event: Window,
    pub mode: NotifyMode,
}

pub type FocusOutEvent = FocusInEvent;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExposeEvent {
    pub response_type: u8,
    pub sequence: u16,
    pub window: Window,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub count: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VisibilityNotifyEvent {
    pub response_type: u8,
    pub sequence: u16,
    pub window: Window,
    pub state: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CreateNotifyEvent {
    pub response_type: u8,
    pub sequence: u16,
    pub parent: Window,
    pub window: Window,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub border_width: u16,
    pub override_redirect: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DestroyNotifyEvent {
    pub response_type: u8,
    pub sequence: u16,
    pub event: Window,
    pub window: Window,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnmapNotifyEvent {
    pub response_type: u8,
    pub sequence: u16,
    pub event: Window,
    pub window: Window,
    pub from_configure: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MapNotifyEvent {
    pub response_type: u8,
    pub sequence: u16,
    pub event: Window,
    pub window: Window,
    pub override_redirect: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReparentNotifyEvent {
    pub response_type: u8,
    pub sequence: u16,
    pub event: Window,
    pub window: Window,
    pub parent: Window,
    pub x: i16,
    pub y: i16,
    pub override_redirect: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConfigureNotifyEvent {
    pub response_type: u8,
    pub sequence: u16,
    pub event: Window,
    pub window: Window,
    pub above_sibling: Window,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub border_width: u16,
    pub override_redirect: bool,
}

impl ConfigureNotifyEvent {
    /// Serializes into a 32-byte X11 wire event packet.
    pub fn serialize(&self) -> [u8; 32] {
        let mut b = [0u8; 32];
        b[0] = self.response_type;
        wr_u16(&mut b, 2, self.sequence);
        wr_u32(&mut b, 4, self.event);
        wr_u32(&mut b, 8, self.window);
        wr_u32(&mut b, 12, self.above_sibling);
        wr_i16(&mut b, 16, self.x);
        wr_i16(&mut b, 18, self.y);
        wr_u16(&mut b, 20, self.width);
        wr_u16(&mut b, 22, self.height);
        wr_u16(&mut b, 24, self.border_width);
        b[26] = u8::from(self.override_redirect);
        b
    }

    /// Parses a 32-byte `ConfigureNotify` wire packet.
    pub fn try_parse(buf: &[u8]) -> Result<(Self, &[u8]), ParseError> {
        if buf.len() < 32 {
            return Err(ParseError::InsufficientData);
        }
        Ok((
            Self {
                response_type: rd_u8(buf, 0)?,
                sequence: rd_u16(buf, 2)?,
                event: rd_u32(buf, 4)?,
                window: rd_u32(buf, 8)?,
                above_sibling: rd_u32(buf, 12)?,
                x: rd_i16(buf, 16)?,
                y: rd_i16(buf, 18)?,
                width: rd_u16(buf, 20)?,
                height: rd_u16(buf, 22)?,
                border_width: rd_u16(buf, 24)?,
                override_redirect: rd_u8(buf, 26)? != 0,
            },
            &buf[32..],
        ))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PropertyNotifyEvent {
    pub response_type: u8,
    pub sequence: u16,
    pub window: Window,
    pub atom: Atom,
    pub time: Timestamp,
    pub state: Property,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SelectionClearEvent {
    pub response_type: u8,
    pub sequence: u16,
    pub time: Timestamp,
    pub owner: Window,
    pub selection: Atom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SelectionRequestEvent {
    pub response_type: u8,
    pub sequence: u16,
    pub time: Timestamp,
    pub owner: Window,
    pub requestor: Window,
    pub selection: Atom,
    pub target: Atom,
    pub property: Atom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SelectionNotifyEvent {
    pub response_type: u8,
    pub sequence: u16,
    pub time: Timestamp,
    pub requestor: Window,
    pub selection: Atom,
    pub target: Atom,
    pub property: Atom,
}

impl IntoRawEvent for SelectionNotifyEvent {
    fn into_raw_event(self) -> [u8; 32] {
        let mut b = [0u8; 32];
        b[0] = self.response_type;
        wr_u16(&mut b, 2, self.sequence);
        wr_u32(&mut b, 4, self.time);
        wr_u32(&mut b, 8, self.requestor);
        wr_u32(&mut b, 12, self.selection);
        wr_u32(&mut b, 16, self.target);
        wr_u32(&mut b, 20, self.property);
        b
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientMessageEvent {
    pub response_type: u8,
    pub format: u8,
    pub sequence: u16,
    pub window: Window,
    pub type_: Atom,
    pub data: ClientMessageData,
}

impl ClientMessageEvent {
    #[inline]
    pub fn new(format: u8, window: Window, type_: Atom, data: impl Into<ClientMessageData>) -> Self {
        Self {
            response_type: CLIENT_MESSAGE_EVENT,
            format,
            sequence: 0,
            window,
            type_,
            data: data.into(),
        }
    }
}

impl IntoRawEvent for ClientMessageEvent {
    fn into_raw_event(self) -> [u8; 32] {
        let mut b = [0u8; 32];
        b[0] = self.response_type;
        b[1] = self.format;
        wr_u16(&mut b, 2, self.sequence);
        wr_u32(&mut b, 4, self.window);
        wr_u32(&mut b, 8, self.type_);
        b[12..32].copy_from_slice(&self.data.0);
        b
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MappingNotifyEvent {
    pub response_type: u8,
    pub sequence: u16,
    pub request: u8,
    pub first_keycode: Keycode,
    pub count: u8,
}
