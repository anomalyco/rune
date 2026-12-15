//! X11 pointer cursors via pure-Rust XCursor theme parsing + XRender `CreateCursor` + core X11
//! `"cursor"` glyph fallback (zero `xcursor` crate, zero `libXcursor`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use x11rb::connection::Connection;
use x11rb::protocol::render::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::xcb_ffi::XCBConnection;

use crate::cursor::{Cursor, CursorIcon, CustomCursorSource};

use super::connection::XConnection;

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
        xcb.create_pixmap(1, pixmap, root, 1, 1).ok()?.ignore_error();
        xcb.create_cursor(cursor, pixmap, pixmap, 0, 0, 0, 0, 0, 0, 0, 0).ok()?.ignore_error();
        xcb.free_pixmap(pixmap).ok()?.ignore_error();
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

fn xcursor_candidates(icon: CursorIcon) -> [&'static str; 3] {
    match icon {
        CursorIcon::Default => ["default", "left_ptr", "arrow"],
        CursorIcon::Pointer => ["pointer", "hand2", "hand1"],
        CursorIcon::Text => ["text", "xterm", "ibeam"],
        CursorIcon::Wait => ["wait", "watch", "left_ptr"],
        CursorIcon::Progress => ["progress", "left_ptr_watch", "watch"],
        CursorIcon::Crosshair => ["crosshair", "cross", "tcross"],
        CursorIcon::Move => ["move", "fleur", "left_ptr"],
        CursorIcon::Grab => ["grab", "openhand", "hand2"],
        CursorIcon::Grabbing => ["grabbing", "closedhand", "fleur"],
        CursorIcon::NotAllowed | CursorIcon::NoDrop => ["not-allowed", "no-drop", "crossed_circle"],
        CursorIcon::EwResize | CursorIcon::ColResize => ["ew-resize", "col-resize", "sb_h_double_arrow"],
        CursorIcon::NsResize | CursorIcon::RowResize => ["ns-resize", "row-resize", "sb_v_double_arrow"],
        CursorIcon::NResize => ["n-resize", "top_side", "sb_v_double_arrow"],
        CursorIcon::SResize => ["s-resize", "bottom_side", "sb_v_double_arrow"],
        CursorIcon::EResize => ["e-resize", "right_side", "sb_h_double_arrow"],
        CursorIcon::WResize => ["w-resize", "left_side", "sb_h_double_arrow"],
        CursorIcon::NeResize | CursorIcon::SwResize | CursorIcon::NeswResize => {
            ["nesw-resize", "ne-resize", "top_right_corner"]
        }
        CursorIcon::NwResize | CursorIcon::SeResize | CursorIcon::NwseResize => {
            ["nwse-resize", "nw-resize", "top_left_corner"]
        }
        _ => [icon.name(), "default", "left_ptr"],
    }
}

fn load_themed_xcursor(xconn: &XConnection, icon: CursorIcon) -> Option<xproto::Cursor> {
    let target = rune_core::env::var("XCURSOR_SIZE")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(24);
    let theme = rune_core::env::var("XCURSOR_THEME")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| String::from("default"));

    let mut dirs = Vec::new();
    if let Some(path) = rune_core::env::var("XCURSOR_PATH") {
        dirs.extend(path.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    }
    if let Some(home) = rune_core::env::var("HOME") {
        dirs.push(PathBuf::from(&home).join(".icons"));
        dirs.push(PathBuf::from(&home).join(".local/share/icons"));
    }
    dirs.push(PathBuf::from("/usr/share/icons"));

    let names = xcursor_candidates(icon);
    for dir in &dirs {
        for th in [theme.as_str(), "default", "Adwaita", "DMZ-White"] {
            let cursors_dir = dir.join(th).join("cursors");
            for name in names {
                if let Ok(bytes) = std::fs::read(cursors_dir.join(name)) {
                    if let Some((w, h, xhot, yhot, argb)) = parse_xcursor_argb(&bytes, target) {
                        return create_argb_cursor(xconn, w, h, xhot, yhot, &argb);
                    }
                }
            }
        }
    }
    None
}

fn parse_xcursor_argb(bytes: &[u8], target_size: u32) -> Option<(u16, u16, u16, u16, Vec<u8>)> {
    const IMAGE_TYPE: u32 = 0xfffd_0002;
    if bytes.len() < 16 || &bytes[0..4] != b"Xcur" {
        return None;
    }
    let header_len = u32::from_le_bytes(bytes[4..8].try_into().ok()?) as usize;
    let ntoc = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
    if header_len < 16 || header_len.saturating_add(ntoc.saturating_mul(12)) > bytes.len() {
        return None;
    }
    let mut best_pos = None;
    let mut best_diff = u32::MAX;
    for i in 0..ntoc {
        let off = header_len + i * 12;
        if u32::from_le_bytes(bytes[off..off + 4].try_into().ok()?) != IMAGE_TYPE {
            continue;
        }
        let subtype = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().ok()?);
        let pos = u32::from_le_bytes(bytes[off + 8..off + 12].try_into().ok()?) as usize;
        let diff = subtype.abs_diff(target_size);
        if diff < best_diff {
            best_diff = diff;
            best_pos = Some(pos);
        }
    }
    let pos = best_pos?;
    if pos.checked_add(36)? > bytes.len() {
        return None;
    }
    let w = u32::from_le_bytes(bytes[pos + 16..pos + 20].try_into().ok()?);
    let h = u32::from_le_bytes(bytes[pos + 20..pos + 24].try_into().ok()?);
    let xhot = u32::from_le_bytes(bytes[pos + 24..pos + 28].try_into().ok()?);
    let yhot = u32::from_le_bytes(bytes[pos + 28..pos + 32].try_into().ok()?);
    if w == 0 || h == 0 || w > 512 || h > 512 {
        return None;
    }
    let len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let start = pos + 36;
    let end = start.checked_add(len)?;
    if end > bytes.len() {
        return None;
    }
    Some((w as u16, h as u16, xhot as u16, yhot as u16, bytes[start..end].to_vec()))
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

fn create_argb_cursor(
    xconn: &XConnection,
    w: u16,
    h: u16,
    xhot: u16,
    yhot: u16,
    argb: &[u8],
) -> Option<xproto::Cursor> {
    let xcb = xconn.xcb();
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

    xcb.create_pixmap(32, pixmap, root, w, h).ok()?.ignore_error();
    xcb.create_gc(gc, pixmap, &xproto::CreateGCAux::new()).ok()?.ignore_error();
    xcb.put_image(xproto::ImageFormat::Z_PIXMAP, pixmap, gc, w, h, 0, 0, 0, 32, argb)
        .ok()?
        .ignore_error();
    xcb.render_create_picture(picture, pixmap, argb32.id, &render::CreatePictureAux::new())
        .ok()?
        .ignore_error();
    xcb.render_create_cursor(cursor, picture, xhot, yhot).ok()?.ignore_error();
    xcb.render_free_picture(picture).ok()?.ignore_error();
    xcb.free_gc(gc).ok()?.ignore_error();
    xcb.free_pixmap(pixmap).ok()?.ignore_error();
    xcb.flush().ok();
    Some(cursor)
}

/// Frees a transient custom cursor XID previously allocated by `create_rgba_cursor`.
pub(crate) fn free_cursor(xcb: &XCBConnection, cursor: xproto::Cursor) {
    if let Ok(c) = xcb.free_cursor(cursor) {
        c.ignore_error();
    }
}