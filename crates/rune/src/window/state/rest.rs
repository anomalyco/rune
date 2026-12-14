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

/// How long a window or overlay draws nothing before it gives back what its screen doesn't use.
pub(crate) const REST_AFTER: Duration = Duration::from_secs(2);
/// The same while the system says memory is low.
pub(crate) const PRESSED_AFTER: Duration = Duration::from_secs(1);
/// How long continuous drawing may keep pushing [`REST_AFTER`] out before issuing one periodic
/// soft [`RestEffect::TrimUnused`] trim (aligned with `heap_trim::TRIM_MIN_GAP`).
pub(crate) const SUSTAINED_TRIM_AFTER: Duration = Duration::from_secs(30);

/// What the renderer may hold that a rest gives back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Rest {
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
pub(crate) enum RestEvent {
    /// A frame reached the screen at `now`; `low` is the system saying memory is low.
    Drew { now: Instant, low: bool },
    /// Hidden, minimised, or covered whole.
    Unseen,
    /// The loop woke at `now`.
    Woke { now: Instant },
}

/// What a transition asks for (`Host::trim_unused` / `Host::give_back` and `OverlayCore::trim_unused` / `OverlayCore::give_back`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestEffect {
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
    pub(crate) fn deadline(self) -> Option<Instant> {
        match self {
            Rest::Drawing { due, .. } => Some(due),
            Rest::Rested | Rest::Idle => None,
        }
    }

    /// Event-loop wake deadline for idle rest, omitted while an external pacer (display link or
    /// swap-chain slot wait) is already waking the loop every frame, and quantized upward to
    /// 1-second steps anchored at `soft_due` while unpaced (except when the remaining wait is at
    /// most [`PRESSED_AFTER`], so low-memory rest never waits an extra second).
    ///
    /// While `paced` is true, active frames still step `RestEvent::Woke` each turn so
    /// [`RestEffect::TrimUnused`] (`SUSTAINED_TRIM_AFTER`) continues firing on schedule, and the
    /// remaining idle deadline arms automatically the turn pacing stops. While unpaced, 1-second
    /// quantization keeps `ControlFlow::WaitUntil` constant across up to a full second of frames
    /// instead of reprogramming the OS wait timer (`CFRunLoopTimerSetNextFireDate` / Win32 timer)
    /// on every draw.
    pub(crate) fn wake_deadline(self, paced: bool, now: Instant) -> Option<Instant> {
        if paced {
            return None;
        }
        match self {
            Rest::Drawing { due, soft_due } => {
                if due.saturating_duration_since(now) <= PRESSED_AFTER {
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
        anchor + ceiled
    }
}

/// The one transition. A drawn frame sets the idle deadline afresh while keeping the sustained
/// animation trim deadline; the idle deadline passing gives back what the screen doesn't use and
/// rests; the sustained deadline passing on an active loop wake trims unused caches once and
/// re-arms for another [`SUSTAINED_TRIM_AFTER`]; going out of sight gives back everything, once.
pub(crate) fn step(state: &mut Rest, event: RestEvent) -> Effects<RestEffect> {
    use RestEvent as E;
    match (*state, event) {
        (prev, E::Drew { now, low }) => {
            let due = now + if low { PRESSED_AFTER } else { REST_AFTER };
            let soft_due = match prev {
                Rest::Drawing { soft_due, .. } => soft_due,
                Rest::Rested | Rest::Idle => now + SUSTAINED_TRIM_AFTER,
            };
            *state = Rest::Drawing { due, soft_due };
            Effects::none()
        }
        (Rest::Drawing { due, .. }, E::Woke { now }) if now >= due => {
            *state = Rest::Idle;
            Effects::one(RestEffect::GiveBackUnused)
        }
        (Rest::Drawing { due, soft_due }, E::Woke { now }) if now >= soft_due => {
            *state = Rest::Drawing { due, soft_due: now + SUSTAINED_TRIM_AFTER };
            Effects::one(RestEffect::TrimUnused)
        }
        (Rest::Drawing { .. } | Rest::Idle, E::Unseen) => {
            *state = Rest::Rested;
            Effects::one(RestEffect::GiveBackAll)
        }
        (Rest::Drawing { .. } | Rest::Idle | Rest::Rested, E::Woke { .. }) | (Rest::Rested, E::Unseen) => Effects::none(),
    }
}

/// Whether the operating system currently reports low memory or memory pressure (macOS
/// `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE`, Linux `/proc/pressure/memory` & `/proc/meminfo` /
/// cgroup v2 limits, and Windows `LowMemoryResourceNotification`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn low_memory() -> bool {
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
pub(crate) const fn should_poll_on_idle_rest(is_macos: bool, oversized_in_flight: bool) -> bool {
    is_macos || oversized_in_flight
}

/// Whether `give_back(false)` or `trim_unused` should issue one non-blocking
/// `Device::poll(Poll)` *after* trimming renderer caches so dropped GPU textures and buffers
/// enter `wgpu-core`'s `LifetimeTracker::triage_submissions` (and `gpu-allocator` block release)
/// immediately on any DX12 or Vulkan adapter (Intel, NVIDIA, AMD, software) without adding polls
/// on Metal/GL/WebGPU or on empty rests / no-op trims where `dropped_resources == false`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const fn should_poll_after_resource_drop(
    backend: wgpu::Backend,
    _vendor: u32,
    dropped_resources: bool,
) -> bool {
    matches!(backend, wgpu::Backend::Dx12 | wgpu::Backend::Vulkan) && dropped_resources
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use super::heap_trim::{
    maybe_trim_heap, maybe_trim_heap_post_compile, set_trim_c_heap as set_c_heap_trim_enabled,
    set_trim_enabled as set_heap_trim_enabled,
};
#[cfg(target_os = "macos")]
pub(crate) use super::heap_trim::note_active_frame_at;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{REST_AFTER, Rest, RestEffect, RestEvent, SUSTAINED_TRIM_AFTER, step};

    #[test]
    fn sustained_animation_emits_periodic_soft_give_back_every_30s() {
        let t0 = crate::time::now();
        let mut state = Rest::default();
        assert!(step(&mut state, RestEvent::Drew { now: t0, low: false }).is_empty());

        // Continuous drawing every 1 s keeps resetting the 2 s idle timer, never going Idle.
        let mut trims = Vec::new();
        for sec in 1..=95 {
            let now = t0 + Duration::from_secs(sec);
            let eff: Vec<_> = step(&mut state, RestEvent::Woke { now }).into_iter().collect();
            if !eff.is_empty() {
                assert_eq!(eff, vec![RestEffect::TrimUnused], "sustained trim must emit TrimUnused, not GiveBackUnused");
                assert!(matches!(state, Rest::Drawing { .. }), "soft trim stays Drawing");
                trims.push(sec);
            }
            assert!(step(&mut state, RestEvent::Drew { now, low: false }).is_empty());
        }
        assert_eq!(trims, vec![30, 60, 90], "soft trim fires once every SUSTAINED_TRIM_AFTER");

        // Stopping animation transitions to Idle after REST_AFTER with no periodic idle timer.
        let idle_at = t0 + Duration::from_secs(95) + REST_AFTER;
        assert_eq!(
            step(&mut state, RestEvent::Woke { now: idle_at }).into_iter().collect::<Vec<_>>(),
            vec![RestEffect::GiveBackUnused],
        );
        assert_eq!(state, Rest::Idle);
        assert_eq!(state.deadline(), None);
        assert!(step(&mut state, RestEvent::Woke { now: idle_at + SUSTAINED_TRIM_AFTER * 2 }).is_empty());
    }

    #[test]
    fn unseen_and_sleep_jump_reset_sustained_trim_cleanly() {
        let t0 = crate::time::now();
        let mut state = Rest::default();
        assert!(step(&mut state, RestEvent::Drew { now: t0, low: false }).is_empty());
        assert!(step(&mut state, RestEvent::Drew { now: t0 + Duration::from_secs(20), low: false }).is_empty());

        // Going unseen drops everything and clears the sustained clock.
        assert_eq!(
            step(&mut state, RestEvent::Unseen).into_iter().collect::<Vec<_>>(),
            vec![RestEffect::GiveBackAll],
        );
        let resume = t0 + Duration::from_secs(29);
        assert!(step(&mut state, RestEvent::Drew { now: resume, low: false }).is_empty());
        assert!(step(&mut state, RestEvent::Woke { now: t0 + SUSTAINED_TRIM_AFTER }).is_empty());

        // Jumping past both due and soft_due transitions directly to Idle with one effect.
        assert_eq!(
            step(&mut state, RestEvent::Woke { now: resume + SUSTAINED_TRIM_AFTER + REST_AFTER })
                .into_iter()
                .collect::<Vec<_>>(),
            vec![RestEffect::GiveBackUnused],
        );
        assert_eq!(state, Rest::Idle);
    }

    #[test]
    fn continuous_120hz_drawing_emits_trim_unused_on_interval_and_respects_min_gap() {
        let t0 = crate::time::now();
        let mut state = Rest::default();
        assert!(step(&mut state, RestEvent::Drew { now: t0, low: false }).is_empty());

        let frame_step = Duration::from_micros(8_333);
        let total = SUSTAINED_TRIM_AFTER * 3 + Duration::from_secs(5);
        let mut elapsed = Duration::ZERO;
        let mut trim_times = Vec::new();
        while elapsed < total {
            elapsed += frame_step;
            let now = t0 + elapsed;
            let eff: Vec<_> = step(&mut state, RestEvent::Woke { now }).into_iter().collect();
            if !eff.is_empty() {
                assert_eq!(eff, vec![RestEffect::TrimUnused]);
                assert!(matches!(state, Rest::Drawing { .. }));
                if let Some(&prev) = trim_times.last() {
                    assert!(
                        now.saturating_duration_since(prev) >= SUSTAINED_TRIM_AFTER,
                        "consecutive active trims must respect SUSTAINED_TRIM_AFTER gap",
                    );
                }
                trim_times.push(now);
                // Extra sub-frame wakes right after a trim must not re-fire.
                assert!(step(&mut state, RestEvent::Woke { now: now + Duration::from_millis(1) }).is_empty());
            }
            assert!(step(&mut state, RestEvent::Drew { now, low: false }).is_empty());
        }
        assert_eq!(trim_times.len(), 3, "expected 3 soft trims across 95 s at 120 Hz");

        // Stopping animation triggers a single real idle rest and resets the sustained timer.
        let idle_at = t0 + elapsed + REST_AFTER;
        assert_eq!(
            step(&mut state, RestEvent::Woke { now: idle_at }).into_iter().collect::<Vec<_>>(),
            vec![RestEffect::GiveBackUnused],
        );
        assert_eq!(state, Rest::Idle);
        assert_eq!(state.deadline(), None);

        // Resuming starts a fresh SUSTAINED_TRIM_AFTER window while drawing keeps due sliding.
        let resume = idle_at + Duration::from_secs(10);
        assert!(step(&mut state, RestEvent::Drew { now: resume, low: false }).is_empty());
        for sec in 1..30 {
            let t = resume + Duration::from_secs(sec);
            assert!(step(&mut state, RestEvent::Woke { now: t }).is_empty());
            assert!(step(&mut state, RestEvent::Drew { now: t, low: false }).is_empty());
        }
        assert!(
            step(&mut state, RestEvent::Woke { now: resume + SUSTAINED_TRIM_AFTER - Duration::from_millis(1) })
                .is_empty()
        );
        assert_eq!(
            step(&mut state, RestEvent::Woke { now: resume + SUSTAINED_TRIM_AFTER })
                .into_iter()
                .collect::<Vec<_>>(),
            vec![RestEffect::TrimUnused],
        );
    }

    #[test]
    fn low_memory_continuous_drawing_keeps_sustained_trim_cadence_and_rests_at_pressed_after() {
        use super::PRESSED_AFTER;

        let t0 = crate::time::now();
        let mut state = Rest::default();
        assert!(step(&mut state, RestEvent::Drew { now: t0, low: true }).is_empty());

        // Drawing every 200 ms under low-memory pressure keeps pushing the 1 s deadline out
        // without thrashing trims every PRESSED_AFTER.
        let mut trims = 0usize;
        let mut elapsed = Duration::ZERO;
        while elapsed < Duration::from_secs(65) {
            elapsed += Duration::from_millis(200);
            let now = t0 + elapsed;
            let eff: Vec<_> = step(&mut state, RestEvent::Woke { now }).into_iter().collect();
            if !eff.is_empty() {
                assert_eq!(eff, vec![RestEffect::TrimUnused]);
                trims += 1;
            }
            assert!(step(&mut state, RestEvent::Drew { now, low: true }).is_empty());
        }
        assert_eq!(trims, 2, "low memory during sustained drawing still trims every 30 s");

        // Once drawing stops under low memory, idle rest fires at PRESSED_AFTER.
        let last = t0 + elapsed;
        assert_eq!(state.deadline(), Some(last + PRESSED_AFTER));
        assert_eq!(
            step(&mut state, RestEvent::Woke { now: last + PRESSED_AFTER }).into_iter().collect::<Vec<_>>(),
            vec![RestEffect::GiveBackUnused],
        );
        assert_eq!(state, Rest::Idle);
        assert_eq!(state.deadline(), None);
    }

    #[test]
    fn wake_deadline_suppressed_while_paced_and_restored_when_unpaced_with_sustained_trim() {
        let t0 = crate::time::now();
        let mut state = Rest::default();
        assert_eq!(state.wake_deadline(false, t0), None);
        assert_eq!(state.wake_deadline(true, t0), None);

        assert!(step(&mut state, RestEvent::Drew { now: t0, low: false }).is_empty());
        assert_eq!(state.wake_deadline(true, t0), None, "paced window omits sliding rest timer");
        assert_eq!(state.wake_deadline(false, t0), Some(t0 + REST_AFTER));

        // 35 s of 120 Hz paced drawing keeps wake_deadline(true) == None while still firing
        // TrimUnused at SUSTAINED_TRIM_AFTER via active Woke turns.
        let frame_step = Duration::from_micros(8_333);
        let mut elapsed = Duration::ZERO;
        let mut trims = 0usize;
        while elapsed < Duration::from_secs(35) {
            elapsed += frame_step;
            let now = t0 + elapsed;
            let eff: Vec<_> = step(&mut state, RestEvent::Woke { now }).into_iter().collect();
            if !eff.is_empty() {
                assert_eq!(eff, vec![RestEffect::TrimUnused]);
                trims += 1;
            }
            assert!(step(&mut state, RestEvent::Drew { now, low: false }).is_empty());
            assert_eq!(state.wake_deadline(true, now), None);
        }
        assert_eq!(trims, 1, "sustained TrimUnused still fires while paced");

        // The instant pacing stops, wake_deadline(false) arms the remaining idle rest deadline.
        let stop = t0 + elapsed;
        let exact_due = state.deadline().expect("drawing deadline");
        let armed = state.wake_deadline(false, stop).expect("unpaced wake deadline");
        assert!(armed >= exact_due, "quantized deadline must never fire early");
        assert!(
            armed.saturating_duration_since(exact_due) < Duration::from_secs(1),
            "quantized deadline must stay within 1 s of exact due",
        );

        // Waking at the armed deadline transitions directly to Idle in one wake.
        assert_eq!(
            step(&mut state, RestEvent::Woke { now: armed }).into_iter().collect::<Vec<_>>(),
            vec![RestEffect::GiveBackUnused],
        );
        assert_eq!(state, Rest::Idle);
        assert_eq!(state.wake_deadline(false, armed), None);
        assert_eq!(state.wake_deadline(true, armed), None);
    }

    #[test]
    fn unpaced_wake_deadline_quantizes_to_stable_one_second_steps_and_keeps_low_memory_exact() {
        use super::PRESSED_AFTER;

        let t0 = crate::time::now();
        let mut state = Rest::default();
        assert!(step(&mut state, RestEvent::Drew { now: t0, low: false }).is_empty());

        // Across 120 frames in (t0, t0 + 1s], wake_deadline(false) stays constant instead of
        // reprogramming the OS wait timer every frame.
        let mut distinct = Vec::new();
        for frame in 1..=120u64 {
            let now = t0 + Duration::from_millis(frame * 8);
            assert!(step(&mut state, RestEvent::Drew { now, low: false }).is_empty());
            let exact = state.deadline().expect("drawing deadline");
            let wake = state.wake_deadline(false, now).expect("unpaced wake deadline");
            assert!(wake >= exact);
            assert!(wake.saturating_duration_since(exact) < Duration::from_secs(1));
            if distinct.last() != Some(&wake) {
                distinct.push(wake);
            }
        }
        assert_eq!(
            distinct.len(),
            1,
            "all frames within one second must share one WaitUntil deadline",
        );

        // Also exercise the due > soft_due branch (29 s of drawing pushes due past 30 s anchor).
        let late = t0 + Duration::from_secs(29);
        let mut late_distinct = Vec::new();
        for frame in 1..=60u64 {
            let now = late + Duration::from_millis(frame * 16);
            assert!(step(&mut state, RestEvent::Drew { now, low: false }).is_empty());
            let exact = state.deadline().expect("late drawing deadline");
            let wake = state.wake_deadline(false, now).expect("late unpaced wake deadline");
            assert!(wake >= exact);
            assert!(wake.saturating_duration_since(exact) < Duration::from_secs(1));
            if late_distinct.last() != Some(&wake) {
                late_distinct.push(wake);
            }
        }
        assert_eq!(
            late_distinct.len(),
            1,
            "frames past soft_due within one second must also share one deadline",
        );

        // Under low-memory pressure (PRESSED_AFTER), wake_deadline skips upward quantization so
        // memory reclamation never waits an extra second.
        let pressed_at = late + Duration::from_millis(1234);
        assert!(step(&mut state, RestEvent::Drew { now: pressed_at, low: true }).is_empty());
        assert_eq!(
            state.wake_deadline(false, pressed_at),
            Some(pressed_at + PRESSED_AFTER),
            "low-memory deadline must remain exact",
        );
    }

    #[test]
    fn should_poll_after_resource_drop_polls_on_any_dx12_or_vulkan_vendor_when_resources_dropped() {
        use super::should_poll_after_resource_drop;
        let intel = rune_gpu::present_policy::INTEL_VENDOR_ID;
        let nvidia = 0x10DE_u32;
        let amd = 0x1002_u32;
        for backend in [wgpu::Backend::Dx12, wgpu::Backend::Vulkan] {
            for vendor in [intel, nvidia, amd, 0x1414, 0] {
                assert!(
                    should_poll_after_resource_drop(backend, vendor, true),
                    "{backend:?} vendor {vendor:#x} must poll after dropping GPU resources",
                );
                assert!(
                    !should_poll_after_resource_drop(backend, vendor, false),
                    "{backend:?} vendor {vendor:#x} must skip post-drop poll when nothing dropped",
                );
            }
        }
        for backend in [
            wgpu::Backend::Metal,
            wgpu::Backend::Gl,
            wgpu::Backend::BrowserWebGpu,
            wgpu::Backend::Noop,
        ] {
            assert!(!should_poll_after_resource_drop(backend, intel, true));
            assert!(!should_poll_after_resource_drop(backend, nvidia, true));
            assert!(!should_poll_after_resource_drop(backend, amd, true));
        }
    }
}
