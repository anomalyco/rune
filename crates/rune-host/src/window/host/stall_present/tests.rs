//! Unit tests for `stall_present` gating, spatial-node snapshot flattening, and `StallLeaseCore`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use rune_motion::{Anim, AnimExt, AnimationStore, NodeId, Spring, Vec2, prop};
use rune_paint::{NO_CLIP, SPATIAL_FLAG_FRAC_OFFSET, SPATIAL_FLAG_HAS_OPACITY, SpatialNode};
use rune_present::spatial_motion::SpatialMotionPath;

use super::snapshot::{CommittedSpatialRow, CommittedSpatialSnapshot};
use super::{
    MAX_STALL_RECORDS, StallFrameRecord, StallGate, StallLeaseCore, TIMEOUT_RETRY, TurnOutcome,
    WorkerWake, advance_due, floor_to_refresh_grid, parse_enabled_env, round_to_refresh_grid,
    stall_grace, stall_sample_time,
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
        quads: Vec::new(),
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
        quads: Vec::new(),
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
        quads: Vec::new(),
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
                                drawable_seq: Some(u64::from(*payload)),
                                started: now,
                                encoded: now,
                                present_returned: now,
                                sample_at: now,
                                presented_slot: None,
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
    assert_eq!(out2.records[0].drawable_seq, Some(2));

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
                    drawable_seq: Some((i + 1) as u64),
                    started: now,
                    encoded: now,
                    present_returned: now,
                    sample_at: now,
                    presented_slot: None,
                }),
            },
        );
    }
    let out = core.revoke();
    assert_eq!(out.records.len(), MAX_STALL_RECORDS);
    assert!(out.drew_any);
}

#[test]
fn snapshot_flattens_nested_scroll_child_and_rejects_unpopulated_scroll() {
    let mut store = AnimationStore::new();
    let id = NodeId(10);
    store.set(id, prop::OFFSET, Vec2::new(-300.0, 0.0));
    store.animate(id, prop::OFFSET, Vec2::new(0.0, 0.0), Spring::new(0.4, 0.0));
    store.tick_at(0.02);
    let anchor = crate::time::now();
    let path = SpatialMotionPath {
        base_position: [-300.0, 0.0],
        base_opacity: 1.0,
        base_scale: 1.0,
        position: store.snapshot_moving_vec2(id, prop::OFFSET),
        opacity: None,
        scale: None,
    };
    let mut snap = CommittedSpatialSnapshot {
        revision: 1,
        scale: 2.0,
        viewport_px: [0.0, 0.0, 1600.0, 1000.0],
        store_now: 0.02,
        time_scale: 1.0,
        anchor,
        rows: vec![
            CommittedSpatialRow::IDENTITY,
            CommittedSpatialRow {
                parent: 0,
                is_rigid: true,
                snap_int: [true, true],
                local_clip_px: [0.0, 0.0, 1600.0, 1000.0],
                own_bounds_px: [0.0, 0.0, 640.0, 1000.0],
                populated_local_rect: [-100.0, 0.0, 700.0, 1000.0],
                motion: Some(path),
                ..CommittedSpatialRow::IDENTITY
            },
            CommittedSpatialRow {
                parent: 1,
                is_scroll: true,
                snap_int: [true, true],
                local_clip_px: [0.0, 80.0, 640.0, 960.0],
                own_bounds_px: [0.0, 80.0, 640.0, 960.0],
                populated_local_rect: [0.0, 80.0, 640.0, 960.0],
                base_delta_px: [0.0, -20.0],
                ..CommittedSpatialRow::IDENTITY
            },
        ],
        quads: Vec::new(),
    };
    let mut out = Vec::new();
    let res = snap.flatten_at(anchor + Duration::from_millis(120), &mut out).expect("flatten");
    assert!(res.changed);
    assert_eq!(out[1].offset[0].fract(), 0.0, "whole-pixel snapped drawer");
    assert_eq!(out[2].offset, [out[1].offset[0], -20.0]);
    assert_eq!(out[2].clip[2], 640.0 + out[1].offset[0]);

    // An unpopulated nested scroll child must fail closed once visible.
    snap.rows[2].populated_local_rect = [0.0; 4];
    assert!(snap.flatten_at(anchor + Duration::from_millis(120), &mut out).is_none());
}

#[test]
fn snapshot_samples_layer_and_scrim_quads_and_guards_cropped_edges() {
    use rune_paint::{Instance, LayerSpec, LayerTransform};
    use rune_render_core::draw::replay::ReplayQuadSlot;
    use super::quads::{CommittedQuad, bind_quad_slots};

    let mut store = AnimationStore::new();
    let scrim_id = NodeId(20);
    let layer_id = NodeId(21);
    let scale_id = NodeId(22);
    store.set(scrim_id, prop::OPACITY, 0.2);
    store.animate(scrim_id, prop::OPACITY, 1.0, Spring::new(0.3, 0.0));
    store.set(layer_id, prop::OFFSET, Vec2::new(-40.0, 0.0));
    store.set(layer_id, prop::OPACITY, 0.8);
    store.animate(layer_id, prop::OFFSET, Vec2::new(-200.0, 0.0), Spring::new(0.3, 0.0));
    store.animate(layer_id, prop::OPACITY, 0.0, Spring::new(0.3, 0.0));
    store.set(scale_id, prop::SCALE, 0.96);
    store.animate(scale_id, prop::SCALE, 1.0, Spring::new(0.3, 0.0));
    store.tick_at(0.02);

    let anchor = crate::time::now();
    let vp = [0.0, 0.0, 800.0, 600.0];
    let scrim_base = Instance {
        rect: [0.0, 0.0, 800.0, 600.0],
        fill: [0.0, 0.0, 0.0, 0.1],
        clip: vp,
        ..bytemuck::Zeroable::zeroed()
    };
    let exit_rect = [0.0, 0.0, 260.0, 600.0]; // left 40 px cropped offscreen at x = -40..0
    let exit_base = Instance::begin_layer(exit_rect, vp, LayerSpec { opacity: 0.8, ..Default::default() });
    let affine_base = Instance::begin_layer([200.0, 100.0, 300.0, 200.0], vp, LayerSpec { opacity: 0.5, ..Default::default() })
        .with_layer_transform(LayerTransform::Affine([0.96, 0.0, 0.0, 0.96, 14.0, 8.0]));

    let snap = CommittedSpatialSnapshot {
        revision: 1,
        scale: 1.0,
        viewport_px: vp,
        store_now: 0.02,
        time_scale: 1.0,
        anchor,
        rows: Vec::new(),
        quads: vec![
            CommittedQuad::Animated {
                base_quad: scrim_base,
                base_rect: scrim_base.rect,
                is_layer: false,
                is_affine: false,
                hw_bilinear: false,
                pivot_px: [0.0; 2],
                opacity_scale: 1.0,
                unscaled_fill: [0.0, 0.0, 0.0, 0.5],
                bounds_px: vp,
                committed_offset_pt: [0.0; 2],
                motion: SpatialMotionPath {
                    base_position: [0.0; 2],
                    base_opacity: 0.2,
                    base_scale: 1.0,
                    position: None,
                    opacity: store.snapshot_moving_f32(scrim_id, prop::OPACITY),
                    scale: None,
                },
                presence: None,
            },
            CommittedQuad::Animated {
                base_quad: exit_base,
                base_rect: exit_rect,
                is_layer: true,
                is_affine: false,
                hw_bilinear: false,
                pivot_px: [0.0; 2],
                opacity_scale: 1.0,
                unscaled_fill: [0.0; 4],
                bounds_px: [-40.0, 0.0, 260.0, 600.0],
                committed_offset_pt: [-40.0, 0.0],
                motion: SpatialMotionPath {
                    base_position: [-40.0, 0.0],
                    base_opacity: 0.8,
                    base_scale: 1.0,
                    position: store.snapshot_moving_vec2(layer_id, prop::OFFSET),
                    opacity: store.snapshot_moving_f32(layer_id, prop::OPACITY),
                    scale: None,
                },
                presence: None,
            },
            CommittedQuad::Animated {
                base_quad: affine_base,
                base_rect: [200.0, 100.0, 300.0, 200.0],
                is_layer: true,
                is_affine: true,
                hw_bilinear: true,
                pivot_px: [350.0, 200.0],
                opacity_scale: 1.0,
                unscaled_fill: [0.0; 4],
                bounds_px: [200.0, 100.0, 500.0, 300.0],
                committed_offset_pt: [0.0; 2],
                motion: SpatialMotionPath {
                    base_position: [0.0; 2],
                    base_opacity: 0.5,
                    base_scale: 0.96,
                    position: None,
                    opacity: None,
                    scale: store.snapshot_moving_f32(scale_id, prop::SCALE),
                },
                presence: None,
            },
        ],
    };
    let (mut nodes, mut quads) = (Vec::new(), Vec::new());
    let res = snap.flatten_with_quads_at(anchor + Duration::from_millis(100), &mut nodes, &mut quads).expect("quad flatten");
    assert!(res.changed && nodes.is_empty() && quads.len() == 3);
    assert!(quads[0].fill[3] > 0.1 && quads[0].fill[3] < 0.5, "scrim faded up");
    assert!(quads[1].rect[0] < 0.0 && quads[1].fill[3] < 0.8, "exiting layer slid left and faded");
    assert_eq!(quads[2].fill[0], 1.0, "hw_bilinear preserved on affine layer");

    // Pulling a cropped left edge inward into the viewport must fail closed.
    let mut inward = store;
    let in_id = NodeId(23);
    inward.set(in_id, prop::OFFSET, Vec2::new(-40.0, 0.0));
    inward.animate(in_id, prop::OFFSET, Vec2::new(0.0, 0.0), Spring::new(0.3, 0.0));
    inward.tick_at(0.03);
    let bad_quad = CommittedQuad::Animated {
        base_quad: exit_base,
        base_rect: exit_rect,
        is_layer: true,
        is_affine: false,
        hw_bilinear: false,
        pivot_px: [0.0; 2],
        opacity_scale: 1.0,
        unscaled_fill: [0.0; 4],
        bounds_px: [-40.0, 0.0, 260.0, 600.0],
        committed_offset_pt: [-40.0, 0.0],
        motion: SpatialMotionPath {
            base_position: [-40.0, 0.0],
            base_opacity: 0.8,
            base_scale: 1.0,
            position: inward.snapshot_moving_vec2(in_id, prop::OFFSET),
            opacity: None,
            scale: None,
        },
        presence: None,
    };
    assert!(bad_quad.sample_at(0.15, 1.0, vp).is_none());

    // A layer target that baked a moving SpatialNode must fail closed during bind.
    let slot = ReplayQuadSlot {
        inst_idx: 4,
        is_layer: true,
        is_affine: false,
        hw_bilinear: false,
        rect: exit_rect,
        base_quad: exit_base,
        spatial_mask: [1 << 2, 0, 0, 0],
    };
    assert!(bind_quad_slots(&[slot], &[], [1 << 2, 0, 0, 0]).is_none());
    assert!(bind_quad_slots(&[slot], &[], [1 << 3, 0, 0, 0]).is_some());
}

#[test]
fn presented_time_slot_tracks_pending_presented_and_discarded() {
    use crate::frame::present_time::slot::{PresentedTimeSlot, SlotState};

    let now = crate::time::now() + Duration::from_secs(10);
    let slot = PresentedTimeSlot::default();
    let mut clock_calls = 0usize;
    assert_eq!(
        slot.read_with(|| {
            clock_calls += 1;
            (now, 100.0)
        }),
        SlotState::Pending,
    );
    assert_eq!(clock_calls, 0, "pending slot must not read the media clock");

    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        slot.record(bad);
        assert_eq!(
            slot.read_with(|| {
                clock_calls += 1;
                (now, 100.0)
            }),
            SlotState::Discarded,
            "value {bad} must mark slot discarded",
        );
    }
    assert_eq!(clock_calls, 0, "discarded slot must not read the media clock");

    slot.record(99.95);
    let state = slot.read_with(|| {
        clock_calls += 1;
        (now, 100.0)
    });
    assert_eq!(clock_calls, 1);
    let SlotState::Presented(at) = state else {
        panic!("expected Presented, got {state:?}");
    };
    let diff = now.saturating_duration_since(at);
    assert!(
        diff >= Duration::from_millis(49) && diff <= Duration::from_millis(51),
        "expected ~50 ms ago, got {diff:?}",
    );
}

#[test]
fn stall_hit_history_selects_frame_visible_at_event_time() {
    use super::hit::{StallHitHistory, StallPresentedPose};
    use crate::frame::present_time::slot::PresentedTimeSlot;
    use crate::runtime::paint::spatial::pose::SpatialPoseStamp;

    let base = crate::time::now() + Duration::from_secs(10);
    let media_base = 100.0f64;
    let clock = || (base, media_base);
    let snap = Arc::new(CommittedSpatialSnapshot {
        revision: 1,
        scale: 2.0,
        viewport_px: [0.0, 0.0, 400.0, 400.0],
        store_now: 0.0,
        time_scale: 1.0,
        anchor: base,
        rows: vec![CommittedSpatialRow::IDENTITY, CommittedSpatialRow::IDENTITY],
        quads: Vec::new(),
    });
    let stamp = SpatialPoseStamp {
        build_gen: 1,
        hit_geom_gen: 1,
        content_hash: 42,
        nodes_len: 2,
        scale_bits: 2.0f32.to_bits(),
    };
    let mut hist = StallHitHistory::new(stamp, snap);
    assert!(hist.is_empty());
    assert_eq!(hist.sample_at_for(Some(base + Duration::from_millis(50)), clock), None);
    assert_eq!(hist.sample_at_for(None, clock), None);

    // Frame 1: sampled at +37 ms, actually scanned out at +33 ms.
    let s1 = Arc::new(PresentedTimeSlot::default());
    s1.record(media_base + 0.033);
    let sample1 = base + Duration::from_millis(37);
    hist.push(StallPresentedPose {
        sample_at: sample1,
        fallback_visible_at: sample1,
        presented_slot: Some(s1),
    });

    // Frame 2: sampled at +54 ms, skipped/discarded by Metal (presentedTime == 0.0).
    let s2 = Arc::new(PresentedTimeSlot::default());
    s2.record(0.0);
    let sample2 = base + Duration::from_millis(54);
    hist.push(StallPresentedPose {
        sample_at: sample2,
        fallback_visible_at: sample2,
        presented_slot: Some(s2),
    });

    // Frame 3: sampled at +70 ms, actually scanned out at +67 ms.
    let s3 = Arc::new(PresentedTimeSlot::default());
    s3.record(media_base + 0.067);
    let sample3 = base + Duration::from_millis(70);
    hist.push(StallPresentedPose {
        sample_at: sample3,
        fallback_visible_at: sample3,
        presented_slot: Some(s3),
    });

    // Frame 4: still pending callback; fallback visible at +87 ms.
    let s4 = Arc::new(PresentedTimeSlot::default());
    let sample4 = base + Duration::from_millis(87);
    hist.push(StallPresentedPose {
        sample_at: sample4,
        fallback_visible_at: sample4,
        presented_slot: Some(s4),
    });

    // Before frame 1 scanned out -> main thread's committed frame (None).
    assert_eq!(hist.sample_at_for(Some(base + Duration::from_millis(20)), clock), None);
    // Between frame 1 scanout (33 ms) and frame 3 scanout (67 ms), skipping discarded frame 2.
    assert_eq!(hist.sample_at_for(Some(base + Duration::from_millis(35)), clock), Some(sample1));
    assert_eq!(hist.sample_at_for(Some(base + Duration::from_millis(60)), clock), Some(sample1));
    // After frame 3 scanout (67 ms), before pending frame 4's fallback (87 ms).
    assert_eq!(hist.sample_at_for(Some(base + Duration::from_millis(80)), clock), Some(sample3));
    // At/after pending frame 4's fallback (87 ms).
    assert_eq!(hist.sample_at_for(Some(base + Duration::from_millis(90)), clock), Some(sample4));
    // Missing timestamp selects the latest non-discarded frame.
    assert_eq!(hist.sample_at_for(None, clock), Some(sample4));

    // Trailing discarded frame is ignored when selecting latest without timestamp.
    let s5 = Arc::new(PresentedTimeSlot::default());
    s5.record(0.0);
    hist.push(StallPresentedPose {
        sample_at: base + Duration::from_millis(104),
        fallback_visible_at: base + Duration::from_millis(104),
        presented_slot: Some(s5),
    });
    assert_eq!(hist.sample_at_for(None, clock), Some(sample4));

    // Bounded at MAX_STALL_RECORDS.
    for i in 0..MAX_STALL_RECORDS + 10 {
        let t = base + Duration::from_millis(200 + i as u64);
        hist.push(StallPresentedPose {
            sample_at: t,
            fallback_visible_at: t,
            presented_slot: None,
        });
    }
    assert_eq!(hist.len(), MAX_STALL_RECORDS);
}

#[test]
fn lease_core_tracks_pending_records_without_drawable_seq() {
    let core = StallLeaseCore::<()>::new();
    assert!(!core.has_pending_records());
    let now = crate::time::now();
    let ep = core.arm((), now);
    let WorkerWake::Run { epoch, .. } = core.wait_next() else {
        panic!("expected run");
    };
    assert_eq!(epoch, ep);
    core.finish_turn(
        epoch,
        TurnOutcome::Disarm {
            wrote_gpu: true,
            record: Some(StallFrameRecord {
                drawable_seq: None,
                started: now,
                encoded: now,
                present_returned: now,
                sample_at: now + Duration::from_millis(8),
                presented_slot: None,
            }),
        },
    );
    assert!(core.has_pending_records());
    let mut drained = Vec::new();
    core.drain_records(&mut drained);
    assert!(!core.has_pending_records());
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].drawable_seq, None);
    assert_eq!(drained[0].sample_at, now + Duration::from_millis(8));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_input_time_prefers_window_event_timestamp() {
    use rune_objc::foundation::NSProcessInfo;
    use winit::event::{DeviceId, ElementState, MouseButton, WindowEvent};

    let uptime = NSProcessInfo::process_info().system_uptime();
    let past_secs = (uptime - 0.12).max(0.001);
    let event = WindowEvent::MouseInput {
        device_id: DeviceId::dummy(),
        state: ElementState::Pressed,
        button: MouseButton::Left,
        time: Duration::try_from_secs_f64(past_secs).ok(),
    };
    let before = crate::time::now();
    let _guard = crate::input::time::arrived(&event).expect("mouse input opens scope");
    let stamped = crate::input::time::current().expect("current() is set");
    let age = before.saturating_duration_since(stamped);
    assert!(
        age >= Duration::from_millis(80) && age <= Duration::from_secs(2),
        "expected ~120 ms event age from WindowEvent::time, got {age:?}",
    );
}

#[test]
fn stall_sample_time_snaps_late_wakeups_to_refresh_grid() {
    let base = crate::time::now();
    // 60 Hz: on-time, +4.3 ms, and +10 ms late wake-ups all land on the same refresh slot.
    let p60 = Duration::from_nanos(16_666_666);
    let submitted = base + Duration::from_millis(2);
    let anchor = base + p60;
    let lead = anchor - submitted;
    let first_due = submitted + p60 + stall_grace(p60);

    let on_time = stall_sample_time(anchor, p60, first_due, lead, None);
    let median_late =
        stall_sample_time(anchor, p60, first_due + Duration::from_micros(4_300), lead, None);
    let ten_ms_late =
        stall_sample_time(anchor, p60, first_due + Duration::from_millis(10), lead, None);
    assert_eq!(on_time, anchor + p60);
    assert_eq!(median_late, anchor + p60);
    assert_eq!(ten_ms_late, anchor + p60);

    // Next on-time wake-up advances by exactly one refresh period (no 1.5x / 0.5x bounce).
    let second = stall_sample_time(anchor, p60, first_due + p60, lead, Some(ten_ms_late));
    assert_eq!(second, anchor + 2 * p60);

    // A wake-up that slips past the next refresh boundary skips ahead by whole refreshes.
    let skipped_one =
        stall_sample_time(anchor, p60, first_due + Duration::from_millis(14), lead, None);
    let skipped_three = stall_sample_time(
        anchor,
        p60,
        first_due + 3 * p60 + Duration::from_millis(5),
        lead,
        Some(skipped_one),
    );
    assert_eq!(skipped_one, anchor + 2 * p60);
    assert_eq!(skipped_three, anchor + 4 * p60);

    // 120 Hz: sub-refresh jitter snaps cleanly; a 10 ms delay skips ahead to the next slot.
    let p120 = Duration::from_nanos(8_333_333);
    let sub120 = base + Duration::from_millis(1);
    let anchor120 = base + p120;
    let lead120 = anchor120 - sub120;
    let due120 = sub120 + p120 + stall_grace(p120);
    assert_eq!(stall_sample_time(anchor120, p120, due120, lead120, None), anchor120 + p120);
    assert_eq!(
        stall_sample_time(anchor120, p120, due120 + Duration::from_micros(3_500), lead120, None),
        anchor120 + p120,
    );
    assert_eq!(
        stall_sample_time(anchor120, p120, due120 + Duration::from_millis(10), lead120, None),
        anchor120 + 2 * p120,
    );
}

#[test]
fn stall_sample_time_and_grid_rounding_handle_monotonicity_and_fallbacks() {
    let base = crate::time::now();
    let anchor = base + Duration::from_millis(20);
    let period = Duration::from_millis(16);

    // Early wake-up clamps to `anchor`.
    assert_eq!(
        stall_sample_time(anchor, period, base, Duration::from_millis(5), None),
        anchor,
    );
    // Never moves backward relative to `prev_sample`.
    let prev = anchor + 3 * period;
    assert_eq!(
        stall_sample_time(anchor, period, anchor + period, Duration::ZERO, Some(prev)),
        prev,
    );
    // Zero period falls back to raw `(started + lead).max(anchor)` and still honors `prev_sample`.
    assert_eq!(
        stall_sample_time(anchor, Duration::ZERO, anchor + Duration::from_millis(7), Duration::from_millis(3), None),
        anchor + Duration::from_millis(10),
    );
    assert_eq!(
        stall_sample_time(anchor, Duration::ZERO, anchor + Duration::from_millis(7), Duration::ZERO, Some(prev)),
        prev,
    );

    // `floor_to_refresh_grid` and `round_to_refresh_grid` boundaries, including odd-ns ties.
    assert_eq!(floor_to_refresh_grid(anchor, period, base), anchor);
    assert_eq!(round_to_refresh_grid(anchor, period, base), anchor);
    assert_eq!(
        round_to_refresh_grid(anchor, Duration::ZERO, anchor + Duration::from_millis(9)),
        anchor + Duration::from_millis(9),
    );
    assert_eq!(round_to_refresh_grid(anchor, period, anchor + Duration::from_millis(7)), anchor);
    assert_eq!(
        round_to_refresh_grid(anchor, period, anchor + Duration::from_millis(8)),
        anchor + period,
    );
    let odd = Duration::from_nanos(11);
    assert_eq!(round_to_refresh_grid(anchor, odd, anchor + Duration::from_nanos(5)), anchor);
    assert_eq!(round_to_refresh_grid(anchor, odd, anchor + Duration::from_nanos(6)), anchor + odd);
}

#[test]
fn advance_due_preserves_refresh_phase_across_overruns_and_retries() {
    let first_due = crate::time::now() + Duration::from_millis(20);
    let period = Duration::from_nanos(16_666_666);

    assert_eq!(advance_due(first_due, period, first_due), first_due + period);
    assert_eq!(
        advance_due(first_due, period, first_due + TIMEOUT_RETRY),
        first_due + period,
    );
    assert_eq!(
        advance_due(first_due, period, first_due + period),
        first_due + 2 * period,
    );
    assert_eq!(
        advance_due(first_due, period, first_due + 2 * period + Duration::from_millis(10)),
        first_due + 3 * period,
    );
    let now = first_due + Duration::from_millis(5);
    assert_eq!(advance_due(first_due, Duration::ZERO, now), now);
}

#[test]
fn snapshot_produces_identical_pose_for_jittered_wakeups_in_same_refresh() {
    let mut store = AnimationStore::new();
    let id = NodeId(7);
    store.set(id, prop::OFFSET, Vec2::new(0.0, 0.0));
    store.animate(id, prop::OFFSET, Vec2::new(300.0, 0.0), Spring::new(0.4, 0.0));
    store.tick_at(0.05);

    let base = crate::time::now();
    let period = Duration::from_nanos(16_666_666);
    let submitted = base + Duration::from_millis(2);
    let anchor = base + period;
    let lead = anchor - submitted;
    let first_due = submitted + period + stall_grace(period);

    let snap = CommittedSpatialSnapshot {
        revision: 1,
        scale: 2.0,
        viewport_px: [0.0, 0.0, 800.0, 400.0],
        store_now: 0.05,
        time_scale: 1.0,
        anchor,
        rows: vec![
            CommittedSpatialRow::IDENTITY,
            CommittedSpatialRow {
                parent: 0,
                is_rigid: true,
                snap_int: [false, false],
                local_clip_px: [0.0, 0.0, 800.0, 400.0],
                own_bounds_px: [0.0, 0.0, 100.0, 40.0],
                populated_local_rect: [-100.0, 0.0, 800.0, 400.0],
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
        quads: Vec::new(),
    };

    let t_on_time = stall_sample_time(anchor, period, first_due, lead, None);
    let t_late =
        stall_sample_time(anchor, period, first_due + Duration::from_millis(10), lead, None);
    let mut out = Vec::new();
    let first = snap.flatten_at(t_on_time, &mut out).expect("first flatten");
    assert!(first.changed);
    let saved = out.clone();
    let again = snap.flatten_at(t_late, &mut out).expect("jittered flatten");
    assert!(!again.changed);
    assert_eq!(out, saved);
}
