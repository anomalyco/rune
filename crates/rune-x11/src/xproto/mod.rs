//! All 46 Core X11 `xproto` requests on [`XcbConn`] + RAII [`WindowWrapper`].

pub mod events;
mod graphics;
pub mod replies;
pub mod types;

pub use events::*;
pub use replies::*;
pub use types::*;

use super::conn::{ReplyCookie, VoidCookie, XcbConn};
use super::errors::{ConnectionError, ReplyOrIdError};
use super::wire::{u16s_to_bytes, u32s_to_bytes, wr_i16, wr_u16, wr_u32};

/// RAII wrapper destroying a temporary X11 window on drop.
pub struct WindowWrapper<'a> {
    conn: &'a XcbConn,
    window: Window,
}

impl<'a> WindowWrapper<'a> {
    /// Allocates an XID and creates a window, returning an RAII wrapper that destroys it on drop.
    pub fn create_window(
        conn: &'a XcbConn,
        depth: u8,
        parent: Window,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        border_width: u16,
        class: WindowClass,
        visual: Visualid,
        aux: &CreateWindowAux,
    ) -> Result<Self, ReplyOrIdError> {
        let window = conn.generate_id()?;
        let cookie = conn.create_window(
            depth,
            window,
            parent,
            x,
            y,
            width,
            height,
            border_width,
            class,
            visual,
            aux,
        )?;
        cookie.ignore_error();
        Ok(Self { conn, window })
    }

    #[inline]
    pub const fn window(&self) -> Window {
        self.window
    }
}

impl Drop for WindowWrapper<'_> {
    fn drop(&mut self) {
        if let Ok(c) = self.conn.destroy_window(self.window) {
            c.ignore_error();
        }
    }
}

impl XcbConn {
    /// Opcode 1: `CreateWindow`.
    pub fn create_window(
        &self,
        depth: u8,
        wid: Window,
        parent: Window,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        border_width: u16,
        class: WindowClass,
        visual: Visualid,
        aux: &CreateWindowAux,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let (value_mask, vals) = aux.pack();
        let mut hdr = [0u8; 32];
        hdr[0] = 1;
        hdr[1] = depth;
        wr_u32(&mut hdr, 4, wid);
        wr_u32(&mut hdr, 8, parent);
        wr_i16(&mut hdr, 12, x);
        wr_i16(&mut hdr, 14, y);
        wr_u16(&mut hdr, 16, width);
        wr_u16(&mut hdr, 18, height);
        wr_u16(&mut hdr, 20, border_width);
        wr_u16(&mut hdr, 22, class.0);
        wr_u32(&mut hdr, 24, visual);
        wr_u32(&mut hdr, 28, value_mask);
        let payload = u32s_to_bytes(&vals);
        self.send_void_checked(&hdr, &[&payload])
    }

    /// Opcode 2: `ChangeWindowAttributes`.
    pub fn change_window_attributes(
        &self,
        window: Window,
        aux: &ChangeWindowAttributesAux,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let (value_mask, vals) = aux.pack();
        let mut hdr = [0u8; 12];
        hdr[0] = 2;
        wr_u32(&mut hdr, 4, window);
        wr_u32(&mut hdr, 8, value_mask);
        let payload = u32s_to_bytes(&vals);
        self.send_void_checked(&hdr, &[&payload])
    }

    /// Opcode 3: `GetWindowAttributes`.
    pub fn get_window_attributes(
        &self,
        window: Window,
    ) -> Result<ReplyCookie<'_, GetWindowAttributesReply>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 3;
        wr_u32(&mut hdr, 4, window);
        self.send_reply(&hdr, &[], parse_get_window_attributes)
    }

    /// Opcode 4: `DestroyWindow`.
    pub fn destroy_window(&self, window: Window) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 4;
        wr_u32(&mut hdr, 4, window);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 7: `ReparentWindow`.
    pub fn reparent_window(
        &self,
        window: Window,
        parent: Window,
        x: i16,
        y: i16,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 16];
        hdr[0] = 7;
        wr_u32(&mut hdr, 4, window);
        wr_u32(&mut hdr, 8, parent);
        wr_i16(&mut hdr, 12, x);
        wr_i16(&mut hdr, 14, y);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 8: `MapWindow`.
    pub fn map_window(&self, window: Window) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 8;
        wr_u32(&mut hdr, 4, window);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 10: `UnmapWindow`.
    pub fn unmap_window(&self, window: Window) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 10;
        wr_u32(&mut hdr, 4, window);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 12: `ConfigureWindow`.
    pub fn configure_window(
        &self,
        window: Window,
        aux: &ConfigureWindowAux,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let (value_mask, vals) = aux.pack();
        let mut hdr = [0u8; 12];
        hdr[0] = 12;
        wr_u32(&mut hdr, 4, window);
        wr_u16(&mut hdr, 8, value_mask);
        let payload = u32s_to_bytes(&vals);
        self.send_void_checked(&hdr, &[&payload])
    }

    /// Opcode 14: `GetGeometry`.
    pub fn get_geometry(
        &self,
        drawable: Drawable,
    ) -> Result<ReplyCookie<'_, GetGeometryReply>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 14;
        wr_u32(&mut hdr, 4, drawable);
        self.send_reply(&hdr, &[], parse_get_geometry)
    }

    /// Opcode 15: `QueryTree`.
    pub fn query_tree(
        &self,
        window: Window,
    ) -> Result<ReplyCookie<'_, QueryTreeReply>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 15;
        wr_u32(&mut hdr, 4, window);
        self.send_reply(&hdr, &[], parse_query_tree)
    }

    /// Opcode 16: `InternAtom`.
    pub fn intern_atom(
        &self,
        only_if_exists: bool,
        name: &[u8],
    ) -> Result<ReplyCookie<'_, InternAtomReply>, ConnectionError> {
        let name_len =
            u16::try_from(name.len()).map_err(|_| ConnectionError::MaximumRequestLengthExceeded)?;
        let mut hdr = [0u8; 8];
        hdr[0] = 16;
        hdr[1] = u8::from(only_if_exists);
        wr_u16(&mut hdr, 4, name_len);
        self.send_reply(&hdr, &[name], parse_intern_atom)
    }

    /// Opcode 17: `GetAtomName`.
    pub fn get_atom_name(
        &self,
        atom: Atom,
    ) -> Result<ReplyCookie<'_, GetAtomNameReply>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 17;
        wr_u32(&mut hdr, 4, atom);
        self.send_reply(&hdr, &[], parse_get_atom_name)
    }

    /// Opcode 18: `ChangeProperty` (raw).
    pub fn change_property(
        &self,
        mode: PropMode,
        window: Window,
        property: impl Into<Atom>,
        type_: impl Into<Atom>,
        format: u8,
        data_len: u32,
        data: &[u8],
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        self.change_property_inner(mode, window, property.into(), type_.into(), format, data_len, data)
    }

    fn change_property_inner(
        &self,
        mode: PropMode,
        window: Window,
        property: Atom,
        type_: Atom,
        format: u8,
        data_len: u32,
        data: &[u8],
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 24];
        hdr[0] = 18;
        hdr[1] = mode.0;
        wr_u32(&mut hdr, 4, window);
        wr_u32(&mut hdr, 8, property);
        wr_u32(&mut hdr, 12, type_);
        hdr[16] = format;
        wr_u32(&mut hdr, 20, data_len);
        self.send_void_checked(&hdr, &[data])
    }

    /// Convenience helper for 8-bit `ChangeProperty`.
    pub fn change_property8(
        &self,
        mode: PropMode,
        window: Window,
        property: impl Into<Atom>,
        type_: impl Into<Atom>,
        data: &[u8],
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let len =
            u32::try_from(data.len()).map_err(|_| ConnectionError::MaximumRequestLengthExceeded)?;
        self.change_property_inner(mode, window, property.into(), type_.into(), 8, len, data)
    }

    /// Convenience helper for 16-bit `ChangeProperty`.
    pub fn change_property16(
        &self,
        mode: PropMode,
        window: Window,
        property: impl Into<Atom>,
        type_: impl Into<Atom>,
        data: &[u16],
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let len =
            u32::try_from(data.len()).map_err(|_| ConnectionError::MaximumRequestLengthExceeded)?;
        let bytes = u16s_to_bytes(data);
        self.change_property_inner(mode, window, property.into(), type_.into(), 16, len, &bytes)
    }

    /// Convenience helper for 32-bit `ChangeProperty`.
    pub fn change_property32(
        &self,
        mode: PropMode,
        window: Window,
        property: impl Into<Atom>,
        type_: impl Into<Atom>,
        data: &[u32],
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let len =
            u32::try_from(data.len()).map_err(|_| ConnectionError::MaximumRequestLengthExceeded)?;
        let bytes = u32s_to_bytes(data);
        self.change_property_inner(mode, window, property.into(), type_.into(), 32, len, &bytes)
    }

    /// Opcode 19: `DeleteProperty`.
    pub fn delete_property(
        &self,
        window: Window,
        property: impl Into<Atom>,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 12];
        hdr[0] = 19;
        wr_u32(&mut hdr, 4, window);
        wr_u32(&mut hdr, 8, property.into());
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 20: `GetProperty`.
    pub fn get_property(
        &self,
        delete: bool,
        window: Window,
        property: impl Into<Atom>,
        type_: impl Into<Atom>,
        long_offset: u32,
        long_length: u32,
    ) -> Result<ReplyCookie<'_, GetPropertyReply>, ConnectionError> {
        self.get_property_inner(delete, window, property.into(), type_.into(), long_offset, long_length)
    }

    fn get_property_inner(
        &self,
        delete: bool,
        window: Window,
        property: Atom,
        type_: Atom,
        long_offset: u32,
        long_length: u32,
    ) -> Result<ReplyCookie<'_, GetPropertyReply>, ConnectionError> {
        let mut hdr = [0u8; 24];
        hdr[0] = 20;
        hdr[1] = u8::from(delete);
        wr_u32(&mut hdr, 4, window);
        wr_u32(&mut hdr, 8, property);
        wr_u32(&mut hdr, 12, type_);
        wr_u32(&mut hdr, 16, long_offset);
        wr_u32(&mut hdr, 20, long_length);
        self.send_reply(&hdr, &[], parse_get_property)
    }

    /// Opcode 22: `SetSelectionOwner`.
    pub fn set_selection_owner(
        &self,
        owner: Window,
        selection: Atom,
        time: Timestamp,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 16];
        hdr[0] = 22;
        wr_u32(&mut hdr, 4, owner);
        wr_u32(&mut hdr, 8, selection);
        wr_u32(&mut hdr, 12, time);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 23: `GetSelectionOwner`.
    pub fn get_selection_owner(
        &self,
        selection: Atom,
    ) -> Result<ReplyCookie<'_, GetSelectionOwnerReply>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 23;
        wr_u32(&mut hdr, 4, selection);
        self.send_reply(&hdr, &[], parse_get_selection_owner)
    }

    /// Opcode 24: `ConvertSelection`.
    pub fn convert_selection(
        &self,
        requestor: Window,
        selection: Atom,
        target: Atom,
        property: Atom,
        time: Timestamp,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 24];
        hdr[0] = 24;
        wr_u32(&mut hdr, 4, requestor);
        wr_u32(&mut hdr, 8, selection);
        wr_u32(&mut hdr, 12, target);
        wr_u32(&mut hdr, 16, property);
        wr_u32(&mut hdr, 20, time);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 25: `SendEvent`.
    pub fn send_event(
        &self,
        propagate: bool,
        destination: Window,
        event_mask: EventMask,
        event: impl IntoRawEvent,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        self.send_event_raw(propagate, destination, event_mask, event.into_raw_event())
    }

    fn send_event_raw(
        &self,
        propagate: bool,
        destination: Window,
        event_mask: EventMask,
        event: [u8; 32],
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 44];
        hdr[0] = 25;
        hdr[1] = u8::from(propagate);
        wr_u32(&mut hdr, 4, destination);
        wr_u32(&mut hdr, 8, event_mask.0);
        hdr[12..44].copy_from_slice(&event);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 26: `GrabPointer`.
    pub fn grab_pointer(
        &self,
        owner_events: bool,
        grab_window: Window,
        event_mask: EventMask,
        pointer_mode: GrabMode,
        keyboard_mode: GrabMode,
        confine_to: Window,
        cursor: Cursor,
        time: Timestamp,
    ) -> Result<ReplyCookie<'_, GrabPointerReply>, ConnectionError> {
        let mut hdr = [0u8; 24];
        hdr[0] = 26;
        hdr[1] = u8::from(owner_events);
        wr_u32(&mut hdr, 4, grab_window);
        wr_u16(&mut hdr, 8, event_mask.0 as u16);
        hdr[10] = pointer_mode.0;
        hdr[11] = keyboard_mode.0;
        wr_u32(&mut hdr, 12, confine_to);
        wr_u32(&mut hdr, 16, cursor);
        wr_u32(&mut hdr, 20, time);
        self.send_reply(&hdr, &[], parse_grab_pointer)
    }

    /// Opcode 27: `UngrabPointer`.
    pub fn ungrab_pointer(&self, time: Timestamp) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 27;
        wr_u32(&mut hdr, 4, time);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 31: `GrabKeyboard`.
    pub fn grab_keyboard(
        &self,
        owner_events: bool,
        grab_window: Window,
        time: Timestamp,
        pointer_mode: GrabMode,
        keyboard_mode: GrabMode,
    ) -> Result<ReplyCookie<'_, GrabKeyboardReply>, ConnectionError> {
        let mut hdr = [0u8; 16];
        hdr[0] = 31;
        hdr[1] = u8::from(owner_events);
        wr_u32(&mut hdr, 4, grab_window);
        wr_u32(&mut hdr, 8, time);
        hdr[12] = pointer_mode.0;
        hdr[13] = keyboard_mode.0;
        self.send_reply(&hdr, &[], parse_grab_keyboard)
    }

    /// Opcode 32: `UngrabKeyboard`.
    pub fn ungrab_keyboard(&self, time: Timestamp) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 32;
        wr_u32(&mut hdr, 4, time);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 33: `GrabKey`.
    pub fn grab_key(
        &self,
        owner_events: bool,
        grab_window: Window,
        modifiers: ModMask,
        key: Keycode,
        pointer_mode: GrabMode,
        keyboard_mode: GrabMode,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 16];
        hdr[0] = 33;
        hdr[1] = u8::from(owner_events);
        wr_u32(&mut hdr, 4, grab_window);
        wr_u16(&mut hdr, 8, modifiers.0);
        hdr[10] = key;
        hdr[11] = pointer_mode.0;
        hdr[12] = keyboard_mode.0;
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 34: `UngrabKey`.
    pub fn ungrab_key(
        &self,
        key: Keycode,
        grab_window: Window,
        modifiers: ModMask,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 12];
        hdr[0] = 34;
        hdr[1] = key;
        wr_u32(&mut hdr, 4, grab_window);
        wr_u16(&mut hdr, 8, modifiers.0);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 35: `AllowEvents`.
    pub fn allow_events(
        &self,
        mode: Allow,
        time: Timestamp,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let hdr = encode_allow_events(mode, time);
        self.send_void_checked(&hdr, &[])
    }
}

/// Encodes the 8-byte fixed header for core X11 opcode 35 (`AllowEvents`).
#[inline]
pub(crate) fn encode_allow_events(mode: Allow, time: Timestamp) -> [u8; 8] {
    let mut hdr = [0u8; 8];
    hdr[0] = 35;
    hdr[1] = mode.0;
    wr_u32(&mut hdr, 4, time);
    hdr
}
