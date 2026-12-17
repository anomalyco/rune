//! Wayland core/xdg/wp protocol `Dispatch` implementations on [`WaylandState`].

use std::sync::atomic::Ordering;

use rune_core::linux_wayland::protocol::wl_buffer::{self, WlBuffer};
use rune_core::linux_wayland::protocol::wl_callback::{self, WlCallback};
use rune_core::linux_wayland::protocol::wl_compositor::{self, WlCompositor};
use rune_core::linux_wayland::protocol::wl_region::{self, WlRegion};
use rune_core::linux_wayland::protocol::wl_shm::{self, WlShm};
use rune_core::linux_wayland::protocol::wl_shm_pool::{self, WlShmPool};
use rune_core::linux_wayland::protocol::wl_surface::{self, WlSurface};
use rune_core::linux_wayland::{Connection, Dispatch, QueueHandle, WEnum};
use rune_core::linux_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::{
    self, WpFractionalScaleManagerV1,
};
use rune_core::linux_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{
    self, WpFractionalScaleV1,
};
use rune_core::linux_wayland::wp::viewporter::client::wp_viewport::{self, WpViewport};
use rune_core::linux_wayland::wp::viewporter::client::wp_viewporter::{self, WpViewporter};
use rune_core::linux_wayland::xdg::activation::v1::client::xdg_activation_token_v1::{
    self, XdgActivationTokenV1,
};
use rune_core::linux_wayland::xdg::activation::v1::client::xdg_activation_v1::{
    self, XdgActivationV1,
};
use rune_core::linux_wayland::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::{
    self, ZxdgDecorationManagerV1,
};
use rune_core::linux_wayland::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::{
    self, Mode as ZxdgDecoMode, ZxdgToplevelDecorationV1,
};
use rune_core::linux_wayland::xdg::shell::client::xdg_surface::{self, XdgSurface};
use rune_core::linux_wayland::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use rune_core::linux_wayland::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

use crate::event::WindowEvent;
use crate::window::ActivationToken;

use super::state::{ActivationTokenData, WaylandState, WindowObjectData};
use super::window::FrameCallbackData;
use super::window::configure::{XdgDecorationMode, XdgWindowStates, parse_wm_capabilities};
use super::{logical_to_physical_rounded, make_window_id};

impl Dispatch<WlCompositor, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WlCompositor,
        _event: wl_compositor::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlRegion, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WlRegion,
        _event: wl_region::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShm, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WlShm,
        _event: wl_shm::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShmPool, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WlShmPool,
        _event: wl_shm_pool::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlBuffer, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WlBuffer,
        _event: wl_buffer::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlCallback, FrameCallbackData> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &WlCallback,
        event: wl_callback::Event,
        data: &FrameCallbackData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let wl_callback::Event::Done { .. } = event else {
            return;
        };
        let matched = state.windows.get(&data.window_id).is_some_and(|win| {
            win.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .frame_callback_received(data.callback_id)
        });
        if matched
            && state
                .redraw_flags
                .get(&data.window_id)
                .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            state.dispatched_events = true;
        }
    }
}

impl Dispatch<WlSurface, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &WlSurface,
        event: wl_surface::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let window_id = make_window_id(proxy);
        match event {
            wl_surface::Event::Enter { output } => {
                // Wake `AboutToWait` so output-presence hooks observe entry at scale 1 without resize.
                state.dispatched_events = true;
                let maybe_scale = if let Some(win) = state.windows.get(&window_id) {
                    let mut st = win.lock().unwrap();
                    if !st.entered_outputs.contains(&output) {
                        st.entered_outputs.push(output);
                    }
                    if !st.has_fractional_scale && st.preferred_buffer_scale.is_none() {
                        let monitors = state.monitors.lock().unwrap();
                        let max_s = st
                            .entered_outputs
                            .iter()
                            .filter_map(|o| monitors.iter().find(|m| m.wl_output == *o))
                            .map(|m| m.scale_factor)
                            .max()
                            .unwrap_or(1);
                        Some(f64::from(max_s))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(scale) = maybe_scale {
                    state.update_window_scale(window_id, scale);
                }
            }
            wl_surface::Event::Leave { output } => {
                // Wake `AboutToWait` so output-presence hooks observe leave without resize.
                state.dispatched_events = true;
                let maybe_scale = if let Some(win) = state.windows.get(&window_id) {
                    let mut st = win.lock().unwrap();
                    st.entered_outputs.retain(|o| *o != output);
                    if !st.has_fractional_scale
                        && st.preferred_buffer_scale.is_none()
                        && !st.entered_outputs.is_empty()
                    {
                        let monitors = state.monitors.lock().unwrap();
                        let max_s = st
                            .entered_outputs
                            .iter()
                            .filter_map(|o| monitors.iter().find(|m| m.wl_output == *o))
                            .map(|m| m.scale_factor)
                            .max()
                            .unwrap_or(1);
                        Some(f64::from(max_s))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(scale) = maybe_scale {
                    state.update_window_scale(window_id, scale);
                }
            }
            wl_surface::Event::PreferredBufferScale { factor } => {
                let apply = state.windows.get(&window_id).is_some_and(|w| {
                    let mut st = w.lock().unwrap();
                    st.preferred_buffer_scale = Some(factor.max(1));
                    !st.has_fractional_scale
                });
                if apply {
                    state.update_window_scale(window_id, f64::from(factor.max(1)));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgWmBase, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        proxy: &XdgWmBase,
        event: xdg_wm_base::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            proxy.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, WindowObjectData> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &XdgSurface,
        event: xdg_surface::Event,
        data: &WindowObjectData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let xdg_surface::Event::Configure { serial } = event else {
            return;
        };
        proxy.ack_configure(serial);
        let window_id = data.0;
        let Some(win) = state.windows.get(&window_id) else {
            return;
        };
        let (outcome, phys) = {
            let mut st = win.lock().unwrap();
            st.initial_configure_done = true;
            let outcome = st.apply_configure();
            if outcome.occluded == Some(false) {
                st.cancel_frame_callback();
            }
            let phys = logical_to_physical_rounded(st.size, st.scale_factor);
            (outcome, phys)
        };
        if let Some(occluded) = outcome.occluded {
            state.events_sink.push_window_event(WindowEvent::Occluded(occluded), window_id);
        }
        if outcome.resized {
            state.events_sink.push_resized_coalesced(phys, window_id);
        }
        if let Some(flag) = state.redraw_flags.get(&window_id) {
            flag.store(true, Ordering::Release);
        }
        state.dispatched_events = true;
    }
}

impl Dispatch<XdgToplevel, WindowObjectData> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &XdgToplevel,
        event: xdg_toplevel::Event,
        data: &WindowObjectData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let window_id = data.0;
        let Some(win) = state.windows.get(&window_id) else {
            return;
        };
        match event {
            xdg_toplevel::Event::Configure { width, height, states } => {
                let mut st = win.lock().unwrap();
                st.pending_configure.new_size = (
                    (width > 0).then_some(width as u32),
                    (height > 0).then_some(height as u32),
                );
                st.pending_configure.states = XdgWindowStates::from_xdg_bytes(&states);
            }
            xdg_toplevel::Event::ConfigureBounds { width, height } => {
                let mut st = win.lock().unwrap();
                st.pending_configure.suggested_bounds =
                    (width > 0 && height > 0).then_some((width as u32, height as u32));
            }
            xdg_toplevel::Event::WmCapabilities { capabilities } => {
                let mut st = win.lock().unwrap();
                st.pending_configure.capabilities = parse_wm_capabilities(&capabilities);
                st.pending_configure.has_capabilities = true;
            }
            xdg_toplevel::Event::Close => {
                state.events_sink.push_window_event(WindowEvent::CloseRequested, window_id);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZxdgDecorationManagerV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &ZxdgDecorationManagerV1,
        _event: zxdg_decoration_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgToplevelDecorationV1, WindowObjectData> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        data: &WindowObjectData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure { mode: WEnum::Value(mode) } = event {
            if let Some(win) = state.windows.get(&data.0) {
                win.lock().unwrap().pending_configure.decoration_mode = match mode {
                    ZxdgDecoMode::ServerSide => XdgDecorationMode::Server,
                    _ => XdgDecorationMode::Client,
                };
            }
        }
    }
}

impl Dispatch<WpFractionalScaleManagerV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WpFractionalScaleManagerV1,
        _event: wp_fractional_scale_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpFractionalScaleV1, WindowObjectData> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        data: &WindowObjectData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            if scale > 0 {
                if let Some(win) = state.windows.get(&data.0) {
                    win.lock().unwrap().has_fractional_scale = true;
                }
                state.update_window_scale(data.0, f64::from(scale) / 120.0);
            }
        }
    }
}

impl Dispatch<WpViewporter, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WpViewporter,
        _event: wp_viewporter::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpViewport, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WpViewport,
        _event: wp_viewport::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgActivationV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &XdgActivationV1,
        _event: xdg_activation_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgActivationTokenV1, ActivationTokenData> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        data: &ActivationTokenData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let xdg_activation_token_v1::Event::Done { token } = event else {
            return;
        };
        match data {
            ActivationTokenData::Request { window_id, serial } => {
                state.events_sink.push_window_event(
                    WindowEvent::ActivationTokenDone {
                        serial: *serial,
                        token: ActivationToken::from_raw(token),
                    },
                    *window_id,
                );
            }
            ActivationTokenData::Attention(surface) => {
                if let Some(act) = state.xdg_activation.as_ref() {
                    act.activate(token, surface);
                }
            }
        }
        proxy.destroy();
    }
}