use rune::{
    Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, Runtime, Tx, WheelEvent, col,
};

use super::*;
use crate::Kit;
use crate::zoom_pan::ZoomPanKeyAction;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn count_a11y_nodes(v: &rune::rune_json::Value) -> usize {
    let children = v["children"]
        .as_array()
        .map(|arr| arr.iter().map(count_a11y_nodes).sum::<usize>())
        .unwrap_or(0);
    1 + children
}

fn build_120_clip_timeline() -> TimelineState {
    let mut state = TimelineState::new().with_fps(24.0).with_px_per_frame(4.0);
    state.set_viewport_size([780.0, 272.0]);
    for t in 0..8 {
        let tid = format!("t{t}");
        state.add_track(
            TimelineTrack::new(tid.clone(), format!("Track {}", t + 1))
                .height(50.0)
                .tone(match t % 4 {
                    0 => ClipTone::Accent,
                    1 => ClipTone::Info,
                    2 => ClipTone::Success,
                    _ => ClipTone::Warning,
                }),
        );
        for c in 0..15 {
            let start = (c as Frame) * 40;
            let cid = format!("t{t}-c{c}");
            state.add_clip(
                TimelineClip::new(cid, tid.clone(), start, 40)
                    .label(format!("Clip {t}:{c}"))
                    .source_in(10)
                    .source_length(200)
                    .min_duration(4),
            );
        }
    }
    state.add_marker(TimelineMarker::new("m-beat", 120).label("Beat 5"));
    state.add_marker(TimelineMarker::new("m-cut", 240).label("Cut"));
    state
}

#[test]
fn frame_quantization_and_delta_readout_formatting() {
    assert_eq!(quantize_frame(0.0), 0);
    assert_eq!(quantize_frame(-14.7), 0);
    assert_eq!(quantize_frame(f64::NAN), 0);
    assert_eq!(quantize_frame(f64::NEG_INFINITY), 0);
    assert_eq!(quantize_frame(12.49), 12);
    assert_eq!(quantize_frame(12.50), 13);
    assert_eq!(quantize_frame(99.9), 100);

    assert_eq!(quantize_delta(-12.49), -12);
    assert_eq!(quantize_delta(-12.51), -13);
    assert_eq!(quantize_delta(7.6), 8);
    assert_eq!(quantize_delta(f64::NAN), 0);

    // Whole-frame round-trip across zoom scales.
    for ppf in [0.5, 2.0, 8.0, 32.0] {
        let scroll = 25.0;
        for f in [25_i64, 40, 128, 300] {
            let x = frame_to_x(f as f64, scroll, ppf);
            assert_eq!(x_to_frame(x, scroll, ppf), f);
        }
    }

    assert_eq!(format_frame_delta(0), "Δ 0f");
    assert_eq!(format_frame_delta(14), "Δ +14f");
    assert_eq!(format_frame_delta(-8), "Δ -8f");

    assert_eq!(format_timecode(0, 24.0), "00:00:00:00");
    assert_eq!(format_timecode(24 * 62 + 4, 24.0), "00:01:02:04");
    assert_eq!(format_timecode(-10, 24.0), "00:00:00:00");
}

#[test]
fn cursor_anchored_zoom_preserves_frame_under_pointer() {
    let mut state = TimelineState::new().with_px_per_frame(8.0);
    state.set_viewport_size([800.0, 300.0]);
    state.set_scroll_frame(200.0);

    let steps: &[(f64, f32)] = &[
        (1.5, 240.0),
        (2.0, 240.0),
        (1.8, 512.5),
        (0.5, 512.5),
        (0.4, 320.0),
        (0.25, 640.0),
        (3.5, 110.0),
        (2.5, 400.0),
        (0.3, 400.0),
        (4.0, 725.0),
    ];

    for &(factor, anchor_x) in steps {
        let frame_before = state.x_to_frame_f64(anchor_x);
        state.zoom_around_x(factor, anchor_x);
        // Whenever scroll_frame is not clamped against frame 0, the frame under `anchor_x`
        // must remain pinned to `anchor_x` to sub-pixel precision.
        if state.scroll_frame() > 0.0 {
            let x_after = state.frame_to_x(frame_before);
            assert!(
                (x_after - anchor_x).abs() < 1e-3,
                "anchor_x={anchor_x} drifted to {x_after} after factor={factor} (ppf={})",
                state.px_per_frame()
            );
        }
    }

    // Zoom limits clamp safely without NaN or negative scroll.
    state.set_zoom_limits(0.2, 64.0);
    state.zoom_around_x(1000.0, 300.0);
    assert!((state.px_per_frame() - 64.0).abs() < 1e-9);
    state.zoom_around_x(0.0001, 300.0);
    assert!((state.px_per_frame() - 0.2).abs() < 1e-9);
    assert!(state.scroll_frame() >= 0.0);
}

#[test]
fn zoom_invariant_snap_threshold_and_alt_bypass() {
    let candidates = vec![
        SnapCandidate { frame: 200, source: SnapSource::Marker("m1".into()) },
        SnapCandidate { frame: 500, source: SnapSource::Playhead },
    ];
    let threshold_px = 10.0_f32;

    // Across 4 orders of zoom scale, snapping always engages at <= 10 px and disengages > 10 px.
    for ppf in [0.25_f64, 2.0, 10.0, 40.0] {
        let within_frames = 8.0 / ppf; // strictly 8 px away (< 10 px)
        let outside_frames = 12.5 / ppf; // strictly 12.5 px away (> 10 px)

        let raw_within = 200.0 + within_frames;
        let hit = find_best_snap(&[(raw_within, 150)], &candidates, ppf, threshold_px, false);
        let (delta, matched) = hit.expect("8 px away must snap at every zoom level");
        assert_eq!(matched.frame, 200);
        assert_eq!(delta, 50);
        assert!((matched.distance_px - 8.0).abs() < 0.05);

        let raw_outside = 200.0 + outside_frames;
        let miss = find_best_snap(&[(raw_outside, 150)], &candidates, ppf, threshold_px, false);
        assert!(miss.is_none(), "12.5 px away must not snap at ppf={ppf}");

        // Alt/Option bypass suppresses snapping even when 1 px away from the target.
        let raw_close = 200.0 + 1.0 / ppf;
        let bypassed = find_best_snap(&[(raw_close, 150)], &candidates, ppf, threshold_px, true);
        assert!(bypassed.is_none(), "Alt must bypass snap at ppf={ppf}");
    }

    // Trailing edge of a moving clip also snaps cleanly.
    let mut state = TimelineState::new().with_px_per_frame(4.0);
    state.set_snap_config(SnapConfig::default().threshold_px(10.0).snap_to_grid(false));
    state.add_track(TimelineTrack::new("v1", "Video"));
    state.add_clip(TimelineClip::new("a", "v1", 20, 40)); // end = 60
    state.add_marker(TimelineMarker::new("m", 100));

    let begin = state
        .begin_drag(TimelineDragKind::Move { clip_id: "a".into(), target_track_id: "v1".into() }, 40)
        .expect("begin");
    assert!(matches!(begin, TimelineDragTransaction::Begin { .. }));

    // Move by +38.0 frames -> trailing edge at 98.0 (8 px from marker 100 at 4 px/frame).
    let prev = state.preview_drag(38.0, None, false, None).expect("preview");
    match prev {
        TimelineDragTransaction::Preview { preview, .. } => {
            assert_eq!(preview.raw_delta, 38);
            assert_eq!(preview.delta, 40);
            assert_eq!(preview.primary_diff.after_start, 60);
            assert_eq!(preview.primary_diff.after_end(), 100);
            assert_eq!(preview.snap.as_ref().map(|s| s.frame), Some(100));
            assert_eq!(preview.delta_readout(), "Δ +40f");
            assert_eq!(&*state.readout_text().get(), "Δ +40f");
        }
        other => panic!("expected Preview, got {other:?}"),
    }

    // Holding Alt mid-drag immediately bypasses snap and yields raw +38 frames.
    let alt_prev = state.preview_drag(38.0, None, true, None).expect("alt preview");
    match alt_prev {
        TimelineDragTransaction::Preview { preview, .. } => {
            assert!(preview.alt_bypass);
            assert!(preview.snap.is_none());
            assert_eq!(preview.delta, 38);
            assert_eq!(preview.primary_diff.after_start, 58);
            assert_eq!(preview.delta_readout(), "Δ +38f");
        }
        other => panic!("expected Preview, got {other:?}"),
    }
}

#[test]
fn whole_frame_hit_testing_distinguishes_trim_handles_body_and_scroll() {
    let mut state = TimelineState::new().with_px_per_frame(5.0);
    state.set_viewport_size([600.0, 100.0]);
    state.add_track(TimelineTrack::new("v1", "V1").height(40.0));
    state.add_track(TimelineTrack::new("v2", "V2").height(40.0));
    state.add_track(TimelineTrack::new("v3", "V3").height(40.0));
    state.add_clip(TimelineClip::new("c1", "v1", 10, 20)); // x in [50, 150]
    state.add_clip(TimelineClip::new("c3", "v3", 20, 10)); // x in [100, 150], y in [80, 120]

    assert_eq!(
        state.hit_test(52.0, 20.0),
        TimelineHit::ClipTrimStart { track_id: "v1".into(), clip_id: "c1".into(), frame: 10 }
    );
    assert_eq!(
        state.hit_test(100.0, 20.0),
        TimelineHit::ClipBody { track_id: "v1".into(), clip_id: "c1".into(), frame: 20 }
    );
    assert_eq!(
        state.hit_test(148.0, 20.0),
        TimelineHit::ClipTrimEnd { track_id: "v1".into(), clip_id: "c1".into(), frame: 30 }
    );
    assert_eq!(
        state.hit_test(200.0, 20.0),
        TimelineHit::TrackEmpty { track_id: "v1".into(), frame: 40 }
    );

    // Scrolling vertically by 20 px shifts track v3 into lane_y [60, 100].
    state.set_scroll_y(20.0);
    assert_eq!(
        state.hit_test(125.0, 75.0),
        TimelineHit::ClipBody { track_id: "v3".into(), clip_id: "c3".into(), frame: 25 }
    );
}

#[test]
fn high_density_120_clip_virtualization_and_ripple_trim_single_commit() {
    let mut state = build_120_clip_timeline();
    assert_eq!(state.clips().len(), 120);

    // Viewport is 780x272 at 4 px/frame (visible frames ~[0, 195], visible tracks ~6 of 8).
    let visible = state.visible_clip_ids(0.0);
    assert!(
        visible.len() < 45 && !visible.is_empty(),
        "expected viewport culling on 120 clips, got {} visible",
        visible.len()
    );
    let ticks = state.visible_ruler_ticks();
    assert!(ticks.len() < 120 && !ticks.is_empty());

    // GPU-painted lanes shape contains ops proportional to visible clips/ticks, not all 120 clips.
    state.sync_live_shapes();
    assert!(!state.lanes_shape().get().is_empty());
    assert!(!state.ruler_shape().get().is_empty());
    assert!(!state.overlay_shape().get().is_empty());

    // Begin ripple TrimEnd on t0-c2 (start=80, dur=40, end=120). Downstream clips on t0 are c3..c14 (12 clips).
    state.set_snap_enabled(false);
    let orig_clips = state.clips().to_vec();
    let begin = state
        .begin_drag(TimelineDragKind::TrimEnd { clip_id: "t0-c2".into(), ripple: true }, 120)
        .expect("begin ripple");
    assert!(matches!(begin, TimelineDragTransaction::Begin { snapshot, .. } if snapshot.len() == 13));

    // Multiple live preview updates must NOT mutate committed clips!
    for &(raw_delta, expected_delta) in &[(5.2, 5_i64), (11.7, 12), (18.1, 18)] {
        let tx = state.preview_drag(raw_delta, None, false, None).expect("preview");
        match tx {
            TimelineDragTransaction::Preview { preview, .. } => {
                assert!(preview.is_valid());
                assert_eq!(preview.delta, expected_delta);
                assert_eq!(preview.primary_diff.after_duration, 40 + expected_delta);
                assert_eq!(preview.ripple_diffs.len(), 12);
                assert_eq!(preview.ripple_diffs[0].clip_id, ClipId::from("t0-c3"));
                assert_eq!(preview.ripple_diffs[0].after_start, 120 + expected_delta);
                assert_eq!(preview.delta_readout(), format!("Δ +{expected_delta}f"));
            }
            other => panic!("expected Preview, got {other:?}"),
        }
        assert_eq!(state.clips(), orig_clips.as_slice(), "preview must never mutate committed model");
    }

    // Releasing emits a single Commit transaction writing all 13 affected clips atomically.
    let commit = state.commit_drag().expect("commit");
    match commit {
        TimelineDragTransaction::Commit { delta, diffs, .. } => {
            assert_eq!(delta, 18);
            assert_eq!(diffs.len(), 13);
        }
        other => panic!("expected Commit, got {other:?}"),
    }

    assert_eq!(state.clip(&"t0-c2".into()).unwrap().duration, 58);
    assert_eq!(state.clip(&"t0-c3".into()).unwrap().start, 138);
    assert_eq!(state.clip(&"t0-c14".into()).unwrap().start, 14 * 40 + 18);
    // Upstream clips and other tracks remain untouched.
    assert_eq!(state.clip(&"t0-c1".into()).unwrap().start, 40);
    assert_eq!(state.clip(&"t1-c3".into()).unwrap().start, 120);
    assert_eq!(&*state.readout_text().get(), "");
}

#[test]
fn ripple_trim_start_and_all_unlocked_tracks_scope() {
    let mut state = TimelineState::new();
    state.set_snap_enabled(false);
    state.set_ripple_scope(RippleScope::AllUnlockedTracks);
    state.add_track(TimelineTrack::new("v1", "Video"));
    state.add_track(TimelineTrack::new("a1", "Audio"));
    state.add_track(TimelineTrack::new("fx", "Locked FX").locked(true));

    state.add_clip(TimelineClip::new("v-lead", "v1", 0, 50).source_in(10).source_length(120));
    state.add_clip(TimelineClip::new("v-next", "v1", 50, 40));
    state.add_clip(TimelineClip::new("a-next", "a1", 50, 40));
    state.add_clip(TimelineClip::new("fx-next", "fx", 50, 40));

    // Ripple TrimStart by +10 trims 10 frames off the head, keeps start at 0, shifts downstream by -10.
    state
        .begin_drag(TimelineDragKind::TrimStart { clip_id: "v-lead".into(), ripple: true }, 0)
        .expect("begin");
    let prev = state.preview_drag(10.0, None, false, None).expect("preview");
    match prev {
        TimelineDragTransaction::Preview { preview, .. } => {
            assert!(preview.is_valid());
            assert_eq!(preview.primary_diff.after_start, 0);
            assert_eq!(preview.primary_diff.after_duration, 40);
            assert_eq!(preview.primary_diff.after_source_in, 20);
            assert_eq!(preview.ripple_diffs.len(), 2);
        }
        other => panic!("expected Preview, got {other:?}"),
    }
    let commit = state.commit_drag().expect("commit");
    assert!(matches!(commit, TimelineDragTransaction::Commit { diffs, .. } if diffs.len() == 3));
    assert_eq!(state.clip(&"v-lead".into()).unwrap().duration, 40);
    assert_eq!(state.clip(&"v-lead".into()).unwrap().source_in, 20);
    assert_eq!(state.clip(&"v-next".into()).unwrap().start, 40);
    assert_eq!(state.clip(&"a-next".into()).unwrap().start, 40);
    // Locked track was not rippled.
    assert_eq!(state.clip(&"fx-next".into()).unwrap().start, 50);
}

#[test]
fn drag_reject_and_clean_rollback_invariants() {
    let mut state = TimelineState::new();
    state.set_snap_enabled(false);
    state.add_track(TimelineTrack::new("v1", "Video"));
    state.add_track(TimelineTrack::new("locked", "Locked").locked(true));
    state.add_clip(
        TimelineClip::new("c1", "v1", 10, 30)
            .source_in(5)
            .source_length(40)
            .min_duration(10),
    );
    state.add_clip(TimelineClip::new("c2", "v1", 50, 30));
    state.add_clip(TimelineClip::new("c-lock", "v1", 90, 20).locked(true));
    let baseline = state.clips().to_vec();

    // 1. OverlapConflict on non-overlapping track.
    state
        .begin_drag(TimelineDragKind::Move { clip_id: "c1".into(), target_track_id: "v1".into() }, 20)
        .unwrap();
    state.preview_drag(25.0, None, false, None);
    let rej = state.commit_drag().unwrap();
    assert!(matches!(
        rej,
        TimelineDragTransaction::Reject {
            reason: TimelineRejectReason::OverlapConflict { .. },
            ..
        }
    ));
    assert_eq!(state.clips(), baseline.as_slice());

    // 2. NegativeFrame rollback.
    state
        .begin_drag(TimelineDragKind::Move { clip_id: "c1".into(), target_track_id: "v1".into() }, 10)
        .unwrap();
    state.preview_drag(-20.0, None, false, None);
    assert!(matches!(
        state.commit_drag().unwrap(),
        TimelineDragTransaction::Reject { reason: TimelineRejectReason::NegativeFrame { .. }, .. }
    ));
    assert_eq!(state.clips(), baseline.as_slice());

    // 3. BelowMinDuration rollback.
    state.begin_drag(TimelineDragKind::TrimEnd { clip_id: "c1".into(), ripple: false }, 40).unwrap();
    state.preview_drag(-25.0, None, false, None);
    assert!(matches!(
        state.commit_drag().unwrap(),
        TimelineDragTransaction::Reject { reason: TimelineRejectReason::BelowMinDuration { .. }, .. }
    ));
    assert_eq!(state.clips(), baseline.as_slice());

    // 4. BeyondSourceMedia rollback (source_in=5, dur=30, source_length=40 => max +5).
    state.begin_drag(TimelineDragKind::TrimEnd { clip_id: "c1".into(), ripple: false }, 40).unwrap();
    state.preview_drag(10.0, None, false, None);
    assert!(matches!(
        state.commit_drag().unwrap(),
        TimelineDragTransaction::Reject { reason: TimelineRejectReason::BeyondSourceMedia { .. }, .. }
    ));
    assert_eq!(state.clips(), baseline.as_slice());

    // 5. TrackLocked rollback when moving onto a locked track.
    state
        .begin_drag(
            TimelineDragKind::Move { clip_id: "c1".into(), target_track_id: "locked".into() },
            20,
        )
        .unwrap();
    state.preview_drag(5.0, None, false, None);
    assert!(matches!(
        state.commit_drag().unwrap(),
        TimelineDragTransaction::Reject { reason: TimelineRejectReason::TrackLocked { .. }, .. }
    ));
    assert_eq!(state.clips(), baseline.as_slice());

    // 6. ClipLocked rollback when ripple trim attempts to shift a locked downstream clip.
    state.begin_drag(TimelineDragKind::TrimEnd { clip_id: "c2".into(), ripple: true }, 80).unwrap();
    state.preview_drag(10.0, None, false, None);
    assert!(matches!(
        state.commit_drag().unwrap(),
        TimelineDragTransaction::Reject { reason: TimelineRejectReason::ClipLocked { .. }, .. }
    ));
    assert_eq!(state.clips(), baseline.as_slice());

    // 7. Custom application validator rejection.
    state
        .begin_drag(TimelineDragKind::Move { clip_id: "c1".into(), target_track_id: "v1".into() }, 10)
        .unwrap();
    let validator = |p: &TimelineDragPreview| {
        if p.delta > 3 { Err("exceeds editorial lock window".into()) } else { Ok(()) }
    };
    state.preview_drag(5.0, None, false, Some(&validator));
    assert!(matches!(
        state.commit_drag().unwrap(),
        TimelineDragTransaction::Reject {
            reason: TimelineRejectReason::Custom(ref msg),
            ..
        } if msg == "exceeds editorial lock window"
    ));
    assert_eq!(state.clips(), baseline.as_slice());

    // 8. Explicit cancel / Escape rollback.
    state
        .begin_drag(TimelineDragKind::Move { clip_id: "c1".into(), target_track_id: "v1".into() }, 10)
        .unwrap();
    state.preview_drag(2.0, None, false, None);
    let mut tx = Tx::default();
    let cancelled = state.cancel_interaction(&mut tx);
    assert!(matches!(
        cancelled.as_slice(),
        [TimelineDragTransaction::Reject { reason: TimelineRejectReason::Cancelled, .. }]
    ));
    assert_eq!(state.clips(), baseline.as_slice());
}

#[test]
fn state_machine_and_keyboard_decoder() {
    let mut phase = TimelinePhase::Idle;
    let eff = step_timeline_phase(
        &mut phase,
        TimelineEvent::RulerDown { initial_frame: 10, target_frame: 42 },
    );
    assert_eq!(eff, rune::machine::Effects::one(TimelineEffect::SetPlayhead { frame: 42, live_only: false }));
    let eff = step_timeline_phase(&mut phase, TimelineEvent::RulerCancel);
    assert_eq!(eff, rune::machine::Effects::one(TimelineEffect::SetPlayhead { frame: 10, live_only: false }));
    assert_eq!(phase, TimelinePhase::Idle);

    let plain = Mods::default();
    let shift = Mods { shift: true, ..plain };
    let alt = Mods { alt: true, ..plain };
    assert_eq!(
        decode_timeline_key(&KeyEvent { key: Key::Text("+".into()), mods: plain }),
        Some(TimelineKeyAction::Zoom(ZoomPanKeyAction::ZoomIn))
    );
    assert_eq!(
        decode_timeline_key(&KeyEvent { key: Key::Text("0".into()), mods: plain }),
        Some(TimelineKeyAction::Zoom(ZoomPanKeyAction::Fit))
    );
    assert_eq!(
        decode_timeline_key(&KeyEvent { key: Key::Right, mods: shift }),
        Some(TimelineKeyAction::StepFrames(10))
    );
    assert_eq!(
        decode_timeline_key(&KeyEvent { key: Key::Left, mods: plain }),
        Some(TimelineKeyAction::StepFrames(-1))
    );
    assert_eq!(
        decode_timeline_key(&KeyEvent { key: Key::Text("s".into()), mods: plain }),
        Some(TimelineKeyAction::ToggleSnap)
    );
    assert_eq!(
        decode_timeline_key(&KeyEvent { key: Key::Escape, mods: plain }),
        Some(TimelineKeyAction::Escape)
    );
    assert_eq!(decode_timeline_key(&KeyEvent { key: Key::Right, mods: alt }), None);
}

#[test]
fn runtime_end_to_end_virtualized_surface_zoom_snap_alt_and_ripple_commit() {
    struct App {
        timeline: TimelineState,
        txs: Vec<TimelineDragTransaction>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let kit = Kit::neutral(true);
        col().size(960.0, 300.0).child(
            Timeline::new(|a: &mut App| &mut a.timeline)
                .key("seq")
                .label("Master sequence")
                .header_width(180.0)
                .ruler_height(28.0)
                .on_transaction(|a, item, _| a.txs.push(item))
                .build(&s.timeline, [960.0, 300.0], &kit),
        )
    }

    let mut timeline = build_120_clip_timeline();
    // Create a gap on track 1 so clip t1-c0 can move and snap to marker `m-beat` (frame 120).
    timeline.remove_clip(&"t1-c1".into());
    timeline.remove_clip(&"t1-c2".into());
    timeline.set_snap_config(SnapConfig::default().threshold_px(10.0).snap_to_grid(false));

    let mut rt = Runtime::new(
        App { timeline, txs: Vec::new() },
        view,
        (960.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Accessibility tree confirms fixed headers are vertically culled (not all 8 tracks)
    // and NO per-clip widget tree was constructed for the 118 clips.
    let tree = rt.accessibility_json();
    let root_a11y = find_a11y(&tree, "seq").expect("timeline root");
    assert_eq!(root_a11y["role"], "group");
    assert_eq!(root_a11y["name"], "Master sequence");
    assert!(find_a11y(&tree, &track_header_el_key("seq", &"t0".into())).is_some());
    assert!(
        find_a11y(&tree, &track_header_el_key("seq", &"t7".into())).is_none(),
        "off-screen track header t7 must be vertically culled"
    );
    assert!(
        count_a11y_nodes(&tree) < 40,
        "virtualized lane rendering must avoid per-clip/per-tick widget explosion"
    );

    // 1. Cursor-anchored Ctrl+wheel zoom keeps the frame under pointer x=420 (lane_x=240) pinned.
    rt.state.timeline.set_scroll_frame(30.0);
    rt.frame(1.0 / 60.0);
    let anchor_lane_x = 240.0_f32;
    let frame_before = rt.state.timeline.x_to_frame_f64(anchor_lane_x);
    let ppf_before = rt.state.timeline.px_per_frame();
    rt.wheel_event(
        WheelEvent::new(0.0, 24.0)
            .at(180.0 + anchor_lane_x, 120.0)
            .mods(Mods { ctrl: true, ..Mods::default() }),
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.state.timeline.px_per_frame() > ppf_before);
    let x_after = rt.state.timeline.frame_to_x(frame_before);
    assert!((x_after - anchor_lane_x).abs() < 1e-2);

    // Reset zoom/scroll to clean coordinates for pointer drag tests.
    rt.state.timeline.set_scroll_frame(0.0);
    rt.state.timeline.set_px_per_frame(4.0);
    rt.frame(1.0 / 60.0);

    // 2. Drag clip t1-c0 (start=0, dur=40 => end=40) right by 78.5 frames (314 px -> end at 118.5,
    //    6 px away from marker 120): snaps to 120 and commits once with after_start=80.
    let c_x = 180.0 + rt.state.timeline.frame_to_x(20.0);
    let c_y = 28.0 + 50.0 + 25.0; // track t1 center
    rt.pointer_down(c_x, c_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(c_x + 314.0, c_y);
    rt.frame(1.0 / 60.0);
    // Committed state untouched during preview!
    assert_eq!(rt.state.timeline.clip(&"t1-c0".into()).unwrap().start, 0);
    assert_eq!(&*rt.state.timeline.readout_text().get(), "Δ +80f");
    rt.pointer_up(c_x + 314.0, c_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.timeline.clip(&"t1-c0".into()).unwrap().start, 80);

    // 3. Alt/Option mid-drag bypasses snap: drag t1-c0 left by 2 frames with Alt held so it does
    //    NOT snap back to marker 120 (within 8 px).
    let c2_x = 180.0 + rt.state.timeline.frame_to_x(100.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods { alt: true, ..Mods::default() }));
    rt.pointer_down(c2_x, c_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(c2_x - 8.0, c_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(c2_x - 8.0, c_y);
    rt.frame(1.0 / 60.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    assert_eq!(rt.state.timeline.clip(&"t1-c0".into()).unwrap().start, 78);

    // 4. Ripple-trimming t0-c0's trailing edge (with ripple_mode=true) emits exactly ONE Commit
    //    updating t0-c0 and all 14 downstream clips on track t0.
    rt.state.txs.clear();
    rt.state.timeline.set_ripple_mode(true);
    rt.state.timeline.set_snap_enabled(false);
    let trim_x = 180.0 + rt.state.timeline.frame_to_x(40.0) - 2.0; // right handle of t0-c0
    let t0_y = 28.0 + 25.0;
    rt.pointer_down(trim_x, t0_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(trim_x + 40.0, t0_y); // +10 frames at 4 px/frame
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.timeline.clip(&"t0-c0".into()).unwrap().duration, 40);
    rt.pointer_up(trim_x + 40.0, t0_y);
    rt.frame(1.0 / 60.0);

    let commits: Vec<_> = rt
        .state
        .txs
        .iter()
        .filter(|t| matches!(t, TimelineDragTransaction::Commit { .. }))
        .collect();
    assert_eq!(commits.len(), 1, "ripple trim must emit exactly one commit on release");
    assert_eq!(rt.state.timeline.clip(&"t0-c0".into()).unwrap().duration, 50);
    assert_eq!(rt.state.timeline.clip(&"t0-c1".into()).unwrap().start, 50);
    assert_eq!(rt.state.timeline.clip(&"t0-c14".into()).unwrap().start, 14 * 40 + 10);
}

#[test]
fn extreme_fps_and_viewport_math_never_overflow_or_cull_visible_clips() {
    use super::types::sanitize_fps_rate;

    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -24.0, 0.0, 0.5] {
        assert_eq!(sanitize_fps_rate(bad), 24);
    }
    assert_eq!(sanitize_fps_rate(1.0), 1);
    assert_eq!(sanitize_fps_rate(29.97), 30);
    assert_eq!(sanitize_fps_rate(i64::MAX as f64), i64::MAX);
    assert_eq!(sanitize_fps_rate(f64::MAX), i64::MAX);

    assert_eq!(format_timecode(0, f64::MAX), "00:00:00:00");
    assert_eq!(format_timecode(12, f64::MAX), "00:00:00:12");
    assert_eq!(format_timecode(i64::MAX, f64::MAX), "00:00:01:00");
    assert_eq!(format_timecode(24, f64::NAN), "00:00:01:00");
    assert_eq!(format_timecode(24, 0.0), "00:00:01:00");

    assert_eq!(ruler_major_step_frames(1.0, f64::NAN), 120);
    assert_eq!(ruler_major_step_frames(1.0, f64::MAX), i64::MAX / 2);
    assert_eq!(ruler_major_step_frames(1e-300, f64::MAX), i64::MAX);
    assert_eq!(ruler_major_step_frames(1e-308, f64::MAX), i64::MAX);
    assert_eq!(ruler_major_step_frames(1e-300, 24.0), i64::MAX);
    assert_eq!(ruler_major_step_frames(1e-18, 1e16), i64::MAX);

    assert_eq!(x_to_frame_f64(40.0, f64::NAN, 8.0), 0.0);
    assert_eq!(x_to_frame_f64(40.0, f64::INFINITY, 8.0), 0.0);
    assert_eq!(x_to_frame_f64(40.0, f64::NEG_INFINITY, 8.0), 0.0);
    assert_eq!(x_to_frame_f64(f32::NAN, 25.0, 8.0), 25.0);
    assert_eq!(x_to_frame_f64(f32::NAN, -5.0, 8.0), 0.0);
    assert_eq!(x_to_frame_f64(f32::NAN, f64::MAX, 8.0), i64::MAX as f64);
    let overflow = x_to_frame_f64(100.0, 0.0, 1e-308);
    assert!(overflow.is_finite());
    assert_eq!(overflow, i64::MAX as f64);
    assert_eq!(quantize_frame(overflow), i64::MAX);
    assert_eq!(quantize_frame(f64::INFINITY), i64::MAX);
    assert_eq!(x_to_frame_f64(-100.0, 0.0, 1e-308), 0.0);

    // Computing `w + pad` in f64 avoids f32 saturation to infinity and keeps visible clips unculled.
    assert_eq!(visible_frame_range(10.0, 1.0, f32::MAX, f32::MAX), (0, i64::MAX));
    assert_eq!(visible_frame_range(0.0, 1e-300, 100.0, 10.0), (0, i64::MAX));
    assert_eq!(visible_frame_range(f64::INFINITY, 1.0, 800.0, 16.0), (0, 0));

    let mut state = TimelineState::new().with_fps(f64::MAX).with_px_per_frame(1.0);
    state.set_viewport_size([f32::MAX, 200.0]);
    state.set_scroll_frame(10.0);
    state.add_track(TimelineTrack::new("v1", "Video 1"));
    state.add_clip(TimelineClip::new("c1", "v1", 50, 30));
    assert_eq!(state.visible_clip_ids(f32::MAX), vec![ClipId::from("c1")]);
    assert!(state.visible_ruler_ticks().iter().all(|t| t.x.is_finite()));
}

#[test]
fn non_finite_pan_events_and_track_heights_keep_viewport_and_hit_test_healthy() {
    use super::paint::visible_track_bands;
    use super::types::sanitize_track_height;
    use rune::machine::Effects;

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(sanitize_track_height(bad), DEFAULT_TRACK_HEIGHT);
    }
    assert_eq!((sanitize_track_height(-10.0), sanitize_track_height(8.0), sanitize_track_height(60.0)), (16.0, 16.0, 60.0));

    let mut state = TimelineState::new().with_px_per_frame(8.0);
    state.set_viewport_size([400.0, 20.0]);
    let mut t1 = TimelineTrack::new("t1", "Track 1");
    t1.height = f32::NAN;
    let mut t2 = TimelineTrack::new("t2", "Track 2");
    t2.height = 4.0;
    state.add_track(t1);
    state.add_track(t2);
    assert_eq!(state.track(&"t1".into()).unwrap().height, DEFAULT_TRACK_HEIGHT);
    assert_eq!(state.track(&"t2".into()).unwrap().height, 16.0);

    // Direct mutations via `track_mut` stay sanitized across height, hit test, and visible bands.
    state.track_mut(&"t1".into()).unwrap().height = f32::INFINITY;
    state.track_mut(&"t2".into()).unwrap().height = -5.0;
    assert_eq!(state.total_tracks_height(), DEFAULT_TRACK_HEIGHT + 16.0);
    assert_eq!(state.track_at_y(20.0).map(|t| t.id.as_str()), Some("t1"));
    assert_eq!(state.track_at_y(DEFAULT_TRACK_HEIGHT + 4.0).map(|t| t.id.as_str()), Some("t2"));
    assert!(state.track_at_y(f32::NAN).is_none());
    let bands = visible_track_bands(state.tracks(), 0.0, 200.0);
    assert_eq!((bands.len(), bands[0].height, bands[1].height), (2, DEFAULT_TRACK_HEIGHT, 16.0));

    // `step_timeline_phase` sanitizes `BgDown` and rejects non-finite `BgMove` / `ClipMove`.
    let mut phase = TimelinePhase::Idle;
    let ev = TimelineEvent::BgDown { scroll_frame: f64::NAN, scroll_y: f32::INFINITY };
    assert_eq!(step_timeline_phase(&mut phase, ev), Effects::none());
    assert_eq!(
        phase,
        TimelinePhase::Panning { initial_scroll_frame: 0.0, initial_scroll_y: 0.0, travel: [0.0, 0.0], moved: false }
    );
    for travel in [[f32::NAN, 0.0], [0.0, f32::INFINITY], [f32::NEG_INFINITY, 10.0]] {
        assert_eq!(step_timeline_phase(&mut phase, TimelineEvent::BgMove { travel }), Effects::none());
        assert!(matches!(phase, TimelinePhase::Panning { moved: false, travel, .. } if travel == [0.0, 0.0]));
    }

    let move_kind = TimelineDragKind::Move { clip_id: "c1".into(), target_track_id: "t1".into() };
    let begin_eff = step_timeline_phase(
        &mut phase,
        TimelineEvent::ClipDown { tx_id: 1, kind: move_kind.clone(), anchor_frame: 0, anchor_px: [0.0, 0.0], snapshot: Vec::new() },
    );
    assert_ne!(begin_eff, Effects::none());
    for (travel_px, raw_delta_f64) in [
        ([f32::NAN, 0.0], 10.0),
        ([f32::INFINITY, 0.0], 10.0),
        ([20.0, 0.0], f64::NAN),
        ([20.0, 0.0], f64::INFINITY),
    ] {
        let ev = TimelineEvent::ClipMove { travel_px, raw_delta_f64, target_track_id: Some("t2".into()), alt_bypass: false };
        assert_eq!(step_timeline_phase(&mut phase, ev), Effects::none());
        assert!(matches!(&phase, TimelinePhase::DraggingClip { moved: false, kind, .. } if kind == &move_kind));
    }

    // Viewport setters, clamping, `pan_by_px`, `PanTo`, and `RestoreViewport` recover cleanly.
    state.scroll_frame = f64::NAN;
    state.scroll_y = f32::NAN;
    state.set_scroll_frame(12.0);
    state.set_scroll_y(10.0);
    assert_eq!((state.scroll_frame(), state.scroll_y()), (12.0, 10.0));
    state.set_scroll_frame(f64::NAN);
    state.set_scroll_y(f32::NAN);
    assert_eq!((state.scroll_frame(), state.scroll_y()), (12.0, 10.0));

    state.scroll_frame = f64::INFINITY;
    state.scroll_y = f32::INFINITY;
    state.set_scroll_frame(f64::NAN);
    state.set_scroll_y(f32::NAN);
    assert_eq!((state.scroll_frame(), state.scroll_y()), (0.0, 0.0));

    state.add_track(TimelineTrack::new("tmp", "Tmp"));
    state.scroll_y = f32::NAN;
    assert!(state.remove_track(&"tmp".into()).is_some());
    assert_eq!(state.scroll_y(), 0.0);

    state.scroll_frame = f64::NAN;
    state.scroll_y = f32::INFINITY;
    assert!(state.pan_by_px(f32::NAN, f32::INFINITY));
    assert_eq!((state.scroll_frame(), state.scroll_y()), (0.0, 0.0));

    let mut tx = Tx::default();
    state.phase = TimelinePhase::Panning {
        initial_scroll_frame: f64::NAN,
        initial_scroll_y: f32::NAN,
        travel: [0.0, 0.0],
        moved: false,
    };
    let _ = state.step_interaction(TimelineEvent::BgMove { travel: [-16.0, -5.0] }, &mut tx, None);
    assert_eq!((state.scroll_frame(), state.scroll_y()), (2.0, 5.0));

    state.phase = TimelinePhase::Panning {
        initial_scroll_frame: f64::NAN,
        initial_scroll_y: f32::INFINITY,
        travel: [0.0, 0.0],
        moved: true,
    };
    let _ = state.step_interaction(TimelineEvent::BgCancel, &mut tx, None);
    assert_eq!((state.scroll_frame(), state.scroll_y()), (0.0, 0.0));
}

#[test]
fn mid_drag_mutations_revalidate_on_commit_clean_stuck_phase_and_escape_scrub_emits_playhead() {
    use std::cell::Cell;

    let mut state = TimelineState::new().with_px_per_frame(4.0);
    state.set_snap_enabled(false);
    state.add_track(TimelineTrack::new("v1", "V1"));
    state.add_track(TimelineTrack::new("v2", "V2"));
    state.add_clip(TimelineClip::new("c1", "v1", 0, 20));
    state.add_clip(TimelineClip::new("other", "v1", 200, 20));
    let mv = |dst: &str| TimelineDragKind::Move { clip_id: "c1".into(), target_track_id: dst.into() };

    // Removing the dragged clip or its track resets the phase to Idle and clears the readout.
    state.begin_drag(mv("v1"), 10).unwrap();
    assert!(state.preview_drag(10.0, None, false, None).is_some());
    assert!(state.remove_clip(&"c1".into()).is_some());
    assert_eq!(state.phase(), &TimelinePhase::Idle);
    assert_eq!(&*state.readout_text().get(), "");

    state.add_clip(TimelineClip::new("c1", "v1", 0, 20));
    state.begin_drag(mv("v1"), 10).unwrap();
    assert!(state.preview_drag(10.0, None, false, None).is_some());
    assert!(state.remove_track(&"v1".into()).is_some());
    assert_eq!(state.phase(), &TimelinePhase::Idle);
    assert_eq!(&*state.readout_text().get(), "");

    // Removing an unrelated clip leaves the active drag intact.
    state.add_track(TimelineTrack::new("v1", "V1"));
    state.add_clip(TimelineClip::new("c1", "v1", 0, 20));
    state.add_clip(TimelineClip::new("other", "v1", 200, 20));
    state.begin_drag(mv("v1"), 10).unwrap();
    assert!(state.preview_drag(10.0, None, false, None).is_some());
    assert!(state.remove_clip(&"other".into()).is_some());
    assert!(matches!(state.commit_drag(), Some(TimelineDragTransaction::Commit { delta: 10, .. })));
    assert_eq!(state.clip(&"c1".into()).unwrap().start, 10);

    // Post-preview overlap rejects with OverlapConflict and leaves committed clips untouched.
    state.begin_drag(mv("v1"), 15).unwrap();
    assert!(state.preview_drag(30.0, None, false, None).is_some());
    state.add_clip(TimelineClip::new("blocker", "v1", 50, 20));
    assert!(matches!(state.commit_drag(), Some(TimelineDragTransaction::Reject { reason: TimelineRejectReason::OverlapConflict { .. }, .. })));
    assert_eq!(state.clip(&"c1".into()).unwrap().start, 10);
    let _ = state.remove_clip(&"blocker".into());

    // Post-preview target track removal rejects with TargetTrackMissing.
    state.begin_drag(mv("v2"), 15).unwrap();
    assert!(state.preview_drag(0.0, None, false, None).is_some());
    let _ = state.remove_track(&"v2".into());
    assert!(matches!(
        state.commit_drag(),
        Some(TimelineDragTransaction::Reject { reason: TimelineRejectReason::TargetTrackMissing { ref track_id }, .. })
            if track_id == &TrackId::from("v2")
    ));
    assert_eq!(state.clip(&"c1".into()).unwrap().track_id, TrackId::from("v1"));

    // Post-preview track lock rejects with TrackLocked.
    state.begin_drag(mv("v1"), 15).unwrap();
    assert!(state.preview_drag(5.0, None, false, None).is_some());
    state.track_mut(&"v1".into()).unwrap().locked = true;
    assert!(matches!(state.commit_drag(), Some(TimelineDragTransaction::Reject { reason: TimelineRejectReason::TrackLocked { .. }, .. })));
    state.track_mut(&"v1".into()).unwrap().locked = false;

    // Post-preview custom validator rejection runs on `ClipUp` in `step_interaction`.
    let reject_now = Cell::new(false);
    let validator = |_: &TimelineDragPreview| {
        if reject_now.get() { Err("locked externally".into()) } else { Ok(()) }
    };
    let mut tx = Tx::default();
    let kind = mv("v1");
    let snapshot = state.capture_snapshot(&kind);
    let _ = state.step_interaction(
        TimelineEvent::ClipDown { tx_id: 99, kind, anchor_frame: 15, anchor_px: [0.0, 0.0], snapshot },
        &mut tx,
        Some(&validator),
    );
    let previews = state.step_interaction(
        TimelineEvent::ClipMove { travel_px: [20.0, 0.0], raw_delta_f64: 5.0, target_track_id: None, alt_bypass: false },
        &mut tx,
        Some(&validator),
    );
    assert!(matches!(previews.as_slice(), [TimelineDragTransaction::Preview { preview, .. }] if preview.is_valid()));
    reject_now.set(true);
    let released = state.step_interaction(TimelineEvent::ClipUp, &mut tx, Some(&validator));
    assert!(matches!(
        released.as_slice(),
        [TimelineDragTransaction::Reject { reason: TimelineRejectReason::Custom(msg), .. }]
            if msg.as_str() == "locked externally"
    ));
    assert_eq!(state.clip(&"c1".into()).unwrap().start, 10);

    // Post-preview diff drift after a custom-validated preview rejects `commit_drag()`.
    let allow_all = |_: &TimelineDragPreview| -> Result<(), String> { Ok(()) };
    state.begin_drag(mv("v1"), 15).unwrap();
    let ok_prev = state.preview_drag(5.0, None, false, Some(&allow_all));
    assert!(matches!(ok_prev, Some(TimelineDragTransaction::Preview { ref preview, .. }) if preview.is_valid()));
    state.clip_mut(&"c1".into()).unwrap().start = 25;
    assert!(matches!(state.commit_drag(), Some(TimelineDragTransaction::Reject { .. })));
    assert_eq!(state.clip(&"c1".into()).unwrap().start, 25);

    // Unchanged diffs after a custom-validated preview still commit via `commit_drag()`.
    state.begin_drag(mv("v1"), 25).unwrap();
    assert!(state.preview_drag(5.0, None, false, Some(&allow_all)).is_some());
    assert!(matches!(state.commit_drag(), Some(TimelineDragTransaction::Commit { delta: 5, .. })));
    assert_eq!(state.clip(&"c1".into()).unwrap().start, 30);

    // Direct removal of the primary clip before commit rejects with ClipMissing.
    state.begin_drag(mv("v1"), 15).unwrap();
    assert!(state.preview_drag(5.0, None, false, None).is_some());
    state.clips.clear();
    assert!(matches!(
        state.commit_drag(),
        Some(TimelineDragTransaction::Reject { reason: TimelineRejectReason::ClipMissing { ref clip_id }, .. })
            if clip_id == &ClipId::from("c1")
    ));

    // Pressing Escape while scrubbing restores the playhead and emits `on_playhead` when changed.
    struct App {
        timeline: TimelineState,
        playheads: Vec<Frame>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let kit = Kit::neutral(true);
        col().size(640.0, 240.0).child(
            Timeline::new(|a: &mut App| &mut a.timeline)
                .key("seq")
                .on_playhead(|a, frame, _| a.playheads.push(frame))
                .build(&s.timeline, [640.0, 240.0], &kit),
        )
    }
    let mut rt = Runtime::new(
        App { timeline: TimelineState::new(), playheads: Vec::new() },
        view,
        (640.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.timeline.set_playhead(12);
        let _ = s.timeline.step_interaction(TimelineEvent::RulerDown { initial_frame: 12, target_frame: 60 }, tx, None);
        tx.focus("seq", true);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.timeline.playhead(), rt.state.playheads.is_empty()), (60, true));

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.timeline.playhead(), rt.state.timeline.phase()), (12, &TimelinePhase::Idle));
    assert_eq!(rt.state.playheads, vec![12]);

    rt.state.playheads.clear();
    rt.update(|s, tx| {
        let _ = s.timeline.step_interaction(TimelineEvent::RulerDown { initial_frame: 12, target_frame: 12 }, tx, None);
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.timeline.phase(), &TimelinePhase::Idle);
    assert!(rt.state.playheads.is_empty());
}
