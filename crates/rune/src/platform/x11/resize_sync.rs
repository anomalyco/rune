//! X11 EWMH §6.2 `_NET_WM_SYNC_REQUEST` resize synchronization helpers and post-present ack.
//!
//! Vendored winit probes XSync >= 3.0 at connection startup, creates a per-window XSync counter
//! (`_NET_WM_SYNC_REQUEST_COUNTER`) before mapping when available, advertises `_NET_WM_SYNC_REQUEST`
//! in `WM_PROTOCOLS`, pairs incoming `ClientMessage` sync requests with their following
//! `ConfigureNotify`, and destroys the counter on teardown. Rune calls [`ack_after_present`] right
//! after presenting a frame so the compositor receives the updated counter immediately once the
//! resized pixels are submitted, while vendored winit's end-of-turn safety net acknowledges any
//! configured request that did not present (same-size configure, minimized/occluded skip, or
//! non-compliant WM).

use crate::machine::Effects;

/// 64-bit signed XSync counter value split into its wire `(hi: i32, lo: u32)` halves
/// (X11 SYNC extension §2 / `x11rb::protocol::sync::Int64`).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct SyncCounterValue {
    pub(crate) hi: i32,
    pub(crate) lo: u32,
}

#[cfg_attr(not(test), allow(dead_code))]
impl SyncCounterValue {
    /// Constructs a counter value from its signed 64-bit integer value.
    #[inline]
    pub(crate) const fn from_i64(value: i64) -> Self {
        Self { hi: (value >> 32) as i32, lo: value as u32 }
    }

    /// Reconstructs the signed 64-bit counter value from `(hi, lo)`.
    #[inline]
    pub(crate) const fn to_i64(self) -> i64 {
        ((self.hi as i64) << 32) | (self.lo as i64)
    }

    /// Whether both halves are zero (illegal as a `_NET_WM_SYNC_REQUEST` counter value per
    /// EWMH §6.2).
    #[inline]
    pub(crate) const fn is_zero(self) -> bool {
        self.hi == 0 && self.lo == 0
    }
}

/// Decoded EWMH §6.2 `_NET_WM_SYNC_REQUEST` `ClientMessage` payload.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SyncRequest {
    pub(crate) timestamp: u32,
    pub(crate) value: SyncCounterValue,
}

/// Decodes a `WM_PROTOCOLS` / `_NET_WM_SYNC_REQUEST` `ClientMessage` (`format == 32`).
///
/// Extracts `timestamp` (`data.l[1]`), low 32 bits (`data.l[2]`), and high 32 bits (`data.l[3]`)
/// from Xlib's `c_long` array, preserving exact unsigned/signed 32-bit bit patterns even when
/// 64-bit Xlib sign-extends `data.l[2]` into `i64`. Returns `None` if the message is not a
/// format-32 `WM_PROTOCOLS` `_NET_WM_SYNC_REQUEST` or carries the illegal zero counter value.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn parse_sync_request_client_message(
    message_type: u32,
    wm_protocols: u32,
    format: i32,
    net_wm_sync_request: u32,
    data_longs: [i64; 5],
) -> Option<SyncRequest> {
    if message_type != wm_protocols || format != 32 {
        return None;
    }
    if (data_longs[0] as u32) != net_wm_sync_request {
        return None;
    }
    let timestamp = data_longs[1] as u32;
    let value = SyncCounterValue {
        hi: data_longs[3] as i32,
        lo: data_longs[2] as u32,
    };
    if value.is_zero() {
        return None;
    }
    Some(SyncRequest { timestamp, value })
}

/// Per-window `_NET_WM_SYNC_REQUEST` lifecycle matching vendored winit's `SyncRequestState`.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SyncState {
    #[default]
    Idle,
    /// `_NET_WM_SYNC_REQUEST` arrived; waiting for the paired `ConfigureNotify`.
    PendingConfigure {
        value: SyncCounterValue,
        waited_turn: bool,
    },
    /// `ConfigureNotify` arrived; ready to acknowledge right after presenting (or at turn end).
    ReadyToAck(SyncCounterValue),
}

/// Events fed into [`step`].
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncEvent {
    SyncRequest(SyncCounterValue),
    ConfigureNotify,
    Presented,
    TurnFinished,
}

/// Side effect emitted by [`step`].
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncEffect {
    SetCounter(SyncCounterValue),
}

/// Pure transition mirroring vendored winit's `UnownedWindow` sync counter transitions.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn step(state: &mut SyncState, event: SyncEvent) -> Effects<SyncEffect> {
    match (*state, event) {
        (_, SyncEvent::SyncRequest(value)) => {
            if value.is_zero() {
                return Effects::none();
            }
            *state = SyncState::PendingConfigure { value, waited_turn: false };
            Effects::none()
        }
        (SyncState::PendingConfigure { value, .. }, SyncEvent::ConfigureNotify) => {
            *state = SyncState::ReadyToAck(value);
            Effects::none()
        }
        (SyncState::Idle | SyncState::ReadyToAck(_), SyncEvent::ConfigureNotify) => Effects::none(),
        (SyncState::ReadyToAck(value), SyncEvent::Presented) => {
            *state = SyncState::Idle;
            Effects::one(SyncEffect::SetCounter(value))
        }
        (SyncState::Idle | SyncState::PendingConfigure { .. }, SyncEvent::Presented) => {
            Effects::none()
        }
        (SyncState::ReadyToAck(value), SyncEvent::TurnFinished) => {
            *state = SyncState::Idle;
            Effects::one(SyncEffect::SetCounter(value))
        }
        (SyncState::PendingConfigure { value, waited_turn: true }, SyncEvent::TurnFinished) => {
            *state = SyncState::Idle;
            Effects::one(SyncEffect::SetCounter(value))
        }
        (SyncState::PendingConfigure { value, waited_turn: false }, SyncEvent::TurnFinished) => {
            *state = SyncState::PendingConfigure { value, waited_turn: true };
            Effects::none()
        }
        (SyncState::Idle, SyncEvent::TurnFinished) => Effects::none(),
    }
}

/// Whether a resize event handler that redraws asynchronously (never drawing synchronously
/// inside `on_resized`) should stage the new size and defer `wgpu::Surface::configure`
/// (`vkCreateSwapchainKHR`) until `WindowFrame::acquire`.
///
/// Only live GPU-backed X11 windows defer here: CPU-first windows and windows between surfaces
/// during `Host::reattach` update `config` directly with zero GPU work, while Wayland, macOS,
/// and Windows keep their existing immediate-configure paths.
#[inline]
pub(crate) const fn should_defer_surface_configure(
    defer_x11: bool,
    has_surface: bool,
    has_gpu: bool,
) -> bool {
    defer_x11 && has_surface && has_gpu
}

/// Coalesced physical drawable extent waiting to configure an X11 window's GPU swap chain right
/// before `WindowFrame::acquire` instead of synchronously inside every `WindowEvent::Resized`.
///
/// Because X11 drains every queued `ConfigureNotify` in a turn before emitting a single
/// `RedrawRequested`, staging validated sizes here coalesces multi-event resize bursts into one
/// `vkCreateSwapchainKHR` per presented frame, cancels round-trip bursts (`A -> B -> A`) before
/// paint with zero swapchain recreations, and skips synchronous swapchain allocation while the
/// window is hidden, covered, or minimized. Under `_NET_WM_SYNC_REQUEST`, the WM still receives
/// its post-present counter update via [`ack_after_present`] once the matching frame presents.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PendingSurfaceResize {
    target: Option<(u32, u32)>,
}

impl PendingSurfaceResize {
    /// Returns the latest staged extent if one is pending, otherwise `configured`.
    #[inline]
    pub(crate) const fn effective(self, configured: (u32, u32)) -> (u32, u32) {
        match self.target {
            Some(size) => size,
            None => configured,
        }
    }

    /// Whether a staged size differs from the currently configured swap chain.
    #[inline]
    pub(crate) const fn is_pending(self) -> bool {
        self.target.is_some()
    }

    /// Records a validated non-zero physical size `next` (already clamped by `drawable_size`)
    /// relative to the currently configured swap-chain size `configured`.
    ///
    /// Returns `(changed, next)`, where `changed` is `true` whenever `next` differs from the
    /// previous effective size (`self.effective(configured)`). When `next == configured`, any
    /// pending resize is cleared so round-trip bursts (`A -> B -> A`) avoid reconfiguring while
    /// still reporting `changed == true` so the runtime viewport resets back to `A`.
    #[inline]
    pub(crate) fn stage(&mut self, configured: (u32, u32), next: (u32, u32)) -> (bool, (u32, u32)) {
        let prev = self.effective(configured);
        let changed = next != prev;
        self.target = (next != configured).then_some(next);
        (changed, next)
    }

    /// Consumes and returns any pending target size.
    #[inline]
    pub(crate) fn take(&mut self) -> Option<(u32, u32)> {
        self.target.take()
    }

    /// Discards any pending target size after a direct configure, surface replacement, or
    /// zero-sized minimize.
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.target = None;
    }
}

/// Acknowledges a configured X11 `_NET_WM_SYNC_REQUEST` right after presenting a frame by updating
/// `_NET_WM_SYNC_REQUEST_COUNTER` and flushing the XCB connection. Returns `true` if a pending
/// sync request was acknowledged; always `false` on Wayland or when XSync is unavailable.
#[cfg(x11)]
#[inline]
pub(crate) fn ack_after_present(window: &winit::window::Window) -> bool {
    winit::platform::x11::WindowExtX11::ack_sync_request(window)
}

#[cfg(test)]
#[path = "resize_sync_tests.rs"]
mod tests;