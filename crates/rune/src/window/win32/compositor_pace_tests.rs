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

#[test]
fn modal_resize_burst_within_one_160hz_tick_admits_once_and_subscribes_for_next_tick() {
    let (clock, mut pace) = new_win11_pace();
    let hz = Some(160.0);
    let period = Duration::from_micros(6_250);
    let t0 = crate::time::now();
    clock.0.tick_seq.store(100, Ordering::Release);

    // Five modal WM_SIZE events within tick T (160 Hz / 6.25 ms): first claims and draws
    // immediately; the remaining four wait while subscribing the clock exactly once.
    let mut admitted = 0usize;
    let mut waited = 0usize;
    for i in 0..5u64 {
        let now = t0 + Duration::from_millis(i);
        match pace.gate(false, true, true, true, false, false, now, hz) {
            CompositorGateOutcome::Admitted { urgent } => {
                assert!(!urgent);
                admitted += 1;
                pace.note_presented(now + Duration::from_micros(400));
                pace.coast_immediate();
            }
            CompositorGateOutcome::Wait => {
                waited += 1;
                assert!(pace.paced(), "deferred modal resize #{i} must stay subscribed to clock");
            }
            other => panic!("unexpected gate outcome on modal resize #{i}: {other:?}"),
        }
    }
    assert_eq!(admitted, 1, "only the first modal WM_SIZE in tick T may draw");
    assert_eq!(waited, 4, "remaining 4 modal WM_SIZE events in tick T must coalesce");
    assert_eq!(clock.0.active_subs.load(Ordering::Acquire), 1);
    assert_eq!(clock.0.total_subscribes.load(Ordering::Acquire), 1);

    // Stray WM_PAINT (resizing == false, pending_resize == true) mid-drag stays coalesced.
    assert_eq!(
        pace.gate(false, false, true, true, false, false, t0 + Duration::from_micros(4_500), hz),
        CompositorGateOutcome::Wait,
    );

    // Tick T + 1 DisplayTick admits the coalesced trailing size and then settles idle.
    let t1 = t0 + period;
    clock.0.tick_seq.store(101, Ordering::Release);
    assert_eq!(
        pace.gate(false, false, true, true, true, false, t1, hz),
        CompositorGateOutcome::Admitted { urgent: false },
    );
    pace.note_presented(t1 + Duration::from_micros(400));
    pace.coast_immediate();
    assert!(!pace.paced());
    assert_eq!(clock.0.active_subs.load(Ordering::Acquire), 0);

    // Active (non-coasted) modal resize burst in tick T + 2 behaves identically and admits tick T + 3.
    let t2 = t1 + period;
    clock.0.tick_seq.store(102, Ordering::Release);
    assert_eq!(
        pace.gate(false, true, true, true, false, false, t2, hz),
        CompositorGateOutcome::Admitted { urgent: false },
    );
    pace.note_presented(t2 + Duration::from_micros(400));
    for i in 1..5u64 {
        assert_eq!(
            pace.gate(false, true, true, true, false, false, t2 + Duration::from_millis(i), hz),
            CompositorGateOutcome::Wait,
        );
    }
    assert!(pace.paced());
    clock.0.tick_seq.store(103, Ordering::Release);
    assert_eq!(
        pace.gate(false, true, true, true, false, false, t2 + period, hz),
        CompositorGateOutcome::Admitted { urgent: false },
    );
}

#[test]
fn late_modal_resize_4ms_into_6_25ms_tick_flushes_on_very_next_vblank() {
    let (clock, mut pace) = new_win11_pace();
    let hz = Some(160.0);
    let period = Duration::from_micros(6_250);
    let t_vblank0 = crate::time::now();
    clock.0.tick_seq.store(200, Ordering::Release);

    // First modal WM_SIZE arrives 4.0 ms into the 6.25 ms vblank interval and draws immediately.
    let t_first = t_vblank0 + Duration::from_millis(4);
    assert_eq!(
        pace.gate(false, true, true, true, false, false, t_first, hz),
        CompositorGateOutcome::Admitted { urgent: false },
    );
    pace.note_presented(t_first + Duration::from_micros(300));
    pace.coast_immediate();

    // Second modal WM_SIZE at 5.0 ms defers and subscribes to the clock.
    assert_eq!(
        pace.gate(false, true, true, true, false, false, t_vblank0 + Duration::from_millis(5), hz),
        CompositorGateOutcome::Wait,
    );
    assert!(pace.paced());

    // A duplicate DisplayTick still on tick 200 must remain Wait (never bypass SameTick).
    assert_eq!(
        pace.gate(false, false, true, true, true, false, t_vblank0 + Duration::from_micros(5_500), hz),
        CompositorGateOutcome::Wait,
    );

    // Very next vblank tick 201 arrives at 6.25 ms (only 2.25 ms after t_first): non-resize ticks
    // still honor TargetGap, while a pending modal resize bypasses TargetGap once tick_seq advances.
    let t_vblank1 = t_vblank0 + period;
    clock.0.tick_seq.store(201, Ordering::Release);
    assert_eq!(
        pace.gate(false, false, false, true, true, false, t_vblank1, hz),
        CompositorGateOutcome::Wait,
    );
    assert_eq!(
        pace.gate(false, false, true, true, true, false, t_vblank1, hz),
        CompositorGateOutcome::Admitted { urgent: false },
    );

    // Unclaiming (e.g. DXGI Slot::Take::Later) must not leak urgent admission.
    pace.unclaim_frame();
    assert!(!pace.has_urgent_admission());
    assert_eq!(
        pace.gate(false, false, false, true, true, false, t_vblank1, hz),
        CompositorGateOutcome::Wait,
    );
    assert_eq!(
        pace.gate(false, false, true, true, true, false, t_vblank1, hz),
        CompositorGateOutcome::Admitted { urgent: false },
    );
    pace.note_presented(t_vblank1 + Duration::from_micros(300));

    // A follow-up WM_SIZE still on tick 201 stays coalesced until tick 202.
    assert_eq!(
        pace.gate(false, true, true, true, false, false, t_vblank1 + Duration::from_millis(1), hz),
        CompositorGateOutcome::Wait,
    );
}

#[test]
fn non_modal_resize_admits_immediately_and_hidden_or_quiet_modal_resizes_behave_safely() {
    let (clock, mut pace) = new_win11_pace();
    let hz = Some(160.0);
    let t0 = crate::time::now();
    clock.0.tick_seq.store(50, Ordering::Release);

    // Modal resize never enters DeferredQuiet even if quiet_timer is set.
    assert_eq!(
        pace.gate(false, true, true, true, false, true, t0, hz),
        CompositorGateOutcome::Admitted { urgent: false },
    );
    pace.note_presented(t0 + Duration::from_micros(300));
    pace.coast_immediate();

    // Non-modal programmatic resize (request_redraw -> draw(false), resizing == false,
    // pending_resize == true, in_size_move == false) in the same tick still admits immediately
    // via begin_unpaced_or_resize_frame without subscribing to the clock.
    assert_eq!(
        pace.gate(false, false, true, false, false, false, t0 + Duration::from_millis(1), hz),
        CompositorGateOutcome::Admitted { urgent: false },
    );
    // Explicit resizing == true outside the modal loop also admits immediately.
    assert_eq!(
        pace.gate(false, true, false, false, false, false, t0 + Duration::from_micros(1_500), hz),
        CompositorGateOutcome::Admitted { urgent: false },
    );
    // Post-WM_EXITSIZEMOVE DisplayTick with a pending resize also admits immediately.
    assert_eq!(
        pace.gate(false, false, true, false, true, false, t0 + Duration::from_micros(1_800), hz),
        CompositorGateOutcome::Admitted { urgent: false },
    );
    assert_eq!(clock.0.total_subscribes.load(Ordering::Acquire), 0);

    // Hidden windows bypass compositor pacing regardless of resize state.
    assert_eq!(
        pace.gate(true, true, true, true, false, false, t0 + Duration::from_millis(2), hz),
        CompositorGateOutcome::Bypass,
    );
}
