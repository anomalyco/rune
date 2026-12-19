//! A window's memory at rest. Between frames the renderer keeps what the next one may reuse:
//! spare layer targets (`render::layers`, up to 16 MiB) and `El::cache` textures no layer drew
//! last frame (up to the cache budget), which the screen on show doesn't use; and the scratch
//! targets of its layers, its backdrop copies and blur pyramid, and returned staging chunks (up to
//! 4 MiB), which each of its frames uses again.
//!
//! A window drawing continuously past [`SUSTAINED_TRIM_AFTER`] issues a periodic soft
//! [`RestEffect::TrimUnused`] on active wakes: it releases unused runtime caches and oversized
//! scratch buffers (`RuntimeCore::trim_unused`), runs the window's opt-in `App::on_active_trim`
//! callback (if registered), drops unshown `El::cache` textures past a short
//! frame grace, prunes emptied GPU image atlas pages, expires retained partial-damage textures
//! after 360 non-partial frames (`RetainedEvent::ActiveTrim`), and trims spare layer targets past
//! a 120-frame TTL down to a 4-target / 1 MiB SDR (2 MiB HDR) warm pool so menus and hovers stay
//! instant without hoarding stale targets forever.
//!
//! A window that has drawn nothing for [`REST_AFTER`] (or [`PRESSED_AFTER`] while the system says
//! memory is low) gives back all of the first kind (including every spare target).
//!
//! A window that can't be seen (hidden, minimised, covered whole) gives back both: the frame that
//! shows it again makes its targets afresh.
//!
//! Either way the runtime's caches go back to what the screen on show uses: text layouts the last
//! commit didn't use and their glyph runs (`TextSystem::rest`), images no element showed in the
//! last frame and the CPU copies of pages left empty (`ImageAtlas::rest`), dormant scene slots,
//! oversized node/paint/memo buffers, and companion thread-local caches (`RuntimeCore::rest`).
//! Then the app's `App::on_rest` runs, for its own caches.

use std::time::Duration;

use crate::machine::Effects;
use crate::time::Instant;

#[doc(hidden)] pub use rune_core::runtime_pods::rest::REST_AFTER;
/// The same while the system says memory is low.
#[doc(hidden)] pub const PRESSED_AFTER: Duration = Duration::from_secs(1);
/// How long continuous drawing may keep pushing [`REST_AFTER`] out before issuing one periodic
/// soft [`RestEffect::TrimUnused`] trim (aligned with `heap_trim::TRIM_MIN_GAP`).
#[doc(hidden)] pub const SUSTAINED_TRIM_AFTER: Duration = Duration::from_secs(30);
/// Upper-bound fallback when `now.checked_add(rest_after)` overflows (for example `Duration::MAX`).
const MAX_FALLBACK_REST_AFTER: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// What the renderer may hold that a rest gives back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Rest {
    /// Nothing: nothing drawn since the surface opened, or since it went out of sight.
    #[default]
    Rested,
    /// Drew; gives back what the screen doesn't use at `due` (unless it draws again first), or
    /// performs a soft unused-cache trim at `soft_due` during sustained animation.
    Drawing { due: Instant, soft_due: Instant },
    /// Gave that back; holds only what the screen on show draws into.
    Idle,
}

/// What happened to the window or overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RestEvent {
    /// A frame reached the screen at `now`; `low` is the system saying memory is low.
    Drew { now: Instant, low: bool },
    /// An ambient-only frame (such as a paced loop or animated icon with no commit, input, scroll,
    /// or non-ambient animation) reached the screen at `now`; `low` is the system saying memory
    /// is low. Unlike [`Self::Drew`], it neither pushes an armed [`Rest::Drawing`] idle deadline
    /// forward nor exits [`Rest::Idle`], so [`Self::Woke`] still emits
    /// [`RestEffect::GiveBackUnused`] once at `due`.
    AmbientDrew { now: Instant, low: bool },
    /// Checks only `soft_due` for sustained drawing ([`RestEffect::TrimUnused`]) right after a
    /// draw without transitioning to [`Rest::Idle`], even when `rest_after` is [`Duration::ZERO`].
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    CheckSustainedTrim { now: Instant },
    /// Hidden, minimised, or covered whole.
    Unseen,
    /// The loop woke at `now`.
    Woke { now: Instant },
}

/// What a transition asks for (`Host::trim_unused` / `Host::give_back` and `OverlayCore::trim_unused` / `OverlayCore::give_back`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RestEffect {
    /// Periodic soft trim during sustained active drawing (`RuntimeCore::trim_unused`, opt-in
    /// `App::on_active_trim`, `Renderer::trim_unused` keeping a 4-target / 1 MiB SDR (2 MiB HDR) warm spare layer pool and expiring stale retained damage, and
    /// guarded heap trim); preserves warm-switch caches, skips thread-local rest hooks,
    /// rewind-tape compaction, and `App::on_rest` so animations keep running smoothly.
    TrimUnused,
    /// What the screen on show doesn't use (runtime caches, `App::on_rest`, and renderer pools).
    GiveBackUnused,
    /// Everything the renderer keeps between frames.
    GiveBackAll,
}

impl Rest {
    /// When the loop must wake to give back.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn deadline(self) -> Option<Instant> {
        match self {
            Rest::Drawing { due, .. } => Some(due),
            Rest::Rested | Rest::Idle => None,
        }
    }

    /// Event-loop wake deadline for idle rest, omitted while an external pacer (display link or
    /// swap-chain slot wait) is already waking the loop every frame.
    ///
    /// Once the window is settled idle (`idle == true`), no further frames will reprogram the OS
    /// wait timer before rest, so this returns the exact `due` (`t_last_draw + REST_AFTER`)
    /// instead of rounding upward by up to an extra second. While unpaced and still actively
    /// drawing (`!paced && !idle`), 1-second upward quantization anchored at `soft_due` keeps
    /// `ControlFlow::WaitUntil` constant across up to a full second of frames instead of
    /// reprogramming the OS timer (`CFRunLoopTimerSetNextFireDate` / Win32 timer) on every draw
    /// (except when the remaining wait is at most [`PRESSED_AFTER`], so low-memory rest never
    /// waits an extra second).
    ///
    /// While `paced` is true, active frames still step `RestEvent::Woke` each turn so
    /// [`RestEffect::TrimUnused`] (`SUSTAINED_TRIM_AFTER`) continues firing on schedule, and the
    /// remaining idle deadline arms automatically the turn pacing stops.
    #[doc(hidden)] pub fn wake_deadline(self, paced: bool, idle: bool, now: Instant) -> Option<Instant> {
        if paced {
            return None;
        }
        match self {
            Rest::Drawing { due, soft_due } => {
                if idle || due.saturating_duration_since(now) <= PRESSED_AFTER {
                    Some(due)
                } else {
                    Some(quantize_due(due, soft_due))
                }
            }
            Rest::Rested | Rest::Idle => None,
        }
    }
}

/// Rounds `due` upward to the next whole-second grid point anchored at `anchor`, preserving
/// `due <= result < due + 1s`.
fn quantize_due(due: Instant, anchor: Instant) -> Instant {
    if due <= anchor {
        let d = anchor.saturating_duration_since(due);
        let floored = Duration::from_secs(d.as_secs());
        anchor.checked_sub(floored).unwrap_or(due)
    } else {
        let d = due.saturating_duration_since(anchor);
        let ceiled = Duration::from_secs(
            d.as_secs().saturating_add(u64::from(d.subsec_nanos() != 0)),
        );
        anchor.checked_add(ceiled).unwrap_or(due)
    }
}

/// Computes a monotonic rest deadline without panicking or expiring early on extreme durations.
fn compute_rest_deadline(now: Instant, delay: Duration) -> Instant {
    now.checked_add(delay)
        .or_else(|| now.checked_add(MAX_FALLBACK_REST_AFTER))
        .unwrap_or(now)
}

/// The one transition, using the default [`REST_AFTER`] idle delay.
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn step(state: &mut Rest, event: RestEvent) -> Effects<RestEffect> {
    step_with_delay(state, event, REST_AFTER)
}

/// Ordered post-draw events (`Drew`, then `CheckSustainedTrim`) for the end of an active frame.
/// Stepping `Drew` first refreshes `due` so a slow frame or delayed rAF arriving at or past `due`
/// does not emit [`RestEffect::GiveBackUnused`], while preserving `soft_due` so the trailing
/// `CheckSustainedTrim` still emits [`RestEffect::TrimUnused`] once `now >= soft_due` without
/// transitioning to [`Rest::Idle`] even when `rest_after` is [`Duration::ZERO`] (a subsequent
/// [`RestEvent::Woke`] at `now >= due` still emits [`RestEffect::GiveBackUnused`]).
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn after_draw_events(now: Instant, low: bool) -> [RestEvent; 2] {
    [RestEvent::Drew { now, low }, RestEvent::CheckSustainedTrim { now }]
}

/// The one transition with a per-surface `rest_after` idle delay. A drawn frame sets the idle
/// deadline afresh while keeping the sustained animation trim deadline (clamping to
/// `PRESSED_AFTER.min(rest_after)` under low-memory pressure); an ambient-only draw arms the
/// deadline from `Rested`, leaves an active `Drawing` deadline unextended (only tightening it to
/// `PRESSED_AFTER.min(rest_after)` under low-memory pressure), and leaves `Idle` unchanged; the
/// idle deadline passing gives
/// back what the screen doesn't use and rests; the sustained deadline passing on an active loop
/// wake trims unused caches once and re-arms for another [`SUSTAINED_TRIM_AFTER`]; going out of
/// sight gives back everything, once.
#[doc(hidden)] pub fn step_with_delay(
    state: &mut Rest,
    event: RestEvent,
    rest_after: Duration,
) -> Effects<RestEffect> {
    use RestEvent as E;
    match (*state, event) {
        (prev, E::Drew { now, low }) => {
            let delay = if low { PRESSED_AFTER.min(rest_after) } else { rest_after };
            let due = compute_rest_deadline(now, delay);
            let soft_due = match prev {
                Rest::Drawing { soft_due, .. } => soft_due,
                Rest::Rested | Rest::Idle => now + SUSTAINED_TRIM_AFTER,
            };
            *state = Rest::Drawing { due, soft_due };
            Effects::none()
        }
        (Rest::Rested, E::AmbientDrew { now, low }) => {
            let delay = if low {
                PRESSED_AFTER.min(rest_after)
            } else {
                rest_after
            };
            let due = compute_rest_deadline(now, delay);
            *state = Rest::Drawing {
                due,
                soft_due: now + SUSTAINED_TRIM_AFTER,
            };
            Effects::none()
        }
        (Rest::Drawing { due, soft_due }, E::AmbientDrew { now, low }) => {
            if low {
                let pressed_due = compute_rest_deadline(now, PRESSED_AFTER.min(rest_after));
                *state = Rest::Drawing {
                    due: due.min(pressed_due),
                    soft_due,
                };
            }
            Effects::none()
        }
        (Rest::Idle, E::AmbientDrew { .. }) => Effects::none(),
        (Rest::Drawing { due, .. }, E::Woke { now }) if now >= due => {
            *state = Rest::Idle;
            Effects::one(RestEffect::GiveBackUnused)
        }
        (Rest::Drawing { due, soft_due }, E::Woke { now } | E::CheckSustainedTrim { now })
            if now >= soft_due =>
        {
            *state = Rest::Drawing { due, soft_due: now + SUSTAINED_TRIM_AFTER };
            Effects::one(RestEffect::TrimUnused)
        }
        (Rest::Drawing { .. } | Rest::Idle, E::Unseen) => {
            *state = Rest::Rested;
            Effects::one(RestEffect::GiveBackAll)
        }
        (
            Rest::Drawing { .. } | Rest::Idle | Rest::Rested,
            E::Woke { .. } | E::CheckSustainedTrim { .. },
        )
        | (Rest::Rested, E::Unseen) => Effects::none(),
    }
}

/// Whether the operating system currently reports low memory or memory pressure (macOS
/// `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE`, Linux `/proc/pressure/memory` & `/proc/meminfo` /
/// cgroup v2 limits, and Windows `LowMemoryResourceNotification`).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn low_memory() -> bool {
    crate::platform::memory_pressure::low_memory()
}
/// Whether `give_back(false)` (visible idle rest after [`REST_AFTER`]) should issue one
/// non-blocking `Device::poll(Poll)` before trimming renderer caches.
///
/// Always `true` on macOS: Metal retains each presented frame's `MTLCommandBuffer`,
/// `CAMetalDrawable` (IOSurface), and `Keep` texture/buffer references in its retire queue
/// until the next submit or poll, and polling on macOS is a non-blocking shared-event read
/// with no DX12 post-poll penalty. Elsewhere, poll only when recyclable oversized staging
/// chunks are in flight (avoiding the 4–9 ms Intel Iris Xe DX12 post-poll cost).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const fn should_poll_on_idle_rest(is_macos: bool, oversized_in_flight: bool) -> bool {
    is_macos || oversized_in_flight
}

/// Whether `give_back(false)` or `trim_unused` should issue one non-blocking
/// `Device::poll(Poll)` *after* trimming renderer caches so dropped GPU textures and buffers
/// enter `wgpu-core`'s `LifetimeTracker::triage_submissions` (and `gpu-allocator` block release)
/// immediately on any DX12 or Vulkan adapter (Intel, NVIDIA, AMD, software) without adding polls
/// on Metal/GL/WebGPU or on empty rests / no-op trims where `dropped_resources == false`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const fn should_poll_after_resource_drop(
    backend: rune_gpu::Backend,
    _vendor: u32,
    dropped_resources: bool,
) -> bool {
    matches!(backend, rune_gpu::Backend::Dx12 | rune_gpu::Backend::Vulkan) && dropped_resources
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use super::heap_trim::{
    maybe_trim_heap, maybe_trim_heap_post_compile, set_trim_c_heap as set_c_heap_trim_enabled,
    set_trim_enabled as set_heap_trim_enabled,
};
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use super::heap_trim::note_active_frame_at;
