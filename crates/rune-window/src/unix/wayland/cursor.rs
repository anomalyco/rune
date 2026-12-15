//! Wayland pointer cursors: `wp_cursor_shape_device_v1`, minimal XCursor theme fallback, and
//! custom RGBA `wl_buffer` cursors.

use std::path::PathBuf;

use wayland_client::protocol::wl_pointer::WlPointer;
use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    self, Shape, WpCursorShapeDeviceV1,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::{
    self, WpCursorShapeManagerV1,
};

use crate::cursor::{Cursor, CursorIcon};

use super::shm::ShmBuffer;
use super::state::WaylandState;

/// Maps a [`CursorIcon`] to the Wayland `wp_cursor_shape_v1` protocol shape.
pub(crate) const fn cursor_icon_to_shape(icon: CursorIcon) -> Shape {
    match icon {
        CursorIcon::Default => Shape::Default,
        CursorIcon::ContextMenu => Shape::ContextMenu,
        CursorIcon::Help => Shape::Help,
        CursorIcon::Pointer => Shape::Pointer,
        CursorIcon::Progress => Shape::Progress,
        CursorIcon::Wait => Shape::Wait,
        CursorIcon::Cell => Shape::Cell,
        CursorIcon::Crosshair => Shape::Crosshair,
        CursorIcon::Text => Shape::Text,
        CursorIcon::VerticalText => Shape::VerticalText,
        CursorIcon::Alias => Shape::Alias,
        CursorIcon::Copy => Shape::Copy,
        CursorIcon::Move => Shape::Move,
        CursorIcon::NoDrop => Shape::NoDrop,
        CursorIcon::NotAllowed => Shape::NotAllowed,
        CursorIcon::Grab => Shape::Grab,
        CursorIcon::Grabbing => Shape::Grabbing,
        CursorIcon::EResize => Shape::EResize,
        CursorIcon::NResize => Shape::NResize,
        CursorIcon::NeResize => Shape::NeResize,
        CursorIcon::NwResize => Shape::NwResize,
        CursorIcon::SResize => Shape::SResize,
        CursorIcon::SeResize => Shape::SeResize,
        CursorIcon::SwResize => Shape::SwResize,
        CursorIcon::WResize => Shape::WResize,
        CursorIcon::EwResize => Shape::EwResize,
        CursorIcon::NsResize => Shape::NsResize,
        CursorIcon::NeswResize => Shape::NeswResize,
        CursorIcon::NwseResize => Shape::NwseResize,
        CursorIcon::ColResize => Shape::ColResize,
        CursorIcon::RowResize => Shape::RowResize,
        CursorIcon::AllScroll => Shape::AllScroll,
        CursorIcon::ZoomIn => Shape::ZoomIn,
        CursorIcon::ZoomOut => Shape::ZoomOut,
    }
}

/// Candidate XCursor filenames for a [`CursorIcon`] (CSS name + common legacy aliases).
fn xcursor_names(icon: CursorIcon) -> [&'static str; 3] {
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
        CursorIcon::NwseResize | CursorIcon::NwResize | CursorIcon::SeResize => {
            ["nwse-resize", "nw-resize", "top_left_corner"]
        }
        CursorIcon::NeswResize | CursorIcon::NeResize | CursorIcon::SwResize => {
            ["nesw-resize", "ne-resize", "top_right_corner"]
        }
        CursorIcon::NResize => ["n-resize", "top_side", "sb_v_double_arrow"],
        CursorIcon::SResize => ["s-resize", "bottom_side", "sb_v_double_arrow"],
        CursorIcon::EResize => ["e-resize", "right_side", "sb_h_double_arrow"],
        CursorIcon::WResize => ["w-resize", "left_side", "sb_h_double_arrow"],
        _ => [icon.name(), "default", "left_ptr"],
    }
}

/// Parsed XCursor image frame (already premultiplied little-endian ARGB8888 on disk).
pub(crate) struct XCursorImage {
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) xhot: i32,
    pub(crate) yhot: i32,
    pub(crate) argb: Vec<u8>,
}

/// Parses an XCursor binary file and picks the image chunk closest to `target_size`.
pub(crate) fn parse_xcursor(bytes: &[u8], target_size: u32) -> Option<XCursorImage> {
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
        let kind = u32::from_le_bytes(bytes[off..off + 4].try_into().ok()?);
        if kind != IMAGE_TYPE {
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
    if w == 0 || h == 0 || w > 1024 || h > 1024 {
        return None;
    }
    let pixel_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let pixel_start = pos + 36;
    let pixel_end = pixel_start.checked_add(pixel_bytes)?;
    if pixel_end > bytes.len() {
        return None;
    }
    Some(XCursorImage {
        width: w as i32,
        height: h as i32,
        xhot: xhot as i32,
        yhot: yhot as i32,
        argb: bytes[pixel_start..pixel_end].to_vec(),
    })
}

fn load_xcursor_icon(icon: CursorIcon, scale: i32) -> Option<XCursorImage> {
    let base_size = rune_core::env::var("XCURSOR_SIZE")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(24);
    let target = base_size.saturating_mul(scale.max(1) as u32);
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
    dirs.push(PathBuf::from("/usr/local/share/icons"));

    let themes = [theme.as_str(), "default", "Adwaita", "DMZ-White"];
    for dir in &dirs {
        for th in themes {
            let cursors_dir = dir.join(th).join("cursors");
            for name in xcursor_names(icon) {
                let candidate = cursors_dir.join(name);
                if let Ok(bytes) = std::fs::read(&candidate) {
                    if let Some(img) = parse_xcursor(&bytes, target) {
                        return Some(img);
                    }
                }
            }
        }
    }
    None
}

/// Applies the requested cursor and visibility on `pointer` for `enter_serial`.
pub(crate) fn apply_pointer_cursor(
    pointer: &WlPointer,
    shape_device: Option<&WpCursorShapeDeviceV1>,
    cursor_surface: Option<&WlSurface>,
    active_buffer: &mut Option<ShmBuffer>,
    shm: Option<&WlShm>,
    qh: &QueueHandle<WaylandState>,
    enter_serial: u32,
    cursor: &Cursor,
    visible: bool,
    scale: i32,
) {
    if !visible {
        pointer.set_cursor(enter_serial, None, 0, 0);
        return;
    }

    match cursor {
        Cursor::Icon(icon) => {
            if let Some(device) = shape_device {
                device.set_shape(enter_serial, cursor_icon_to_shape(*icon));
                return;
            }
            let (Some(surface), Some(shm)) = (cursor_surface, shm) else {
                return;
            };
            if let Some(img) = load_xcursor_icon(*icon, scale) {
                if let Ok(buf) = ShmBuffer::new_argb8888(shm, qh, img.width, img.height, &img.argb) {
                    let s = scale.max(1);
                    if surface.version() >= 3 {
                        surface.set_buffer_scale(s);
                    }
                    surface.attach(Some(buf.wl_buffer()), 0, 0);
                    surface.damage(0, 0, img.width, img.height);
                    surface.commit();
                    pointer.set_cursor(enter_serial, Some(surface), img.xhot / s, img.yhot / s);
                    *active_buffer = Some(buf);
                }
            }
        }
        Cursor::Custom(custom) => {
            let (Some(surface), Some(shm)) = (cursor_surface, shm) else {
                return;
            };
            let src = custom.source();
            let w = i32::from(src.width());
            let h = i32::from(src.height());
            if let Ok(buf) = ShmBuffer::from_rgba(shm, qh, w, h, src.rgba()) {
                if surface.version() >= 3 {
                    surface.set_buffer_scale(1);
                }
                surface.attach(Some(buf.wl_buffer()), 0, 0);
                surface.damage(0, 0, w, h);
                surface.commit();
                pointer.set_cursor(
                    enter_serial,
                    Some(surface),
                    i32::from(src.hotspot_x()),
                    i32::from(src.hotspot_y()),
                );
                *active_buffer = Some(buf);
            }
        }
    }
}

impl Dispatch<WpCursorShapeManagerV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WpCursorShapeManagerV1,
        _event: wp_cursor_shape_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpCursorShapeDeviceV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WpCursorShapeDeviceV1,
        _event: wp_cursor_shape_device_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}