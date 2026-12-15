use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::platform::win32::compositor_clock::ClockCounters;
use crate::platform::win32::vblank_clock::MonitorKey;
use crate::render::CopyRingTarget;
use crate::window::surface::Win32ClockKind;
use crate::window::surface::damage::copy_ring_target_with_count_and_pacing;
use rune_present::pacing::compositor_clock::{CompositorAdmission, CompositorSkip};

use super::*;

struct MockClockState {
    kind: Mutex<Win32ClockKind>,
    tick_seq: AtomicU64,
    timeout_seq: AtomicU64,
    error_seq: AtomicU64,
    per_monitor_ticks: Mutex<HashMap<MonitorKey, u64>>,
    active_subs: AtomicUsize,
    total_subscribes: AtomicUsize,
    subscribed_monitors: Mutex<Vec<MonitorKey>>,
}

impl Default for MockClockState {
    fn default() -> Self {
        Self {
            kind: Mutex::new(Win32ClockKind::None),
            tick_seq: AtomicU64::new(0),
            timeout_seq: AtomicU64::new(0),
            error_seq: AtomicU64::new(0),
            per_monitor_ticks: Mutex::new(HashMap::new()),
            active_subs: AtomicUsize::new(0),
            total_subscribes: AtomicUsize::new(0),
            subscribed_monitors: Mutex::new(Vec::new()),
        }
    }
}

#[derive(Clone, Default)]
struct MockClock(Arc<MockClockState>);

impl MockClock {
    fn set_kind(&self, kind: Win32ClockKind) {
        *self.0.kind.lock().unwrap() = kind;
    }

    fn set_monitor_tick(&self, monitor: MonitorKey, tick: u64) {
        self.0.per_monitor_ticks.lock().unwrap().insert(monitor, tick);
    }
}

struct MockSubscription(Arc<MockClockState>);

impl Drop for MockSubscription {
    fn drop(&mut self) {
        self.0.active_subs.fetch_sub(1, Ordering::AcqRel);
    }
}

impl ClockSource for MockClock {
    type Subscription = MockSubscription;

    fn clock_kind(&self) -> Win32ClockKind {
        *self.0.kind.lock().unwrap()
    }

    fn counters(&self, kind: Win32ClockKind, monitor: MonitorKey) -> ClockCounters {
        let tick_seq = if kind == Win32ClockKind::DxgiVblankFallback {
            self.0
                .per_monitor_ticks
                .lock()
                .unwrap()
                .get(&monitor)
                .copied()
                .unwrap_or_else(|| self.0.tick_seq.load(Ordering::Acquire))
        } else {
            self.0.tick_seq.load(Ordering::Acquire)
        };
        ClockCounters {
            tick_seq,
            timeout_seq: self.0.timeout_seq.load(Ordering::Acquire),
            error_seq: self.0.error_seq.load(Ordering::Acquire),
        }
    }

    fn subscribe(
        &self,
        kind: Win32ClockKind,
        monitor: MonitorKey,
        _wake: Waker,
    ) -> Option<Self::Subscription> {
        if !kind.is_available() {
            return None;
        }
        self.0.active_subs.fetch_add(1, Ordering::AcqRel);
        self.0.total_subscribes.fetch_add(1, Ordering::AcqRel);
        self.0.subscribed_monitors.lock().unwrap().push(monitor);
        Some(MockSubscription(Arc::clone(&self.0)))
    }

}

fn new_win11_pace() -> (MockClock, CompositorPaceInner<MockClock>) {
    let clock = MockClock::default();
    clock.set_kind(Win32ClockKind::DcompCompositorClock);
    let mut pace = CompositorPaceInner::with_clock(clock.clone(), Some(Arc::new(|| {})));
    pace.configure_for_surface_with_env(
        rune_gpu::PresentMode::Mailbox,
        rune_gpu::Backend::Dx12,
        Some(60.0),
        MonitorKey::PRIMARY,
        Some(true),
    );
    (clock, pace)
}

fn new_win10_pace(monitor: MonitorKey, hz: f64) -> (MockClock, CompositorPaceInner<MockClock>) {
    let clock = MockClock::default();
    clock.set_kind(Win32ClockKind::DxgiVblankFallback);
    let mut pace = CompositorPaceInner::with_clock(clock.clone(), Some(Arc::new(|| {})));
    pace.configure_for_surface_with_env(
        rune_gpu::PresentMode::Mailbox,
        rune_gpu::Backend::Dx12,
        Some(hz),
        monitor,
        Some(true),
    );
    (clock, pace)
}

#[test]
fn copy_ring_target_preserving_for_paced_mailbox_and_non_preserving_for_urgent_or_unpaced() {
    let (clock, mut pace) = new_win11_pace();
    let t0 = crate::time::now();
    let period = Duration::from_nanos(1_000_000_000 / 60);

    // Frame 1 (rested wake): preserving copy-ring and Present1 dirty rects allowed on Win11.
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
            rune_gpu::PresentMode::Mailbox,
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
            rune_gpu::PresentMode::Mailbox,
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
        rune_gpu::PresentMode::Mailbox,
        rune_gpu::Backend::Dx12,
        Some(60.0),
        MonitorKey::PRIMARY,
        Some(false),
    );
    assert!(!pace.is_enabled());
    assert!(!pace.allows_preserving_copy_ring());
    assert_eq!(
        copy_ring_target_with_count_and_pacing(
            Some(3),
            5,
            rune_gpu::PresentMode::Mailbox,
            true,
            pace.allows_preserving_copy_ring()
        ),
        CopyRingTarget::NonPreserving
    );
}

#[test]
fn win10_vblank_clock_forces_non_preserving_copy_ring_and_whole_present() {
    let mon = MonitorKey::from_raw(0x1001);
    let (clock, mut pace) = new_win10_pace(mon, 144.0);
    let t0 = crate::time::now();
    let period = Duration::from_secs_f64(1.0 / 144.0);

    assert!(pace.is_enabled());
    assert_eq!(pace.clock_kind(), Win32ClockKind::DxgiVblankFallback);
    assert_eq!(pace.monitor(), mon);

    // Frame 1 (rested wake): Win10 scanout clock MUST force NonPreserving + whole Present(0, 0).
    clock.set_monitor_tick(mon, 1);
    assert_eq!(
        pace.claim_frame(false, t0, Some(144.0)),
        CompositorAdmission::RestedNow
    );
    assert!(!pace.allows_preserving_copy_ring());
    assert!(pace.forces_whole_present());
    assert_eq!(
        copy_ring_target_with_count_and_pacing(
            Some(3),
            7,
            rune_gpu::PresentMode::Mailbox,
            true,
            pace.allows_preserving_copy_ring()
        ),
        CopyRingTarget::NonPreserving
    );
    pace.note_presented(t0 + Duration::from_millis(1));

    // Frame 2 (clean 1-per-tick vblank): STILL forces NonPreserving + whole Present(0, 0).
    clock.set_monitor_tick(mon, 2);
    let t1 = t0 + period;
    assert_eq!(
        pace.claim_frame(true, t1, Some(144.0)),
        CompositorAdmission::Tick { tick_seq: 2 }
    );
    assert!(!pace.allows_preserving_copy_ring());
    assert!(pace.forces_whole_present());
    assert_eq!(
        copy_ring_target_with_count_and_pacing(
            Some(3),
            7,
            rune_gpu::PresentMode::Mailbox,
            true,
            pace.allows_preserving_copy_ring()
        ),
        CopyRingTarget::NonPreserving
    );

    // Default AutoVsync on Win10 keeps pacer disabled with zero subscriptions.
    pace.configure_for_surface_with_env(
        rune_gpu::PresentMode::AutoVsync,
        rune_gpu::Backend::Dx12,
        Some(144.0),
        mon,
        None,
    );
    assert!(!pace.is_enabled());
    assert_eq!(pace.clock_kind(), Win32ClockKind::None);
    assert_eq!(clock.0.total_subscribes.load(Ordering::Acquire), 0);
}

#[test]
fn win10_monitor_change_rebinds_subscription_to_new_hmonitor_and_resets_tick_space() {
    let mon_primary_60 = MonitorKey::from_raw(0x1001);
    let mon_secondary_144 = MonitorKey::from_raw(0x2002);
    let (clock, mut pace) = new_win10_pace(mon_primary_60, 60.0);
    let t0 = crate::time::now();

    // Animate on primary 60 Hz monitor at tick_seq = 500.
    clock.set_monitor_tick(mon_primary_60, 500);
    assert_eq!(
        pace.claim_frame(false, t0, Some(60.0)),
        CompositorAdmission::RestedNow
    );
    pace.note_presented(t0 + Duration::from_millis(1));
    assert!(pace.schedule_non_idle(false, true));
    assert_eq!(clock.0.active_subs.load(Ordering::Acquire), 1);

    // Move window to 144 Hz secondary monitor whose fresh vblank hub starts at tick_seq = 1.
    clock.set_monitor_tick(mon_secondary_144, 1);
    pace.on_display_changed(Some(144.0), mon_secondary_144);
    assert_eq!(pace.monitor(), mon_secondary_144);
    assert_eq!(clock.0.active_subs.load(Ordering::Acquire), 1);
    assert_eq!(
        *clock.0.subscribed_monitors.lock().unwrap(),
        vec![mon_primary_60, mon_secondary_144]
    );

    // Next tick from secondary 144 Hz hub (tick_seq=1 < old 500) is admitted immediately without
    // stalling behind primary monitor's counter space, and still forces NonPreserving.
    let t1 = t0 + Duration::from_millis(7);
    assert_eq!(
        pace.claim_frame(true, t1, Some(144.0)),
        CompositorAdmission::Tick { tick_seq: 1 }
    );
    assert!(!pace.allows_preserving_copy_ring());
    assert!(pace.forces_whole_present());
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
            rune_gpu::PresentMode::Mailbox,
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

#[test]
fn win11_monitor_change_preserves_flip_sequential_guard_and_subscription() {
    let mon_a = MonitorKey::from_raw(0x1001);
    let mon_b = MonitorKey::from_raw(0x2002);
    let (clock, mut pace) = new_win11_pace();
    let t0 = crate::time::now();

    clock.0.tick_seq.store(10, Ordering::Release);
    assert_eq!(
        pace.claim_frame(false, t0, Some(60.0)),
        CompositorAdmission::RestedNow
    );
    pace.note_presented(t0 + Duration::from_millis(1));
    assert!(pace.schedule_non_idle(false, true));
    assert_eq!(clock.0.total_subscribes.load(Ordering::Acquire), 1);

    // Move across monitors mid-vblank on Win11: must keep existing global DComp subscription
    // and MUST NOT reset FlipSequentialGuard present history!
    pace.on_display_changed(Some(144.0), mon_a);
    pace.on_display_changed(Some(144.0), mon_b);
    assert_eq!(clock.0.total_subscribes.load(Ordering::Acquire), 1);
    assert_eq!(clock.0.active_subs.load(Ordering::Acquire), 1);

    // Urgent mid-vblank present on the same Win11 tick 10 must STILL fail closed to NonPreserving!
    pace.admit_once();
    assert_eq!(
        pace.claim_frame(false, t0 + Duration::from_millis(2), Some(144.0)),
        CompositorAdmission::UrgentNow
    );
    assert!(!pace.allows_preserving_copy_ring());
    assert!(pace.forces_whole_present());
}
