use super::tests::make_runtime;
use super::*;
use crate::PhysicalKeyCode;
use crate::edit::{Ime, Mods};
use crate::input::window_event::{KeyLocation, LogicalKey, PhysicalKey, RawKeyEvent, WindowEvent};

fn synthetic_capture(
    node_count: usize,
    frame_count: usize,
    deltas_per_frame: usize,
    interval_count: usize,
) -> Runecap {
    let semantic_nodes: Vec<SemanticNode> = (1..=node_count as u32)
        .map(|id| SemanticNode {
            id,
            parent: (id > 1).then_some(1),
            role: "box".into(),
            static_name: (id <= 4).then(|| format!("node_{id}")),
            rect_q: [(id as i32) * 100, 200, 8000, 2400],
            opacity_q: 1000,
            flags: SemanticFlags::default(),
        })
        .collect();
    let timeline_elements: Vec<TimelineElement> = (1..=node_count as u32)
        .map(|id| TimelineElement {
            id,
            static_name: (id <= 4).then(|| format!("node_{id}")),
            initial_q: Some([(id as i32) * 100, 0, 8000, 2400, 1000]),
        })
        .collect();
    let el_n = node_count.max(1);
    let timeline_frames: Vec<TimelineFrame> = (0..frame_count)
        .map(|k| {
            let rel_ms = -(((frame_count - 1 - k) as f64) * 16.67);
            let rel_ms = (rel_ms * 100.0).round() / 100.0;
            let deltas = (0..deltas_per_frame)
                .map(|j| {
                    let id = ((k + j) % el_n) as u32 + 1;
                    let y = (k as i32) * 10 + (j as i32);
                    TimelineDelta {
                        id,
                        mask: 0b00011,
                        values: [(id as i32) * 100 + (k as i32), y, 0, 0, 0],
                        jump: false,
                    }
                })
                .collect();
            TimelineFrame { rel_ms, deltas }
        })
        .collect();
    let frame_intervals: Vec<FrameIntervalSample> = (0..interval_count)
        .map(|i| FrameIntervalSample {
            frame_index: i as u64 + 1,
            dt_ms: if i + 5 == interval_count { 64.5 } else { 16.67 },
        })
        .collect();

    Runecap {
        schema_version: RUNECAP_VERSION,
        capture_kind: "observed_diagnostic".into(),
        exact_replay_supported: false,
        identity: CaptureIdentity {
            rune_version: "0.0.1".into(),
            target_os: "linux".into(),
            target_arch: "x86_64".into(),
            viewport_pt: [1280.0, 800.0],
            device_scale: 2.0,
            dark_system: true,
            reduced_motion: false,
            commit_revision: 42,
            presented_frame: frame_count as u64,
            window_label: None,
            build_id: Some("rev-synth".into()),
        },
        privacy: PrivacyReport {
            mode: "strict_allowlist".into(),
            raw_text_excluded: true,
            dynamic_keys_excluded: true,
            secure_input_excluded: true,
            ime_text_events_excluded: true,
            external_effects_excluded: true,
            omitted: OmittedInputs::default(),
        },
        coverage: CoverageReport {
            observed_frames: frame_count as u64,
            retained_frames: frame_count as u32,
            dropped_oldest_frames: 0,
            observed_window_secs: (frame_count as f64) / 60.0,
            retained_window_secs: 0.0,
            observed_elements: node_count as u64,
            retained_elements: node_count as u32,
            observed_semantic_nodes: node_count as u64,
            retained_semantic_nodes: node_count as u32,
            dropped_semantic_nodes: 0,
            observed_semantic_deltas: 0,
            retained_semantic_deltas: 0,
            dropped_semantic_deltas: 0,
            observed_intervals: interval_count as u64,
            retained_intervals: interval_count as u32,
            dropped_intervals: 0,
            observed_perf_observations: 0,
            retained_perf_observations: 0,
            dropped_perf_observations: 0,
            observed_events: 0,
            retained_events: 0,
            dropped_events: 0,
        },
        truncation: TruncationReport {
            truncated: false,
            byte_budget: DEFAULT_CAPTURE_MAX_BYTES,
            encoded_bytes: 0,
            reasons: Vec::new(),
        },
        timeline_elements,
        timeline_frames,
        semantic: SemanticSnapshot {
            revision: 42,
            nodes: semantic_nodes,
        },
        semantic_deltas: Vec::new(),
        frame_intervals,
        surface_counts: Some(ObservedSurfaceCounts {
            redraws: 100,
            unpaced: 2,
            presents: 98,
            skipped: 1,
            occluded: 0,
            timeouts: 0,
            outdated: 0,
            configures: 3,
        }),
        perf_observations: Vec::new(),
        observed_events: Vec::new(),
        unsupported_features: Vec::new(),
    }
}

#[test]
fn prepare_from_runtime_is_send_static_and_matches_freeze_byte_for_byte() {
    fn assert_send_sync_static<T: Send + Sync + 'static>() {}
    assert_send_sync_static::<Runecap>();

    let mut rt = make_runtime(true);
    let mut recorder = CaptureRecorder::default();
    for step in 1..=25u32 {
        rt.update(|s, tx| {
            s.y = (step as f32) * 3.0;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        recorder.record_frame_interval_ms(16.67);
    }
    recorder.record_semantic(&rt);
    recorder.record_perf_observation(20, "slow_frame", Some(31.25), "gpu_wait");

    for max_bytes in [DEFAULT_CAPTURE_MAX_BYTES, 3072] {
        let opts = CaptureOptions {
            max_bytes,
            build_id: Some("rev-parity".into()),
            ..Default::default()
        };
        let (frozen_cap, frozen_bytes) =
            freeze_from_runtime(&rt, Some(&recorder), 27, &opts).expect("freeze");
        let mut prepared = prepare_from_runtime(&rt, Some(&recorder), 27, &opts);
        let (worker_cap, worker_bytes) = std::thread::spawn(move || {
            let bytes = encode_runecap(&mut prepared, max_bytes).expect("off-thread encode");
            (prepared, bytes)
        })
        .join()
        .expect("worker join");

        assert_eq!(worker_bytes, frozen_bytes, "max_bytes={max_bytes}");
        assert_eq!(worker_cap, frozen_cap, "max_bytes={max_bytes}");
    }
}

#[test]
fn strict_prepare_strips_sensitive_data_before_handing_to_worker() {
    // Non-privacy-safe Rewind + allowlist-seeded recorder: strict `prepare_from_runtime` must
    // still strip every forbidden string BEFORE `encode_runecap` runs on a worker thread.
    let mut rt = make_runtime(false);
    let mut recorder = CaptureRecorder::new(PrivacyPolicy::Allowlist {
        keys: vec!["unmarked-only-dynamic-token-777".into()],
    });
    recorder.record_semantic(&rt);
    rt.update(|s, tx| {
        s.y = 24.0;
        s.extra = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    recorder.record_semantic(&rt);
    recorder.record_window_event(
        2,
        &WindowEvent::Ime(Ime::Commit("PREPARE_SECRET_IME".into())),
        false,
    );
    recorder.record_window_event(
        2,
        &WindowEvent::Key(RawKeyEvent {
            physical_key: PhysicalKey::Code(PhysicalKeyCode::KeyS),
            logical_key: LogicalKey::Character("PREPARE_SECRET_KEY".into()),
            key_without_modifiers: None,
            location: KeyLocation::Standard,
            pressed: true,
            repeat: false,
            text: Some("PREPARE_SECRET_TYPED".into()),
            mods: Mods::default(),
            consumed_mods: Mods::default(),
        }),
        true,
    );

    let opts = CaptureOptions {
        privacy: PrivacyPolicy::Strict,
        window_label: Some("PREPARE_SECRET_WINDOW_TITLE".into()),
        ..Default::default()
    };
    let prepared = prepare_from_runtime(&rt, Some(&recorder), 3, &opts);
    let debug_dump = format!("{prepared:?}");
    for forbidden in [
        "PRIVATE_USER_BODY_TEXT_991",
        "PRIVATE_LABEL_XYZ",
        "PRIVATE_TOOLTIP_ABC",
        "PRIVATE_DESC_DEF",
        "dynamic-session-secret-root-key",
        "dynamic-key-user-email-alice",
        "moving-dynamic-key-unmarked",
        "unmarked-only-dynamic-token-777",
        "SUPER_SECRET_PASSWORD_42",
        "password-field-secret-key",
        "password-secret-label",
        "secure_secret_trace",
        "PREPARE_SECRET_IME",
        "PREPARE_SECRET_KEY",
        "PREPARE_SECRET_TYPED",
        "PREPARE_SECRET_WINDOW_TITLE",
    ] {
        assert!(
            !debug_dump.contains(forbidden),
            "forbidden string {forbidden:?} entered prepared Runecap before worker encode"
        );
    }
    assert_eq!(prepared.identity.window_label, None);
    assert!(prepared.privacy.is_strict());
}

#[test]
fn over_budget_timeline_preserves_frame_intervals_and_newest_frames() {
    let mut cap = synthetic_capture(1_500, 2_400, 20, MAX_FRAME_INTERVALS);
    cap.perf_observations = (0..8)
        .map(|i| PerfObservation {
            frame_index: 2_390 + i,
            kind: "slow_present".into(),
            value_ms: Some(42.5),
            detail_code: "vsync_miss".into(),
        })
        .collect();
    cap.coverage.observed_perf_observations = 8;
    cap.coverage.retained_perf_observations = 8;

    let orig_last_rel_ms = cap.timeline_frames.last().expect("last").rel_ms;
    let orig_frames = cap.timeline_frames.clone();
    let orig_elements = cap.timeline_elements.clone();

    let bytes = encode_runecap(&mut cap, DEFAULT_CAPTURE_MAX_BYTES).expect("encode");
    assert!(bytes.len() <= DEFAULT_CAPTURE_MAX_BYTES);
    assert_eq!(cap.truncation.encoded_bytes, bytes.len());
    assert!(cap.truncation.truncated);
    assert!(
        cap.truncation
            .reasons
            .contains(&TruncationReason::TimelineBudget)
    );
    assert!(
        !cap.truncation
            .reasons
            .contains(&TruncationReason::IntervalsBudget),
        "frame_intervals must not be trimmed while timeline_frames absorbs the budget"
    );

    let decoded = decode_runecap(&bytes).expect("decode");
    assert_eq!(decoded, cap);
    assert_eq!(decoded.frame_intervals.len(), MAX_FRAME_INTERVALS);
    assert_eq!(decoded.coverage.dropped_intervals, 0);
    // Preserved frame_intervals keep jank spike detection intact even after timeline trimming.
    let bad = decoded.first_bad_frame().expect("preserved interval spike");
    assert!(matches!(
        bad.reason,
        BadFrameReason::FrameIntervalSpike { interval_ms, .. } if (interval_ms - 64.5).abs() < 0.01
    ));
    assert_eq!(decoded.perf_observations.len(), 8);
    assert_eq!(decoded.semantic.nodes.len(), 1_500);
    assert!(decoded.coverage.dropped_oldest_frames > 0);
    assert!(!decoded.timeline_frames.is_empty());
    assert_eq!(
        decoded.timeline_frames.last().expect("newest").rel_ms,
        orig_last_rel_ms
    );
    assert_eq!(
        decoded.coverage.retained_frames as u64 + decoded.coverage.dropped_oldest_frames,
        2_400
    );

    // Verify chronological order and exact folded `initial_q` state after dropping oldest frames.
    let dropped = decoded.coverage.dropped_oldest_frames as usize;
    assert_eq!(decoded.timeline_frames.as_slice(), &orig_frames[dropped..]);
    let mut expected_q: std::collections::HashMap<u32, Option<[i32; 5]>> =
        orig_elements.iter().map(|e| (e.id, e.initial_q)).collect();
    for frame in &orig_frames[..dropped] {
        for d in &frame.deltas {
            if let Some(slot) = expected_q.get_mut(&d.id) {
                if d.mask == 0 {
                    *slot = None;
                } else {
                    let mut q = slot.unwrap_or([0; 5]);
                    for (bit, v) in q.iter_mut().enumerate() {
                        if d.mask & (1 << bit) != 0 {
                            *v = d.values[bit];
                        }
                    }
                    *slot = Some(q);
                }
            }
        }
    }
    for el in &decoded.timeline_elements {
        assert_eq!(el.initial_q, expected_q[&el.id], "folded id={}", el.id);
    }
}

#[test]
fn tight_budget_falls_back_to_trimming_frame_intervals_and_reports_exact_minimum() {
    // Case 1: 0 timeline frames + 1024 intervals with a 4 KiB budget trims oldest intervals last.
    let mut cap = synthetic_capture(5, 0, 0, MAX_FRAME_INTERVALS);
    let last_frame_index = cap.frame_intervals.last().expect("last iv").frame_index;
    let bytes = encode_runecap(&mut cap, 4 * 1024).expect("tight 4 KiB encode");
    assert!(bytes.len() <= 4 * 1024);
    assert!(cap.truncation.truncated);
    assert!(
        cap.truncation
            .reasons
            .contains(&TruncationReason::IntervalsBudget)
    );
    assert!(!cap.frame_intervals.is_empty());
    assert!(cap.coverage.dropped_intervals > 0);
    assert_eq!(
        cap.coverage.retained_intervals as u64 + cap.coverage.dropped_intervals,
        MAX_FRAME_INTERVALS as u64
    );
    assert_eq!(
        cap.frame_intervals.last().expect("newest iv").frame_index,
        last_frame_index
    );
    assert_eq!(decode_runecap(&bytes).expect("decode"), cap);

    // Case 2: Huge semantic tree (> 512 KiB) trims semantic nodes while still preserving intervals.
    let mut big_dom = synthetic_capture(6_500, 120, 10, MAX_FRAME_INTERVALS);
    let dom_bytes = encode_runecap(&mut big_dom, DEFAULT_CAPTURE_MAX_BYTES).expect("big dom");
    assert!(dom_bytes.len() <= DEFAULT_CAPTURE_MAX_BYTES);
    assert_eq!(big_dom.timeline_frames.len(), 0);
    assert_eq!(big_dom.timeline_elements.len(), 0);
    assert!(big_dom.coverage.dropped_semantic_nodes > 0);
    assert_eq!(big_dom.frame_intervals.len(), MAX_FRAME_INTERVALS);
    assert!(
        !big_dom
            .truncation
            .reasons
            .contains(&TruncationReason::IntervalsBudget)
    );

    // Case 3: BudgetTooSmall reports the exact minimal encoded size that subsequently succeeds.
    let mut tiny = synthetic_capture(4, 5, 2, 16);
    let Err(CaptureError::BudgetTooSmall { required, limit }) =
        encode_runecap(&mut tiny, MIN_CAPTURE_MAX_BYTES)
    else {
        panic!("expected BudgetTooSmall for MIN_CAPTURE_MAX_BYTES");
    };
    assert_eq!(limit, MIN_CAPTURE_MAX_BYTES);
    assert!(required > MIN_CAPTURE_MAX_BYTES);
    let exact = encode_runecap(&mut tiny, required).expect("encode at exact required budget");
    assert_eq!(exact.len(), required);
    assert_eq!(decode_runecap(&exact).expect("decode exact"), tiny);
}

#[test]
fn adversarial_one_bit_deltas_sparse_ids_and_canonical_json_encoding() {
    // Each frame introduces a new sparse element ID (no initial_q) with a 1-bit delta so folding
    // adds `"q":[v,0,0,0,0]` to `timelineElements` (net positive bytes per fold).
    let n = 400u32;
    let mut cap = synthetic_capture(0, 0, 0, 64);
    cap.identity.build_id = Some("quote\"slash\\ctrl\n\t\x01uni\u{2028}ok".into());
    for i in 0..n {
        let id = u32::MAX - n + 1 + i;
        cap.timeline_elements.push(TimelineElement {
            id,
            static_name: None,
            initial_q: None,
        });
        cap.timeline_frames.push(TimelineFrame {
            rel_ms: -((n - 1 - i) as f64),
            deltas: vec![TimelineDelta {
                id,
                mask: 1,
                values: [i32::MIN + (i as i32), 0, 0, 0, 0],
                jump: i % 17 == 0,
            }],
        });
    }
    cap.coverage.observed_elements = u64::from(n);
    cap.coverage.observed_frames = u64::from(n);

    let budget = 6 * 1024;
    let bytes = encode_runecap(&mut cap, budget).expect("adversarial encode");
    assert!(bytes.len() <= budget);
    assert_eq!(cap.frame_intervals.len(), 64);
    fn sort_object_keys(value: &mut rune_json::Value) {
        match value {
            rune_json::Value::Array(items) => {
                for item in items {
                    sort_object_keys(item);
                }
            }
            rune_json::Value::Object(entries) => {
                entries.sort_by(|(a, _), (b, _)| a.cmp(b));
                for (_, val) in entries {
                    sort_object_keys(val);
                }
            }
            _ => {}
        }
    }

    let payload = &bytes[RUNECAP_HEADER_LEN..];
    let payload_str = core::str::from_utf8(payload).expect("valid utf-8");
    let mut reparsed = rune_json::parse_owned(payload_str).expect("valid json");
    sort_object_keys(&mut reparsed);
    let canonical = rune_json::to_vec(&reparsed).expect("canonical rune_json");
    assert_eq!(
        payload,
        canonical.as_slice(),
        "direct streaming JSON must match canonical sorted rune_json byte-for-byte"
    );
    assert_eq!(decode_runecap(&bytes).expect("decode"), cap);

    // Non-finite float serializes as JSON null (matching `rune_json::Value` Display).
    let mut non_finite = synthetic_capture(1, 0, 0, 0);
    non_finite.identity.device_scale = f32::NAN;
    let nf_bytes = encode_runecap(&mut non_finite, DEFAULT_CAPTURE_MAX_BYTES).expect("nan encode");
    let nf_str = core::str::from_utf8(&nf_bytes[RUNECAP_HEADER_LEN..]).expect("nan valid utf-8");
    let nf_val = rune_json::parse_owned(nf_str).expect("nan valid json");
    assert!(nf_val["identity"]["deviceScale"].is_null());
}

#[test]
fn trim_stops_at_semantic_deltas_and_events_without_spurious_reasons() {
    let mut cap = synthetic_capture(4, 4, 2, 16);
    for rev in 1..=12u64 {
        cap.semantic_deltas.push(SemanticDelta {
            base_revision: rev - 1,
            revision: rev,
            added: cap.semantic.nodes.clone(),
            updated: Vec::new(),
            removed: Vec::new(),
        });
    }
    cap.coverage.observed_semantic_deltas = 12;
    let full = encode_runecap(&mut cap.clone(), DEFAULT_CAPTURE_MAX_BYTES)
        .expect("full")
        .len();
    let mid_budget = full - 1024;
    let bytes = encode_runecap(&mut cap, mid_budget).expect("trim deltas only");
    assert!(bytes.len() <= mid_budget);
    assert_eq!(
        cap.truncation.reasons,
        vec![TruncationReason::SemanticDeltasBudget]
    );
    assert_eq!(cap.timeline_frames.len(), 4);
    assert_eq!(cap.frame_intervals.len(), 16);

    // Trimming observed_events alone must stop before touching timeline_frames or frame_intervals.
    let mut ev_cap = synthetic_capture(4, 4, 2, 16);
    ev_cap.observed_events = (0..120u32)
        .map(|i| ObservedEvent {
            frame_index: i,
            kind: ObservedEventKind::Resized {
                width: 1280 + i,
                height: 800,
            },
        })
        .collect();
    ev_cap.coverage.observed_events = 120;
    let ev_full = encode_runecap(&mut ev_cap.clone(), DEFAULT_CAPTURE_MAX_BYTES)
        .expect("ev full")
        .len();
    let ev_budget = ev_full - 512;
    let ev_bytes = encode_runecap(&mut ev_cap, ev_budget).expect("trim events only");
    assert!(ev_bytes.len() <= ev_budget);
    assert_eq!(
        ev_cap.truncation.reasons,
        vec![TruncationReason::EventsBudget]
    );
    assert!(!ev_cap.observed_events.is_empty());
    assert_eq!(ev_cap.timeline_frames.len(), 4);
    assert_eq!(ev_cap.frame_intervals.len(), 16);
}
