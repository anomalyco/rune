use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use crate::platform::win32::compositor_clock::ClockCounters;
use crate::render::CopyRingTarget;
use crate::window::surface::damage::copy_ring_target_with_count_and_pacing;
use rune_present::pacing::compositor_clock::{CompositorAdmission, CompositorSkip};

use super::*;

#[derive(Default)]
struct MockClockState {
    supported: AtomicBool,
    tick_seq: AtomicU64,
    timeout_seq: AtomicU64,
    error_seq: AtomicU64,
    active_subs: AtomicUsize,
    total_subscribes: AtomicUsize,
}

#[derive(Clone, Default)]
struct MockClock(Arc<MockClockState>);

struct MockSubscription(Arc<MockClockState>);

impl Drop for MockSubscription {
    fn drop(&mut self) {
        self.0.active_subs.fetch_sub(1, Ordering::AcqRel);
    }
}

impl ClockSource for MockClock {
    type Subscription = MockSubscription;

    fn is_supported(&self) -> bool {
        self.0.supported.load(Ordering::Acquire)
    }

    fn counters(&self) -> ClockCounters {
        ClockCounters {
            tick_seq: self.0.tick_seq.load(Ordering::Acquire),
            timeout_seq: self.0.timeout_seq.load(Ordering::Acquire),
            error_seq: self.0.error_seq.load(Ordering::Acquire),
        }
    }

    fn subscribe(&self, _wake: Waker) -> Option<Self::Subscription> {
        if !self.is_supported() {
            return None;
        }
        self.0.active_subs.fetch_add(1, Ordering::AcqRel);
        self.0.total_subscribes.fetch_add(1, Ordering::AcqRel);
        Some(MockSubscription(Arc::clone(&self.0)))
    }
}

fn new_win11_pace() -> (MockClock, CompositorPaceInner<MockClock>) {
    let clock = MockClock::default();
    clock.0.supported.store(true, Ordering::Release);
    let mut pace = CompositorPaceInner::with_clock(clock.clone(), Some(Arc::new(|| {})));
    pace.configure_for_surface_with_env(
        wgpu::PresentMode::Mailbox,
        wgpu::Backend::Dx12,
        Some(60.0),
        Some(true),
    );
    (clock, pace)
}

#[test]
fn copy_ring_target_preserving_for_paced_mailbox_and_non_preserving_for_urgent_or_unpaced() {
    let (clock, mut pace) = new_win11_pace();
    let t0 = crate::time::now();
    let period = Duration::from_nanos(1_000_000_000 / 60);

    // Frame 1 (rested wake): preserving copy-ring and Present1 dirty rects allowed.
    clock.0.tick_seq.store(1, Ordering::Release);
    assert_eq!(
        pace.claim_frame(false, t0, Some(60.0)),
        CompositorAdmission::RestedNow
    );
    assert!(pace.allows_preserving_copy_ring());
    assert!(!pace.forces_whole_present());
    assert_eq!(
        copy_ring_target_with_count_and_pacing(
            Some(3),
            5,
            wgpu::PresentMode::Mailbox,
            true,
            pace.allows_preserving_copy_ring()
        ),
        CopyRingTarget::Preserving {
            generation: 5,
            buffer_count: 3,
        }
    );
    pace.note_presented(t0 + Duration::from_millis(2));

    // Urgent mid-vblank present on same tick_seq=1: fails closed to NonPreserving + whole Present.
    pace.admit_once();
    let t_urgent = t0 + Duration::from_millis(5);
    assert_eq!(
        pace.claim_frame(false, t_urgent, Some(60.0)),
        CompositorAdmission::UrgentNow
    );
    assert!(!pace.allows_preserving_copy_ring());
    assert!(pace.forces_whole_present());
    assert_eq!(
        copy_ring_target_with_count_and_pacing(
            Some(3),
            5,
            wgpu::PresentMode::Mailbox,
            true,
            pace.allows_preserving_copy_ring()
        ),
        CopyRingTarget::NonPreserving
    );
    pace.note_presented(t_urgent + Duration::from_millis(1));

    // Next paced tick_seq=2 resumes Preserving copy-ring + Present1 dirty rects.
    clock.0.tick_seq.store(2, Ordering::Release);
    let t2 = t_urgent + period;
    assert_eq!(
        pace.claim_frame(true, t2, Some(60.0)),
        CompositorAdmission::Tick { tick_seq: 2 }
    );
    assert!(pace.allows_preserving_copy_ring());
    assert!(!pace.forces_whole_present());
    pace.note_presented(t2 + Duration::from_millis(1));

    // Unpaced Mailbox (`RUNE_WIN32_COMPOSITOR_CLOCK=0`) stays NonPreserving.
    pace.configure_for_surface_with_env(
        wgpu::PresentMode::Mailbox,
        wgpu::Backend::Dx12,
        Some(60.0),
        Some(false),
    );
    assert!(!pace.is_enabled());
    assert!(!pace.allows_preserving_copy_ring());
    assert_eq!(
        copy_ring_target_with_count_and_pacing(
            Some(3),
            5,
            wgpu::PresentMode::Mailbox,
            true,
            pace.allows_preserving_copy_ring()
        ),
        CopyRingTarget::NonPreserving
    );
}

#[test]
fn frame_cap_deferral_and_coast_immediate_pause_subscription_with_zero_coasting_wakes() {
    let (clock, mut pace) = new_win11_pace();
    let t0 = crate::time::now();

    // Static click -> RestedNow does not even subscribe until a non-idle frame settles!
    assert_eq!(
        pace.claim_frame(false, t0, Some(60.0)),
        CompositorAdmission::RestedNow
    );
    assert_eq!(clock.0.total_subscribes.load(Ordering::Acquire), 0);
    pace.note_presented(t0 + Duration::from_millis(1));
    pace.coast_immediate();
    assert_eq!(clock.0.active_subs.load(Ordering::Acquire), 0);
    assert!(!pace.paced());

    // Animation starts -> schedule_non_idle subscribes once; Win::paced() becomes true.
    let t1 = t0 + Duration::from_millis(50);
    assert_eq!(
        pace.claim_frame(false, t1, Some(60.0)),
        CompositorAdmission::RestedNow
    );
    pace.note_presented(t1 + Duration::from_millis(1));
    assert!(pace.schedule_non_idle(false, true));
    assert_eq!(clock.0.active_subs.load(Ordering::Acquire), 1);
    assert!(pace.paced());

    // FrameCap defers (e.g. unfocused_fps / ambient_fps) -> immediately unsubscribes.
    assert!(!pace.schedule_non_idle(true, true));
    assert_eq!(clock.0.active_subs.load(Ordering::Acquire), 0);
    assert!(!pace.paced());

    // FrameCap lifts -> re-subscribes cleanly; coast_immediate unsubscribes immediately.
    assert!(pace.schedule_non_idle(false, true));
    assert_eq!(clock.0.active_subs.load(Ordering::Acquire), 1);
    assert!(pace.paced());
    pace.coast_immediate();
    assert_eq!(clock.0.active_subs.load(Ordering::Acquire), 0);
    assert!(!pace.paced());
}

#[test]
fn timeout_streak_degrades_to_fallback_and_drops_subscription() {
    let (clock, mut pace) = new_win11_pace();
    let t0 = crate::time::now();

    assert_eq!(
        pace.claim_frame(false, t0, Some(60.0)),
        CompositorAdmission::RestedNow
    );
    pace.note_presented(t0 + Duration::from_millis(1));
    assert!(pace.schedule_non_idle(false, true));
    assert_eq!(clock.0.active_subs.load(Ordering::Acquire), 1);

    clock.0.timeout_seq.store(3, Ordering::Release);
    assert!(pace.poll_clock_health());
    assert_eq!(clock.0.active_subs.load(Ordering::Acquire), 0);
    assert!(!pace.paced());
    assert!(!pace.is_enabled_and_usable());
    assert_eq!(
        pace.claim_frame(true, t0 + Duration::from_millis(180), Some(60.0)),
        CompositorAdmission::Wait(CompositorSkip::Fallback)
    );
}

#[test]
fn slow_frame_crossing_vblank_records_actual_present_tick_and_guards_same_tick_reentry() {
    let (clock, mut pace) = new_win11_pace();
    let t0 = crate::time::now();
    let period = Duration::from_nanos(1_000_000_000 / 60);

    // Frame 1 admitted on tick T=10 at t0.
    clock.0.tick_seq.store(10, Ordering::Release);
    assert_eq!(
        pace.claim_frame(false, t0, Some(60.0)),
        CompositorAdmission::RestedNow
    );
    assert!(pace.allows_preserving_copy_ring());
    assert!(!pace.forces_whole_present());

    // Frame 1 runs slow across the vblank boundary and presents during tick T+1=11!
    clock.0.tick_seq.store(11, Ordering::Release);
    let t_present = t0 + Duration::from_millis(18);
    pace.note_presented(t_present);

    // A non-urgent frame on tick 11 immediately after must NOT double-present in tick 11.
    let t_immediate = t_present + Duration::from_millis(1);
    assert_eq!(
        pace.claim_frame(true, t_immediate, Some(60.0)),
        CompositorAdmission::Wait(CompositorSkip::SameTick)
    );

    // Even if forced via UrgentNow on tick 11, FlipSequentialGuard must fail closed to
    // CopyRingTarget::NonPreserving and whole Present(0, 0) because Frame 1 presented in tick 11!
    pace.admit_once();
    assert_eq!(
        pace.claim_frame(false, t_immediate, Some(60.0)),
        CompositorAdmission::UrgentNow
    );
    assert!(!pace.allows_preserving_copy_ring());
    assert!(pace.forces_whole_present());
    assert_eq!(
        copy_ring_target_with_count_and_pacing(
            Some(3),
            9,
            wgpu::PresentMode::Mailbox,
            true,
            pace.allows_preserving_copy_ring()
        ),
        CopyRingTarget::NonPreserving
    );
    pace.note_presented(t_immediate + Duration::from_millis(1));

    // On tick T+2=12 one period later, preserving copy-ring and Present1 dirty rects resume.
    clock.0.tick_seq.store(12, Ordering::Release);
    let t_next = t_immediate + period;
    assert_eq!(
        pace.claim_frame(true, t_next, Some(60.0)),
        CompositorAdmission::Tick { tick_seq: 12 }
    );
    assert!(pace.allows_preserving_copy_ring());
    assert!(!pace.forces_whole_present());
}