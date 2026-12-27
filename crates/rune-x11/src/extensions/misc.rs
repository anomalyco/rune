//! `XFIXES` (2), `SYNC` (4), `SHAPE` (3), `MIT-SHM` (4), `RENDER` (4), and `DRI3` (2) extensions.

use std::os::fd::OwnedFd;

use super::super::conn::{FdReplyCookie, ReplyCookie, UncheckedVoidCookie, VoidCookie, XcbConn};
use super::super::errors::{ConnectionError, ParseError};
use super::super::wire::{check_capacity, rd_u8, rd_u16, rd_u32, wr_i16, wr_i32, wr_u16, wr_u32};
use super::super::xproto::{
    Atom, ClipOrdering, Colormap, Cursor, Drawable, Gcontext, Pixmap, Rectangle, Timestamp, Window,
};

pub mod xfixes {
    use core::ops::{BitOr, BitOrAssign};

    use super::*;

    pub const X11_EXTENSION_NAME: &str = "XFIXES";

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct SelectionEventMask(pub u32);

    impl SelectionEventMask {
        pub const SET_SELECTION_OWNER: Self = Self(1 << 0);
        pub const SELECTION_WINDOW_DESTROY: Self = Self(1 << 1);
        pub const SELECTION_CLIENT_CLOSE: Self = Self(1 << 2);
    }

    impl BitOr for SelectionEventMask {
        type Output = Self;
        #[inline]
        fn bitor(self, rhs: Self) -> Self {
            Self(self.0 | rhs.0)
        }
    }

    impl BitOrAssign for SelectionEventMask {
        #[inline]
        fn bitor_assign(&mut self, rhs: Self) {
            self.0 |= rhs.0;
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct QueryVersionReply {
        pub major_version: u32,
        pub minor_version: u32,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct SelectionNotifyEvent {
        pub response_type: u8,
        pub subtype: u8,
        pub sequence: u16,
        pub window: Window,
        pub owner: Window,
        pub selection: Atom,
        pub timestamp: Timestamp,
        pub selection_timestamp: Timestamp,
    }

    impl XcbConn {
        /// XFIXES minor 0: `QueryVersion`.
        pub fn xfixes_query_version(
            &self,
            client_major_version: u32,
            client_minor_version: u32,
        ) -> Result<ReplyCookie<'_, QueryVersionReply>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let mut hdr = [0u8; 12];
            hdr[0] = maj;
            hdr[1] = 0;
            wr_u32(&mut hdr, 4, client_major_version);
            wr_u32(&mut hdr, 8, client_minor_version);
            self.send_reply(&hdr, &[], parse_query_version)
        }

        /// XFIXES minor 2: `SelectSelectionInput`.
        pub fn xfixes_select_selection_input(
            &self,
            window: Window,
            selection: Atom,
            event_mask: SelectionEventMask,
        ) -> Result<VoidCookie<'_>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let mut hdr = [0u8; 16];
            hdr[0] = maj;
            hdr[1] = 2;
            wr_u32(&mut hdr, 4, window);
            wr_u32(&mut hdr, 8, selection);
            wr_u32(&mut hdr, 12, event_mask.0);
            self.send_void_checked(&hdr, &[])
        }
    }

    fn parse_query_version(buf: &[u8]) -> Result<QueryVersionReply, ParseError> {
        if buf.len() < 32 {
            return Err(ParseError::InsufficientData);
        }
        Ok(QueryVersionReply { major_version: rd_u32(buf, 8)?, minor_version: rd_u32(buf, 12)? })
    }
}

pub mod sync {
    use super::*;

    pub const X11_EXTENSION_NAME: &str = "SYNC";

    pub type Counter = u32;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Int64 {
        pub hi: i32,
        pub lo: u32,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct InitializeReply {
        pub major_version: u8,
        pub minor_version: u8,
    }

    impl XcbConn {
        /// SYNC minor 0: `Initialize`.
        pub fn sync_initialize(
            &self,
            desired_major_version: u8,
            desired_minor_version: u8,
        ) -> Result<ReplyCookie<'_, InitializeReply>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let hdr = [maj, 0, 0, 0, desired_major_version, desired_minor_version, 0, 0];
            self.send_reply(&hdr, &[], parse_initialize)
        }

        /// SYNC minor 2: `CreateCounter`.
        pub fn sync_create_counter(
            &self,
            id: Counter,
            initial_value: Int64,
        ) -> Result<VoidCookie<'_>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let mut hdr = [0u8; 16];
            hdr[0] = maj;
            hdr[1] = 2;
            wr_u32(&mut hdr, 4, id);
            wr_i32(&mut hdr, 8, initial_value.hi);
            wr_u32(&mut hdr, 12, initial_value.lo);
            self.send_void_checked(&hdr, &[])
        }

        /// SYNC minor 3: `SetCounter`.
        pub fn sync_set_counter(
            &self,
            counter: Counter,
            value: Int64,
        ) -> Result<VoidCookie<'_>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let mut hdr = [0u8; 16];
            hdr[0] = maj;
            hdr[1] = 3;
            wr_u32(&mut hdr, 4, counter);
            wr_i32(&mut hdr, 8, value.hi);
            wr_u32(&mut hdr, 12, value.lo);
            self.send_void_checked(&hdr, &[])
        }

        /// SYNC minor 6: `DestroyCounter`.
        pub fn sync_destroy_counter(
            &self,
            counter: Counter,
        ) -> Result<VoidCookie<'_>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let mut hdr = [0u8; 8];
            hdr[0] = maj;
            hdr[1] = 6;
            wr_u32(&mut hdr, 4, counter);
            self.send_void_checked(&hdr, &[])
        }
    }

    fn parse_initialize(buf: &[u8]) -> Result<InitializeReply, ParseError> {
        if buf.len() < 32 {
            return Err(ParseError::InsufficientData);
        }
        Ok(InitializeReply { major_version: rd_u8(buf, 8)?, minor_version: rd_u8(buf, 9)? })
    }
}

pub mod shape {
    use super::*;

    pub const X11_EXTENSION_NAME: &str = "SHAPE";

    /// Shape operation (`SO`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct SO(pub u8);
    impl SO {
        pub const SET: Self = Self(0);
        pub const UNION: Self = Self(1);
        pub const INTERSECT: Self = Self(2);
        pub const SUBTRACT: Self = Self(3);
        pub const INVERT: Self = Self(4);
    }

    /// Shape kind (`SK`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct SK(pub u8);
    impl SK {
        pub const BOUNDING: Self = Self(0);
        pub const CLIP: Self = Self(1);
        pub const INPUT: Self = Self(2);
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct QueryVersionReply {
        pub major_version: u16,
        pub minor_version: u16,
    }

    impl XcbConn {
        /// SHAPE minor 0: `QueryVersion`.
        pub fn shape_query_version(
            &self,
        ) -> Result<ReplyCookie<'_, QueryVersionReply>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let hdr = [maj, 0, 0, 0];
            self.send_reply(&hdr, &[], parse_query_version)
        }

        /// SHAPE minor 1: `Rectangles`.
        pub fn shape_rectangles(
            &self,
            operation: SO,
            destination_kind: SK,
            ordering: ClipOrdering,
            destination_window: Window,
            x_offset: i16,
            y_offset: i16,
            rectangles: &[Rectangle],
        ) -> Result<VoidCookie<'_>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let mut hdr = [0u8; 16];
            hdr[0] = maj;
            hdr[1] = 1;
            hdr[4] = operation.0;
            hdr[5] = destination_kind.0;
            hdr[6] = ordering.0;
            wr_u32(&mut hdr, 8, destination_window);
            wr_i16(&mut hdr, 12, x_offset);
            wr_i16(&mut hdr, 14, y_offset);
            let payload_len = rectangles
                .len()
                .checked_mul(8)
                .ok_or(ConnectionError::MaximumRequestLengthExceeded)?;
            if payload_len.saturating_add(16) > self.maximum_request_bytes() {
                return Err(ConnectionError::MaximumRequestLengthExceeded);
            }
            let mut payload = Vec::with_capacity(payload_len);
            for r in rectangles {
                payload.extend_from_slice(&r.x.to_ne_bytes());
                payload.extend_from_slice(&r.y.to_ne_bytes());
                payload.extend_from_slice(&r.width.to_ne_bytes());
                payload.extend_from_slice(&r.height.to_ne_bytes());
            }
            self.send_void_checked(&hdr, &[&payload])
        }

        /// SHAPE minor 2: `Mask`.
        pub fn shape_mask(
            &self,
            operation: SO,
            destination_kind: SK,
            destination_window: Window,
            x_offset: i16,
            y_offset: i16,
            source_bitmap: Pixmap,
        ) -> Result<VoidCookie<'_>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let mut hdr = [0u8; 20];
            hdr[0] = maj;
            hdr[1] = 2;
            hdr[4] = operation.0;
            hdr[5] = destination_kind.0;
            wr_u32(&mut hdr, 8, destination_window);
            wr_i16(&mut hdr, 12, x_offset);
            wr_i16(&mut hdr, 14, y_offset);
            wr_u32(&mut hdr, 16, source_bitmap);
            self.send_void_checked(&hdr, &[])
        }
    }

    fn parse_query_version(buf: &[u8]) -> Result<QueryVersionReply, ParseError> {
        if buf.len() < 32 {
            return Err(ParseError::InsufficientData);
        }
        Ok(QueryVersionReply { major_version: rd_u16(buf, 8)?, minor_version: rd_u16(buf, 10)? })
    }
}

pub mod shm {
    use super::*;

    pub const X11_EXTENSION_NAME: &str = "MIT-SHM";

    pub type Seg = u32;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct QueryVersionReply {
        pub shared_pixmaps: bool,
        pub major_version: u16,
        pub minor_version: u16,
        pub uid: u16,
        pub gid: u16,
        pub pixmap_format: u8,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct CompletionEvent {
        pub response_type: u8,
        pub sequence: u16,
        pub drawable: Drawable,
        pub minor_event: u16,
        pub major_event: u8,
        pub shmseg: Seg,
        pub offset: u32,
    }

    /// MIT-SHM minor 0: `QueryVersion`.
    pub fn query_version(
        conn: &XcbConn,
    ) -> Result<ReplyCookie<'_, QueryVersionReply>, ConnectionError> {
        let maj = conn.ext_opcode(X11_EXTENSION_NAME)?;
        let hdr = [maj, 0, 0, 0];
        conn.send_reply(&hdr, &[], parse_query_version)
    }

    /// MIT-SHM minor 1: `Attach` (checked so `ShmAttach` errors surface synchronously via `.check()`).
    pub fn attach(
        conn: &XcbConn,
        shmseg: Seg,
        shmid: u32,
        read_only: bool,
    ) -> Result<VoidCookie<'_>, ConnectionError> {
        let maj = conn.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 16];
        hdr[0] = maj;
        hdr[1] = 1;
        wr_u32(&mut hdr, 4, shmseg);
        wr_u32(&mut hdr, 8, shmid);
        hdr[12] = u8::from(read_only);
        conn.send_void_checked(&hdr, &[])
    }

    /// MIT-SHM minor 2: `Detach`.
    pub fn detach(conn: &XcbConn, shmseg: Seg) -> Result<VoidCookie<'_>, ConnectionError> {
        let maj = conn.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 8];
        hdr[0] = maj;
        hdr[1] = 2;
        wr_u32(&mut hdr, 4, shmseg);
        conn.send_void_checked(&hdr, &[])
    }

    /// MIT-SHM minor 3: `PutImage` (sent unchecked so async server errors such as `BadMatch` or
    /// `ShmBadSeg` arrive as `Event::Error` on the event queue without stalling each present).
    pub fn put_image(
        conn: &XcbConn,
        drawable: Drawable,
        gc: Gcontext,
        total_width: u16,
        total_height: u16,
        src_x: u16,
        src_y: u16,
        src_width: u16,
        src_height: u16,
        dst_x: i16,
        dst_y: i16,
        depth: u8,
        format: u8,
        send_event: bool,
        shmseg: Seg,
        offset: u32,
    ) -> Result<UncheckedVoidCookie, ConnectionError> {
        let maj = conn.ext_opcode(X11_EXTENSION_NAME)?;
        let mut hdr = [0u8; 40];
        hdr[0] = maj;
        hdr[1] = 3;
        wr_u32(&mut hdr, 4, drawable);
        wr_u32(&mut hdr, 8, gc);
        wr_u16(&mut hdr, 12, total_width);
        wr_u16(&mut hdr, 14, total_height);
        wr_u16(&mut hdr, 16, src_x);
        wr_u16(&mut hdr, 18, src_y);
        wr_u16(&mut hdr, 20, src_width);
        wr_u16(&mut hdr, 22, src_height);
        wr_i16(&mut hdr, 24, dst_x);
        wr_i16(&mut hdr, 26, dst_y);
        hdr[28] = depth;
        hdr[29] = format;
        hdr[30] = u8::from(send_event);
        wr_u32(&mut hdr, 32, shmseg);
        wr_u32(&mut hdr, 36, offset);
        conn.send_void_unchecked(&hdr, &[])
    }

    fn parse_query_version(buf: &[u8]) -> Result<QueryVersionReply, ParseError> {
        if buf.len() < 32 {
            return Err(ParseError::InsufficientData);
        }
        Ok(QueryVersionReply {
            shared_pixmaps: rd_u8(buf, 1)? != 0,
            major_version: rd_u16(buf, 8)?,
            minor_version: rd_u16(buf, 10)?,
            uid: rd_u16(buf, 12)?,
            gid: rd_u16(buf, 14)?,
            pixmap_format: rd_u8(buf, 16)?,
        })
    }
}

pub mod render {
    use super::*;

    pub const X11_EXTENSION_NAME: &str = "RENDER";

    pub type Pictformat = u32;
    pub type Picture = u32;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct PictType(pub u8);
    impl PictType {
        pub const INDEXED: Self = Self(0);
        pub const DIRECT: Self = Self(1);
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Directformat {
        pub red_shift: u16,
        pub red_mask: u16,
        pub green_shift: u16,
        pub green_mask: u16,
        pub blue_shift: u16,
        pub blue_mask: u16,
        pub alpha_shift: u16,
        pub alpha_mask: u16,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Pictforminfo {
        pub id: Pictformat,
        pub type_: PictType,
        pub depth: u8,
        pub direct: Directformat,
        pub colormap: Colormap,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct QueryPictFormatsReply {
        pub formats: Vec<Pictforminfo>,
    }

    #[derive(Clone, Copy, Debug, Default)]
    pub struct CreatePictureAux;

    impl CreatePictureAux {
        #[inline]
        pub const fn new() -> Self {
            Self
        }
    }

    impl XcbConn {
        /// RENDER minor 1: `QueryPictFormats`.
        pub fn render_query_pict_formats(
            &self,
        ) -> Result<ReplyCookie<'_, QueryPictFormatsReply>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let hdr = [maj, 1, 0, 0];
            self.send_reply(&hdr, &[], parse_pict_formats)
        }

        /// RENDER minor 4: `CreatePicture`.
        pub fn render_create_picture(
            &self,
            pid: Picture,
            drawable: Drawable,
            format: Pictformat,
            _aux: &CreatePictureAux,
        ) -> Result<VoidCookie<'_>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let mut hdr = [0u8; 20];
            hdr[0] = maj;
            hdr[1] = 4;
            wr_u32(&mut hdr, 4, pid);
            wr_u32(&mut hdr, 8, drawable);
            wr_u32(&mut hdr, 12, format);
            wr_u32(&mut hdr, 16, 0);
            self.send_void_checked(&hdr, &[])
        }

        /// RENDER minor 7: `FreePicture`.
        pub fn render_free_picture(&self, picture: Picture) -> Result<VoidCookie<'_>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let mut hdr = [0u8; 8];
            hdr[0] = maj;
            hdr[1] = 7;
            wr_u32(&mut hdr, 4, picture);
            self.send_void_checked(&hdr, &[])
        }

        /// RENDER minor 27: `CreateCursor`.
        pub fn render_create_cursor(
            &self,
            cid: Cursor,
            source: Picture,
            x: u16,
            y: u16,
        ) -> Result<VoidCookie<'_>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let mut hdr = [0u8; 16];
            hdr[0] = maj;
            hdr[1] = 27;
            wr_u32(&mut hdr, 4, cid);
            wr_u32(&mut hdr, 8, source);
            wr_u16(&mut hdr, 12, x);
            wr_u16(&mut hdr, 14, y);
            self.send_void_checked(&hdr, &[])
        }
    }

    pub(crate) fn parse_pict_formats(buf: &[u8]) -> Result<QueryPictFormatsReply, ParseError> {
        if buf.len() < 32 {
            return Err(ParseError::InsufficientData);
        }
        let num_formats = rd_u32(buf, 8)? as usize;
        let mut pos = 32usize;
        let mut formats = Vec::with_capacity(check_capacity(buf.len() - pos, num_formats, 28)?);
        for _ in 0..num_formats {
            if buf.len().saturating_sub(pos) < 28 {
                return Err(ParseError::InsufficientData);
            }
            formats.push(Pictforminfo {
                id: rd_u32(buf, pos)?,
                type_: PictType(rd_u8(buf, pos + 4)?),
                depth: rd_u8(buf, pos + 5)?,
                direct: Directformat {
                    red_shift: rd_u16(buf, pos + 8)?,
                    red_mask: rd_u16(buf, pos + 10)?,
                    green_shift: rd_u16(buf, pos + 12)?,
                    green_mask: rd_u16(buf, pos + 14)?,
                    blue_shift: rd_u16(buf, pos + 16)?,
                    blue_mask: rd_u16(buf, pos + 18)?,
                    alpha_shift: rd_u16(buf, pos + 20)?,
                    alpha_mask: rd_u16(buf, pos + 22)?,
                },
                colormap: rd_u32(buf, pos + 24)?,
            });
            pos += 28;
        }
        Ok(QueryPictFormatsReply { formats })
    }
}

pub mod dri3 {
    use super::*;

    pub const X11_EXTENSION_NAME: &str = "DRI3";

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct QueryVersionReply {
        pub major_version: u32,
        pub minor_version: u32,
    }

    #[derive(Debug)]
    pub struct OpenReply {
        pub nfd: u8,
        pub device_fd: OwnedFd,
    }

    impl XcbConn {
        /// DRI3 minor 0: `QueryVersion`.
        pub fn dri3_query_version(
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

        /// DRI3 minor 1: `Open` (with `XCB_REQUEST_REPLY_FDS` + `xcb_get_reply_fds`).
        pub fn dri3_open(
            &self,
            drawable: Drawable,
            provider: u32,
        ) -> Result<FdReplyCookie<'_, OpenReply>, ConnectionError> {
            let maj = self.ext_opcode(X11_EXTENSION_NAME)?;
            let mut hdr = [0u8; 12];
            hdr[0] = maj;
            hdr[1] = 1;
            wr_u32(&mut hdr, 4, drawable);
            wr_u32(&mut hdr, 8, provider);
            self.send_reply_fds(&hdr, &[], parse_open)
        }
    }

    fn parse_query_version(buf: &[u8]) -> Result<QueryVersionReply, ParseError> {
        if buf.len() < 32 {
            return Err(ParseError::InsufficientData);
        }
        Ok(QueryVersionReply { major_version: rd_u32(buf, 8)?, minor_version: rd_u32(buf, 12)? })
    }

    fn parse_open(buf: &[u8], mut fds: Vec<OwnedFd>) -> Result<OpenReply, ParseError> {
        if buf.len() < 32 {
            return Err(ParseError::InsufficientData);
        }
        let nfd = rd_u8(buf, 1)?;
        if fds.is_empty() {
            return Err(ParseError::InsufficientData);
        }
        Ok(OpenReply { nfd, device_fd: fds.remove(0) })
    }
}