//! XInput2 extension (`"XInputExtension"`, 4 requests + XI2 device/raw/enter event types).

use core::ops::{BitOr, BitOrAssign};

use super::super::conn::{ReplyCookie, VoidCookie, XcbConn};
use super::super::errors::{ConnectionError, ParseError};
use super::super::wire::{check_capacity, rd_i32, rd_u8, rd_u16, rd_u32, wr_u16, wr_u32};
use super::super::xproto::{Timestamp, Window};

pub const X11_EXTENSION_NAME: &str = "XInputExtension";

pub type DeviceId = u16;
pub type Fp1616 = i32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fp3232 {
    pub integral: i32,
    pub frac: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Device(pub u16);

impl Device {
    pub const ALL: Self = Self(0);
    pub const ALL_MASTER: Self = Self(1);
}

impl From<Device> for u16 {
    #[inline]
    fn from(d: Device) -> Self {
        d.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct XIEventMask(pub u32);

impl XIEventMask {
    pub const DEVICE_CHANGED: Self = Self(1 << 1);
    pub const KEY_PRESS: Self = Self(1 << 2);
    pub const KEY_RELEASE: Self = Self(1 << 3);
    pub const BUTTON_PRESS: Self = Self(1 << 4);
    pub const BUTTON_RELEASE: Self = Self(1 << 5);
    pub const MOTION: Self = Self(1 << 6);
    pub const ENTER: Self = Self(1 << 7);
    pub const LEAVE: Self = Self(1 << 8);
    pub const FOCUS_IN: Self = Self(1 << 9);
    pub const FOCUS_OUT: Self = Self(1 << 10);
    pub const HIERARCHY: Self = Self(1 << 11);
    pub const PROPERTY: Self = Self(1 << 12);
    pub const RAW_KEY_PRESS: Self = Self(1 << 13);
    pub const RAW_KEY_RELEASE: Self = Self(1 << 14);
    pub const RAW_BUTTON_PRESS: Self = Self(1 << 15);
    pub const RAW_BUTTON_RELEASE: Self = Self(1 << 16);
    pub const RAW_MOTION: Self = Self(1 << 17);
    pub const TOUCH_BEGIN: Self = Self(1 << 18);
    pub const TOUCH_UPDATE: Self = Self(1 << 19);
    pub const TOUCH_END: Self = Self(1 << 20);
}

impl BitOr for XIEventMask {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for XIEventMask {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventMask {
    pub deviceid: DeviceId,
    pub mask: Vec<XIEventMask>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PointerEventFlags(pub u32);

impl PointerEventFlags {
    pub const POINTER_EMULATED: Self = Self(1 << 16);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyEventFlags(pub u32);

impl KeyEventFlags {
    pub const KEY_REPEAT: Self = Self(1 << 16);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotifyMode(pub u8);

impl NotifyMode {
    pub const NORMAL: Self = Self(0);
    pub const GRAB: Self = Self(1);
    pub const UNGRAB: Self = Self(2);
    pub const WHILE_GRABBED: Self = Self(3);
    pub const PASSIVE_GRAB: Self = Self(4);
    pub const PASSIVE_UNGRAB: Self = Self(5);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotifyDetail(pub u8);

impl NotifyDetail {
    pub const ANCESTOR: Self = Self(0);
    pub const VIRTUAL: Self = Self(1);
    pub const INFERIOR: Self = Self(2);
    pub const NONLINEAR: Self = Self(3);
    pub const NONLINEAR_VIRTUAL: Self = Self(4);
    pub const POINTER: Self = Self(5);
    pub const POINTER_ROOT: Self = Self(6);
    pub const NONE: Self = Self(7);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollType(pub u16);

impl ScrollType {
    pub const VERTICAL: Self = Self(1);
    pub const HORIZONTAL: Self = Self(2);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChangeReason(pub u8);

impl ChangeReason {
    pub const SLAVE_SWITCH: Self = Self(1);
    pub const DEVICE_CHANGE: Self = Self(2);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValuatorClass {
    pub number: u16,
    pub label: u32,
    pub min: Fp3232,
    pub max: Fp3232,
    pub value: Fp3232,
    pub resolution: u32,
    pub mode: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollClass {
    pub number: u16,
    pub scroll_type: ScrollType,
    pub flags: u32,
    pub increment: Fp3232,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceClassData {
    Valuator(ValuatorClass),
    Scroll(ScrollClass),
    Other,
}

impl DeviceClassData {
    #[inline]
    pub fn as_valuator(&self) -> Option<&ValuatorClass> {
        match self {
            Self::Valuator(v) => Some(v),
            Self::Scroll(_) | Self::Other => None,
        }
    }

    #[inline]
    pub fn as_scroll(&self) -> Option<&ScrollClass> {
        match self {
            Self::Scroll(s) => Some(s),
            Self::Valuator(_) | Self::Other => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceClass {
    pub type_: u16,
    pub sourceid: DeviceId,
    pub data: DeviceClassData,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XIDeviceInfo {
    pub deviceid: DeviceId,
    pub type_: u16,
    pub attachment: DeviceId,
    pub enabled: bool,
    pub name: Vec<u8>,
    pub classes: Vec<DeviceClass>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XIQueryVersionReply {
    pub major_version: u16,
    pub minor_version: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XIQueryDeviceReply {
    pub infos: Vec<XIDeviceInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XIListPropertiesReply {
    pub properties: Vec<u32>,
}

// --- XI2 Events ---

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceEvent {
    pub sequence: u16,
    pub event_type: u16,
    pub deviceid: DeviceId,
    pub time: Timestamp,
    pub detail: u32,
    pub root: Window,
    pub event: Window,
    pub child: Window,
    pub root_x: Fp1616,
    pub root_y: Fp1616,
    pub event_x: Fp1616,
    pub event_y: Fp1616,
    pub sourceid: DeviceId,
    pub flags: PointerEventFlags,
    pub button_mask: Vec<u32>,
    pub valuator_mask: Vec<u32>,
    pub axisvalues: Vec<Fp3232>,
}

pub type ButtonPressEvent = DeviceEvent;
pub type ButtonReleaseEvent = DeviceEvent;
pub type MotionEvent = DeviceEvent;
pub type TouchBeginEvent = DeviceEvent;
pub type TouchUpdateEvent = DeviceEvent;
pub type TouchEndEvent = DeviceEvent;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnterEvent {
    pub sequence: u16,
    pub event_type: u16,
    pub deviceid: DeviceId,
    pub time: Timestamp,
    pub sourceid: DeviceId,
    pub mode: NotifyMode,
    pub detail: NotifyDetail,
    pub root: Window,
    pub event: Window,
    pub child: Window,
    pub root_x: Fp1616,
    pub root_y: Fp1616,
    pub event_x: Fp1616,
    pub event_y: Fp1616,
    pub same_screen: bool,
    pub focus: bool,
}

pub type LeaveEvent = EnterEvent;
pub type FocusInEvent = EnterEvent;
pub type FocusOutEvent = EnterEvent;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawEvent {
    pub sequence: u16,
    pub event_type: u16,
    pub deviceid: DeviceId,
    pub time: Timestamp,
    pub detail: u32,
    pub sourceid: DeviceId,
    pub flags: KeyEventFlags,
    pub valuator_mask: Vec<u32>,
    pub axisvalues: Vec<Fp3232>,
    pub axisvalues_raw: Vec<Fp3232>,
}

pub type RawKeyPressEvent = RawEvent;
pub type RawKeyReleaseEvent = RawEvent;
pub type RawButtonPressEvent = RawEvent;
pub type RawButtonReleaseEvent = RawEvent;
pub type RawMotionEvent = RawEvent;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HierarchyEvent {
    pub sequence: u16,
    pub deviceid: DeviceId,
    pub time: Timestamp,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceChangedEvent {
    pub sequence: u16,
    pub deviceid: DeviceId,
    pub time: Timestamp,
    pub sourceid: DeviceId,
    pub reason: ChangeReason,
    pub classes: Vec<DeviceClass>,
}

impl XcbConn {
    /// XInput2 minor 46: `XISelectEvents`.
    pub fn xinput_xi_select_events(
        &self,
        window: Window,
        masks: &[EventMask],
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let num_mask =
            u16::try_from(masks.len()).map_err(|_| ConnectionError::MaximumRequestLengthExceeded)?;
        let mut hdr = [0u8; 12];
        hdr[0] = maj;
        hdr[1] = 46;
        wr_u32(&mut hdr, 4, window);
        wr_u16(&mut hdr, 8, num_mask);
        let mut payload = Vec::new();
        for m in masks {
            let mask_len = u16::try_from(m.mask.len())
                .map_err(|_| ConnectionError::MaximumRequestLengthExceeded)?;
            payload.extend_from_slice(&m.deviceid.to_ne_bytes());
            payload.extend_from_slice(&mask_len.to_ne_bytes());
            for word in &m.mask {
                payload.extend_from_slice(&word.0.to_ne_bytes());
            }
        }
        self.send_void_checked(&hdr, &[&payload])
    }

    /// XInput2 minor 47: `XIQueryVersion`.
    pub fn xinput_xi_query_version(
        &self,
        major_version: u16,
        minor_version: u16,
    ) -> Result<ReplyCookie<'_, XIQueryVersionReply>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 8];
        hdr[0] = maj;
        hdr[1] = 47;
        wr_u16(&mut hdr, 4, major_version);
        wr_u16(&mut hdr, 6, minor_version);
        self.send_reply(&hdr, &[], parse_xi_query_version)
    }

    /// XInput2 minor 48: `XIQueryDevice`.
    pub fn xinput_xi_query_device(
        &self,
        deviceid: DeviceId,
    ) -> Result<ReplyCookie<'_, XIQueryDeviceReply>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 8];
        hdr[0] = maj;
        hdr[1] = 48;
        wr_u16(&mut hdr, 4, deviceid);
        self.send_reply(&hdr, &[], parse_xi_query_device)
    }

    /// XInput2 minor 56: `XIListProperties`.
    pub fn xinput_xi_list_properties(
        &self,
        deviceid: DeviceId,
    ) -> Result<ReplyCookie<'_, XIListPropertiesReply>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 8];
        hdr[0] = maj;
        hdr[1] = 56;
        wr_u16(&mut hdr, 4, deviceid);
        self.send_reply(&hdr, &[], parse_xi_list_properties)
    }
}

fn parse_xi_query_version(buf: &[u8]) -> Result<XIQueryVersionReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(XIQueryVersionReply { major_version: rd_u16(buf, 8)?, minor_version: rd_u16(buf, 10)? })
}

pub(crate) fn parse_device_classes(
    buf: &[u8],
    mut pos: usize,
    num_classes: usize,
) -> Result<(Vec<DeviceClass>, usize), ParseError> {
    if num_classes == 0 {
        return Ok((Vec::new(), pos));
    }
    if pos > buf.len() {
        return Err(ParseError::InsufficientData);
    }
    let mut classes = Vec::with_capacity(check_capacity(buf.len() - pos, num_classes, 8)?);
    for _ in 0..num_classes {
        if buf.len().saturating_sub(pos) < 8 {
            return Err(ParseError::InsufficientData);
        }
        let ctype = rd_u16(buf, pos)?;
        let clen_words = usize::from(rd_u16(buf, pos + 2)?);
        let clen_bytes = clen_words.checked_mul(4).ok_or(ParseError::InsufficientData)?;
        if clen_bytes < 8 || buf.len().saturating_sub(pos) < clen_bytes {
            return Err(ParseError::InsufficientData);
        }
        let sourceid = rd_u16(buf, pos + 4)?;
        let data = if ctype == 2 && clen_bytes >= 44 {
            // ValuatorClass (type == 2): number@6, label@8, min@12..20, max@20..28,
            // value@28..36, resolution@36..40, mode@40
            DeviceClassData::Valuator(ValuatorClass {
                number: rd_u16(buf, pos + 6)?,
                label: rd_u32(buf, pos + 8)?,
                min: Fp3232 { integral: rd_i32(buf, pos + 12)?, frac: rd_u32(buf, pos + 16)? },
                max: Fp3232 { integral: rd_i32(buf, pos + 20)?, frac: rd_u32(buf, pos + 24)? },
                value: Fp3232 { integral: rd_i32(buf, pos + 28)?, frac: rd_u32(buf, pos + 32)? },
                resolution: rd_u32(buf, pos + 36)?,
                mode: rd_u8(buf, pos + 40)?,
            })
        } else if ctype == 3 && clen_bytes >= 24 {
            // ScrollClass (type == 3): number@6, scroll_type@8, flags@12, increment@16..24
            DeviceClassData::Scroll(ScrollClass {
                number: rd_u16(buf, pos + 6)?,
                scroll_type: ScrollType(rd_u16(buf, pos + 8)?),
                flags: rd_u32(buf, pos + 12)?,
                increment: Fp3232 {
                    integral: rd_i32(buf, pos + 16)?,
                    frac: rd_u32(buf, pos + 20)?,
                },
            })
        } else {
            DeviceClassData::Other
        };
        classes.push(DeviceClass { type_: ctype, sourceid, data });
        pos += clen_bytes;
    }
    Ok((classes, pos))
}

pub(crate) fn parse_xi_query_device(buf: &[u8]) -> Result<XIQueryDeviceReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    let num_infos = usize::from(rd_u16(buf, 8)?);
    let mut pos = 32usize;
    let mut infos = Vec::with_capacity(check_capacity(buf.len() - pos, num_infos, 12)?);
    for _ in 0..num_infos {
        if buf.len().saturating_sub(pos) < 12 {
            return Err(ParseError::InsufficientData);
        }
        let deviceid = rd_u16(buf, pos)?;
        let type_ = rd_u16(buf, pos + 2)?;
        let attachment = rd_u16(buf, pos + 4)?;
        let num_classes = usize::from(rd_u16(buf, pos + 6)?);
        let name_len = usize::from(rd_u16(buf, pos + 8)?);
        let enabled = rd_u8(buf, pos + 10)? != 0;
        pos += 12;

        let name_end = pos.checked_add(name_len).ok_or(ParseError::InsufficientData)?;
        let name = buf.get(pos..name_end).ok_or(ParseError::InsufficientData)?.to_vec();
        let name_padded = (name_len + 3) & !3;
        pos = pos.checked_add(name_padded).ok_or(ParseError::InsufficientData)?;
        if pos > buf.len() {
            return Err(ParseError::InsufficientData);
        }

        let (classes, next_pos) = parse_device_classes(buf, pos, num_classes)?;
        pos = next_pos;
        infos.push(XIDeviceInfo { deviceid, type_, attachment, enabled, name, classes });
    }
    Ok(XIQueryDeviceReply { infos })
}

pub(crate) fn parse_xi_list_properties(buf: &[u8]) -> Result<XIListPropertiesReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    let num_properties = usize::from(rd_u16(buf, 8)?);
    let count = check_capacity(buf.len() - 32, num_properties, 4)?;
    let mut properties = Vec::with_capacity(count);
    for i in 0..count {
        properties.push(rd_u32(buf, 32 + i * 4)?);
    }
    Ok(XIListPropertiesReply { properties })
}