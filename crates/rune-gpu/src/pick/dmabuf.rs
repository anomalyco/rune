use std::ffi::OsStr;

use rune_wayland::globals::{GlobalListContents, registry_queue_init};
use rune_wayland::protocol::wl_registry::WlRegistry;
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
use rune_wayland::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1};
use rune_wayland::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;

#[derive(Default)]
struct State {
    main: Option<Vec<u8>>,
    done: bool,
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &WlRegistry, _: <WlRegistry as Proxy>::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for State {
    fn event(_: &mut Self, _: &ZwpLinuxDmabufV1, _: <ZwpLinuxDmabufV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for State {
    fn event(state: &mut Self, _: &ZwpLinuxDmabufFeedbackV1, event: zwp_linux_dmabuf_feedback_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            zwp_linux_dmabuf_feedback_v1::Event::MainDevice { device } => state.main = Some(device),
            zwp_linux_dmabuf_feedback_v1::Event::Done => state.done = true,
            _ => {}
        }
    }
}

/// Returns whether it is safe to open a short-lived Wayland connection for the dmabuf probe.
///
/// `Connection::connect_to_env()` delegates to `wl_display_connect(NULL)` whenever
/// `WAYLAND_SOCKET` is set and non-empty, which consumes and unsets the inherited descriptor
/// intended for the main window (for example in embedded panel applets).
fn can_probe(wayland_display: Option<&OsStr>, wayland_socket: Option<&OsStr>) -> bool {
    let has_display = wayland_display.is_some_and(|v| !v.is_empty());
    let has_socket = wayland_socket.is_some_and(|v| !v.is_empty());
    has_display && !has_socket
}

/// The compositor's main device `dev_t`, from its default dmabuf feedback on a short-lived
/// connection of our own. None off Wayland, when `WAYLAND_SOCKET` is set, or before
/// `zwp_linux_dmabuf_v1` version 4. Version 6 stops sending the main device, so Rune binds at
/// most 5.
pub(super) fn main_device() -> Option<Vec<u8>> {
    let display = rune_core::env::var_os("WAYLAND_DISPLAY");
    let socket = rune_core::env::var_os("WAYLAND_SOCKET");
    if !can_probe(display.as_deref(), socket.as_deref()) {
        return None;
    }
    let conn = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn).ok()?;
    let dmabuf = globals.bind::<ZwpLinuxDmabufV1, _, _>(&queue.handle(), 4..=5, ()).ok()?;
    let feedback = dmabuf.get_default_feedback(&queue.handle(), ());
    let mut state = State::default();
    for _ in 0..4 {
        if state.done { break; }
        queue.roundtrip(&mut state).ok()?;
    }
    feedback.destroy();
    dmabuf.destroy();
    queue.flush().ok();
    state.main
}

#[cfg(test)]
#[path = "dmabuf_tests.rs"]
mod tests;
