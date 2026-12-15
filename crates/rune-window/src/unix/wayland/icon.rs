//! Wayland `xdg_toplevel_icon_manager_v1` premultiplied ARGB8888 window icon upload.

use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1::{
    self, XdgToplevelIconManagerV1,
};
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_v1::{
    self, XdgToplevelIconV1,
};

use crate::icon::Icon;

use super::shm::ShmBuffer;
use super::state::WaylandState;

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
        let rgba = icon.rgba();
        let w = icon.width() as i32;
        let h = icon.height() as i32;
        let buffer = ShmBuffer::from_rgba(shm, qh, w, h, rgba)?;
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