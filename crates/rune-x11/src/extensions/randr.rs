//! XRandR extension (`"RANDR"`, 8 requests).

use core::ops::{BitOr, BitOrAssign};

use super::super::conn::{ReplyCookie, VoidCookie, XcbConn};
use super::super::errors::{ConnectionError, ParseError};
use super::super::wire::{check_capacity, rd_i16, rd_u8, rd_u16, rd_u32, rd_u32_vec, wr_u16, wr_u32};
use super::super::xproto::{Atom, Timestamp, Window};

pub const X11_EXTENSION_NAME: &str = "RANDR";

pub type Mode = u32;
pub type Crtc = u32;
pub type Output = u32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotifyMask(pub u16);

impl NotifyMask {
    pub const SCREEN_CHANGE: Self = Self(1 << 0);
    pub const CRTC_CHANGE: Self = Self(1 << 1);
    pub const OUTPUT_CHANGE: Self = Self(1 << 2);
    pub const OUTPUT_PROPERTY: Self = Self(1 << 3);
}

impl BitOr for NotifyMask {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for NotifyMask {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModeFlag(pub u32);

impl ModeFlag {
    pub const HSYNC_POSITIVE: Self = Self(1 << 0);
    pub const HSYNC_NEGATIVE: Self = Self(1 << 1);
    pub const VSYNC_POSITIVE: Self = Self(1 << 2);
    pub const VSYNC_NEGATIVE: Self = Self(1 << 3);
    pub const INTERLACE: Self = Self(1 << 4);
    pub const DOUBLE_SCAN: Self = Self(1 << 5);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryVersionReply {
    pub major_version: u32,
    pub minor_version: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeInfo {
    pub id: Mode,
    pub width: u16,
    pub height: u16,
    pub dot_clock: u32,
    pub hsync_start: u16,
    pub hsync_end: u16,
    pub htotal: u16,
    pub hskew: u16,
    pub vsync_start: u16,
    pub vsync_end: u16,
    pub vtotal: u16,
    pub name_len: u16,
    pub mode_flags: ModeFlag,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetScreenResourcesReply {
    pub timestamp: Timestamp,
    pub config_timestamp: Timestamp,
    pub crtcs: Vec<Crtc>,
    pub outputs: Vec<Output>,
    pub modes: Vec<ModeInfo>,
    pub names: Vec<u8>,
}

pub type GetScreenResourcesCurrentReply = GetScreenResourcesReply;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetOutputInfoReply {
    pub status: u8,
    pub timestamp: Timestamp,
    pub crtc: Crtc,
    pub mm_width: u32,
    pub mm_height: u32,
    pub connection: u8,
    pub subpixel_order: u8,
    pub crtcs: Vec<Crtc>,
    pub modes: Vec<Mode>,
    pub clones: Vec<Output>,
    pub name: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetCrtcInfoReply {
    pub status: u8,
    pub timestamp: Timestamp,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub mode: Mode,
    pub rotation: u16,
    pub rotations: u16,
    pub outputs: Vec<Output>,
    pub possible: Vec<Output>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GetOutputPrimaryReply {
    pub output: Output,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorInfo {
    pub name: Atom,
    pub primary: bool,
    pub automatic: bool,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub width_in_millimeters: u32,
    pub height_in_millimeters: u32,
    pub outputs: Vec<Output>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetMonitorsReply {
    pub timestamp: Timestamp,
    pub monitors: Vec<MonitorInfo>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScreenChangeNotifyEvent {
    pub response_type: u8,
    pub rotation: u8,
    pub sequence: u16,
    pub timestamp: Timestamp,
    pub config_timestamp: Timestamp,
    pub root: Window,
    pub request_window: Window,
    pub size_id: u16,
    pub subpixel_order: u16,
    pub width: u16,
    pub height: u16,
    pub mwidth: u16,
    pub mheight: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotifyEvent {
    pub response_type: u8,
    pub sub_code: u8,
    pub sequence: u16,
}

impl XcbConn {
    /// RANDR minor 0: `QueryVersion`.
    pub fn randr_query_version(
        &self,
        major_version: u32,
        minor_version: u32,
    ) -> Result<ReplyCookie<'_, QueryVersionReply>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 12];
        hdr[0] = maj;
        hdr[1] = 0;
        wr_u32(&mut hdr, 4, major_version);
        wr_u32(&mut hdr, 8, minor_version);
        self.send_reply(&hdr, &[], parse_query_version)
    }

    /// RANDR minor 4: `SelectInput`.
    pub fn randr_select_input(
        &self,
        window: Window,
        enable: NotifyMask,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 12];
        hdr[0] = maj;
        hdr[1] = 4;
        wr_u32(&mut hdr, 4, window);
        wr_u16(&mut hdr, 8, enable.0);
        self.send_void_checked(&hdr, &[])
    }

    /// RANDR minor 8: `GetScreenResources`.
    pub fn randr_get_screen_resources(
        &self,
        window: Window,
    ) -> Result<ReplyCookie<'_, GetScreenResourcesReply>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 8];
        hdr[0] = maj;
        hdr[1] = 8;
        wr_u32(&mut hdr, 4, window);
        self.send_reply(&hdr, &[], parse_screen_resources)
    }

    /// RANDR minor 9: `GetOutputInfo`.
    pub fn randr_get_output_info(
        &self,
        output: Output,
        config_timestamp: Timestamp,
    ) -> Result<ReplyCookie<'_, GetOutputInfoReply>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 12];
        hdr[0] = maj;
        hdr[1] = 9;
        wr_u32(&mut hdr, 4, output);
        wr_u32(&mut hdr, 8, config_timestamp);
        self.send_reply(&hdr, &[], parse_output_info)
    }

    /// RANDR minor 20: `GetCrtcInfo`.
    pub fn randr_get_crtc_info(
        &self,
        crtc: Crtc,
        config_timestamp: Timestamp,
    ) -> Result<ReplyCookie<'_, GetCrtcInfoReply>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 12];
        hdr[0] = maj;
        hdr[1] = 20;
        wr_u32(&mut hdr, 4, crtc);
        wr_u32(&mut hdr, 8, config_timestamp);
        self.send_reply(&hdr, &[], parse_crtc_info)
    }

    /// RANDR minor 25: `GetScreenResourcesCurrent`.
    pub fn randr_get_screen_resources_current(
        &self,
        window: Window,
    ) -> Result<ReplyCookie<'_, GetScreenResourcesCurrentReply>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 8];
        hdr[0] = maj;
        hdr[1] = 25;
        wr_u32(&mut hdr, 4, window);
        self.send_reply(&hdr, &[], parse_screen_resources)
    }

    /// RANDR minor 31: `GetOutputPrimary`.
    pub fn randr_get_output_primary(
        &self,
        window: Window,
    ) -> Result<ReplyCookie<'_, GetOutputPrimaryReply>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 8];
        hdr[0] = maj;
        hdr[1] = 31;
        wr_u32(&mut hdr, 4, window);
        self.send_reply(&hdr, &[], parse_output_primary)
    }

    /// RANDR minor 42: `GetMonitors`.
    pub fn randr_get_monitors(
        &self,
        window: Window,
        get_active: bool,
    ) -> Result<ReplyCookie<'_, GetMonitorsReply>, ConnectionError> {
        let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 12];
        hdr[0] = maj;
        hdr[1] = 42;
        wr_u32(&mut hdr, 4, window);
        hdr[8] = u8::from(get_active);
        self.send_reply(&hdr, &[], parse_monitors)
    }
}

fn parse_query_version(buf: &[u8]) -> Result<QueryVersionReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(QueryVersionReply { major_version: rd_u32(buf, 8)?, minor_version: rd_u32(buf, 12)? })
}

pub(crate) fn parse_screen_resources(buf: &[u8]) -> Result<GetScreenResourcesReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    let timestamp = rd_u32(buf, 8)?;
    let config_timestamp = rd_u32(buf, 12)?;
    let num_crtcs = usize::from(rd_u16(buf, 16)?);
    let num_outputs = usize::from(rd_u16(buf, 18)?);
    let num_modes = usize::from(rd_u16(buf, 20)?);
    let names_len = usize::from(rd_u16(buf, 22)?);
    let (crtcs, pos) = rd_u32_vec(buf, 32, num_crtcs)?;
    let (outputs, mut pos) = rd_u32_vec(buf, pos, num_outputs)?;
    let mut modes = Vec::with_capacity(check_capacity(buf.len() - pos, num_modes, 32)?);
    for _ in 0..num_modes {
        if buf.len().saturating_sub(pos) < 32 {
            return Err(ParseError::InsufficientData);
        }
        modes.push(ModeInfo {
            id: rd_u32(buf, pos)?,
            width: rd_u16(buf, pos + 4)?,
            height: rd_u16(buf, pos + 6)?,
            dot_clock: rd_u32(buf, pos + 8)?,
            hsync_start: rd_u16(buf, pos + 12)?,
            hsync_end: rd_u16(buf, pos + 14)?,
            htotal: rd_u16(buf, pos + 16)?,
            hskew: rd_u16(buf, pos + 18)?,
            vsync_start: rd_u16(buf, pos + 20)?,
            vsync_end: rd_u16(buf, pos + 22)?,
            vtotal: rd_u16(buf, pos + 24)?,
            name_len: rd_u16(buf, pos + 26)?,
            mode_flags: ModeFlag(rd_u32(buf, pos + 28)?),
        });
        pos += 32;
    }
    let end = pos.checked_add(names_len).ok_or(ParseError::InsufficientData)?;
    let names = buf.get(pos..end).ok_or(ParseError::InsufficientData)?.to_vec();
    Ok(GetScreenResourcesReply { timestamp, config_timestamp, crtcs, outputs, modes, names })
}

pub(crate) fn parse_output_info(buf: &[u8]) -> Result<GetOutputInfoReply, ParseError> {
    if buf.len() < 36 {
        return Err(ParseError::InsufficientData);
    }
    let status = rd_u8(buf, 1)?;
    let timestamp = rd_u32(buf, 8)?;
    let crtc = rd_u32(buf, 12)?;
    let mm_width = rd_u32(buf, 16)?;
    let mm_height = rd_u32(buf, 20)?;
    let connection = rd_u8(buf, 24)?;
    let subpixel_order = rd_u8(buf, 25)?;
    let num_crtcs = usize::from(rd_u16(buf, 26)?);
    let num_modes = usize::from(rd_u16(buf, 28)?);
    let num_clones = usize::from(rd_u16(buf, 32)?);
    let name_len = usize::from(rd_u16(buf, 34)?);
    let (crtcs, pos) = rd_u32_vec(buf, 36, num_crtcs)?;
    let (modes, pos) = rd_u32_vec(buf, pos, num_modes)?;
    let (clones, pos) = rd_u32_vec(buf, pos, num_clones)?;
    let end = pos.checked_add(name_len).ok_or(ParseError::InsufficientData)?;
    let name = buf.get(pos..end).ok_or(ParseError::InsufficientData)?.to_vec();
    Ok(GetOutputInfoReply {
        status,
        timestamp,
        crtc,
        mm_width,
        mm_height,
        connection,
        subpixel_order,
        crtcs,
        modes,
        clones,
        name,
    })
}

fn parse_crtc_info(buf: &[u8]) -> Result<GetCrtcInfoReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    let status = rd_u8(buf, 1)?;
    let timestamp = rd_u32(buf, 8)?;
    let x = rd_i16(buf, 12)?;
    let y = rd_i16(buf, 14)?;
    let width = rd_u16(buf, 16)?;
    let height = rd_u16(buf, 18)?;
    let mode = rd_u32(buf, 20)?;
    let rotation = rd_u16(buf, 24)?;
    let rotations = rd_u16(buf, 26)?;
    let num_outputs = usize::from(rd_u16(buf, 28)?);
    let num_possible = usize::from(rd_u16(buf, 30)?);
    let (outputs, pos) = rd_u32_vec(buf, 32, num_outputs)?;
    let (possible, _) = rd_u32_vec(buf, pos, num_possible)?;
    Ok(GetCrtcInfoReply {
        status,
        timestamp,
        x,
        y,
        width,
        height,
        mode,
        rotation,
        rotations,
        outputs,
        possible,
    })
}

fn parse_output_primary(buf: &[u8]) -> Result<GetOutputPrimaryReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    Ok(GetOutputPrimaryReply { output: rd_u32(buf, 8)? })
}

pub(crate) fn parse_monitors(buf: &[u8]) -> Result<GetMonitorsReply, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    let timestamp = rd_u32(buf, 8)?;
    let n_monitors = rd_u32(buf, 12)? as usize;
    let mut pos = 32usize;
    let mut monitors = Vec::with_capacity(check_capacity(buf.len() - pos, n_monitors, 24)?);
    for _ in 0..n_monitors {
        if buf.len().saturating_sub(pos) < 24 {
            return Err(ParseError::InsufficientData);
        }
        let name = rd_u32(buf, pos)?;
        let primary = rd_u8(buf, pos + 4)? != 0;
        let automatic = rd_u8(buf, pos + 5)? != 0;
        let n_output = usize::from(rd_u16(buf, pos + 6)?);
        let x = rd_i16(buf, pos + 8)?;
        let y = rd_i16(buf, pos + 10)?;
        let width = rd_u16(buf, pos + 12)?;
        let height = rd_u16(buf, pos + 14)?;
        let width_in_millimeters = rd_u32(buf, pos + 16)?;
        let height_in_millimeters = rd_u32(buf, pos + 20)?;
        pos += 24;
        let (outputs, next_pos) = rd_u32_vec(buf, pos, n_output)?;
        pos = next_pos;
        monitors.push(MonitorInfo {
            name,
            primary,
            automatic,
            x,
            y,
            width,
            height,
            width_in_millimeters,
            height_in_millimeters,
            outputs,
        });
    }
    Ok(GetMonitorsReply { timestamp, monitors })
}