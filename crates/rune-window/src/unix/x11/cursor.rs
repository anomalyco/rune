//! X11 pointer cursors via pure-Rust XCursor theme parsing + XRender `CreateCursor` + core X11
//! `"cursor"` glyph fallback (zero `xcursor` crate, zero `libXcursor`).

use std::collections::HashMap;
use std::sync::Mutex;

use rune_core::linux_x11::{ConnectionError, VoidCookie, XcbConn, render, xproto};

use crate::cursor::{Cursor, CursorIcon, CustomCursorSource};

use super::connection::XConnection;

/// Fixed X11 `PutImage` request header size in bytes (opcode 72).
const PUT_IMAGE_HEADER_BYTES: usize = 24;
/// Maximum X11 core request size in bytes before `BIG-REQUESTS` adds a 4-byte length word.
const STANDARD_MAX_REQUEST_BYTES: usize = (u16::MAX as usize) * 4;
/// Extended length word inserted by X11 `BIG-REQUESTS` above [`STANDARD_MAX_REQUEST_BYTES`].
const BIG_REQUEST_EXTRA_BYTES: usize = 4;

/// Per-connection X11 cursor cache.
pub(crate) struct X11CursorCache {
    named: Mutex<HashMap<CursorIcon, xproto::Cursor>>,
    hidden: Mutex<Option<xproto::Cursor>>,
    cursor_font: Mutex<Option<xproto::Font>>,
}

impl X11CursorCache {
    pub(crate) fn new(_xconn: &XConnection) -> Self {
        Self {
            named: Mutex::new(HashMap::new()),
            hidden: Mutex::new(None),
            cursor_font: Mutex::new(None),
        }
    }

    /// Resolves an X11 cursor XID for `cursor` / `visible`, returning `(cursor_id, is_transient)`.
    pub(crate) fn resolve(
        &self,
        xconn: &XConnection,
        cursor: &Cursor,
        visible: bool,
    ) -> Option<(xproto::Cursor, bool)> {
        if !visible {
            return self.hidden_cursor(xconn).map(|id| (id, false));
        }
        match cursor {
            Cursor::Icon(icon) => self.named_cursor(xconn, *icon).map(|id| (id, false)),
            Cursor::Custom(custom) => {
                create_rgba_cursor(xconn, custom.source()).map(|id| (id, true))
            }
        }
    }

    fn named_cursor(&self, xconn: &XConnection, icon: CursorIcon) -> Option<xproto::Cursor> {
        if let Some(&cached) = self.named.lock().unwrap().get(&icon) {
            return Some(cached);
        }
        let id = load_themed_xcursor(xconn, icon)
            .or_else(|| self.glyph_cursor(xconn, icon))?;
        self.named.lock().unwrap().insert(icon, id);
        Some(id)
    }

    fn glyph_cursor(&self, xconn: &XConnection, icon: CursorIcon) -> Option<xproto::Cursor> {
        let xcb = xconn.xcb();
        let font = {
            let mut guard = self.cursor_font.lock().unwrap();
            if let Some(f) = *guard {
                f
            } else {
                let f = xcb.generate_id().ok()?;
                xcb.open_font(f, b"cursor").ok()?.ignore_error();
                *guard = Some(f);
                f
            }
        };
        let glyph = x11_cursor_glyph(icon);
        let id = xcb.generate_id().ok()?;
        xcb.create_glyph_cursor(id, font, font, glyph, glyph + 1, 0, 0, 0, 0xffff, 0xffff, 0xffff)
            .ok()?
            .ignore_error();
        Some(id)
    }

    fn hidden_cursor(&self, xconn: &XConnection) -> Option<xproto::Cursor> {
        let mut guard = self.hidden.lock().unwrap();
        if let Some(id) = *guard {
            return Some(id);
        }
        let xcb = xconn.xcb();
        let root = xconn.default_root().root;
        let pixmap = xcb.generate_id().ok()?;
        let cursor = xcb.generate_id().ok()?;
        xcb.create_pixmap(1, pixmap, root, 1, 1).ok()?.check().ok()?;
        let cursor_created = xcb
            .create_cursor(cursor, pixmap, pixmap, 0, 0, 0, 0, 0, 0, 0, 0)
            .is_ok_and(|c| c.check().is_ok());
        let pixmap_freed = discard_void(xcb.free_pixmap(pixmap));
        if !cursor_created || !pixmap_freed {
            if cursor_created {
                free_cursor(xcb, cursor);
            }
            return None;
        }
        *guard = Some(cursor);
        Some(cursor)
    }
}

fn x11_cursor_glyph(icon: CursorIcon) -> u16 {
    match icon {
        CursorIcon::Pointer => 60,                          // XC_hand2
        CursorIcon::Text | CursorIcon::VerticalText => 152, // XC_xterm
        CursorIcon::Wait | CursorIcon::Progress => 150,     // XC_watch
        CursorIcon::Crosshair => 34,                        // XC_crosshair
        CursorIcon::Move | CursorIcon::AllScroll => 52,     // XC_fleur
        CursorIcon::EwResize | CursorIcon::ColResize => 108, // XC_sb_h_double_arrow
        CursorIcon::NsResize | CursorIcon::RowResize => 116, // XC_sb_v_double_arrow
        CursorIcon::NResize => 138,                         // XC_top_side
        CursorIcon::SResize => 16,                          // XC_bottom_side
        CursorIcon::EResize => 96,                          // XC_right_side
        CursorIcon::WResize => 70,                          // XC_left_side
        CursorIcon::NeResize => 136,                        // XC_top_right_corner
        CursorIcon::NwResize => 134,                        // XC_top_left_corner
        CursorIcon::SeResize => 14,                         // XC_bottom_right_corner
        CursorIcon::SwResize => 12,                         // XC_bottom_left_corner
        _ => 68,                                            // XC_left_ptr
    }
}

fn load_themed_xcursor(xconn: &XConnection, icon: CursorIcon) -> Option<xproto::Cursor> {
    let img = crate::unix::xcursor::load_xcursor_icon(icon, 1)?;
    if img.width <= 0 || img.height <= 0 || img.width > 512 || img.height > 512 {
        return None;
    }
    let w = u16::try_from(img.width).ok()?;
    let h = u16::try_from(img.height).ok()?;
    let xhot = u16::try_from(img.xhot.max(0)).ok()?;
    let yhot = u16::try_from(img.yhot.max(0)).ok()?;
    create_argb_cursor(xconn, w, h, xhot, yhot, &img.argb)
}

/// Uploads a validated custom RGBA cursor via XRender `CreateCursor`.
fn create_rgba_cursor(xconn: &XConnection, src: &CustomCursorSource) -> Option<xproto::Cursor> {
    let mut argb = vec![0u8; src.rgba().len()];
    for (dst, px) in argb.chunks_exact_mut(4).zip(src.rgba().chunks_exact(4)) {
        let a = u32::from(px[3]);
        let r = (u32::from(px[0]) * a + 127) / 255;
        let g = (u32::from(px[1]) * a + 127) / 255;
        let b = (u32::from(px[2]) * a + 127) / 255;
        let pixel = (a << 24) | (r << 16) | (g << 8) | b;
        dst.copy_from_slice(&pixel.to_ne_bytes());
    }
    create_argb_cursor(xconn, src.width(), src.height(), src.hotspot_x(), src.hotspot_y(), &argb)
}

/// Plans how many 32-bpp ARGB rows fit into a single X11 `PutImage` request within
/// `max_req_bytes` (accounting for the 24-byte header and, above [`STANDARD_MAX_REQUEST_BYTES`],
/// the 4-byte `BIG-REQUESTS` extended length word).
///
/// Returns `None` for zero dimensions or when even a single row cannot fit.
pub(crate) fn plan_put_image_row_band(
    width: u16,
    height: u16,
    max_req_bytes: usize,
) -> Option<u16> {
    if width == 0 || height == 0 {
        return None;
    }
    let row_bytes = usize::from(width).checked_mul(4)?;
    let header_bytes = if max_req_bytes > STANDARD_MAX_REQUEST_BYTES {
        PUT_IMAGE_HEADER_BYTES + BIG_REQUEST_EXTRA_BYTES
    } else {
        PUT_IMAGE_HEADER_BYTES
    };
    let payload_bytes = max_req_bytes.checked_sub(header_bytes)?;
    let max_rows = payload_bytes / row_bytes;
    if max_rows == 0 {
        return None;
    }
    u16::try_from(max_rows.min(usize::from(height))).ok()
}

fn discard_void(res: Result<VoidCookie<'_>, ConnectionError>) -> bool {
    if let Ok(c) = res {
        c.ignore_error();
        true
    } else {
        false
    }
}

fn create_argb_cursor(
    xconn: &XConnection,
    w: u16,
    h: u16,
    xhot: u16,
    yhot: u16,
    argb: &[u8],
) -> Option<xproto::Cursor> {
    let xcb = xconn.xcb();
    let row_bytes = usize::from(w).checked_mul(4)?;
    let expected_bytes = row_bytes.checked_mul(usize::from(h))?;
    if argb.len() < expected_bytes {
        return None;
    }
    let band_rows = plan_put_image_row_band(w, h, xcb.maximum_request_bytes())?;

    let formats = xcb.render_query_pict_formats().ok()?.reply().ok()?;
    let argb32 = formats.formats.iter().find(|f| {
        f.type_ == render::PictType::DIRECT
            && f.depth == 32
            && f.direct.alpha_shift == 24
            && f.direct.red_shift == 16
            && f.direct.green_shift == 8
            && f.direct.blue_shift == 0
    })?;

    let root = xconn.default_root().root;
    let pixmap = xcb.generate_id().ok()?;
    let gc = xcb.generate_id().ok()?;
    let picture = xcb.generate_id().ok()?;
    let cursor = xcb.generate_id().ok()?;

    let mut pixmap_created = false;
    let mut gc_created = false;
    let mut picture_created = false;
    let mut cursor_created = false;

    let created = (|| -> Option<()> {
        xcb.create_pixmap(32, pixmap, root, w, h).ok()?.check().ok()?;
        pixmap_created = true;
        xcb.create_gc(gc, pixmap, &xproto::CreateGCAux::new()).ok()?.check().ok()?;
        gc_created = true;

        let mut y = 0u16;
        while y < h {
            let rows = band_rows.min(h - y);
            let dst_y = i16::try_from(y).ok()?;
            let start = usize::from(y).checked_mul(row_bytes)?;
            let len = usize::from(rows).checked_mul(row_bytes)?;
            let end = start.checked_add(len)?;
            xcb.put_image(
                xproto::ImageFormat::Z_PIXMAP,
                pixmap,
                gc,
                w,
                rows,
                0,
                dst_y,
                0,
                32,
                argb.get(start..end)?,
            )
            .ok()?
            .check()
            .ok()?;
            y = y.checked_add(rows)?;
        }

        xcb.render_create_picture(picture, pixmap, argb32.id, &render::CreatePictureAux::new())
            .ok()?
            .check()
            .ok()?;
        picture_created = true;
        xcb.render_create_cursor(cursor, picture, xhot, yhot).ok()?.check().ok()?;
        cursor_created = true;
        Some(())
    })();

    let mut cleanup_ok = true;
    if picture_created && !discard_void(xcb.render_free_picture(picture)) {
        cleanup_ok = false;
    }
    if gc_created && !discard_void(xcb.free_gc(gc)) {
        cleanup_ok = false;
    }
    if pixmap_created && !discard_void(xcb.free_pixmap(pixmap)) {
        cleanup_ok = false;
    }
    if created.is_none() || !cleanup_ok || xcb.flush().is_err() {
        if cursor_created {
            free_cursor(xcb, cursor);
        }
        return None;
    }
    Some(cursor)
}

/// Frees a transient custom cursor XID previously allocated by `create_rgba_cursor`.
pub(crate) fn free_cursor(xcb: &XcbConn, cursor: xproto::Cursor) {
    if let Ok(c) = xcb.free_cursor(cursor) {
        c.ignore_error();
    }
}