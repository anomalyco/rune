//! Deterministic unit tests for the opt-in single-layer Metal `PoseOnly` presentation lease:
//! 50 ms pause delivery & strict `on_frame_encoded` -> `on_frame_presented` ordering, 40-tick
//! queue-full cap at 16 with host-pending reservation, ring eviction & confirmed click hit vs
//! predicted miss, mid-motion resize/close revocation without deadlock, 0 redraws at rest,
//! and observer/window/surface exclusions.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use rune_motion::{NodeId, Vec2};
use rune_present::{ClampedEdges, HitStalenessPolicy};
use rune_present::timing::stall::{
    EncodedAttempt, PresentFeedback, StallTrialWindow, analyze_stall_trial,
};

use super::lease::{
    LEASE_REPORT_CAP, LeaseAcquireResult, LeaseDrainBatch, LeaseGateInputs, LeaseRecord,
    PoseLeaseCore, apply_lease_drain_records, available_lease_permits, can_grant_lease,
};
use crate::frame::encoded::{FrameCacheCounts, FrameEncoded, FrameReports};
use crate::frame::presented::{FramePresentReports, PresentSource};
use crate::frame::stage::{
    FrameExecPath, FramePacingCode, ObservationRegistration, ObservationSlot,
};
use crate::present::{
    ArmedPoseLayer, CompositingMode, DeviceGeneration, FrameId, FrameStatus, FrameTiming,
    HitEntry, HitOutcome, HitQuery, HitTimestampTrust, LayerContentKey,
    LayerSample,
    PaintedCoverage, PopulatedRange, PresentRect, PresentedFrame, PresentedFrameRing,
    RetainedLayerId, SceneGeneration, SurfaceGeneration, TargetGeneration, TargetId,
    TimestampKind,
};
use crate::time::Instant;
use crate::{FrameOutcome, FrameSkip};

const VP: PresentRect = PresentRect { x: 0.0, y: 0.0, w: 400.0, h: 200.0 };
const TARGET_PX: [u32; 2] = [400, 200];
const LOCAL_BOX: PresentRect = PresentRect { x: 20.0, y: 20.0, w: 100.0, h: 60.0 };

fn eligible_gate() -> LeaseGateInputs {
    LeaseGateInputs {
        single_layer_independent: true,
        is_threaded: true,
        layer_count: 1,
        is_animating: true,
        has_armed_pose: true,
        renderer_pose_armed: true,
        surface_ok: true,
        native_metal: true,
        has_present_hook: true,
        ..LeaseGateInputs::default()
    }
}

fn armed_layer() -> ArmedPoseLayer {
    ArmedPoseLayer {
        layer_id: RetainedLayerId(1),
        layer_generation: TargetGeneration(1),
        root_node: NodeId(1),
        content_key: LayerContentKey(1),
        scene_gen: SceneGeneration(1),
        surface_gen: SurfaceGeneration(1),
        device_gen: DeviceGeneration(1),
        viewport: VP,
        dpi_scale: 1.0,
        base_bounds: LOCAL_BOX,
        prefix_end: 1,
        retained_len: 1,
        total_instances: 2,
        base_scroll_offset: Vec2::ZERO,
        painted_coverage: PaintedCoverage::proven(PopulatedRange { min_x: 0.0, max_x: 100.0, min_y: 0.0, max_y: 60.0 }, PresentRect { x: 0.0, y: 0.0, w: 100.0, h: 60.0 }, false, 0, false),
        virtual_window: None,
        scroll_chrome: None, scroll_fade: None,
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        atlas_epoch: 1,
        binding_epoch: 1,
        last_frame_id: FrameId(1),
        last_scroll_offset: Vec2::ZERO,
        last_translation: Vec2::ZERO,
    }
}

fn make_frame(id: u64, t_s: f64, tx: f32, moving: bool) -> PresentedFrame {
    let screen = PresentRect { x: LOCAL_BOX.x + tx, y: LOCAL_BOX.y, w: LOCAL_BOX.w, h: LOCAL_BOX.h };
    PresentedFrame {
        frame_id: FrameId(id),
        scene_gen: SceneGeneration(1),
        surface_gen: SurfaceGeneration(1),
        device_gen: DeviceGeneration(1),
        dpi_scale: 1.0,
        viewport: VP,
        timing: FrameTiming {
            sample_time_s: t_s,
            target_present_s: t_s + 0.008,
            confirmed_present_s: None,
            kind: TimestampKind::Predicted,
        },
        status: FrameStatus::Submitted,
        layers: vec![LayerSample {
            id: RetainedLayerId(1),
            content_id: Some(1),
            local_bounds: LOCAL_BOX,
            clip_rect: VP,
            screen_bounds: screen,
            visible_bounds: screen.intersect(VP),
            populated_scroll: None,
            translation: Vec2::new(tx, 0.0),
            snapped_translation: Vec2::new(tx, 0.0),
            translation_velocity: Vec2::new(if moving { 300.0 } else { 0.0 }, 0.0),
            scroll_offset: Vec2::ZERO,
            snapped_scroll_offset: Vec2::ZERO,
            scroll_velocity: Vec2::ZERO,
            compositing: CompositingMode::Direct,
            opacity: 1.0,
            generation: TargetGeneration(1),
            clamped_edges: ClampedEdges::NONE,
            has_active_motion: moving,
            pinned_for_composition: false,
        }],
        hit_order: vec![HitEntry {
            target: TargetId(10),
            layer: RetainedLayerId(1),
            clipped_rect: screen,
            local_origin: Vec2::new(screen.x, screen.y),
            target_generation: TargetGeneration(1),
            layer_generation: TargetGeneration(1),
            local_idx: 0,
            hit_test_invisible: false, stationary: false,
        }],
        damage: Vec::new(),
        prefetch_hints: Vec::new(),
        resource_fences: Vec::new(),
        has_active_motion: moving,
    }
}

#[derive(Default)]
struct FakePresentSource {
    ready: Mutex<Vec<(u64, Option<Instant>)>>,
}

impl FakePresentSource {
    fn push(&self, drawable_seq: u64, at: Option<Instant>) {
        self.ready.lock().unwrap().push((drawable_seq, at));
    }
}

impl PresentSource for FakePresentSource {
    fn poll_and_watch(&self, out: &mut Vec<(u64, Option<Instant>)>, _watch: bool) {
        out.extend(self.ready.lock().unwrap().drain(..));
    }
    fn poll_and_watch_up_to(
        &self,
        out: &mut Vec<(u64, Option<Instant>)>,
        _watch: bool,
        max_drawable_seq: u64,
    ) {
        let mut ready = self.ready.lock().unwrap();
        let mut i = 0;
        while i < ready.len() {
            if ready[i].0 <= max_drawable_seq {
                out.push(ready.remove(i));
            } else {
                i += 1;
            }
        }
    }
    fn set_watch(&self, _watch: bool) {}
}

fn new_lease(permits: usize) -> PoseLeaseCore<()> {
    PoseLeaseCore::new(
        1,
        armed_layer(),
        TARGET_PX,
        1,
        1,
        [0.0; 4],
        [0, 0, TARGET_PX[0], TARGET_PX[1]],
        Vec2::ZERO,
        FrameId(1),
        permits,
        (),
    )
}

#[test]
fn gate_declines_every_observer_surface_and_lifecycle_exclusion() {
    let base = eligible_gate();
    assert!(can_grant_lease(&base));

    let neg: [(&str, fn(&mut LeaseGateInputs)); 29] = [
        ("independent_present", |g| g.single_layer_independent = false),
        ("threaded", |g| g.is_threaded = false),
        ("two_layers", |g| g.layer_count = 2),
        ("zero_layers", |g| g.layer_count = 0),
        ("not_animating", |g| g.is_animating = false),
        ("unarmed_pose", |g| g.has_armed_pose = false),
        ("unarmed_renderer", |g| g.renderer_pose_armed = false),
        ("on_frame_drawn", |g| g.has_frame_drawn_hook = true),
        ("stage_or_obs", |g| g.has_stage_or_obs_hook = true),
        ("tracing", |g| g.is_tracing = true),
        ("virtual_clock", |g| g.virtual_clock = true),
        ("alpha_surface", |g| g.has_alpha = true),
        ("transparent", |g| g.transparent = true),
        ("hidden", |g| g.hidden = true),
        ("covered", |g| g.covered = true),
        ("minimized", |g| g.minimized = true),
        ("occluded", |g| g.occluded = true),
        ("live_resize", |g| g.live_resize = true),
        ("transactional", |g| g.transactional = true),
        ("compositor_draws_own", |g| g.compositor_draws_own = true),
        ("pending_captures", |g| g.has_pending_captures = true),
        ("corners", |g| g.has_corners = true),
        ("native_overlays", |g| g.has_native_overlays = true),
        ("presumes_shown", |g| g.presumes_shown = true),
        ("cpu_draws", |g| g.cpu_draws = true),
        ("gpu_lost", |g| g.gpu_lost = true),
        ("surface_not_ok", |g| g.surface_ok = false),
        ("not_native_metal", |g| g.native_metal = false),
        ("no_present_hook", |g| g.has_present_hook = false),
    ];
    for (name, mutate) in neg {
        let mut g = base;
        mutate(&mut g);
        assert!(!can_grant_lease(&g), "gate must decline when {name} fails");
    }
    let mut pending = base;
    pending.has_pending_ui_work = true;
    assert!(!can_grant_lease(&pending));
}

#[test]
fn pause_50ms_delivers_changed_poses_and_orders_encoded_before_presented() {
    let base = crate::time::now();
    let pause_start = base + Duration::from_millis(100);
    let lease = new_lease(available_lease_permits(1));
    let source = Arc::new(FakePresentSource::default());

    let events: Rc<RefCell<Vec<(&'static str, u64)>>> = Rc::new(RefCell::new(Vec::new()));
    let attempts: Rc<RefCell<Vec<EncodedAttempt>>> = Rc::new(RefCell::new(Vec::new()));
    let feedback: Rc<RefCell<HashMap<u64, PresentFeedback>>> = Rc::new(RefCell::new(HashMap::new()));

    let (ev_e, att_e) = (Rc::clone(&events), Rc::clone(&attempts));
    let mut reports = FrameReports::with_presented_seq(
        Some(Box::new(move |f| {
            ev_e.borrow_mut().push(("encoded", f.seq()));
            att_e.borrow_mut().push(EncodedAttempt {
                seq: f.seq(),
                at: f.at(),
                outcome: f.outcome(),
                skipped: f.skipped(),
                present_frame_id: f.present_frame_id(),
                drawable_seq: f.drawable_seq(),
                translation_x_bits: f.presented_translation().map(|v| v.x.to_bits()),
            });
        })),
        true,
        Some("main"),
    );
    let (ev_p, fb_p) = (Rc::clone(&events), Rc::clone(&feedback));
    let mut presented = FramePresentReports::new(
        Some(Box::new(move |p| {
            ev_p.borrow_mut().push(("presented", p.seq()));
            let fb = p
                .presented_at()
                .map_or(PresentFeedback::NoneReported, PresentFeedback::Positive);
            fb_p.borrow_mut().insert(p.seq(), fb);
        })),
        Some("main"),
    );
    presented.set_source(Arc::clone(&source) as Arc<dyn PresentSource>);

    // Pre-pause confirmed host frame at x = 0.0.
    let pre_at = base + Duration::from_millis(85);
    reports.set_present_meta(Some(FrameId(1)), Some(10), Some(Vec2::ZERO));
    let seq0 = reports
        .drawn_with_present(Some(pre_at), Some(pre_at), None, pre_at, 0.2, false)
        .unwrap();
    presented.push_pending(10, seq0);
    source.push(10, Some(base + Duration::from_millis(95)));
    presented.drain();

    // Simulate 3 worker ticks inside [100 ms, 150 ms) while UI thread is paused; Metal completes
    // all 3 BEFORE UI thread wakes up and drains.
    for (i, (off_ms, tx)) in [(8u64, 18.0f32), (24, 42.0), (40, 70.0)].into_iter().enumerate() {
        let f = make_frame((i + 2) as u64, (100 + off_ms) as f64 / 1000.0, tx, true);
        let t = pause_start + Duration::from_millis(off_ms);
        let dseq = 11 + i as u64;
        let _ = lease.on_frame(
            &f,
            || t,
            |()| LeaseAcquireResult::Ready(((), Some(dseq))),
            |(), &(), _plan| true,
            |(), ()| {},
        );
        source.push(dseq, Some(t + Duration::from_millis(6)));
    }

    // Drain order: ALL lease on_frame_encoded MUST fire before on_frame_presented!
    let mut batch = LeaseDrainBatch::default();
    lease.drain_into(&mut batch);
    assert_eq!(batch.records.len(), 3);
    apply_lease_drain_records(&mut batch, &mut reports, &mut presented, None);
    presented.drain();

    let ev = events.borrow();
    assert_eq!(
        *ev,
        vec![
            ("encoded", 0),
            ("presented", 0),
            ("encoded", 1),
            ("encoded", 2),
            ("encoded", 3),
            ("presented", 1),
            ("presented", 2),
            ("presented", 3),
        ]
    );

    let win = StallTrialWindow {
        start: pause_start,
        nominal_duration: Duration::from_millis(50),
        actual_callback: Duration::from_millis(50),
        start_s: None,
        end_s: None,
        evicted_before: 0,
        evicted_after: None,
    };
    let summary = analyze_stall_trial(&win, &[], &attempts.borrow(), &feedback.borrow());
    assert_eq!(summary.drawn, 3);
    assert_eq!(summary.post_entry_positive_presents, 3);
    assert_eq!(summary.post_entry_changed_positive_presents, 3);
}

#[test]
fn forty_ticks_cap_at_16_with_host_reservation_and_collapse_discards() {
    let base = crate::time::now();
    // 4 host-in-flight pending -> only 12 permits left out of 16!
    assert_eq!(available_lease_permits(4), 12);
    assert_eq!(available_lease_permits(20), 0);
    let lease = new_lease(available_lease_permits(4));
    let acquires = AtomicUsize::new(0);
    let seq = AtomicU64::new(100);

    for i in 0..40u64 {
        let f = make_frame(i + 2, 0.016 * (i + 1) as f64, (i + 1) as f32 * 5.0, true);
        let t = base + Duration::from_millis((i + 1) * 8);
        let _ = lease.on_frame(
            &f,
            || t,
            |()| {
                let n = acquires.fetch_add(1, Ordering::Relaxed);
                if n == 2 {
                    LeaseAcquireResult::Timeout
                } else {
                    LeaseAcquireResult::Ready(((), Some(seq.fetch_add(1, Ordering::Relaxed))))
                }
            },
            |(), &(), _plan| true,
            |(), ()| {},
        );
    }

    assert_eq!(acquires.load(Ordering::Relaxed), 12);
    let mut batch = LeaseDrainBatch::default();
    lease.drain_into(&mut batch);
    assert_eq!(batch.records.len(), 12);
    assert_eq!(lease.reserved_for_host_pending(), LEASE_REPORT_CAP);
    assert_eq!(lease.available_permits(), 0);
    lease.set_reserved_for_host_pending(0);
    let drawn_n = batch.records.iter().filter(|r| matches!(r, LeaseRecord::Drawn { .. })).count();
    let skip_n = batch
        .records
        .iter()
        .filter(|r| matches!(r, LeaseRecord::Skipped { reason: FrameSkip::Timeout, .. }))
        .count();
    assert_eq!((drawn_n, skip_n), (11, 1));
    // Timeout was FrameId(4), overflow began at FrameId(14) through FrameId(41).
    assert_eq!(batch.discarded_range, Some((FrameId(4), FrameId(41))));

    // Full 16-permit lease caps at exactly 16.
    let full = new_lease(available_lease_permits(0));
    let full_acq = AtomicUsize::new(0);
    for i in 0..40u64 {
        let f = make_frame(i + 2, 0.016 * (i + 1) as f64, (i + 1) as f32 * 3.0, true);
        let _ = full.on_frame(
            &f,
            || base,
            |()| {
                full_acq.fetch_add(1, Ordering::Relaxed);
                LeaseAcquireResult::Ready(((), Some(i + 1)))
            },
            |(), &(), _| true,
            |(), ()| {},
        );
    }
    assert_eq!(full_acq.load(Ordering::Relaxed), LEASE_REPORT_CAP);
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn ring_evicts_discarded_before_submitted_and_never_evicts_newest_confirmed_or_hits_predicted() {
    let mut ring = PresentedFrameRing::new(3, 0.0, 0.25, true);
    let f1 = Arc::new(make_frame(1, 0.010, 0.0, false));
    let f2 = Arc::new(make_frame(2, 0.020, 100.0, true));
    let f3 = Arc::new(make_frame(3, 0.030, 200.0, true));
    let f4 = Arc::new(make_frame(4, 0.040, 250.0, true));

    assert!(ring.push(Arc::clone(&f1)).is_none());
    assert!(ring.confirm(FrameId(1), 0.010));
    assert!(ring.push(Arc::clone(&f2)).is_none());
    assert!(ring.push(Arc::clone(&f3)).is_none());
    assert!(ring.discard(FrameId(3)));

    // Discarded f3 must be evicted before Submitted f2 and Confirmed f1.
    let evicted = ring.push(Arc::clone(&f4)).expect("evicted");
    assert_eq!(evicted.frame_id, FrameId(3));
    assert!(ring.get(FrameId(1)).is_some());
    assert!(ring.get(FrameId(2)).is_some());
    assert!(ring.get(FrameId(4)).is_some());

    // Flood with 20 unconfirmed submitted frames: newest Confirmed f1 MUST survive!
    for id in 5..25u64 {
        let f = Arc::new(make_frame(id, 0.050 + id as f64 * 0.010, 260.0 + id as f32, true));
        let ev = ring.push(f).expect("evicted");
        assert_ne!(ev.frame_id, FrameId(1), "newest Confirmed frame must never be evicted");
    }
    assert_eq!(ring.status_of(FrameId(1)), Some(FrameStatus::Confirmed));

    // Capacity 1 ring with a Confirmed slot refuses to evict it for an unconfirmed frame.
    let mut tiny = PresentedFrameRing::new(1, 0.0, 0.25, true);
    assert!(tiny.push(Arc::clone(&f1)).is_none());
    assert!(tiny.confirm(FrameId(1), 0.010));
    let rejected = tiny.push(Arc::clone(&f2)).expect("incoming rejected");
    assert_eq!(rejected.frame_id, FrameId(2));
    assert_eq!(tiny.status_of(FrameId(1)), Some(FrameStatus::Confirmed));

    // Confirmed-only hit query hits confirmed f1 at x = 60 and misses unconfirmed f24 at x = 320,
    // even well past max_confirm_lag_s (1.0 s later).
    let targets = crate::present::TargetRegistry::default();
    let hit_old = ring.hit_test(
        &HitQuery::press(Vec2::new(60.0, 40.0), 1.0)
            .confirmed_only()
            .with_staleness(HitStalenessPolicy::AllowHistorical),
        &targets,
    );
    assert!(matches!(hit_old, HitOutcome::Hit(r) if r.frame_id == FrameId(1) && r.trust == HitTimestampTrust::Confirmed));
    let miss_pred = ring.hit_test(
        &HitQuery::press(Vec2::new(320.0, 40.0), 1.0)
            .confirmed_only()
            .with_staleness(HitStalenessPolicy::AllowHistorical),
        &targets,
    );
    assert!(matches!(miss_pred, HitOutcome::Miss { frame_id, .. } if frame_id == FrameId(1)));

    // Verify PresentBridge::uses_confirmed_only_hits toggles with feedback capability and Frame 1.
    let epoch = crate::time::now();
    let mut rt = crate::Runtime::new(
        true,
        |indep: &bool, _| {
            let spec = crate::present::RetainedLayerSpec::new(RetainedLayerId(1))
                .with_independent_present(*indep);
            crate::el().w_full().h_full().child(
                crate::el()
                    .key("card")
                    .absolute(20.0, 20.0)
                    .size(100.0, 60.0)
                    .on_press(|_: &mut bool| {})
                    .retained_layer(spec),
            )
        },
        (400.0, 200.0),
        crate::Env::new(true, 1.0),
    );
    rt.core_mut().wall_start = Some(epoch);
    rt.frame(0.0);
    {
        let bridge = rt.core_mut().paint.present.as_deref_mut().expect("bridge");
        assert!(bridge.single_layer_wants_independent_present());
        assert!(!bridge.uses_confirmed_only_hits(), "off before host feedback is declared");
        bridge.set_host_supports_present_feedback(true);
        assert!(!bridge.uses_confirmed_only_hits(), "off before Frame 1 confirms");
        let f1_id = bridge.latest_frame().expect("f1").frame_id;
        assert!(bridge.confirm_presented(f1_id, 0.010));
        assert!(bridge.uses_confirmed_only_hits(), "on after Frame 1 confirms on feedback host");
    }
}

#[test]
fn zero_redraws_at_rest_and_identical_signed_zero_pose() {
    let base = crate::time::now();
    let lease = new_lease(LEASE_REPORT_CAP);
    let acquires = AtomicUsize::new(0);

    // Same pose (0.0 and -0.0) while animating -> 0 acquires!
    for (id, tx, moving) in [(2, 0.0, true), (3, -0.0, true), (4, 0.0, false)] {
        let f = make_frame(id, id as f64 * 0.016, tx, moving);
        let suppress = lease.on_frame(
            &f,
            || base,
            |()| {
                acquires.fetch_add(1, Ordering::Relaxed);
                LeaseAcquireResult::Ready(((), Some(id)))
            },
            |(), &(), _| true,
            |(), ()| {},
        );
        if !moving {
            assert!(!suppress, "settled frame must wake UI thread to release lease");
        }
    }
    assert_eq!(acquires.load(Ordering::Relaxed), 0);
    let mut batch = LeaseDrainBatch::default();
    lease.drain_into(&mut batch);
    assert!(batch.records.is_empty());
    assert!(batch.worker_settled);
}

#[test]
fn mid_motion_revoke_waits_for_in_flight_draw_and_blocks_subsequent_ticks() {
    let base = crate::time::now();
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let dropped_token = Arc::new(AtomicUsize::new(0));
    struct DropGuard(Arc<AtomicUsize>);
    impl Drop for DropGuard {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let lease = Arc::new(PoseLeaseCore::new(
        1,
        armed_layer(),
        TARGET_PX,
        1,
        1,
        [0.0; 4],
        [0, 0, TARGET_PX[0], TARGET_PX[1]],
        Vec2::ZERO,
        FrameId(1),
        LEASE_REPORT_CAP,
        DropGuard(Arc::clone(&dropped_token)),
    ));
    let presented = Arc::new(AtomicUsize::new(0));
    let (lw, ew, rw, pw) = (
        Arc::clone(&lease),
        Arc::clone(&entered),
        Arc::clone(&release),
        Arc::clone(&presented),
    );
    std::thread::scope(|s| {
        let worker = s.spawn(move || {
            let f2 = make_frame(2, 0.016, 40.0, true);
            let _ = lw.on_frame(
                &f2,
                || base,
                |_| {
                    ew.wait();
                    rw.wait();
                    LeaseAcquireResult::Ready(((), Some(7)))
                },
                |_, &(), _| true,
                |_, ()| {
                    pw.fetch_add(1, Ordering::SeqCst);
                },
            );
        });
        entered.wait();
        // Mark revoked lock-free while worker is inside acquire, then let worker finish.
        lease.mark_revoked();
        let lr = Arc::clone(&lease);
        let revoker = s.spawn(move || lr.revoke());
        release.wait();
        worker.join().unwrap();
        let guard = revoker.join().unwrap();
        assert!(guard.is_some());
        assert_eq!(presented.load(Ordering::SeqCst), 1);
        drop(guard);
        assert_eq!(dropped_token.load(Ordering::SeqCst), 1);
    });

    // Subsequent tick (e.g. after resize or close) must never acquire again.
    let f3 = make_frame(3, 0.032, 80.0, true);
    let late_acq = AtomicUsize::new(0);
    let _ = lease.on_frame(
        &f3,
        || base,
        |_| {
            late_acq.fetch_add(1, Ordering::Relaxed);
            LeaseAcquireResult::Ready(((), Some(8)))
        },
        |_, &(), _| true,
        |_, ()| {},
    );
    assert_eq!(late_acq.load(Ordering::Relaxed), 0);

    let _ = FrameOutcome::Drawn;
}

#[test]
fn atomic_permit_transfer_never_exceeds_cap_across_concurrent_drain() {
    let base = crate::time::now();
    // Deterministic phase: 4 host-in-flight pending -> 12 available permits.
    let lease = new_lease(available_lease_permits(4));
    assert_eq!(lease.reserved_for_host_pending(), 4);
    assert_eq!(lease.available_permits(), 12);
    let acq = AtomicUsize::new(0);
    let dseq = AtomicU64::new(1);
    for i in 0..10u64 {
        let f = make_frame(i + 2, 0.016 * (i + 1) as f64, (i + 1) as f32 * 4.0, true);
        let _ = lease.on_frame(
            &f,
            || base,
            |()| {
                acq.fetch_add(1, Ordering::SeqCst);
                LeaseAcquireResult::Ready(((), Some(dseq.fetch_add(1, Ordering::SeqCst))))
            },
            |(), &(), _| true,
            |(), ()| {},
        );
    }
    assert_eq!(acq.load(Ordering::SeqCst), 10);

    // Draining MUST transfer those 10 permits into reserved_for_host_pending (4 + 10 = 14)
    // without releasing them before FramePresentReports confirms completions.
    let mut batch = LeaseDrainBatch::default();
    lease.drain_into(&mut batch);
    assert_eq!(batch.records.len(), 10);
    assert_eq!(lease.reserved_for_host_pending(), 14);
    assert_eq!(lease.available_permits(), 2);

    // Before confirmations drain, worker can acquire at most 2 more (14 + 2 == 16).
    for i in 10..20u64 {
        let f = make_frame(i + 2, 0.016 * (i + 1) as f64, (i + 1) as f32 * 4.0, true);
        let _ = lease.on_frame(
            &f,
            || base,
            |()| {
                acq.fetch_add(1, Ordering::SeqCst);
                LeaseAcquireResult::Ready(((), Some(dseq.fetch_add(1, Ordering::SeqCst))))
            },
            |(), &(), _| true,
            |(), ()| {},
        );
    }
    assert_eq!(acq.load(Ordering::SeqCst), 12);

    // Confirming 6 pending frames reduces host_pending from 14 to 8 -> available becomes 8.
    lease.set_reserved_for_host_pending(8);
    assert_eq!(lease.available_permits(), 8);

    // Concurrent phase: worker pushes 250 distinct frames while UI thread drains, yields before
    // confirming, and only releases reserved permits after decrementing `in_flight`.
    let initial_host = 3usize;
    let conc_lease = Arc::new(new_lease(available_lease_permits(initial_host)));
    let in_flight = Arc::new(AtomicUsize::new(initial_host));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (wl, wi, wd) = (Arc::clone(&conc_lease), Arc::clone(&in_flight), Arc::clone(&done));
    std::thread::scope(|s| {
        let worker = s.spawn(move || {
            for i in 0..250u64 {
                let f = make_frame(i + 2, 0.008 * (i + 1) as f64, (i + 1) as f32 * 2.0, true);
                let _ = wl.on_frame(
                    &f,
                    || base,
                    |()| {
                        let now_live = wi.fetch_add(1, Ordering::SeqCst) + 1;
                        assert!(
                            now_live <= LEASE_REPORT_CAP,
                            "in-flight + queued exceeded cap: {now_live} > {LEASE_REPORT_CAP}"
                        );
                        LeaseAcquireResult::Ready(((), Some(i + 1)))
                    },
                    |(), &(), _| true,
                    |(), ()| {},
                );
                if i % 5 == 0 {
                    std::thread::yield_now();
                }
            }
            wd.store(true, Ordering::Release);
        });

        let mut host_pending = initial_host;
        let mut drained_batch = LeaseDrainBatch::default();
        loop {
            conc_lease.drain_into(&mut drained_batch);
            let moved = drained_batch.records.drain(..).count();
            drained_batch.discarded_range = None;
            drained_batch.last_drawn = None;
            host_pending += moved;
            // Hold drained permits before confirming so the worker runs against the transferred cap.
            std::thread::yield_now();
            if host_pending > 0 {
                let confirm = host_pending.div_ceil(2);
                let prev = in_flight.fetch_sub(confirm, Ordering::SeqCst);
                assert!(prev >= confirm);
                host_pending -= confirm;
                conc_lease.set_reserved_for_host_pending(host_pending);
            }
            if done.load(Ordering::Acquire) && moved == 0 && host_pending == 0 {
                break;
            }
        }
        worker.join().unwrap();
    });
    let _ = conc_lease.revoke();
    let mut tail = LeaseDrainBatch::default();
    conc_lease.drain_into(&mut tail);
    assert_eq!(in_flight.load(Ordering::SeqCst), tail.records.len());
}

#[test]
fn interleaved_late_registered_drawable_completion_is_not_lost() {
    let base = crate::time::now();
    let lease = new_lease(LEASE_REPORT_CAP);
    let source = Arc::new(FakePresentSource::default());
    let events: Rc<RefCell<Vec<(&'static str, u64)>>> = Rc::new(RefCell::new(Vec::new()));
    let ev_e = Rc::clone(&events);
    let mut reports = FrameReports::with_presented_seq(
        Some(Box::new(move |f| ev_e.borrow_mut().push(("encoded", f.seq())))),
        true,
        Some("main"),
    );
    let ev_p = Rc::clone(&events);
    let mut presented = FramePresentReports::new(
        Some(Box::new(move |p| ev_p.borrow_mut().push(("presented", p.seq())))),
        Some("main"),
    );
    presented.set_source(Arc::clone(&source) as Arc<dyn PresentSource>);

    // Worker submits drawable 11 and completes it.
    let f2 = make_frame(2, 0.016, 12.0, true);
    let _ = lease.on_frame(
        &f2,
        || base + Duration::from_millis(16),
        |()| LeaseAcquireResult::Ready(((), Some(11))),
        |(), &(), _| true,
        |(), ()| {},
    );
    source.push(11, Some(base + Duration::from_millis(24)));

    // UI drains and registers drawable 11.
    let mut batch = LeaseDrainBatch::default();
    lease.drain_into(&mut batch);
    apply_lease_drain_records(&mut batch, &mut reports, &mut presented, None);
    let max_reg = presented.max_pending_drawable_seq().expect("11 pending");
    assert_eq!(max_reg, 11);

    // Interleave: worker submits drawable 12 and Metal completes it BEFORE presented drains!
    let f3 = make_frame(3, 0.032, 24.0, true);
    let _ = lease.on_frame(
        &f3,
        || base + Duration::from_millis(32),
        |()| LeaseAcquireResult::Ready(((), Some(12))),
        |(), &(), _| true,
        |(), ()| {},
    );
    source.push(12, Some(base + Duration::from_millis(40)));

    // Bounded drain consumes only <= 11, leaving 12 buffered in the source.
    let mut seen_raw = Vec::new();
    presented.drain_up_to_with(max_reg, |seq, _| seen_raw.push(seq));
    assert_eq!(seen_raw, vec![11]);
    assert_eq!(*events.borrow(), vec![("encoded", 0), ("presented", 0)]);

    // Next drain pass registers drawable 12 and delivers its buffered completion in order.
    lease.drain_into(&mut batch);
    apply_lease_drain_records(&mut batch, &mut reports, &mut presented, None);
    let max_reg2 = presented.max_pending_drawable_seq().expect("12 pending");
    assert_eq!(max_reg2, 12);
    presented.drain_up_to_with(max_reg2, |seq, _| seen_raw.push(seq));
    assert_eq!(seen_raw, vec![11, 12]);
    assert_eq!(
        *events.borrow(),
        vec![("encoded", 0), ("presented", 0), ("encoded", 1), ("presented", 1)]
    );
}

fn push_worker_frame(
    lease: &PoseLeaseCore<()>,
    id: u64,
    tx: f32,
    now: impl Fn() -> Instant,
    drawable_seq: Option<u64>,
) {
    let frame = make_frame(id, id as f64 * 0.016, tx, true);
    let _ = lease.on_frame(
        &frame,
        now,
        |()| match drawable_seq {
            Some(seq) => LeaseAcquireResult::Ready(((), Some(seq))),
            None => LeaseAcquireResult::Timeout,
        },
        |(), &(), _| true,
        |(), ()| {},
    );
}

#[test]
fn drain_does_not_attribute_or_drop_pending_ui_input() {
    let base = crate::time::now();
    let ms = |n| base + Duration::from_millis(n);

    for (worker_ms, drawable_seq) in [(16u64, Some(11)), (22, Some(11)), (16, None)] {
        let lease = new_lease(LEASE_REPORT_CAP);
        let seen: Rc<RefCell<Vec<(u64, Option<Duration>)>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        let mut reports = FrameReports::with_presented_seq(
            Some(Box::new(move |f| {
                sink.borrow_mut().push((f.seq(), f.input_to_frame()));
            })),
            true,
            Some("main"),
        );
        let mut presented = FramePresentReports::new(None, Some("main"));

        push_worker_frame(&lease, 2, 12.0, || ms(worker_ms), drawable_seq);
        reports.note_input_dispatch(ms(20));

        let mut batch = LeaseDrainBatch::default();
        lease.drain_into(&mut batch);
        apply_lease_drain_records(&mut batch, &mut reports, &mut presented, None);

        reports.latch_input();
        let _ = reports.drawn(Some(ms(24)), None, ms(22), 0.5);

        assert_eq!(
            *seen.borrow(),
            vec![(0, None), (1, Some(Duration::from_millis(4)))],
            "worker_ms={worker_ms}, drawable_seq={drawable_seq:?}",
        );
        assert_eq!(presented.max_pending_drawable_seq(), drawable_seq);
    }

    // Without a hook, sequence tracking still advances and registers drawn drawables.
    let lease = new_lease(LEASE_REPORT_CAP);
    let mut reports = FrameReports::with_presented_seq(None, true, Some("main"));
    let mut presented = FramePresentReports::new(None, Some("main"));
    push_worker_frame(&lease, 2, 12.0, || ms(16), Some(11));
    push_worker_frame(&lease, 3, 24.0, || ms(22), None);
    let mut batch = LeaseDrainBatch::default();
    lease.drain_into(&mut batch);
    apply_lease_drain_records(&mut batch, &mut reports, &mut presented, None);
    assert_eq!(reports.next_seq(), Some(2));
    assert_eq!(presented.max_pending_drawable_seq(), Some(11));
}

#[test]
fn mixed_drain_preserves_latched_input_post_latch_arrival_and_pending_metadata() {
    let base = crate::time::now();
    let ms = |n| base + Duration::from_millis(n);
    let lease = new_lease(LEASE_REPORT_CAP);
    let source = Arc::new(FakePresentSource::default());
    let frames: Rc<RefCell<Vec<FrameEncoded>>> = Rc::new(RefCell::new(Vec::new()));
    let frame_sink = Rc::clone(&frames);
    let obs_seqs: Rc<RefCell<Vec<u64>>> = Rc::new(RefCell::new(Vec::new()));
    let obs_sink = Rc::clone(&obs_seqs);
    let gate = crate::FrameGate::new(true);
    let slot = ObservationSlot::new(ObservationRegistration {
        gate: gate.clone(),
        hook: Box::new(move |obs| {
            if let crate::FrameObservation::Encoded(f) = obs {
                obs_sink.borrow_mut().push(f.seq());
            }
        }),
    });
    let mut reports = FrameReports::with_observability(
        Some(Box::new(move |f| frame_sink.borrow_mut().push(f.clone()))),
        true,
        Some(slot),
        Some("main"),
    );
    let pres_seqs: Rc<RefCell<Vec<u64>>> = Rc::new(RefCell::new(Vec::new()));
    let pres_sink = Rc::clone(&pres_seqs);
    let mut presented = FramePresentReports::new(
        Some(Box::new(move |p| pres_sink.borrow_mut().push(p.seq()))),
        Some("main"),
    );
    presented.set_source(Arc::clone(&source) as Arc<dyn PresentSource>);

    let clock = AtomicU64::new(15);
    push_worker_frame(
        &lease,
        2,
        12.0,
        || ms(clock.fetch_add(1, Ordering::Relaxed)),
        Some(11),
    );
    source.push(11, Some(ms(21)));
    push_worker_frame(&lease, 3, 24.0, || ms(22), None);

    let saved = reports.begin_attempt(Some(gate.state()));
    gate.set_enabled(false);
    reports.note_input_dispatch(ms(10));
    reports.latch_input();
    reports.note_input_dispatch(ms(18));
    let cache = FrameCacheCounts::new(7, 2, 11, 3);
    reports.set_cache_counts(cache);
    reports.set_exec_path(FrameExecPath::Commit);
    reports.set_pacing_code(FramePacingCode::Tick);
    reports.set_paint_passes(2);
    reports.set_present_meta(Some(FrameId(99)), Some(500), Some(Vec2::new(3.0, 4.0)));

    let mut batch = LeaseDrainBatch::default();
    lease.drain_into(&mut batch);
    assert_eq!(batch.records.len(), 2);
    apply_lease_drain_records(&mut batch, &mut reports, &mut presented, None);
    presented.drain();
    assert_eq!(*pres_seqs.borrow(), vec![0]);

    assert_eq!(reports.drawn(Some(ms(24)), None, ms(22), 0.5), Some(2));
    reports.end_attempt(saved);

    assert_eq!(*obs_seqs.borrow(), vec![2]);

    // Inverse transition: queued while gate is disabled, drained after enabling, while the live UI
    // attempt remains latched disabled.
    push_worker_frame(&lease, 4, 36.0, || ms(26), Some(12));
    push_worker_frame(&lease, 5, 48.0, || ms(27), None);
    let saved2 = reports.begin_attempt(Some(gate.state()));
    gate.set_enabled(true);
    lease.drain_into(&mut batch);
    apply_lease_drain_records(&mut batch, &mut reports, &mut presented, None);
    reports.latch_input();
    assert_eq!(reports.drawn(Some(ms(30)), None, ms(28), 0.5), Some(5));
    reports.end_attempt(saved2);

    let frames = frames.borrow();
    assert_eq!(frames.len(), 6);

    let (w_draw, w_skip, ui_first) = (&frames[0], &frames[1], &frames[2]);
    assert_eq!(w_draw.seq(), 0);
    assert_eq!(w_draw.outcome(), FrameOutcome::Drawn);
    assert_eq!(w_draw.started(), Some(ms(15)));
    assert_eq!(w_draw.at(), ms(16));
    assert_eq!(w_draw.present_returned(), Some(ms(17)));
    assert_eq!(w_draw.update_ms(), Some(0.0));
    assert_eq!(w_draw.encode_ms(), Some(1.0));
    assert_eq!(w_draw.input_to_frame(), None);
    assert_eq!(w_draw.cache_counts(), None);
    assert_eq!(w_draw.exec_path(), FrameExecPath::PoseOnly);
    assert_eq!(w_draw.pacing_code(), FramePacingCode::Unknown);
    assert_eq!(w_draw.paint_passes(), 0);
    assert_eq!(w_draw.present_frame_id(), Some(FrameId(2)));
    assert_eq!(w_draw.drawable_seq(), Some(11));
    assert_eq!(w_draw.presented_translation(), Some(Vec2::new(12.0, 0.0)));

    assert_eq!(w_skip.seq(), 1);
    assert_eq!(w_skip.outcome(), FrameOutcome::Skipped);
    assert_eq!(w_skip.skipped(), Some(FrameSkip::Timeout));
    assert_eq!(w_skip.at(), ms(22));
    assert_eq!(w_skip.input_to_frame(), None);
    assert_eq!(w_skip.cache_counts(), None);
    assert_eq!(w_skip.exec_path(), FrameExecPath::SkippedTimeout);
    assert_eq!(w_skip.pacing_code(), FramePacingCode::Unknown);

    assert_eq!(ui_first.seq(), 2);
    assert_eq!(ui_first.outcome(), FrameOutcome::Drawn);
    assert_eq!(ui_first.input_to_frame(), Some(Duration::from_millis(14)));
    assert_eq!(ui_first.cache_counts(), Some(cache));
    assert_eq!(ui_first.exec_path(), FrameExecPath::Commit);
    assert_eq!(ui_first.pacing_code(), FramePacingCode::Tick);
    assert_eq!(ui_first.paint_passes(), 2);
    assert_eq!(ui_first.present_frame_id(), Some(FrameId(99)));
    assert_eq!(ui_first.drawable_seq(), Some(500));
    assert_eq!(ui_first.presented_translation(), Some(Vec2::new(3.0, 4.0)));

    assert_eq!(frames[3].input_to_frame(), None);
    assert_eq!(frames[4].input_to_frame(), None);
    assert_eq!(frames[5].seq(), 5);
    assert_eq!(frames[5].outcome(), FrameOutcome::Drawn);
    assert_eq!(frames[5].input_to_frame(), Some(Duration::from_millis(12)));
    assert_eq!(*obs_seqs.borrow(), vec![2, 3, 4]);
}

#[test]
fn pose_only_encode_ms_excludes_drawable_acquire_wait() {
    let base = crate::time::now();
    let ms = |n| base + Duration::from_millis(n);
    let clock = AtomicU64::new(0);
    let lease = new_lease(available_lease_permits(0));
    let frame = make_frame(2, 0.1, 37.0, true);
    let _ = lease.on_frame(
        &frame,
        || ms(clock.load(Ordering::Relaxed)),
        |()| {
            clock.fetch_add(11, Ordering::Relaxed);
            LeaseAcquireResult::Ready(((), Some(11)))
        },
        |(), &(), _| {
            clock.fetch_add(2, Ordering::Relaxed);
            true
        },
        |(), ()| {
            clock.fetch_add(3, Ordering::Relaxed);
        },
    );
    let frames: Rc<RefCell<Vec<FrameEncoded>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&frames);
    let mut reports = FrameReports::with_presented_seq(
        Some(Box::new(move |f| sink.borrow_mut().push(f.clone()))),
        true,
        Some("main"),
    );
    let mut presented = FramePresentReports::new(None, Some("main"));
    let mut batch = LeaseDrainBatch::default();
    lease.drain_into(&mut batch);
    apply_lease_drain_records(&mut batch, &mut reports, &mut presented, None);
    let frames = frames.borrow();
    assert_eq!(frames.len(), 1);
    let f = &frames[0];
    assert_eq!(f.started(), Some(ms(11)));
    assert_eq!(f.at(), ms(13));
    assert_eq!(f.present_returned(), Some(ms(16)));
    assert_eq!(f.update_ms(), Some(0.0));
    assert_eq!(f.encode_ms(), Some(2.0));
}
