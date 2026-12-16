//! Wayland `xdg_toplevel_icon_manager_v1` square premultiplied ARGB8888 window icon upload.

use rune_core::linux_wayland::protocol::wl_shm::WlShm;
use rune_core::linux_wayland::{Connection, Dispatch, QueueHandle};
use rune_core::linux_wayland::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1::{
    self, XdgToplevelIconManagerV1,
};
use rune_core::linux_wayland::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_v1::{
    self, XdgToplevelIconV1,
};

use crate::icon::Icon;

use super::shm::ShmBuffer;
use super::state::WaylandState;

/// Center-pads an RGBA8888 icon into a square `side x side` (`side = max(w, h)`) transparent
/// premultiplied little-endian ARGB8888 buffer as required by `xdg_toplevel_icon_v1::add_buffer`.
pub(crate) fn rgba_to_square_premultiplied_argb8888(
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Option<(i32, Vec<u8>)> {
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if rgba.len() < expected {
        return None;
    }
    let side = width.max(height);
    let side_i32 = i32::try_from(side).ok()?;
    let byte_len = (side as usize).checked_mul(side as usize)?.checked_mul(4)?;
    let mut out = vec![0u8; byte_len];
    let pad_x = ((side - width) / 2) as usize;
    let pad_y = ((side - height) / 2) as usize;
    let side_usize = side as usize;
    let w_usize = width as usize;

    for row in 0..(height as usize) {
        let src_row = &rgba[row * w_usize * 4..(row + 1) * w_usize * 4];
        let dst_start = ((row + pad_y) * side_usize + pad_x) * 4;
        let dst_row = &mut out[dst_start..dst_start + w_usize * 4];
        super::shm::rgba_to_premultiplied_argb8888(src_row, dst_row);
    }
    Some((side_i32, out))
}

/// Keeps the icon's `wl_buffer` alive while the compositor displays it on the toplevel.
#[derive(Debug)]
pub(crate) struct ToplevelIcon {
    buffer: ShmBuffer,
}

impl ToplevelIcon {
    pub(crate) fn new(
        icon: &Icon,
        shm: &WlShm,
        qh: &QueueHandle<WaylandState>,
    ) -> std::io::Result<Self> {
        let (side, argb) = rgba_to_square_premultiplied_argb8888(
            icon.rgba(),
            icon.width(),
            icon.height(),
        )
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid window icon dimensions")
        })?;
        let buffer = ShmBuffer::new_argb8888(shm, qh, side, side, &argb)?;
        Ok(Self { buffer })
    }

    pub(crate) fn add_buffer(&self, icon: &XdgToplevelIconV1) {
        icon.add_buffer(self.buffer.wl_buffer(), 1);
    }
}

impl Dispatch<XdgToplevelIconManagerV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &XdgToplevelIconManagerV1,
        _event: xdg_toplevel_icon_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgToplevelIconV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &XdgToplevelIconV1,
        _event: xdg_toplevel_icon_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}