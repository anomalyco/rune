use std::ffi::OsStr;

use rune_wayland::globals::{GlobalListContents, registry_queue_init};
use rune_wayland::protocol::wl_registry::WlRegistry;
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
use rune_wayland::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_feedback_v1::{
    self, TrancheFlags, ZwpLinuxDmabufFeedbackV1,
};
use rune_wayland::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;

/// Upper bound on distinct `sampling` tranche `dev_t` entries retained from one feedback batch.
const MAX_SAMPLING_DEVICES: usize = 16;

/// Raw `dev_t` payloads received from `zwp_linux_dmabuf_feedback_v1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RawFeedback {
    /// Bound `zwp_linux_dmabuf_v1` protocol version (`4..=6`).
    pub(super) version: u32,
    /// `main_device` payload (sent on versions 4 and 5; omitted on version 6+).
    pub(super) main: Option<Vec<u8>>,
    /// `tranche_target_device` payloads for tranches carrying `TrancheFlags::Sampling`, in
    /// descending preference order (populated on version 6+).
    pub(super) sampling: Vec<Vec<u8>>,
}

#[derive(Default)]
struct PendingBatch {
    main: Option<Vec<u8>>,
    sampling: Vec<Vec<u8>>,
    tranche_device: Option<Vec<u8>>,
    tranche_flags: TrancheFlags,
}

#[derive(Default)]
struct State {
    version: u32,
    pending: PendingBatch,
    committed: Option<RawFeedback>,
}

impl State {
    fn new(version: u32) -> Self {
        Self { version, ..Self::default() }
    }

    fn apply_event(&mut self, event: zwp_linux_dmabuf_feedback_v1::Event) {
        use zwp_linux_dmabuf_feedback_v1::Event;
        match event {
            Event::MainDevice { device } => self.pending.main = Some(device),
            Event::TrancheTargetDevice { device } => self.pending.tranche_device = Some(device),
            Event::TrancheFlags { flags } => {
                // Truncate unknown future bits so `Sampling` stays recognized alongside `Scanout`
                // or newer flags.
                self.pending.tranche_flags = TrancheFlags::from_bits_truncate(u32::from(flags));
            }
            Event::TrancheDone => {
                let device = self.pending.tranche_device.take();
                let flags = std::mem::take(&mut self.pending.tranche_flags);
                if self.version >= 6
                    && flags.contains(TrancheFlags::Sampling)
                    && let Some(device) = device
                    && self.pending.sampling.len() < MAX_SAMPLING_DEVICES
                    && !self.pending.sampling.contains(&device)
                {
                    self.pending.sampling.push(device);
                }
            }
            Event::Done => {
                let batch = std::mem::take(&mut self.pending);
                self.committed = Some(RawFeedback {
                    version: self.version,
                    main: batch.main,
                    sampling: batch.sampling,
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &WlRegistry, _: <WlRegistry as Proxy>::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for State {
    fn event(_: &mut Self, _: &ZwpLinuxDmabufV1, _: <ZwpLinuxDmabufV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for State {
    fn event(state: &mut Self, _: &ZwpLinuxDmabufFeedbackV1, event: zwp_linux_dmabuf_feedback_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        state.apply_event(event);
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

/// The compositor's default dmabuf feedback on a short-lived connection of our own. `None` off
/// Wayland, when `WAYLAND_SOCKET` is set, before `zwp_linux_dmabuf_v1` version 4, or when no
/// complete feedback batch (`done`) arrives.
///
/// Binds up to version 6: versions 4 and 5 report `main_device`, while version 6 drops
/// `main_device` and advertises sampling-capable devices via tranches with the `sampling` flag in
/// descending preference order.
pub(super) fn default_feedback() -> Option<RawFeedback> {
    let display = rune_core::env::var_os("WAYLAND_DISPLAY");
    let socket = rune_core::env::var_os("WAYLAND_SOCKET");
    if !can_probe(display.as_deref(), socket.as_deref()) {
        return None;
    }
    let conn = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn).ok()?;
    let dmabuf = globals.bind::<ZwpLinuxDmabufV1, _, _>(&queue.handle(), 4..=6, ()).ok()?;
    let version = dmabuf.version();
    let feedback = dmabuf.get_default_feedback(&queue.handle(), ());
    let mut state = State::new(version);
    for _ in 0..4 {
        if state.committed.is_some() { break; }
        queue.roundtrip(&mut state).ok()?;
    }
    feedback.destroy();
    dmabuf.destroy();
    queue.flush().ok();
    state.committed
}

#[cfg(test)]
#[path = "dmabuf_tests.rs"]
mod tests;
