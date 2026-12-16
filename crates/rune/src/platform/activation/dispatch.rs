//! `wayland_client::Dispatch` impls for the activation queue's `QueueState`.

use rune_core::linux_wayland::protocol::wl_fixes::WlFixes;
use rune_core::linux_wayland::protocol::wl_registry::{self, WlRegistry};
use rune_core::linux_wayland::protocol::wl_seat::WlSeat;
use rune_core::linux_wayland::{Connection, Dispatch, Proxy, QueueHandle};
use rune_core::linux_wayland::xdg::activation::v1::client::xdg_activation_token_v1::{
    self, XdgActivationTokenV1,
};
use rune_core::linux_wayland::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

use super::{QueueState, TokenOwner, release_seat};

impl Dispatch<WlRegistry, ()> for QueueState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        match event {
            wl_registry::Event::Global { name, interface, version } => {
                if interface == XdgActivationV1::interface().name && version >= 1 {
                    state.activation_globals.push(name);
                } else if interface == WlSeat::interface().name {
                    state.seat_globals.insert(name, version);
                } else if interface == WlFixes::interface().name
                    && state.wl_fixes.is_none()
                    && version >= 1
                {
                    state.wl_fixes = Some(registry.bind::<WlFixes, _, _>(name, 1, qh, ()));
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.activation_globals.retain(|n| *n != name);
                if state.activation_global_name == Some(name) {
                    state.activation_global_name = None;
                }
                state.seat_globals.remove(&name);
                if let Some(seat) = state.seats.remove(&name) {
                    release_seat(conn, seat);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlFixes, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &WlFixes,
        _: <WlFixes as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, u32> for QueueState {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as Proxy>::Event,
        _: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgActivationV1, ()> for QueueState {
    fn event(
        _: &mut Self,
        _: &XdgActivationV1,
        _: <XdgActivationV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgActivationTokenV1, TokenOwner> for QueueState {
    fn event(
        state: &mut Self,
        _: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        owner: &TokenOwner,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        if let xdg_activation_token_v1::Event::Done { token } = event {
            match *owner {
                TokenOwner::Window(attempt) => state.completed_window.push((attempt, token)),
                TokenOwner::ExternalLink(attempt) => state.completed_links.push((attempt, token)),
                TokenOwner::Flash(attempt) => state.completed_flash_tokens.push((attempt, token)),
            }
        }
    }
}
