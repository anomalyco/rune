//! Unit tests for `stall_present` gating, spatial-node snapshot flattening, and `StallLeaseCore`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use rune_motion::{Anim, AnimExt, AnimationStore, NodeId, Spring, Vec2, prop};
use rune_paint::{NO_CLIP, SPATIAL_FLAG_FRAC_OFFSET, SPATIAL_FLAG_HAS_OPACITY, SpatialNode};
use rune_present::spatial_motion::SpatialMotionPath;

use super::snapshot::{CommittedSpatialRow, CommittedSpatialSnapshot};
use super::{
    MAX_STALL_RECORDS, StallFrameRecord, StallGate, StallLeaseCore, TurnOutcome, WorkerWake,
    parse_enabled_env, stall_grace,
};

fn eligible_gate() -> StallGate {
    StallGate {
        enabled: true,
        shown: true,
        uncovered: true,
        surface_ok: true,
        ..StallGate::default()
    }
}

#[test]
fn env_opt_out_and_grace_bounds() {
    assert!(parse_enabled_env(None));
    assert!(parse_enabled_env(Some("1")));
    assert!(parse_enabled_env(Some("true")));
    assert!(!parse_enabled_env(Some("0")));
    assert!(!parse_enabled_env(Some(" off ")));
    assert!(!parse_enabled_env(Some("FALSE")));
    assert!(!parse_enabled_env(Some("no")));

    assert_eq!(stall_grace(Duration::from_millis(16)), Duration::from_millis(4));
    assert_eq!(stall_grace(Duration::from_millis(8)), Duration::from_millis(2));
    assert_eq!(stall_grace(Duration::from_millis(4)), Duration::from_millis(2));
    assert_eq!(stall_grace(Duration::from_millis(100)), Duration::from_millis(4));
}

#[test]
fn gate_rejects_every_unsafe_condition() {
    assert!(eligible_gate().eligible());
    assert!(!StallGate { live_resize: true, ..eligible_gate() }.eligible());
    assert!(!StallGate { transactional: true, ..eligible_gate() }.eligible());
    assert!(!StallGate { minimized: true, ..eligible_gate() }.eligible());
    assert!(!StallGate { uncovered: false, ..eligible_gate() }.eligible());
    assert!(!StallGate { has_native_overlays: true, ..eligible_gate() }.eligible());
    assert!(!StallGate { has_compositor: true, ..eligible_gate() }.eligible());
    assert!(!StallGate { gpu_lost: true, ..eligible_gate() }.eligible());
    assert!(!StallGate { needs_commit: true, ..eligible_gate() }.eligible());
}

#[test]
fn snapshot_flattens_position_opacity_and_child_clip_and_clamps_horizon() {
    let mut store = AnimationStore::new();
    let id = NodeId(1);
    store.set(id, prop::OFFSET, Vec2::new(0.0, 0.0));
    store.set(id, prop::OPACITY, 1.0);
    store.animate(id, prop::OFFSET, Vec2::new(200.0, 0.0), Spring::new(0.5, 0.0));
    store.animate(id, prop::OPACITY, 0.5, Spring::new(0.5, 0.0));
    store.tick_at(0.02);

    let anchor = crate::time::now();
    let parent_path = SpatialMotionPath {
        base_position: [0.0, 0.0],
        base_opacity: 1.0,
        base_scale: 1.0,
        position: store.snapshot_moving_vec2(id, prop::OFFSET),
        opacity: store.snapshot_moving_f32(id, prop::OPACITY),
        scale: None,
    };
    let snap = CommittedSpatialSnapshot {
        revision: 1,
        scale: 2.0,
        viewport_px: [0.0, 0.0, 800.0, 400.0],
        store_now: 0.02,
        time_scale: 1.0,
        anchor,
        rows: vec![
            CommittedSpatialRow::IDENTITY,
            CommittedSpatialRow {
                parent: 0,
                is_rigid: true,
                snap_int: [false, false],
                local_clip_px: [0.0, 0.0, 800.0, 400.0],
                own_bounds_px: [0.0, 120.0, 144.0, 216.0],
                populated_local_rect: [-100.0, 0.0, 800.0, 400.0],
                motion: Some(parent_path),
                ..CommittedSpatialRow::IDENTITY
            },
            CommittedSpatialRow {
                parent: 1,
                is_rigid: true,
                snap_int: [true, true],
                local_clip_px: [10.0, 120.0, 100.0, 200.0],
                base_delta_px: [8.0, 4.0],
                base_opacity: 0.8,
                ..CommittedSpatialRow::IDENTITY
            },
        ],
    };

    let mut out = Vec::new();
    let mid = snap
        .flatten_at(anchor + Duration::from_millis(100), &mut out)
        .expect("mid flatten");
    assert!(mid.changed && !mid.all_settled && !mid.at_horizon);
    assert_eq!(out.len(), 3);
    assert_eq!(out[0], SpatialNode::IDENTITY);
    assert!(out[1].offset[0] > 0.0 && out[1].offset[0] < 400.0);
    assert!(out[1].opacity < 1.0 && out[1].opacity > 0.5);
    assert_ne!(out[1].meta & SPATIAL_FLAG_HAS_OPACITY, 0);
    if out[1].offset[0].fract() != 0.0 {
        assert_ne!(out[1].meta & SPATIAL_FLAG_FRAC_OFFSET, 0);
    }
    // Child inherits parent's moved offset, translated clip, and cumulative opacity.
    assert!((out[2].offset[0] - (out[1].offset[0] + 8.0)).abs() < 1e-4);
    assert!((out[2].offset[1] - 4.0).abs() < 1e-4);
    assert!((out[2].clip[0] - (10.0 + out[1].offset[0])).abs() < 1e-4);
    assert!((out[2].opacity - out[1].opacity * 0.8).abs() < 1e-5);

    // Past MAX_GAP (250 ms), store_now clamps to anchor + 0.25 s.
    let far = snap
        .flatten_at(anchor + Duration::from_millis(600), &mut out)
        .expect("clamped flatten");
    assert!(far.at_horizon);
    assert!((far.store_now - 0.27).abs() < 1e-9);
}

#[test]
fn snapshot_fails_closed_on_scale_unpainted_edge_and_delayed_segment() {
    let mut store = AnimationStore::new();
    let id = NodeId(2);
    store.set(id, prop::OFFSET, Vec2::new(0.0, 0.0));
    store.set(id, prop::SCALE, 0.5);
    store.animate(id, prop::OFFSET, Vec2::new(200.0, 0.0), Spring::new(0.3, 0.0));
    store.animate(id, prop::SCALE, 1.0, Spring::new(0.3, 0.0));
    store.tick_at(0.01);
    let anchor = crate::time::now();

    // Non-identity scale fails closed.
    let scaled = CommittedSpatialSnapshot {
        revision: 1,
        scale: 1.0,
        viewport_px: [0.0, 0.0, 400.0, 200.0],
        store_now: 0.01,
        time_scale: 1.0,
        anchor,
        rows: vec![
            CommittedSpatialRow::IDENTITY,
            CommittedSpatialRow {
                parent: 0,
                is_rigid: true,
                snap_int: [false, false],
                local_clip_px: NO_CLIP,
                motion: Some(SpatialMotionPath {
                    base_position: [0.0, 0.0],
                    base_opacity: 1.0,
                    base_scale: 0.5,
                    position: None,
                    opacity: None,
                    scale: store.snapshot_moving_f32(id, prop::SCALE),
                }),
                ..CommittedSpatialRow::IDENTITY
            },
        ],
    };
    let mut out = Vec::new();
    assert!(scaled.flatten_at(anchor + Duration::from_millis(50), &mut out).is_none());

    // Moving an unpainted left edge of a wide panel into the viewport fails closed.
    let clipped = CommittedSpatialSnapshot {
        revision: 2,
        scale: 1.0,
        viewport_px: [0.0, 0.0, 400.0, 200.0],
        store_now: 0.01,
        time_scale: 1.0,
        anchor,
        rows: vec![
            CommittedSpatialRow::IDENTITY,
            CommittedSpatialRow {
                parent: 0,
                is_rigid: true,
                snap_int: [false, false],
                local_clip_px: [0.0, 0.0, 400.0, 200.0],
                own_bounds_px: [-200.0, 0.0, 400.0, 100.0],
                populated_local_rect: [0.0, 0.0, 400.0, 200.0],
                motion: Some(SpatialMotionPath {
                    base_position: [0.0, 0.0],
                    base_opacity: 1.0,
                    base_scale: 1.0,
                    position: store.snapshot_moving_vec2(id, prop::OFFSET),
                    opacity: None,
                    scale: None,
                }),
                ..CommittedSpatialRow::IDENTITY
            },
        ],
    };
    assert!(clipped.flatten_at(anchor + Duration::from_millis(120), &mut out).is_none());

    // Delayed segment coming due stops replay.
    store.animate(id, prop::OFFSET, Vec2::new(0.0, 0.0), Anim::from(Spring::new(0.3, 0.0)).delay(0.05));
    let delayed = CommittedSpatialSnapshot {
        rows: vec![
            CommittedSpatialRow::IDENTITY,
            CommittedSpatialRow {
                parent: 0,
                is_rigid: true,
                snap_int: [false, false],
                local_clip_px: NO_CLIP,
                motion: Some(SpatialMotionPath {
                    base_position: [0.0, 0.0],
                    base_opacity: 1.0,
                    base_scale: 1.0,
                    position: store.snapshot_moving_vec2(id, prop::OFFSET),
                    opacity: None,
                    scale: None,
                }),
                ..CommittedSpatialRow::IDENTITY
            },
        ],
        ..clipped
    };
    assert!(delayed.flatten_at(anchor + Duration::from_millis(20), &mut out).is_some());
    assert!(delayed.flatten_at(anchor + Duration::from_millis(80), &mut out).is_none());
}

#[test]
fn lease_core_revoke_waits_for_in_flight_and_cancels_before_due() {
    let core = Arc::new(StallLeaseCore::<u32>::new());
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let runs = Arc::new(AtomicUsize::new(0));
    let finished_before_revoke = Arc::new(AtomicBool::new(false));

    let wc = Arc::clone(&core);
    let wr = Arc::clone(&runs);
    let wf = Arc::clone(&finished_before_revoke);
    let handle = std::thread::spawn(move || {
        loop {
            match wc.wait_next() {
                WorkerWake::Shutdown => break,
                WorkerWake::Run { epoch, payload, .. } => {
                    wr.fetch_add(1, Ordering::AcqRel);
                    if *payload == 2 {
                        entered_tx.send(epoch).ok();
                        release_rx.recv().ok();
                        wf.store(true, Ordering::Release);
                    }
                    let now = crate::time::now();
                    wc.finish_turn(
                        epoch,
                        TurnOutcome::Disarm {
                            wrote_gpu: true,
                            record: Some(StallFrameRecord {
                                drawable_seq: u64::from(*payload),
                                started: now,
                                encoded: now,
                                present_returned: now,
                            }),
                        },
                    );
                }
            }
        }
    });

    // Revoke well before `first_due`: worker must not run.
    core.arm(1, crate::time::now() + Duration::from_secs(5));
    let out1 = core.revoke();
    assert!(out1.was_armed && !out1.drew_any && out1.records.is_empty());
    assert_eq!(runs.load(Ordering::Acquire), 0);

    // Arm due immediately and ensure `revoke` blocks until the in-flight turn completes.
    let ep = core.arm(2, crate::time::now());
    assert_eq!(entered_rx.recv_timeout(Duration::from_secs(2)).unwrap(), ep);
    let rc = Arc::clone(&core);
    let revoker = std::thread::spawn(move || rc.revoke());
    std::thread::sleep(Duration::from_millis(15));
    assert!(!revoker.is_finished());
    assert_ne!(core.epoch(), ep);
    release_tx.send(()).unwrap();
    let out2 = revoker.join().unwrap();
    assert!(finished_before_revoke.load(Ordering::Acquire));
    assert!(out2.was_armed && out2.drew_any);
    assert_eq!(out2.records.len(), 1);
    assert_eq!(out2.records[0].drawable_seq, 2);

    let _ = core.begin_shutdown();
    handle.join().unwrap();
}

#[test]
fn lease_core_bounds_records_and_self_disarms() {
    let core = StallLeaseCore::<()>::new();
    let now = crate::time::now();
    let ep = core.arm((), now);
    for i in 0..MAX_STALL_RECORDS {
        let WorkerWake::Run { epoch, .. } = core.wait_next() else {
            panic!("expected run");
        };
        assert_eq!(epoch, ep);
        core.finish_turn(
            epoch,
            TurnOutcome::Continue {
                next_due: now,
                wrote_gpu: true,
                record: Some(StallFrameRecord {
                    drawable_seq: (i + 1) as u64,
                    started: now,
                    encoded: now,
                    present_returned: now,
                }),
            },
        );
    }
    let out = core.revoke();
    assert_eq!(out.records.len(), MAX_STALL_RECORDS);
    assert!(out.drew_any);
}
