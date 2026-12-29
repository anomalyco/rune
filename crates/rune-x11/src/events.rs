//! X11 event enum & wire decoder for all 20 Core events, 6 extension events, `Event::Error`, and
//! all 16 XI2 `GenericEvent`s (accounting for `libxcb`'s byte-32 `full_sequence` splice).

use super::conn::ExtensionSet;
use super::errors::{ErrorKind, ParseError, X11Error};
use super::extensions::{randr, shm, xfixes, xinput, xkb};
use super::wire::{rd_i16, rd_i32, rd_u8, rd_u16, rd_u32, rd_u32_vec};
use super::xproto::{self, ClientMessageData, KeyButMask, ModMask, NotifyDetail, NotifyMode, Property};

/// Decoded X11 event from `XcbConn::poll_for_event`, `wait_for_event`, or [`Event::parse`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Error(X11Error),
    KeyPress(xproto::KeyPressEvent),
    KeyRelease(xproto::KeyReleaseEvent),
    ButtonPress(xproto::ButtonPressEvent),
    ButtonRelease(xproto::ButtonReleaseEvent),
    MotionNotify(xproto::MotionNotifyEvent),
    EnterNotify(xproto::EnterNotifyEvent),
    LeaveNotify(xproto::LeaveNotifyEvent),
    FocusIn(xproto::FocusInEvent),
    FocusOut(xproto::FocusOutEvent),
    Expose(xproto::ExposeEvent),
    VisibilityNotify(xproto::VisibilityNotifyEvent),
    CreateNotify(xproto::CreateNotifyEvent),
    DestroyNotify(xproto::DestroyNotifyEvent),
    UnmapNotify(xproto::UnmapNotifyEvent),
    MapNotify(xproto::MapNotifyEvent),
    ReparentNotify(xproto::ReparentNotifyEvent),
    ConfigureNotify(xproto::ConfigureNotifyEvent),
    PropertyNotify(xproto::PropertyNotifyEvent),
    SelectionClear(xproto::SelectionClearEvent),
    SelectionRequest(xproto::SelectionRequestEvent),
    SelectionNotify(xproto::SelectionNotifyEvent),
    ClientMessage(xproto::ClientMessageEvent),
    MappingNotify(xproto::MappingNotifyEvent),
    RandrScreenChangeNotify(randr::ScreenChangeNotifyEvent),
    RandrNotify(randr::NotifyEvent),
    ShmCompletion(shm::CompletionEvent),
    XfixesSelectionNotify(xfixes::SelectionNotifyEvent),
    XkbNewKeyboardNotify(xkb::NewKeyboardNotifyEvent),
    XkbMapNotify(xkb::MapNotifyEvent),
    XkbStateNotify(xkb::StateNotifyEvent),
    XinputDeviceChanged(xinput::DeviceChangedEvent),
    XinputButtonPress(xinput::ButtonPressEvent),
    XinputButtonRelease(xinput::ButtonReleaseEvent),
    XinputMotion(xinput::MotionEvent),
    XinputEnter(xinput::EnterEvent),
    XinputLeave(xinput::LeaveEvent),
    XinputFocusIn(xinput::FocusInEvent),
    XinputFocusOut(xinput::FocusOutEvent),
    XinputHierarchy(xinput::HierarchyEvent),
    XinputRawKeyPress(xinput::RawKeyPressEvent),
    XinputRawKeyRelease(xinput::RawKeyReleaseEvent),
    XinputRawButtonPress(xinput::RawButtonPressEvent),
    XinputRawButtonRelease(xinput::RawButtonReleaseEvent),
    XinputRawMotion(xinput::RawMotionEvent),
    XinputTouchBegin(xinput::TouchBeginEvent),
    XinputTouchUpdate(xinput::TouchUpdateEvent),
    XinputTouchEnd(xinput::TouchEndEvent),
    Unknown(u8),
}

impl Event {
    /// Parses a raw X11 wire event packet (no `libxcb` byte-32 `full_sequence` splice).
    pub fn parse(buf: &[u8], exts: &ExtensionSet) -> Result<Self, ParseError> {
        parse_event_inner(buf, exts, false)
    }
}

/// Parses an event buffer returned directly by `libxcb`'s `xcb_poll_for_event`/`xcb_wait_for_event`,
/// where `xcb_ge_generic_event_t` carries a 4-byte `full_sequence` field at bytes `32..36`.
pub fn parse_xcb_event(buf: &[u8], exts: &ExtensionSet) -> Result<Event, ParseError> {
    parse_event_inner(buf, exts, true)
}

fn parse_event_inner(
    buf: &[u8],
    exts: &ExtensionSet,
    has_xcb_full_sequence: bool,
) -> Result<Event, ParseError> {
    if buf.len() < 32 {
        return Err(ParseError::InsufficientData);
    }
    let raw_type = buf[0];
    let code = raw_type & 0x7f;

    if code == 0 {
        let error_code = buf[1];
        let shm_base = exts.shm.map(|i| i.first_error);
        return Ok(Event::Error(X11Error {
            error_kind: ErrorKind::from_wire(error_code, shm_base),
            error_code,
            sequence: rd_u16(buf, 2)?,
            bad_value: rd_u32(buf, 4)?,
            minor_opcode: rd_u16(buf, 8)?,
            major_opcode: rd_u8(buf, 10)?,
            extension_name: None,
            request_name: None,
        }));
    }

    if code == 35 {
        return parse_generic_event(buf, exts, has_xcb_full_sequence);
    }

    // Core X11 events (2..=34)
    match code {
        xproto::KEY_PRESS_EVENT => return Ok(Event::KeyPress(parse_key_button_motion(buf)?)),
        xproto::KEY_RELEASE_EVENT => return Ok(Event::KeyRelease(parse_key_button_motion(buf)?)),
        xproto::BUTTON_PRESS_EVENT => return Ok(Event::ButtonPress(parse_key_button_motion(buf)?)),
        xproto::BUTTON_RELEASE_EVENT => return Ok(Event::ButtonRelease(parse_key_button_motion(buf)?)),
        xproto::MOTION_NOTIFY_EVENT => return Ok(Event::MotionNotify(parse_key_button_motion(buf)?)),
        xproto::ENTER_NOTIFY_EVENT => return Ok(Event::EnterNotify(parse_enter_leave(buf)?)),
        xproto::LEAVE_NOTIFY_EVENT => return Ok(Event::LeaveNotify(parse_enter_leave(buf)?)),
        xproto::FOCUS_IN_EVENT => return Ok(Event::FocusIn(parse_focus(buf)?)),
        xproto::FOCUS_OUT_EVENT => return Ok(Event::FocusOut(parse_focus(buf)?)),
        xproto::EXPOSE_EVENT => {
            return Ok(Event::Expose(xproto::ExposeEvent {
                response_type: raw_type,
                sequence: rd_u16(buf, 2)?,
                window: rd_u32(buf, 4)?,
                x: rd_u16(buf, 8)?,
                y: rd_u16(buf, 10)?,
                width: rd_u16(buf, 12)?,
                height: rd_u16(buf, 14)?,
                count: rd_u16(buf, 16)?,
            }));
        }
        xproto::VISIBILITY_NOTIFY_EVENT => {
            return Ok(Event::VisibilityNotify(xproto::VisibilityNotifyEvent {
                response_type: raw_type,
                sequence: rd_u16(buf, 2)?,
                window: rd_u32(buf, 4)?,
                state: rd_u8(buf, 8)?,
            }));
        }
        xproto::CREATE_NOTIFY_EVENT => {
            return Ok(Event::CreateNotify(xproto::CreateNotifyEvent {
                response_type: raw_type,
                sequence: rd_u16(buf, 2)?,
                parent: rd_u32(buf, 4)?,
                window: rd_u32(buf, 8)?,
                x: rd_i16(buf, 12)?,
                y: rd_i16(buf, 14)?,
                width: rd_u16(buf, 16)?,
                height: rd_u16(buf, 18)?,
                border_width: rd_u16(buf, 20)?,
                override_redirect: rd_u8(buf, 22)? != 0,
            }));
        }
        xproto::DESTROY_NOTIFY_EVENT => {
            return Ok(Event::DestroyNotify(xproto::DestroyNotifyEvent {
                response_type: raw_type,
                sequence: rd_u16(buf, 2)?,
                event: rd_u32(buf, 4)?,
                window: rd_u32(buf, 8)?,
            }));
        }
        xproto::UNMAP_NOTIFY_EVENT => {
            return Ok(Event::UnmapNotify(xproto::UnmapNotifyEvent {
                response_type: raw_type,
                sequence: rd_u16(buf, 2)?,
                event: rd_u32(buf, 4)?,
                window: rd_u32(buf, 8)?,
                from_configure: rd_u8(buf, 12)? != 0,
            }));
        }
        xproto::MAP_NOTIFY_EVENT => {
            return Ok(Event::MapNotify(xproto::MapNotifyEvent {
                response_type: raw_type,
                sequence: rd_u16(buf, 2)?,
                event: rd_u32(buf, 4)?,
                window: rd_u32(buf, 8)?,
                override_redirect: rd_u8(buf, 12)? != 0,
            }));
        }
        xproto::REPARENT_NOTIFY_EVENT => {
            return Ok(Event::ReparentNotify(xproto::ReparentNotifyEvent {
                response_type: raw_type,
                sequence: rd_u16(buf, 2)?,
                event: rd_u32(buf, 4)?,
                window: rd_u32(buf, 8)?,
                parent: rd_u32(buf, 12)?,
                x: rd_i16(buf, 16)?,
                y: rd_i16(buf, 18)?,
                override_redirect: rd_u8(buf, 20)? != 0,
            }));
        }
        xproto::CONFIGURE_NOTIFY_EVENT => {
            let (ev, _) = xproto::ConfigureNotifyEvent::try_parse(buf)?;
            return Ok(Event::ConfigureNotify(ev));
        }
        xproto::PROPERTY_NOTIFY_EVENT => {
            return Ok(Event::PropertyNotify(xproto::PropertyNotifyEvent {
                response_type: raw_type,
                sequence: rd_u16(buf, 2)?,
                window: rd_u32(buf, 4)?,
                atom: rd_u32(buf, 8)?,
                time: rd_u32(buf, 12)?,
                state: Property(rd_u8(buf, 16)?),
            }));
        }
        xproto::SELECTION_CLEAR_EVENT => {
            return Ok(Event::SelectionClear(xproto::SelectionClearEvent {
                response_type: raw_type,
                sequence: rd_u16(buf, 2)?,
                time: rd_u32(buf, 4)?,
                owner: rd_u32(buf, 8)?,
                selection: rd_u32(buf, 12)?,
            }));
        }
        xproto::SELECTION_REQUEST_EVENT => {
            return Ok(Event::SelectionRequest(xproto::SelectionRequestEvent {
                response_type: raw_type,
                sequence: rd_u16(buf, 2)?,
                time: rd_u32(buf, 4)?,
                owner: rd_u32(buf, 8)?,
                requestor: rd_u32(buf, 12)?,
                selection: rd_u32(buf, 16)?,
                target: rd_u32(buf, 20)?,
                property: rd_u32(buf, 24)?,
            }));
        }
        xproto::SELECTION_NOTIFY_EVENT => {
            return Ok(Event::SelectionNotify(xproto::SelectionNotifyEvent {
                response_type: raw_type,
                sequence: rd_u16(buf, 2)?,
                time: rd_u32(buf, 4)?,
                requestor: rd_u32(buf, 8)?,
                selection: rd_u32(buf, 12)?,
                target: rd_u32(buf, 16)?,
                property: rd_u32(buf, 20)?,
            }));
        }
        xproto::CLIENT_MESSAGE_EVENT => {
            let mut data = [0u8; 20];
            data.copy_from_slice(&buf[12..32]);
            return Ok(Event::ClientMessage(xproto::ClientMessageEvent {
                response_type: raw_type,
                format: rd_u8(buf, 1)?,
                sequence: rd_u16(buf, 2)?,
                window: rd_u32(buf, 4)?,
                type_: rd_u32(buf, 8)?,
                data: ClientMessageData(data),
            }));
        }
        xproto::MAPPING_NOTIFY_EVENT => {
            return Ok(Event::MappingNotify(xproto::MappingNotifyEvent {
                response_type: raw_type,
                sequence: rd_u16(buf, 2)?,
                request: rd_u8(buf, 4)?,
                first_keycode: rd_u8(buf, 5)?,
                count: rd_u8(buf, 6)?,
            }));
        }
        _ => {}
    }

    // Extension base-offset events
    if let Some(rr) = exts.randr {
        if code == rr.first_event {
            return Ok(Event::RandrScreenChangeNotify(randr::ScreenChangeNotifyEvent {
                response_type: raw_type,
                rotation: rd_u8(buf, 1)?,
                sequence: rd_u16(buf, 2)?,
                timestamp: rd_u32(buf, 4)?,
                config_timestamp: rd_u32(buf, 8)?,
                root: rd_u32(buf, 12)?,
                request_window: rd_u32(buf, 16)?,
                size_id: rd_u16(buf, 20)?,
                subpixel_order: rd_u16(buf, 22)?,
                width: rd_u16(buf, 24)?,
                height: rd_u16(buf, 26)?,
                mwidth: rd_u16(buf, 28)?,
                mheight: rd_u16(buf, 30)?,
            }));
        }
        if code == rr.first_event.wrapping_add(1) {
            return Ok(Event::RandrNotify(randr::NotifyEvent {
                response_type: raw_type,
                sub_code: rd_u8(buf, 1)?,
                sequence: rd_u16(buf, 2)?,
            }));
        }
    }

    if let Some(shm_ext) = exts.shm
        && code == shm_ext.first_event
    {
        return Ok(Event::ShmCompletion(shm::CompletionEvent {
            response_type: raw_type,
            sequence: rd_u16(buf, 2)?,
            drawable: rd_u32(buf, 4)?,
            minor_event: rd_u16(buf, 8)?,
            major_event: rd_u8(buf, 10)?,
            shmseg: rd_u32(buf, 12)?,
            offset: rd_u32(buf, 16)?,
        }));
    }

    if let Some(xf) = exts.xfixes
        && code == xf.first_event
    {
        return Ok(Event::XfixesSelectionNotify(xfixes::SelectionNotifyEvent {
            response_type: raw_type,
            subtype: rd_u8(buf, 1)?,
            sequence: rd_u16(buf, 2)?,
            window: rd_u32(buf, 4)?,
            owner: rd_u32(buf, 8)?,
            selection: rd_u32(buf, 12)?,
            timestamp: rd_u32(buf, 16)?,
            selection_timestamp: rd_u32(buf, 20)?,
        }));
    }

    if let Some(xkb_ext) = exts.xkb
        && code == xkb_ext.first_event
    {
        let xkb_type = rd_u8(buf, 1)?;
        let sequence = rd_u16(buf, 2)?;
        let time = rd_u32(buf, 4)?;
        let device_id = rd_u8(buf, 8)?;
        return match xkb_type {
            0 => Ok(Event::XkbNewKeyboardNotify(xkb::NewKeyboardNotifyEvent {
                sequence,
                time,
                device_id,
            })),
            1 => Ok(Event::XkbMapNotify(xkb::MapNotifyEvent { sequence, time, device_id })),
            2 => Ok(Event::XkbStateNotify(xkb::StateNotifyEvent {
                sequence,
                time,
                device_id,
                mods: ModMask::from(rd_u8(buf, 9)?),
                base_mods: ModMask::from(rd_u8(buf, 10)?),
                latched_mods: ModMask::from(rd_u8(buf, 11)?),
                locked_mods: ModMask::from(rd_u8(buf, 12)?),
                group: rd_u8(buf, 13)?,
                base_group: rd_i16(buf, 14)?,
                latched_group: rd_i16(buf, 16)?,
                locked_group: rd_u8(buf, 18)?,
            })),
            _ => Ok(Event::Unknown(code)),
        };
    }

    Ok(Event::Unknown(code))
}

fn parse_key_button_motion(buf: &[u8]) -> Result<xproto::KeyPressEvent, ParseError> {
    Ok(xproto::KeyPressEvent {
        response_type: rd_u8(buf, 0)?,
        detail: rd_u8(buf, 1)?,
        sequence: rd_u16(buf, 2)?,
        time: rd_u32(buf, 4)?,
        root: rd_u32(buf, 8)?,
        event: rd_u32(buf, 12)?,
        child: rd_u32(buf, 16)?,
        root_x: rd_i16(buf, 20)?,
        root_y: rd_i16(buf, 22)?,
        event_x: rd_i16(buf, 24)?,
        event_y: rd_i16(buf, 26)?,
        state: KeyButMask(rd_u16(buf, 28)?),
        same_screen: rd_u8(buf, 30)? != 0,
    })
}

fn parse_enter_leave(buf: &[u8]) -> Result<xproto::EnterNotifyEvent, ParseError> {
    Ok(xproto::EnterNotifyEvent {
        response_type: rd_u8(buf, 0)?,
        detail: NotifyDetail(rd_u8(buf, 1)?),
        sequence: rd_u16(buf, 2)?,
        time: rd_u32(buf, 4)?,
        root: rd_u32(buf, 8)?,
        event: rd_u32(buf, 12)?,
        child: rd_u32(buf, 16)?,
        root_x: rd_i16(buf, 20)?,
        root_y: rd_i16(buf, 22)?,
        event_x: rd_i16(buf, 24)?,
        event_y: rd_i16(buf, 26)?,
        state: KeyButMask(rd_u16(buf, 28)?),
        mode: NotifyMode(rd_u8(buf, 30)?),
        same_screen_focus: rd_u8(buf, 31)?,
    })
}

fn parse_focus(buf: &[u8]) -> Result<xproto::FocusInEvent, ParseError> {
    Ok(xproto::FocusInEvent {
        response_type: rd_u8(buf, 0)?,
        detail: NotifyDetail(rd_u8(buf, 1)?),
        sequence: rd_u16(buf, 2)?,
        event: rd_u32(buf, 4)?,
        mode: NotifyMode(rd_u8(buf, 8)?),
    })
}

fn rd_fp3232_vec(
    buf: &[u8],
    mut pos: usize,
    count: usize,
) -> Result<(Vec<xinput::Fp3232>, usize), ParseError> {
    let bytes = count.checked_mul(8).ok_or(ParseError::InsufficientData)?;
    if buf.len().saturating_sub(pos) < bytes {
        return Err(ParseError::InsufficientData);
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(xinput::Fp3232 { integral: rd_i32(buf, pos)?, frac: rd_u32(buf, pos + 4)? });
        pos += 8;
    }
    Ok((out, pos))
}

fn parse_generic_event(
    buf: &[u8],
    exts: &ExtensionSet,
    has_xcb_full_sequence: bool,
) -> Result<Event, ParseError> {
    let extension = rd_u8(buf, 1)?;
    let Some(xi2) = exts.xinput else {
        return Ok(Event::Unknown(35));
    };
    if extension != xi2.major_opcode {
        return Ok(Event::Unknown(35));
    }

    let sequence = rd_u16(buf, 2)?;
    let evtype = rd_u16(buf, 8)?;
    // CRITICAL `libxcb` invariant: `xcb_ge_generic_event_t` splices a 4-byte `full_sequence` at
    // byte offset 32..36, shifting all payload fields past byte 32 by +4 bytes compared to raw wire.
    let tail = if has_xcb_full_sequence { 36usize } else { 32usize };

    match evtype {
        1 => {
            let num_classes = usize::from(rd_u16(buf, 16)?);
            let sourceid = rd_u16(buf, 18)?;
            let reason = xinput::ChangeReason(rd_u8(buf, 20)?);
            let (classes, _) = xinput::parse_device_classes(buf, tail, num_classes)?;
            Ok(Event::XinputDeviceChanged(xinput::DeviceChangedEvent {
                sequence,
                deviceid: rd_u16(buf, 10)?,
                time: rd_u32(buf, 12)?,
                sourceid,
                reason,
                classes,
            }))
        }
        11 => Ok(Event::XinputHierarchy(xinput::HierarchyEvent {
            sequence,
            deviceid: rd_u16(buf, 10)?,
            time: rd_u32(buf, 12)?,
        })),
        4..=6 | 18..=20 => {
            if buf.len() < tail + 48 {
                return Err(ParseError::InsufficientData);
            }
            let buttons_len = usize::from(rd_u16(buf, tail + 16)?);
            let valuators_len = usize::from(rd_u16(buf, tail + 18)?);
            let sourceid = rd_u16(buf, tail + 20)?;
            let flags = xinput::PointerEventFlags(rd_u32(buf, tail + 24)?);
            let (button_mask, pos) = rd_u32_vec(buf, tail + 48, buttons_len)?;
            let (valuator_mask, pos) = rd_u32_vec(buf, pos, valuators_len)?;
            let n_vals: usize = valuator_mask.iter().map(|w| w.count_ones() as usize).sum();
            let (axisvalues, _) = rd_fp3232_vec(buf, pos, n_vals)?;
            let dev = xinput::DeviceEvent {
                sequence,
                event_type: evtype,
                deviceid: rd_u16(buf, 10)?,
                time: rd_u32(buf, 12)?,
                detail: rd_u32(buf, 16)?,
                root: rd_u32(buf, 20)?,
                event: rd_u32(buf, 24)?,
                child: rd_u32(buf, 28)?,
                root_x: rd_i32(buf, tail)?,
                root_y: rd_i32(buf, tail + 4)?,
                event_x: rd_i32(buf, tail + 8)?,
                event_y: rd_i32(buf, tail + 12)?,
                sourceid,
                flags,
                button_mask,
                valuator_mask,
                axisvalues,
            };
            Ok(match evtype {
                4 => Event::XinputButtonPress(dev),
                5 => Event::XinputButtonRelease(dev),
                6 => Event::XinputMotion(dev),
                18 => Event::XinputTouchBegin(dev),
                19 => Event::XinputTouchUpdate(dev),
                _ => Event::XinputTouchEnd(dev),
            })
        }
        7..=10 => {
            if buf.len() < tail + 40 {
                return Err(ParseError::InsufficientData);
            }
            let enter = xinput::EnterEvent {
                sequence,
                event_type: evtype,
                deviceid: rd_u16(buf, 10)?,
                time: rd_u32(buf, 12)?,
                sourceid: rd_u16(buf, 16)?,
                mode: xinput::NotifyMode(rd_u8(buf, 18)?),
                detail: xinput::NotifyDetail(rd_u8(buf, 19)?),
                root: rd_u32(buf, 20)?,
                event: rd_u32(buf, 24)?,
                child: rd_u32(buf, 28)?,
                root_x: rd_i32(buf, tail)?,
                root_y: rd_i32(buf, tail + 4)?,
                event_x: rd_i32(buf, tail + 8)?,
                event_y: rd_i32(buf, tail + 12)?,
                same_screen: rd_u8(buf, tail + 16)? != 0,
                focus: rd_u8(buf, tail + 17)? != 0,
            };
            Ok(match evtype {
                7 => Event::XinputEnter(enter),
                8 => Event::XinputLeave(enter),
                9 => Event::XinputFocusIn(enter),
                _ => Event::XinputFocusOut(enter),
            })
        }
        13..=17 => {
            if buf.len() < tail {
                return Err(ParseError::InsufficientData);
            }
            let valuators_len = usize::from(rd_u16(buf, 22)?);
            let (valuator_mask, pos) = rd_u32_vec(buf, tail, valuators_len)?;
            let n_vals: usize = valuator_mask.iter().map(|w| w.count_ones() as usize).sum();
            let (axisvalues, pos) = rd_fp3232_vec(buf, pos, n_vals)?;
            let (axisvalues_raw, _) = rd_fp3232_vec(buf, pos, n_vals)?;
            let raw = xinput::RawEvent {
                sequence,
                event_type: evtype,
                deviceid: rd_u16(buf, 10)?,
                time: rd_u32(buf, 12)?,
                detail: rd_u32(buf, 16)?,
                sourceid: rd_u16(buf, 20)?,
                flags: xinput::KeyEventFlags(rd_u32(buf, 24)?),
                valuator_mask,
                axisvalues,
                axisvalues_raw,
            };
            Ok(match evtype {
                13 => Event::XinputRawKeyPress(raw),
                14 => Event::XinputRawKeyRelease(raw),
                15 => Event::XinputRawButtonPress(raw),
                16 => Event::XinputRawButtonRelease(raw),
                _ => Event::XinputRawMotion(raw),
            })
        }
        _ => Ok(Event::Unknown(35)),
    }
}