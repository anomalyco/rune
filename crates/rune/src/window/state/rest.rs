//! A window's memory at rest. Between frames the renderer keeps what the next one may reuse:
//! spare layer targets (`render::layers`, up to 32 MiB) and `El::cache` textures no layer drew
//! last frame (up to the cache budget), which the screen on show doesn't use; and the scratch
//! targets of its layers, its backdrop copies and blur pyramid, and returned staging chunks (up to
//! 4 MiB), which each of its frames uses again.
//!
//! A window that has drawn nothing for [`REST_AFTER`] (or [`PRESSED_AFTER`] while the system says
//! memory is low) gives back the first kind, keeping the most recently used 8 MiB of spare targets
//! for the menus and hovers of the screen on show: making a target costs the frame that takes it a
//! few ms on an integrated GPU.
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
pub(crate) const REST_AFTER: Duration = Duration::from_secs(10);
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

/// What a transition asks for (`Host::give_back` / `OverlayCore::give_back`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestEffect {
    /// Periodic renderer unused-pool and allocator trim during sustained animation; skips
    /// `RuntimeCore::rest` and `App::on_rest` so mid-animation frames never run idle compaction.
    TrimUnused,
    /// What the screen on show doesn't use (runtime caches, `App::on_rest`, and renderer pools).
    GiveBackUnused,
    /// Everything the renderer keeps between frames.
    GiveBackAll,
}

impl Rest {
    /// When the loop must wake to give back.
    pub(crate) fn deadline(self) -> Option<Instant> {
        match self {
            Rest::Drawing { due, .. } => Some(due),
            Rest::Rested | Rest::Idle => None,
        }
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

/// Whether the system says memory is low (Windows' low-memory resource notification).
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub(crate) fn low_memory() -> bool {
    use windows_sys::Win32::System::Memory::{CreateMemoryResourceNotification, LowMemoryResourceNotification, QueryMemoryResourceNotification};
    static EVENT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    // SAFETY: the notification handle is made once and never closed; the query writes one BOOL.
    let event = *EVENT.get_or_init(|| unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) } as usize);
    let mut low = 0;
    // SAFETY: as above.
    event != 0 && unsafe { QueryMemoryResourceNotification(event as _, &mut low) } != 0 && low != 0
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn low_memory() -> bool { false }
/// Whether `give_back(false)` (visible idle rest after [`REST_AFTER`]) should issue one
/// non-blocking `Device::poll(Poll)` before trimming renderer caches.
///
/// Always `true` on macOS: Metal retains each presented frame's `MTLCommandBuffer`,
/// `CAMetalDrawable` (IOSurface), and `Keep` texture/buffer references in its retire queue
/// until the next submit or poll, and polling on macOS is a non-blocking shared-event read
/// with no DX12 post-poll penalty. Elsewhere, poll only when recyclable oversized staging
/// chunks are in flight (avoiding the 4–9 ms Intel Iris Xe DX12 post-poll cost).
pub(crate) const fn should_poll_on_idle_rest(is_macos: bool, oversized_in_flight: bool) -> bool {
    is_macos || oversized_in_flight
}

pub(crate) use super::heap_trim::{
    maybe_trim_heap, set_trim_c_heap as set_c_heap_trim_enabled,
    set_trim_enabled as set_heap_trim_enabled,
};

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{REST_AFTER, Rest, RestEffect, RestEvent, SUSTAINED_TRIM_AFTER, step};

    #[test]
    fn sustained_animation_emits_periodic_soft_give_back_every_30s() {
        let t0 = crate::time::now();
        let mut state = Rest::default();
        assert!(step(&mut state, RestEvent::Drew { now: t0, low: false }).is_empty());

        // Continuous drawing every 5 s keeps resetting the 10 s idle timer, never going Idle.
        let mut trims = Vec::new();
        for sec in (5..=95).step_by(5) {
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
        let resume = t0 + Duration::from_secs(25);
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
}
