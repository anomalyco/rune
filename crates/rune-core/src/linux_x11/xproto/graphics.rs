//! Core X11 `xproto` input, focus, graphics, colormap, cursor, extension, and keymap requests.

use super::super::conn::{ReplyCookie, VoidCookie, XcbConn};
use super::super::errors::ConnectionError;
use super::super::wire::{u32s_to_bytes, wr_i16, wr_u16, wr_u32};
use super::replies::*;
use super::types::*;

impl XcbConn {
    /// Opcode 38: `QueryPointer`.
    pub fn query_pointer(
        &self,
        window: Window,
    ) -> Result<ReplyCookie<'_, QueryPointerReply>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 38;
        wr_u32(&mut hdr, 4, window);
        self.send_reply(&hdr, &[], parse_query_pointer)
    }

    /// Opcode 40: `TranslateCoordinates`.
    pub fn translate_coordinates(
        &self,
        src_window: Window,
        dst_window: Window,
        src_x: i16,
        src_y: i16,
    ) -> Result<ReplyCookie<'_, TranslateCoordinatesReply>, ConnectionError> {
        let mut hdr = [0u8; 16];
        hdr[0] = 40;
        wr_u32(&mut hdr, 4, src_window);
        wr_u32(&mut hdr, 8, dst_window);
        wr_i16(&mut hdr, 12, src_x);
        wr_i16(&mut hdr, 14, src_y);
        self.send_reply(&hdr, &[], parse_translate_coordinates)
    }

    /// Opcode 41: `WarpPointer`.
    pub fn warp_pointer(
        &self,
        src_window: Window,
        dst_window: Window,
        src_x: i16,
        src_y: i16,
        src_width: u16,
        src_height: u16,
        dst_x: i16,
        dst_y: i16,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 24];
        hdr[0] = 41;
        wr_u32(&mut hdr, 4, src_window);
        wr_u32(&mut hdr, 8, dst_window);
        wr_i16(&mut hdr, 12, src_x);
        wr_i16(&mut hdr, 14, src_y);
        wr_u16(&mut hdr, 16, src_width);
        wr_u16(&mut hdr, 18, src_height);
        wr_i16(&mut hdr, 20, dst_x);
        wr_i16(&mut hdr, 22, dst_y);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 42: `SetInputFocus`.
    pub fn set_input_focus(
        &self,
        revert_to: InputFocus,
        focus: Window,
        time: Timestamp,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 12];
        hdr[0] = 42;
        hdr[1] = revert_to.0;
        wr_u32(&mut hdr, 4, focus);
        wr_u32(&mut hdr, 8, time);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 43: `GetInputFocus`.
    pub fn get_input_focus(
        &self,
    ) -> Result<ReplyCookie<'_, GetInputFocusReply>, ConnectionError> {
        let hdr = [43u8, 0, 0, 0];
        self.send_reply(&hdr, &[], parse_get_input_focus)
    }

    /// Opcode 45: `OpenFont`.
    pub fn open_font(&self, fid: Font, name: &[u8]) -> Result<VoidCookie<'_>, ConnectionError> {
        let name_len =
            u16::try_from(name.len()).map_err(|_| ConnectionError::MaximumRequestLengthExceeded)?;
        let mut hdr = [0u8; 12];
        hdr[0] = 45;
        wr_u32(&mut hdr, 4, fid);
        wr_u16(&mut hdr, 8, name_len);
        self.send_void_checked(&hdr, &[name])
    }

    /// Opcode 46: `CloseFont`.
    pub fn close_font(&self, font: Font) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 46;
        wr_u32(&mut hdr, 4, font);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 53: `CreatePixmap`.
    pub fn create_pixmap(
        &self,
        depth: u8,
        pid: Pixmap,
        drawable: Drawable,
        width: u16,
        height: u16,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 16];
        hdr[0] = 53;
        hdr[1] = depth;
        wr_u32(&mut hdr, 4, pid);
        wr_u32(&mut hdr, 8, drawable);
        wr_u16(&mut hdr, 12, width);
        wr_u16(&mut hdr, 14, height);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 54: `FreePixmap`.
    pub fn free_pixmap(&self, pixmap: Pixmap) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 54;
        wr_u32(&mut hdr, 4, pixmap);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 55: `CreateGC`.
    pub fn create_gc(
        &self,
        cid: Gcontext,
        drawable: Drawable,
        aux: &CreateGCAux,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let (value_mask, vals) = aux.pack();
        let mut hdr = [0u8; 16];
        hdr[0] = 55;
        wr_u32(&mut hdr, 4, cid);
        wr_u32(&mut hdr, 8, drawable);
        wr_u32(&mut hdr, 12, value_mask);
        let payload = u32s_to_bytes(&vals);
        self.send_void_checked(&hdr, &[&payload])
    }

    /// Opcode 60: `FreeGC`.
    pub fn free_gc(&self, gc: Gcontext) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 60;
        wr_u32(&mut hdr, 4, gc);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 61: `ClearArea`.
    pub fn clear_area(
        &self,
        exposures: bool,
        window: Window,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 16];
        hdr[0] = 61;
        hdr[1] = u8::from(exposures);
        wr_u32(&mut hdr, 4, window);
        wr_i16(&mut hdr, 8, x);
        wr_i16(&mut hdr, 10, y);
        wr_u16(&mut hdr, 12, width);
        wr_u16(&mut hdr, 14, height);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 72: `PutImage` (automatically handles `BIG-REQUESTS` via `libxcb`).
    pub fn put_image(
        &self,
        format: ImageFormat,
        drawable: Drawable,
        gc: Gcontext,
        width: u16,
        height: u16,
        dst_x: i16,
        dst_y: i16,
        left_pad: u8,
        depth: u8,
        data: &[u8],
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 24];
        hdr[0] = 72;
        hdr[1] = format.0;
        wr_u32(&mut hdr, 4, drawable);
        wr_u32(&mut hdr, 8, gc);
        wr_u16(&mut hdr, 12, width);
        wr_u16(&mut hdr, 14, height);
        wr_i16(&mut hdr, 16, dst_x);
        wr_i16(&mut hdr, 18, dst_y);
        hdr[20] = left_pad;
        hdr[21] = depth;
        self.send_void_checked(&hdr, &[data])
    }

    /// Opcode 78: `CreateColormap`.
    pub fn create_colormap(
        &self,
        alloc: ColormapAlloc,
        mid: Colormap,
        window: Window,
        visual: Visualid,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 16];
        hdr[0] = 78;
        hdr[1] = alloc.0;
        wr_u32(&mut hdr, 4, mid);
        wr_u32(&mut hdr, 8, window);
        wr_u32(&mut hdr, 12, visual);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 79: `FreeColormap`.
    pub fn free_colormap(&self, cmap: Colormap) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 79;
        wr_u32(&mut hdr, 4, cmap);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 93: `CreateCursor`.
    pub fn create_cursor(
        &self,
        cid: Cursor,
        source: Pixmap,
        mask: Pixmap,
        fore_red: u16,
        fore_green: u16,
        fore_blue: u16,
        back_red: u16,
        back_green: u16,
        back_blue: u16,
        x: u16,
        y: u16,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 32];
        hdr[0] = 93;
        wr_u32(&mut hdr, 4, cid);
        wr_u32(&mut hdr, 8, source);
        wr_u32(&mut hdr, 12, mask);
        wr_u16(&mut hdr, 16, fore_red);
        wr_u16(&mut hdr, 18, fore_green);
        wr_u16(&mut hdr, 20, fore_blue);
        wr_u16(&mut hdr, 22, back_red);
        wr_u16(&mut hdr, 24, back_green);
        wr_u16(&mut hdr, 26, back_blue);
        wr_u16(&mut hdr, 28, x);
        wr_u16(&mut hdr, 30, y);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 94: `CreateGlyphCursor`.
    pub fn create_glyph_cursor(
        &self,
        cid: Cursor,
        source_font: Font,
        mask_font: Font,
        source_char: u16,
        mask_char: u16,
        fore_red: u16,
        fore_green: u16,
        fore_blue: u16,
        back_red: u16,
        back_green: u16,
        back_blue: u16,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 32];
        hdr[0] = 94;
        wr_u32(&mut hdr, 4, cid);
        wr_u32(&mut hdr, 8, source_font);
        wr_u32(&mut hdr, 12, mask_font);
        wr_u16(&mut hdr, 16, source_char);
        wr_u16(&mut hdr, 18, mask_char);
        wr_u16(&mut hdr, 20, fore_red);
        wr_u16(&mut hdr, 22, fore_green);
        wr_u16(&mut hdr, 24, fore_blue);
        wr_u16(&mut hdr, 26, back_red);
        wr_u16(&mut hdr, 28, back_green);
        wr_u16(&mut hdr, 30, back_blue);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 95: `FreeCursor`.
    pub fn free_cursor(&self, cursor: Cursor) -> Result<VoidCookie<'_>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 95;
        wr_u32(&mut hdr, 4, cursor);
        self.send_void_checked(&hdr, &[])
    }

    /// Opcode 98: `QueryExtension`.
    pub fn query_extension(
        &self,
        name: &[u8],
    ) -> Result<ReplyCookie<'_, QueryExtensionReply>, ConnectionError> {
        let name_len =
            u16::try_from(name.len()).map_err(|_| ConnectionError::MaximumRequestLengthExceeded)?;
        let mut hdr = [0u8; 8];
        hdr[0] = 98;
        wr_u16(&mut hdr, 4, name_len);
        self.send_reply(&hdr, &[name], parse_query_extension)
    }

    /// Opcode 101: `GetKeyboardMapping`.
    pub fn get_keyboard_mapping(
        &self,
        first_keycode: Keycode,
        count: u8,
    ) -> Result<ReplyCookie<'_, GetKeyboardMappingReply>, ConnectionError> {
        let mut hdr = [0u8; 8];
        hdr[0] = 101;
        hdr[4] = first_keycode;
        hdr[5] = count;
        self.send_reply(&hdr, &[], parse_get_keyboard_mapping)
    }

    /// Opcode 119: `GetModifierMapping`.
    pub fn get_modifier_mapping(
        &self,
    ) -> Result<ReplyCookie<'_, GetModifierMappingReply>, ConnectionError> {
        let hdr = [119u8, 0, 0, 0];
        self.send_reply(&hdr, &[], parse_get_modifier_mapping)
    }
}
