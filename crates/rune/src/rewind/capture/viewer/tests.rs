use super::*;
use crate::El;
use crate::edit::{Key, KeyEvent, Mods};
use crate::machine::Seq;
use crate::rewind::capture::{
    CaptureError, CaptureIdentity, CaptureOptions, CoverageReport, FrameIntervalSample,
    MAX_CAPTURE_ELEMENTS, MAX_DECODE_BYTES, OmittedInputs, PerfObservation, PrivacyReport,
    RUNECAP_HEADER_LEN,
    RUNECAP_MAGIC, RUNECAP_VERSION, Runecap, SemanticDelta, SemanticFlags, SemanticNode,
    SemanticNodeUpdate, SemanticSnapshot, TimelineDelta, TimelineElement, TimelineFrame,
    TruncationReason, TruncationReport, UnsupportedFeature, encode_runecap,
};
use crate::runtime::{Cx, Env, Runtime};

fn make_sample_runecap(
    dropped_oldest: u64,
    frame_count: usize,
    jump_local_frame: Option<usize>,
    intervals: Vec<FrameIntervalSample>,
    perf_observations: Vec<PerfObservation>,
) -> Runecap {
    let mut frames = Vec::with_capacity(frame_count);
    for k in 0..frame_count {
        let mut deltas = Vec::new();
        // Element 1 moves smoothly by +1.0 pt per frame, or jumps +42.0 pt on `jump_local_frame`.
        let y_q = if jump_local_frame == Some(k) {
            (k as i32) * 100 + 4200
        } else {
            (k as i32) * 100
        };
        let is_jump = jump_local_frame == Some(k);
        deltas.push(TimelineDelta {
            id: 1,
            mask: 0b00010, // y only
            values: [0, y_q, 0, 0, 0],
            jump: is_jump,
        });
        // Element 2 appears on frame 1, resizes on frame 2, fades on frame 3, disappears on frame 4.
        if k == 1 {
            deltas.push(TimelineDelta {
                id: 2,
                mask: 0b11111,
                values: [2000, 3000, 6000, 2400, 1000],
                jump: false,
            });
        } else if k == 2 {
            deltas.push(TimelineDelta {
                id: 2,
                mask: 0b01100, // w, h only
                values: [0, 0, 9000, 3200, 0],
                jump: false,
            });
        } else if k == 3 {
            deltas.push(TimelineDelta {
                id: 2,
                mask: 0b10000, // opacity only
                values: [0, 0, 0, 0, 500],
                jump: false,
            });
        } else if k == 4 {
            deltas.push(TimelineDelta {
                id: 2,
                mask: 0, // removed
                values: [0; 5],
                jump: false,
            });
        }
        frames.push(TimelineFrame {
            rel_ms: -((frame_count.saturating_sub(1) - k) as f64) * 16.67,
            deltas,
        });
    }

    let root_node = SemanticNode {
        id: 10,
        parent: None,
        role: "box".into(),
        static_name: Some("root_container".into()),
        rect_q: [0, 0, 32000, 20000],
        opacity_q: 1000,
        flags: SemanticFlags {
            clips: true,
            ..Default::default()
        },
    };
    let card_node = SemanticNode {
        id: 1,
        parent: Some(10),
        role: "button".into(),
        static_name: Some("moving_card".into()),
        rect_q: [1200, 4800, 8000, 2400],
        opacity_q: 1000,
        flags: SemanticFlags {
            focusable: true,
            focused: true,
            ..Default::default()
        },
    };

    Runecap {
        schema_version: RUNECAP_VERSION,
        capture_kind: "observed_diagnostic".into(),
        exact_replay_supported: false,
        identity: CaptureIdentity {
            rune_version: "0.0.1".into(),
            target_os: "linux".into(),
            target_arch: "x86_64".into(),
            viewport_pt: [320.0, 200.0],
            device_scale: 2.0,
            dark_system: true,
            reduced_motion: false,
            commit_revision: 5,
            presented_frame: dropped_oldest + frame_count as u64,
            window_label: Some("main".into()),
            build_id: Some("rev-test".into()),
        },
        privacy: PrivacyReport {
            mode: "strict_allowlist".into(),
            raw_text_excluded: true,
            dynamic_keys_excluded: true,
            secure_input_excluded: true,
            ime_text_events_excluded: true,
            external_effects_excluded: true,
            omitted: OmittedInputs {
                ime_text_events: 1,
                key_events: 4,
                secure_events: 0,
                unmarked_keys: 2,
                secure_nodes: 1,
                external_payloads: 0,
            },
        },
        coverage: CoverageReport {
            observed_frames: dropped_oldest + frame_count as u64,
            retained_frames: frame_count as u32,
            dropped_oldest_frames: dropped_oldest,
            observed_window_secs: 2.0,
            retained_window_secs: 1.0,
            observed_elements: 3,
            retained_elements: 3,
            observed_semantic_nodes: 2,
            retained_semantic_nodes: 2,
            dropped_semantic_nodes: 0,
            observed_semantic_deltas: 1,
            retained_semantic_deltas: 1,
            dropped_semantic_deltas: 0,
            observed_intervals: intervals.len() as u64,
            retained_intervals: intervals.len() as u32,
            dropped_intervals: 0,
            observed_perf_observations: perf_observations.len() as u64,
            retained_perf_observations: perf_observations.len() as u32,
            dropped_perf_observations: 0,
            observed_events: 0,
            retained_events: 0,
            dropped_events: 0,
        },
        truncation: TruncationReport {
            truncated: dropped_oldest > 0,
            byte_budget: 512 * 1024,
            encoded_bytes: 0,
            reasons: if dropped_oldest > 0 {
                vec![TruncationReason::RewindRingEvicted]
            } else {
                Vec::new()
            },
        },
        timeline_elements: vec![
            TimelineElement {
                id: 10,
                static_name: Some("root_container".into()),
                initial_q: Some([0, 0, 32000, 20000, 1000]),
            },
            TimelineElement {
                id: 1,
                static_name: Some("moving_card".into()),
                initial_q: Some([1200, 0, 8000, 2400, 1000]),
            },
            TimelineElement {
                id: 2,
                static_name: None, // strict anonymous element
                initial_q: None,
            },
        ],
        timeline_frames: frames,
        semantic: SemanticSnapshot {
            revision: 5,
            nodes: vec![root_node, card_node.clone()],
        },
        semantic_deltas: vec![SemanticDelta {
            base_revision: 4,
            revision: 5,
            added: Vec::new(),
            updated: vec![SemanticNodeUpdate {
                node: card_node,
                changed_fields: vec!["rect".into(), "flags".into()],
            }],
            removed: vec![99],
        }],
        frame_intervals: intervals,
        surface_counts: None,
        perf_observations,
        observed_events: Vec::new(),
        unsupported_features: vec![UnsupportedFeature {
            feature: "backdrop_blur".into(),
            count: 1,
            sample_capture_id: Some(10),
        }],
    }
}

fn encode_sample(mut cap: Runecap) -> Vec<u8> {
    encode_runecap(&mut cap, CaptureOptions::default().max_bytes).expect("encode")
}

#[test]
fn v1_decode_jumps_automatically_to_first_suspicious_frame() {
    let intervals = (0..10)
        .map(|i| FrameIntervalSample {
            frame_index: i,
            dt_ms: if i == 6 { 45.0 } else { 8.33 },
        })
        .collect();
    let cap = make_sample_runecap(0, 10, Some(4), intervals, Vec::new());
    let bytes = encode_sample(cap);

    let viewer = CaptureViewer::from_bytes(bytes, Some("jump.runecap".into()));
    let loaded = viewer.loaded().expect("viewer should load valid v1 bundle");

    // Frame 4 has the geometry jump, earlier than the frame 6 interval spike.
    assert_eq!(loaded.frame, 4);
    assert_eq!(loaded.selected_element, Some(1));
    assert!(!loaded.analysis.initial_focus().geometry_gap);
    assert_eq!(loaded.analysis.suspicious_frames().len(), 2);
    assert_eq!(loaded.analysis.suspicious_frames()[0].observed_frame, 4);
    assert_eq!(loaded.analysis.suspicious_frames()[1].observed_frame, 6);
}

#[test]
fn dropped_history_maps_observed_indices_and_surfaces_geometry_gap() {
    // Dropped oldest 20 frames; retained frames are observed #20..#28.
    // Interval spike at observed #5 precedes retained geometry -> explicit geometry gap.
    let intervals = vec![
        FrameIntervalSample {
            frame_index: 4,
            dt_ms: 8.33,
        },
        FrameIntervalSample {
            frame_index: 5,
            dt_ms: 48.0,
        },
        FrameIntervalSample {
            frame_index: 20,
            dt_ms: 8.33,
        },
        FrameIntervalSample {
            frame_index: 21,
            dt_ms: 8.33,
        },
        FrameIntervalSample {
            frame_index: 22,
            dt_ms: 8.33,
        },
    ];
    let cap = make_sample_runecap(20, 8, Some(3), intervals, Vec::new());
    let bytes = encode_sample(cap);

    let analysis = CaptureAnalysis::from_bytes(&bytes).expect("decode");
    let focus = analysis.initial_focus();
    let target = focus.target.as_ref().expect("suspicious target");
    assert_eq!(target.observed_frame, 5);
    assert_eq!(target.retained_frame, None);
    assert!(
        focus.geometry_gap,
        "must flag gap when first bad frame was trimmed"
    );
    assert_eq!(
        focus.landing_frame,
        Some(0),
        "lands on earliest retained frame"
    );
    assert_eq!(analysis.observed_frame_index(3), 23);
    assert_eq!(analysis.local_frame_index(23), Some(3));
    assert_eq!(analysis.local_frame_index(5), None);

    // Next suspicious retained frame jumps straight to local frame 3 (observed #23).
    assert_eq!(analysis.next_suspicious_retained(0, 1), Some(3));
}

#[test]
fn zero_frame_rewind_disabled_capture_opens_gracefully_without_panics() {
    let intervals = vec![
        FrameIntervalSample {
            frame_index: 1,
            dt_ms: 8.0,
        },
        FrameIntervalSample {
            frame_index: 2,
            dt_ms: 8.0,
        },
        FrameIntervalSample {
            frame_index: 3,
            dt_ms: 60.0,
        },
    ];
    let perf = vec![PerfObservation {
        frame_index: 3,
        kind: "slow_commit".into(),
        value_ms: Some(60.0),
        detail_code: "budget".into(),
    }];
    let cap = make_sample_runecap(0, 0, None, intervals, perf);
    let bytes = encode_sample(cap);

    let mut viewer = CaptureViewer::from_bytes(bytes, Some("zero-frames.runecap".into()));
    let loaded = viewer.loaded().expect("0-frame capture is valid v1");
    assert!(loaded.analysis.is_rewind_disabled());
    assert_eq!(loaded.analysis.retained_frame_count(), 0);
    assert_eq!(loaded.frame, 0);
    assert_eq!(loaded.current_retained_frame(), None);
    assert_eq!(loaded.tab, InspectorTab::Semantics);
    assert!(loaded.analysis.initial_focus().geometry_gap);
    assert_eq!(loaded.analysis.initial_focus().landing_frame, None);
    assert!(loaded.analysis.frame_elements(0).is_empty());
    assert!(loaded.analysis.frame_deltas(0).is_empty());
    assert!(loaded.analysis.element_trail(1, 0, 10).is_empty());
    assert_eq!(loaded.analysis.freeze_time_boxes().len(), 2);

    // Stepping, seeking, playing, and jumping on 0 frames never panic or enter Playing.
    assert!(!viewer.dispatch(ViewerEvent::SeekFrame(10), None));
    assert!(!viewer.dispatch(ViewerEvent::StepFrame(1), None));
    assert!(!viewer.dispatch(ViewerEvent::StepFrame(-1), None));
    assert!(!viewer.dispatch(ViewerEvent::TogglePlay { now: 1.0 }, None));
    assert!(!viewer.dispatch(ViewerEvent::JumpNextSuspicious(1), None));
    assert!(viewer.dispatch(ViewerEvent::JumpFirstSuspicious, None));
    assert_eq!(viewer.loaded().unwrap().playback, PlaybackState::Paused);

    // Stage click on a 0-frame capture hit-tests freeze-time semantic boxes!
    let transform = StageTransform::fit([320.0, 200.0], [640.0, 400.0], 20.0);
    let pt = transform.point_to_stage(20.0, 55.0);
    assert!(viewer.dispatch(
        ViewerEvent::StageClick {
            x: pt[0],
            y: pt[1],
            stage_w: 640.0,
            stage_h: 400.0,
        },
        None,
    ));
    let loaded = viewer.loaded().unwrap();
    // Both #1 (moving_card, smaller) and #10 (root_container, larger) contain (20, 55).
    assert_eq!(loaded.selected_element, Some(1));
    assert_eq!(loaded.overlap_candidates, vec![1, 10]);
}

#[test]
fn element_deltas_units_and_checkpoints_match_linear_replay_past_stride() {
    // 140 frames (> 2 * DEFAULT_CHECKPOINT_STRIDE) exercises multi-checkpoint seeking.
    let cap = make_sample_runecap(0, 140, Some(100), Vec::new(), Vec::new());
    let analysis = CaptureAnalysis::from_runecap(cap);

    assert!(analysis.checkpoint_count() >= 3);
    assert!(analysis.checkpoint_bytes() <= MAX_CHECKPOINT_BYTES);

    // Frame 1: element #2 appears with quantized [2000, 3000, 6000, 2400, 1000] -> 1/100 pt & 1/1000 op.
    let d1 = analysis.frame_deltas(1);
    let el2_f1 = d1.iter().find(|d| d.id == 2).expect("el 2 appeared");
    assert_eq!(el2_f1.kind, DeltaKind::Appeared);
    assert_eq!(el2_f1.before, None);
    let after1 = el2_f1.after.expect("after shot");
    assert_eq!(after1.rect, [20.0, 30.0, 60.0, 24.0]);
    assert!((after1.opacity - 1.0).abs() < 1e-6);

    // Frame 2: element #2 resized only (mask 0b01100 keeps x,y,opacity untouched).
    let d2 = analysis.frame_deltas(2);
    let el2_f2 = d2.iter().find(|d| d.id == 2).expect("el 2 resized");
    assert_eq!(el2_f2.kind, DeltaKind::Resized);
    assert!((el2_f2.dx).abs() < 1e-5);
    assert!((el2_f2.dy).abs() < 1e-5);
    assert!((el2_f2.dw - 30.0).abs() < 1e-5);
    assert!((el2_f2.dh - 8.0).abs() < 1e-5);

    // Frame 3: element #2 faded only (mask 0b10000 -> opacity 0.5).
    let d3 = analysis.frame_deltas(3);
    let el2_f3 = d3.iter().find(|d| d.id == 2).expect("el 2 faded");
    assert_eq!(el2_f3.kind, DeltaKind::Faded);
    assert!((el2_f3.d_opacity + 0.5).abs() < 1e-5);

    // Frame 4: element #2 mask == 0 removes it from the active scene.
    let d4 = analysis.frame_deltas(4);
    let el2_f4 = d4.iter().find(|d| d.id == 2).expect("el 2 disappeared");
    assert_eq!(el2_f4.kind, DeltaKind::Disappeared);
    assert_eq!(el2_f4.after, None);
    assert!(!analysis.frame_elements(4).iter().any(|e| e.id == 2));

    // Frame 100 (after second checkpoint): jump of +43.0 pt relative to frame 99 (y=99 -> y=142).
    let d100 = analysis.frame_deltas(100);
    let el1_f100 = d100.iter().find(|d| d.id == 1).expect("el 1 jumped");
    assert!(el1_f100.jump);
    assert_eq!(el1_f100.kind, DeltaKind::Moved);
    assert!((el1_f100.dy - 43.0).abs() < 1e-4);
    assert!((el1_f100.distance_pt - 43.0).abs() < 1e-4);

    // Motion trail around frame 100 includes frame 99, jump at 100, and return at 101.
    let trail = analysis.element_trail(1, 100, 2);
    assert_eq!(trail.len(), 5);
    assert!(!trail[1].jump);
    assert!(trail[2].jump);
    assert_eq!(trail[2].local_frame, 100);
    assert!(!trail[3].jump);
}

#[test]
fn stage_hit_testing_orders_overlaps_smallest_first_and_cycles() {
    let cap = make_sample_runecap(0, 6, None, Vec::new(), Vec::new());
    let mut viewer = CaptureViewer::from_runecap(cap, None);
    viewer.dispatch(ViewerEvent::SeekFrame(1), None);

    // At frame 1:
    // #10 root_container: [0, 0, 320, 200] (area 64000)
    // #1 moving_card: [12, 1, 80, 24] (area 1920)
    // #2 anonymous: [20, 30, 60, 24] (area 1440)
    let transform = StageTransform::fit([320.0, 200.0], [680.0, 440.0], 20.0);

    // Click inside #1 and #10 -> #1 first (smaller), then #10.
    let pt = transform.point_to_stage(25.0, 10.0);
    let hits = viewer
        .loaded()
        .unwrap()
        .analysis
        .hit_test_stage(Some(1), pt[0], pt[1], transform);
    assert_eq!(hits, vec![1, 10]);

    // First click selects #1; second click at same spot cycles to #10!
    viewer.dispatch(
        ViewerEvent::StageClick {
            x: pt[0],
            y: pt[1],
            stage_w: 680.0,
            stage_h: 440.0,
        },
        None,
    );
    assert_eq!(viewer.loaded().unwrap().selected_element, Some(1));

    viewer.dispatch(
        ViewerEvent::StageClick {
            x: pt[0],
            y: pt[1],
            stage_w: 680.0,
            stage_h: 440.0,
        },
        None,
    );
    assert_eq!(viewer.loaded().unwrap().selected_element, Some(10));

    // Clicking outside the captured viewport clears selection.
    viewer.dispatch(
        ViewerEvent::StageClick {
            x: 1.0,
            y: 1.0,
            stage_w: 680.0,
            stage_h: 440.0,
        },
        None,
    );
    assert_eq!(viewer.loaded().unwrap().selected_element, None);
}

#[test]
fn playback_machine_fences_stale_timers_and_steps_at_240hz() {
    let cap = make_sample_runecap(0, 5, None, Vec::new(), Vec::new());
    let mut seq = Seq::default();
    let mut state = ViewerState::Empty;
    let _ = step(
        &mut seq,
        &mut state,
        ViewerEvent::LoadRunecap {
            source_label: None,
            runecap: Box::new(cap),
        },
    );
    let _ = step(&mut seq, &mut state, ViewerEvent::SeekFrame(0));

    let eff = step(&mut seq, &mut state, ViewerEvent::TogglePlay { now: 1.0 });
    let (attempt1, due1) = match &state {
        ViewerState::Loaded(v) => match v.playback {
            PlaybackState::Playing {
                attempt, next_due, ..
            } => (attempt, next_due),
            PlaybackState::Paused => panic!("expected Playing"),
        },
        _ => panic!("expected Loaded"),
    };
    assert!((due1 - (1.0 + 1.0 / 240.0)).abs() < 1e-6);
    assert!(
        eff.into_iter()
            .any(|e| matches!(e, ViewerEffect::WakeAt(_)))
    );

    // Early timer tick before `due1` is ignored.
    assert!(
        step(
            &mut seq,
            &mut state,
            ViewerEvent::TimerDue {
                attempt: attempt1,
                now: due1 - 0.001,
            },
        )
        .is_empty()
    );

    // Due tick advances frame 0 -> 1 and schedules the next wake.
    let eff2 = step(
        &mut seq,
        &mut state,
        ViewerEvent::TimerDue {
            attempt: attempt1,
            now: due1,
        },
    );
    assert!(!eff2.is_empty());
    let ViewerState::Loaded(v) = &state else {
        panic!("expected Loaded");
    };
    assert_eq!(v.frame, 1);

    // Switching cadence issues a fresh attempt; stale `attempt1` ticks are rejected!
    let _ = step(
        &mut seq,
        &mut state,
        ViewerEvent::SetCadence {
            cadence: PlaybackCadence::Hz60,
            now: 2.0,
        },
    );
    assert!(
        step(
            &mut seq,
            &mut state,
            ViewerEvent::TimerDue {
                attempt: attempt1,
                now: 10.0,
            },
        )
        .is_empty()
    );
}

#[test]
fn untrusted_malformed_and_oversized_runecap_inputs_return_error_without_panic() {
    // 1. Truncated header
    let v_short = CaptureViewer::from_bytes(b"RUNE".to_vec(), Some("short.runecap".into()));
    assert!(matches!(v_short.state(), ViewerState::Error { .. }));

    // 2. Bad magic
    let mut bad_magic = vec![0u8; RUNECAP_HEADER_LEN + 16];
    bad_magic[0..8].copy_from_slice(b"NOTRUNE!");
    let err = CaptureAnalysis::from_bytes(&bad_magic).unwrap_err();
    assert_eq!(err, CaptureError::BadMagic);

    // 3. Tampered BLAKE3 checksum on a real encoded capture
    let mut bytes = encode_sample(make_sample_runecap(0, 3, None, Vec::new(), Vec::new()));
    let last = bytes.len() - 1;
    bytes[last] ^= 0x55;
    let err_hash = CaptureAnalysis::from_bytes(&bytes).unwrap_err();
    assert_eq!(err_hash, CaptureError::ChecksumMismatch);

    // 4. Oversized input rejected before allocation
    let err_limit = CaptureAnalysis::from_bytes_with_limit(&bytes, 32).unwrap_err();
    assert!(matches!(err_limit, CaptureError::PayloadTooLarge { .. }));

    // 5. Out-of-bounds header frame_count on small payload
    let mut huge_count = vec![0u8; RUNECAP_HEADER_LEN + 16];
    huge_count[0..8].copy_from_slice(RUNECAP_MAGIC);
    huge_count[8..10].copy_from_slice(&RUNECAP_VERSION.to_le_bytes());
    huge_count[12..16].copy_from_slice(&16u32.to_le_bytes()); // payload_len = 16
    huge_count[16..20].copy_from_slice(&9999u32.to_le_bytes()); // impossible frame_count
    let err_cnt =
        CaptureAnalysis::from_bytes_with_limit(&huge_count, MAX_DECODE_BYTES).unwrap_err();
    assert!(matches!(
        err_cnt,
        CaptureError::CountOutOfBounds {
            field: "frame_count",
            ..
        }
    ));
}

#[test]
fn headless_runtime_renders_viewer_handles_keys_and_zero_frame_capture() {
    struct Host {
        viewer: CaptureViewer,
    }
    fn host_view(s: &Host, _: &mut Cx<Host>) -> El {
        s.viewer.view(|h: &mut Host| &mut h.viewer)
    }

    // 1. Multi-frame capture with jump at frame 3
    let bytes = encode_sample(make_sample_runecap(0, 6, Some(3), Vec::new(), Vec::new()));
    let mut rt = Runtime::new(
        Host {
            viewer: CaptureViewer::from_bytes(bytes, Some("demo.runecap".into())),
        },
        host_view,
        (1100.0, 700.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.viewer.loaded().unwrap().frame, 3);
    assert!(rt.presented("runecap-stage-canvas").is_some());
    assert!(rt.presented("runecap-scrub-track").is_some());

    // Step right via key -> frame 4; press '2' -> Semantics tab.
    rt.update(|s, tx| {
        let ev_right = KeyEvent {
            key: Key::Right,
            mods: Mods::default(),
        };
        assert!(s.viewer.key(&ev_right, tx));
        let ev_tab = KeyEvent {
            key: Key::Text("2".into()),
            mods: Mods::default(),
        };
        assert!(s.viewer.key(&ev_tab, tx));
    });
    rt.frame(1.0 / 60.0);
    let loaded = rt.state.viewer.loaded().unwrap();
    assert_eq!(loaded.frame, 4);
    assert_eq!(loaded.tab, InspectorTab::Semantics);

    // 2. Load a 0-frame capture into the live viewer and render without panics.
    let zero_bytes = encode_sample(make_sample_runecap(0, 0, None, Vec::new(), Vec::new()));
    rt.update(|s, tx| {
        s.viewer
            .load_bytes(zero_bytes, Some("zero.runecap".into()), Some(tx))
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.presented("runecap-banner-rewind-off").is_some());
    assert!(rt.presented("runecap-timeline-empty").is_some());
}

#[test]
fn polish_invariants_finite_stage_bounds_activity_cache_and_overlap_clear() {
    // 1. Non-finite coordinates return None from stage_to_viewport.
    let tf = StageTransform::fit([320.0, 200.0], [640.0, 400.0], 20.0);
    assert_eq!(tf.stage_to_viewport(f32::NAN, 100.0), None);
    assert_eq!(tf.stage_to_viewport(100.0, f32::INFINITY), None);

    // 2. Appear-only and disappear-only frames produce non-zero frame_activity (0.35).
    let mut cap = make_sample_runecap(0, 0, None, Vec::new(), Vec::new());
    cap.timeline_frames = vec![
        TimelineFrame {
            rel_ms: -16.67,
            deltas: vec![TimelineDelta {
                id: 2,
                mask: 0b11111,
                values: [1000, 1000, 4000, 2000, 1000],
                jump: false,
            }],
        },
        TimelineFrame {
            rel_ms: 0.0,
            deltas: vec![TimelineDelta {
                id: 2,
                mask: 0,
                values: [0; 5],
                jump: false,
            }],
        },
    ];
    cap.coverage.retained_frames = 2;
    cap.coverage.observed_frames = 2;
    let analysis = CaptureAnalysis::from_runecap(cap);
    assert!((analysis.frame_activity(0) - 0.35).abs() < 1e-6);
    assert!((analysis.frame_activity(1) - 0.35).abs() < 1e-6);

    // 3. No-op StepFrame at bounds returns no Redraw; TimerDue clears overlap_candidates and
    //    keeps cached_elements / cached_deltas synchronized with the new frame.
    let cap2 = make_sample_runecap(0, 5, None, Vec::new(), Vec::new());
    let mut seq = Seq::default();
    let mut state = ViewerState::Empty;
    let _ = step(
        &mut seq,
        &mut state,
        ViewerEvent::LoadRunecap {
            source_label: None,
            runecap: Box::new(cap2),
        },
    );
    let _ = step(&mut seq, &mut state, ViewerEvent::SeekFrame(0));
    assert!(
        step(&mut seq, &mut state, ViewerEvent::StepFrame(-1)).is_empty(),
        "already paused at frame 0 must not request Redraw"
    );

    let pt = tf.point_to_stage(25.0, 10.0);
    let _ = step(
        &mut seq,
        &mut state,
        ViewerEvent::StageClick {
            x: pt[0],
            y: pt[1],
            stage_w: 640.0,
            stage_h: 400.0,
        },
    );
    let ViewerState::Loaded(v) = &state else {
        panic!("expected Loaded");
    };
    assert!(!v.overlap_candidates.is_empty());

    let _ = step(&mut seq, &mut state, ViewerEvent::TogglePlay { now: 1.0 });
    let (attempt, due) = match &state {
        ViewerState::Loaded(v) => match v.playback {
            PlaybackState::Playing {
                attempt, next_due, ..
            } => (attempt, next_due),
            PlaybackState::Paused => panic!("expected Playing"),
        },
        _ => panic!("expected Loaded"),
    };
    let _ = step(
        &mut seq,
        &mut state,
        ViewerEvent::TimerDue { attempt, now: due },
    );
    let ViewerState::Loaded(v) = &state else {
        panic!("expected Loaded");
    };
    assert_eq!(v.frame, 1);
    assert!(
        v.overlap_candidates.is_empty(),
        "TimerDue frame advance must clear stale stage overlap candidates"
    );
    assert_eq!(v.cached_elements(), v.analysis.frame_elements(1).as_slice());
    assert_eq!(v.cached_deltas(), v.analysis.frame_deltas(1).as_slice());
}

#[test]
fn viewer_jump_index_handles_large_distinct_jump_frame_and_caps_undeclared_live_state() {
    // 1. Frame with 4,096 distinct jumping elements plus a duplicate ID builds linearly and
    //    preserves first-seen deduplicated order.
    let n = 4_096u32;
    let mut cap = make_sample_runecap(0, 0, None, Vec::new(), Vec::new());
    cap.timeline_elements = (1..=n)
        .map(|id| TimelineElement {
            id,
            static_name: None,
            initial_q: Some([0, 0, 1000, 1000, 1000]),
        })
        .collect();
    let mut deltas: Vec<TimelineDelta> = (1..=n)
        .map(|id| TimelineDelta {
            id,
            mask: 0b00010,
            values: [0, 5000, 0, 0, 0],
            jump: true,
        })
        .collect();
    // Duplicate jump on element 1 must not be duplicated in element_ids.
    deltas.push(TimelineDelta {
        id: 1,
        mask: 0b00010,
        values: [0, 5200, 0, 0, 0],
        jump: true,
    });
    cap.timeline_frames = vec![TimelineFrame {
        rel_ms: 0.0,
        deltas,
    }];
    cap.coverage.observed_frames = 1;
    cap.coverage.retained_frames = 1;
    cap.coverage.observed_elements = u64::from(n);
    cap.coverage.retained_elements = n;

    let analysis = CaptureAnalysis::from_runecap(cap);
    assert_eq!(analysis.suspicious_frames().len(), 1);
    match &analysis.suspicious_frames()[0].kind {
        SuspiciousKind::GeometryJump { element_ids, .. } => {
            assert_eq!(element_ids.len(), n as usize);
            assert_eq!(element_ids[0], 1);
            assert_eq!(element_ids[(n - 1) as usize], n);
        }
        other => panic!("expected GeometryJump, got {other:?}"),
    }

    // 2. Direct in-memory `from_runecap` with deltas beyond `MAX_CAPTURE_ELEMENTS` caps live
    //    state size and keeps checkpoint memory within `MAX_CHECKPOINT_BYTES`.
    let mut cap2 = make_sample_runecap(0, 0, None, Vec::new(), Vec::new());
    cap2.timeline_elements.clear();
    let frame0_deltas: Vec<TimelineDelta> = (1..=MAX_CAPTURE_ELEMENTS)
        .map(|id| TimelineDelta {
            id,
            mask: 0b00001,
            values: [100, 0, 0, 0, 0],
            jump: false,
        })
        .collect();
    let frame1_deltas: Vec<TimelineDelta> = (1..=64u32)
        .map(|offset| TimelineDelta {
            id: MAX_CAPTURE_ELEMENTS + offset,
            mask: 0b00001,
            values: [200, 0, 0, 0, 0],
            jump: false,
        })
        .collect();
    cap2.timeline_frames = vec![
        TimelineFrame {
            rel_ms: -16.67,
            deltas: frame0_deltas,
        },
        TimelineFrame {
            rel_ms: 0.0,
            deltas: frame1_deltas,
        },
    ];
    cap2.coverage.observed_frames = 2;
    cap2.coverage.retained_frames = 2;
    cap2.coverage.observed_elements = 0;
    cap2.coverage.retained_elements = 0;

    let analysis2 = CaptureAnalysis::from_runecap(cap2);
    assert_eq!(
        analysis2.frame_elements(1).len(),
        MAX_CAPTURE_ELEMENTS as usize
    );
    assert!(analysis2.checkpoint_bytes() <= MAX_CHECKPOINT_BYTES);
}
