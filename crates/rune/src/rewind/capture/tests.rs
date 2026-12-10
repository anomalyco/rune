use super::*;
use crate::edit::{Ime, Mods};
use crate::el::El;
use crate::input::window_event::{KeyLocation, LogicalKey, PhysicalKey, RawKeyEvent, WindowEvent};
use crate::rewind::Rewind;
use crate::runtime::{Cx, Env, Runtime};
use crate::{PhysicalKeyCode, PointerButton};

pub(super) struct SampleState {
    pub(super) y: f32,
    pub(super) extra: bool,
    secret: &'static str,
    rewind: Rewind,
}

fn sample_view(s: &SampleState, _: &mut Cx<SampleState>) -> El {
    let mut root = crate::col()
        .key("dynamic-session-secret-root-key")
        .trace_name("app_root")
        .size(320.0, 200.0)
        .child(
            crate::text("PRIVATE_USER_BODY_TEXT_991")
                .key("dynamic-key-user-email-alice")
                .label("PRIVATE_LABEL_XYZ")
                .help("PRIVATE_TOOLTIP_ABC")
                .description("PRIVATE_DESC_DEF")
                .trace_name("message_body"),
        )
        .child(
            crate::el()
                .key("moving-dynamic-key-unmarked")
                .trace_name("moving_card")
                .absolute(12.0, s.y)
                .size(80.0, 24.0)
                .fill(crate::Color::WHITE),
        )
        .child(
            crate::text(s.secret)
                .key("password-field-secret-key")
                .label("password-secret-label")
                .trace_name("secure_secret_trace")
                .secure(),
        )
        .child(
            crate::el()
                .key("unmarked-only-dynamic-token-777")
                .size(20.0, 20.0)
                .backdrop_blur(8.0),
        );
    if s.extra {
        root = root.child(crate::el().trace_name("extra_banner").size(100.0, 16.0));
    }
    root
}

pub(super) fn make_runtime(privacy_safe_rewind: bool) -> Runtime<SampleState> {
    let rewind = if privacy_safe_rewind {
        Rewind::new_privacy_safe()
    } else {
        Rewind::new()
    };
    let state = SampleState {
        y: 0.0,
        extra: false,
        secret: "SUPER_SECRET_PASSWORD_42",
        rewind,
    };
    let mut rt = Runtime::new(state, sample_view, (320.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    rt.frame(1.0 / 60.0);
    rt
}

#[test]
fn runecap_roundtrip_preserves_observations_and_checksum() {
    let mut rt = make_runtime(true);
    let mut recorder = CaptureRecorder::default();
    recorder.record_semantic(&rt);
    recorder.record_frame_interval_ms(16.67);

    rt.update(|s, tx| {
        s.y = 48.0;
        s.extra = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    recorder.record_semantic(&rt);
    recorder.record_frame_interval_ms(16.5);
    recorder.record_perf_observation(2, "slow_commit", Some(28.4), "commit_budget");

    let opts = CaptureOptions {
        build_id: Some("rev-test-123".into()),
        window_label: Some("main".into()),
        extra_unsupported: vec!["custom_effect".into()],
        ..Default::default()
    };
    let (cap, bytes) = freeze_from_runtime(&rt, Some(&recorder), 3, &opts).expect("freeze");
    assert_eq!(&bytes[0..8], RUNECAP_MAGIC);
    let hdr = read_header(&bytes, MAX_DECODE_BYTES).expect("header");
    assert_eq!(hdr.version, RUNECAP_VERSION);
    assert!(hdr.is_privacy_strict());
    assert!(!hdr.is_truncated());

    let decoded = decode_runecap(&bytes).expect("decode");
    assert_eq!(decoded, cap);
    assert_eq!(decoded.capture_kind, "observed_diagnostic");
    assert!(!decoded.exact_replay_supported);
    assert_eq!(decoded.identity.build_id.as_deref(), Some("rev-test-123"));
    assert_eq!(decoded.identity.viewport_pt, [320.0, 200.0]);
    assert_eq!(decoded.identity.device_scale, 2.0);
    assert!(!decoded.semantic_deltas.is_empty());
    assert!(
        decoded
            .unsupported_features
            .iter()
            .any(|u| u.feature == "backdrop_blur")
    );
    assert!(
        decoded
            .unsupported_features
            .iter()
            .any(|u| u.feature == "custom_effect")
    );
    let text = decoded.format_summary();
    assert!(text.contains("Observed Diagnostic Capture"));
    assert!(text.contains("exact arbitrary-process replay: `false`"));
}

#[test]
fn privacy_by_default_excludes_text_dynamic_keys_secure_and_ime_at_ingestion() {
    let rt = make_runtime(true);
    let mut recorder = CaptureRecorder::default();

    // Feed sensitive pre-routing IME and keyboard events: both must be dropped immediately.
    let key_ev = WindowEvent::Key(RawKeyEvent {
        physical_key: PhysicalKey::Code(PhysicalKeyCode::KeyA),
        logical_key: LogicalKey::Character("TOP_SECRET_CHAR_KEY".into()),
        key_without_modifiers: Some(LogicalKey::Character("a".into())),
        location: KeyLocation::Standard,
        pressed: true,
        repeat: false,
        text: Some("TOP_SECRET_TYPED_TEXT".into()),
        mods: Mods::default(),
        consumed_mods: Mods::default(),
    });
    let ime_ev = WindowEvent::Ime(Ime::Commit("TOP_SECRET_IME_COMMIT".into()));
    let ptr_secure = WindowEvent::PointerButton {
        button: PointerButton::Primary,
        pressed: true,
        position: Some((10.0, 10.0)),
        mods: Mods::default(),
    };
    let resize_ev = WindowEvent::Resized {
        width: 640,
        height: 400,
    };

    recorder.record_window_event(1, &key_ev, false);
    recorder.record_window_event(1, &ime_ev, false);
    recorder.record_window_event(1, &ptr_secure, true);
    recorder.record_window_event(1, &resize_ev, false);
    recorder.note_external_payload_omitted();
    recorder.record_semantic(&rt);

    // Also verify privacy-safe Rewind itself never interned dynamic keys into its ring tape.
    let clip = rt.state.rewind.freeze();
    for id in 0..clip.names.len() as u32 {
        let name = clip.name(id);
        assert!(
            !name.contains("unmarked-only-dynamic-token-777"),
            "privacy_safe Rewind must not ingest dynamic key: {name:?}"
        );
        assert!(
            !name.contains("password-field-secret-key"),
            "privacy_safe Rewind must not ingest secure key: {name:?}"
        );
        assert!(
            !name.contains("secure_secret_trace"),
            "privacy_safe Rewind must not ingest secure trace name: {name:?}"
        );
    }

    let (cap, bytes) =
        freeze_from_runtime(&rt, Some(&recorder), 2, &CaptureOptions::default()).expect("freeze");
    let raw_lossy = String::from_utf8_lossy(&bytes);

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
        "TOP_SECRET_CHAR_KEY",
        "TOP_SECRET_TYPED_TEXT",
        "TOP_SECRET_IME_COMMIT",
    ] {
        assert!(
            !raw_lossy.contains(forbidden),
            "forbidden sensitive string {forbidden:?} leaked into .runecap bytes"
        );
    }

    // Static compile-time trace names on non-secure nodes remain available for diagnosis.
    assert!(raw_lossy.contains("app_root"));
    assert!(raw_lossy.contains("moving_card"));
    assert_eq!(cap.privacy.omitted.key_events, 1);
    assert_eq!(cap.privacy.omitted.ime_text_events, 1);
    assert_eq!(cap.privacy.omitted.secure_events, 1);
    assert_eq!(cap.privacy.omitted.external_payloads, 1);
    assert!(cap.privacy.omitted.unmarked_keys >= 1);
    assert!(cap.privacy.omitted.secure_nodes >= 1);
    assert!(
        cap.semantic
            .nodes
            .iter()
            .any(|n| n.flags.secure && n.static_name.is_none())
    );
    assert_eq!(cap.observed_events.len(), 1);
}

#[test]
fn non_privacy_rewind_still_strips_dynamic_keys_during_strict_capture() {
    let rt = make_runtime(false);
    let (_cap, bytes) =
        freeze_from_runtime(&rt, None, 2, &CaptureOptions::default()).expect("freeze");
    let raw_lossy = String::from_utf8_lossy(&bytes);
    assert!(!raw_lossy.contains("unmarked-only-dynamic-token-777"));
    assert!(!raw_lossy.contains("password-field-secret-key"));
    assert!(raw_lossy.contains("moving_card"));
}

#[test]
fn tight_byte_budget_sets_explicit_truncation_markers_and_never_silently_drops() {
    let mut rt = make_runtime(true);
    let mut recorder = CaptureRecorder::default();
    for step in 1..=60u32 {
        rt.update(|s, tx| {
            s.y = (step as f32) * 2.5;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        recorder.record_frame_interval_ms(16.6);
    }

    let full_bytes = freeze_from_runtime(&rt, Some(&recorder), 62, &CaptureOptions::default())
        .expect("full freeze")
        .1;
    let tight_budget = (full_bytes.len() / 2).max(2048);
    assert!(
        tight_budget < full_bytes.len(),
        "need tight budget smaller than full size"
    );

    let opts = CaptureOptions {
        max_bytes: tight_budget,
        ..Default::default()
    };
    let (cap, bytes) = freeze_from_runtime(&rt, Some(&recorder), 62, &opts).expect("tight freeze");
    assert!(
        bytes.len() <= tight_budget,
        "{} > {tight_budget}",
        bytes.len()
    );
    assert!(cap.truncation.truncated, "truncation flag must be set");
    assert!(
        !cap.truncation.reasons.is_empty(),
        "truncation reasons must be populated"
    );
    assert!(
        cap.coverage.dropped_oldest_frames > 0,
        "dropped frames must be counted"
    );
    assert_eq!(
        cap.coverage.retained_frames as u64 + cap.coverage.dropped_oldest_frames,
        cap.coverage.observed_frames
    );

    let hdr = read_header(&bytes, MAX_DECODE_BYTES).expect("hdr");
    assert!(hdr.is_truncated());
    let decoded = decode_runecap(&bytes).expect("decode truncated");
    assert!(decoded.truncation.truncated);

    // Impossibly tiny budget must error explicitly instead of producing corrupt bytes.
    let too_small = CaptureOptions {
        max_bytes: 128,
        ..Default::default()
    };
    assert!(matches!(
        freeze_from_runtime(&rt, Some(&recorder), 62, &too_small),
        Err(CaptureError::BudgetTooSmall { .. })
    ));
}

#[test]
fn decoder_rejects_malformed_and_oversized_headers_before_allocating() {
    let rt = make_runtime(true);
    let (_cap, valid) =
        freeze_from_runtime(&rt, None, 2, &CaptureOptions::default()).expect("valid");

    // 1. Truncated header.
    assert!(matches!(
        decode_runecap(&valid[..10]),
        Err(CaptureError::TruncatedHeader { .. })
    ));

    // 2. Bad magic.
    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    assert_eq!(decode_runecap(&bad_magic), Err(CaptureError::BadMagic));

    // 3. Unsupported version.
    let mut bad_ver = valid.clone();
    bad_ver[8..10].copy_from_slice(&99u16.to_le_bytes());
    assert_eq!(
        decode_runecap(&bad_ver),
        Err(CaptureError::UnsupportedVersion {
            found: 99,
            supported: RUNECAP_VERSION
        })
    );

    // 4. Unknown flags.
    let mut bad_flags = valid.clone();
    bad_flags[10..12].copy_from_slice(&0x8000u16.to_le_bytes());
    assert_eq!(
        decode_runecap(&bad_flags),
        Err(CaptureError::UnknownFlags(0x8000))
    );

    // 5. Non-zero reserved field.
    let mut bad_res = valid.clone();
    bad_res[32..36].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(
        decode_runecap(&bad_res),
        Err(CaptureError::NonZeroReserved(1))
    );

    // 6. Unbounded payload_len / frame_count / element_count / semantic_node_count / delta_count.
    let mut huge_payload = valid.clone();
    huge_payload[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(
        read_header(&huge_payload, MAX_DECODE_BYTES),
        Err(CaptureError::PayloadTooLarge { .. })
    ));

    for (offset, field) in [
        (16, "frame_count"),
        (20, "element_count"),
        (24, "semantic_node_count"),
        (28, "semantic_delta_count"),
    ] {
        let mut forged = valid.clone();
        forged[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            read_header(&forged, MAX_DECODE_BYTES),
            Err(CaptureError::CountOutOfBounds { field: f, .. }) if f == field
        ));
    }

    // 7. Tiny valid-length header claiming more frames than payload bytes could hold.
    let mut implausible = vec![0u8; RUNECAP_HEADER_LEN + 16];
    implausible[0..8].copy_from_slice(RUNECAP_MAGIC);
    implausible[8..10].copy_from_slice(&RUNECAP_VERSION.to_le_bytes());
    implausible[12..16].copy_from_slice(&16u32.to_le_bytes());
    implausible[16..20].copy_from_slice(&50u32.to_le_bytes());
    assert!(matches!(
        read_header(&implausible, MAX_DECODE_BYTES),
        Err(CaptureError::CountOutOfBounds {
            field: "frame_count",
            ..
        })
    ));

    // 8. Tampered payload fails BLAKE3 checksum.
    let mut tampered = valid.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    assert_eq!(
        decode_runecap(&tampered),
        Err(CaptureError::ChecksumMismatch)
    );

    // 9. Re-signed header with mismatched count rejected after decode.
    let mut bad_count = valid.clone();
    bad_count[16..20].copy_from_slice(&0u32.to_le_bytes());
    let mut h = blake3::Hasher::new();
    h.update(&bad_count[0..36]);
    h.update(&bad_count[RUNECAP_HEADER_LEN..]);
    bad_count[36..68].copy_from_slice(h.finalize().as_bytes());
    assert!(matches!(
        decode_runecap(&bad_count),
        Err(CaptureError::HeaderCountMismatch {
            field: "frame_count",
            ..
        })
    ));
}

#[test]
fn first_bad_frame_detects_geometry_jump_and_interval_spike() {
    let mut rt = make_runtime(true);
    let mut recorder = CaptureRecorder::default();
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
        recorder.record_frame_interval_ms(16.6);
    }
    // Inject a big single-frame jump on moving_card.
    rt.update(|s, tx| {
        s.y = 120.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    recorder.record_frame_interval_ms(16.6);
    rt.frame(1.0 / 60.0);
    recorder.record_frame_interval_ms(85.0);

    let (cap, _) =
        freeze_from_runtime(&rt, Some(&recorder), 8, &CaptureOptions::default()).expect("freeze");
    let bad = cap.first_bad_frame().expect("expected jump finding");
    assert!(matches!(bad.reason, BadFrameReason::GeometryJump { .. }));
    assert!(cap.summarize().jump_frame_count >= 1);
}

#[test]
fn unified_capture_ids_strict_window_label_flag_crosscheck_and_idle_gap_filtering() {
    let mut rt = make_runtime(true);
    let mut recorder = CaptureRecorder::default();
    recorder.record_semantic(&rt);
    recorder.record_frame_interval_at(1, 16.6);
    // Long resting pause (>= 500 ms) must be counted as an idle gap, NOT a frame stall spike.
    recorder.record_frame_interval_at(2, 2400.0);

    rt.update(|s, tx| {
        s.y = 3.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    recorder.record_semantic(&rt);
    recorder.record_frame_interval_at(3, 16.6);

    let opts = CaptureOptions {
        window_label: Some("SECRET_WINDOW_KEY".into()),
        ..Default::default()
    };
    let (cap, bytes) = freeze_from_runtime(&rt, Some(&recorder), 3, &opts).expect("freeze");
    assert_eq!(
        cap.identity.window_label, None,
        "strict mode must omit window_label"
    );
    assert!(!String::from_utf8_lossy(&bytes).contains("SECRET_WINDOW_KEY"));
    assert_eq!(cap.idle_gap_count(), 1);
    assert!(
        cap.first_bad_frame().is_none(),
        "idle pause must not be reported as bad frame"
    );

    // Verify unified CaptureIdTable: moving_card has the EXACT same capture-local ID across
    // semantic.nodes, semantic_deltas, and timeline_elements.
    let sem_id = cap
        .semantic
        .nodes
        .iter()
        .find(|n| n.static_name.as_deref() == Some("moving_card"))
        .expect("semantic moving_card")
        .id;
    let tl_id = cap
        .timeline_elements
        .iter()
        .find(|e| e.static_name.as_deref() == Some("moving_card"))
        .expect("timeline moving_card")
        .id;
    let delta_id = cap.semantic_deltas[0]
        .updated
        .iter()
        .find(|u| u.node.static_name.as_deref() == Some("moving_card"))
        .expect("delta moving_card")
        .node
        .id;
    assert_eq!(sem_id, tl_id);
    assert_eq!(sem_id, delta_id);

    // Explicit allowlist clears HEADER_FLAG_PRIVACY_STRICT (0x1) and preserves window_label.
    let allow_opts = CaptureOptions {
        privacy: PrivacyPolicy::Allowlist {
            keys: vec!["unmarked-only-dynamic-token-777".into()],
        },
        window_label: Some("main".into()),
        ..Default::default()
    };
    let (allow_cap, allow_bytes) =
        freeze_from_runtime(&rt, Some(&recorder), 3, &allow_opts).expect("allow freeze");
    let allow_hdr = read_header(&allow_bytes, MAX_DECODE_BYTES).expect("allow hdr");
    assert!(
        !allow_hdr.is_privacy_strict(),
        "allowlist must clear strict header bit"
    );
    assert_eq!(allow_cap.identity.window_label.as_deref(), Some("main"));

    // Flipping header strict bit and re-signing fails HeaderFlagMismatch on decode.
    let mut forged = allow_bytes.clone();
    let bad_flags = allow_hdr.flags | HEADER_FLAG_PRIVACY_STRICT;
    forged[10..12].copy_from_slice(&bad_flags.to_le_bytes());
    let mut h = blake3::Hasher::new();
    h.update(&forged[0..36]);
    h.update(&forged[RUNECAP_HEADER_LEN..]);
    forged[36..68].copy_from_slice(h.finalize().as_bytes());
    assert!(matches!(
        decode_runecap(&forged),
        Err(CaptureError::HeaderFlagMismatch {
            flag: "privacy_strict",
            ..
        })
    ));

    // Non-privacy Rewind must STILL keep secure nodes completely anonymous (even trace_name).
    let raw_rt = make_runtime(false);
    let raw_clip = raw_rt.state.rewind.freeze();
    for id in 0..raw_clip.names.len() as u32 {
        assert!(!raw_clip.name(id).contains("secure_secret_trace"));
    }
}

#[test]
fn derived_interval_drain_records_truncation_and_preserves_observed_frame_index() {
    let mut rt = make_runtime(true);
    // Produce > MAX_FRAME_INTERVALS (1024) rewind frames to trigger interval draining.
    for step in 0..1040u32 {
        let dt = if step == 1030 { 0.080 } else { 1.0 / 60.0 };
        rt.frame(dt);
    }
    let (cap, _) =
        freeze_from_runtime(&rt, None, 1050, &CaptureOptions::default()).expect("freeze");
    assert!(cap.truncation.truncated);
    assert!(
        cap.truncation
            .reasons
            .contains(&TruncationReason::IntervalsBudget)
    );
    assert!(cap.coverage.dropped_intervals > 0);
    assert_eq!(
        cap.coverage.retained_intervals as u64 + cap.coverage.dropped_intervals,
        cap.coverage.observed_intervals
    );
    let bad = cap.first_bad_frame().expect("spike at frame > 1024");
    assert!(
        bad.frame_index > 1000,
        "expected true observed frame index, got {}",
        bad.frame_index
    );
    assert!(matches!(
        bad.reason,
        BadFrameReason::FrameIntervalSpike { .. }
    ));
}

#[test]
fn runecap_scrubs_timeline_name_on_secure_transition_and_stale_clip() {
    struct ToggleState {
        secure: bool,
        rewind: Rewind,
    }
    fn toggle_view(s: &ToggleState, _: &mut Cx<ToggleState>) -> El {
        let mut traced = crate::text("TOP_SECRET_VALUE")
            .key("toggle-pw-key")
            .trace_name("toggle_pw_trace")
            .size(120.0, 24.0);
        let mut allowlisted = crate::text("TOP_SECRET_ALLOWLISTED")
            .key("allowlisted-pw-key")
            .size(120.0, 24.0);
        if s.secure {
            traced = traced.secure();
            allowlisted = allowlisted.secure();
        }
        crate::col()
            .trace_name("public_root")
            .size(320.0, 200.0)
            .child(traced)
            .child(allowlisted)
    }

    let state = ToggleState {
        secure: false,
        rewind: Rewind::new(),
    };
    let mut rt = Runtime::new(state, toggle_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    rt.frame(1.0 / 60.0);

    // Snapshot while both elements are still non-secure (simulates a paused/stale Clip).
    let stale_clip = rt.state.rewind.snapshot_clip();
    assert!(stale_clip.names.iter().any(|n| n == "toggle_pw_trace"));
    assert!(stale_clip.names.iter().any(|n| n == "allowlisted-pw-key"));

    // Transition both elements to secure on the same keyed NodeIds and record a frame.
    rt.update(|s, tx| {
        s.secure = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    let allow_opts = CaptureOptions {
        privacy: PrivacyPolicy::Allowlist {
            keys: vec!["allowlisted-pw-key".into()],
        },
        ..Default::default()
    };

    let sem_only = prepare_runecap_core(rt.core(), None, None, None, None, None, 2, &allow_opts);
    let base_omitted = sem_only.privacy.omitted.unmarked_keys;
    assert!(base_omitted >= 2);

    // 1. Live capture: scrubbed Tape leaves no trace of either name under Strict or Allowlist,
    // without double-counting already-scrubbed empty names during timeline assembly.
    for opts in [&CaptureOptions::default(), &allow_opts] {
        let (cap, bytes) = freeze_from_runtime(&rt, None, 2, opts).expect("live freeze");
        let raw = String::from_utf8_lossy(&bytes);
        for forbidden in [
            "toggle_pw_trace",
            "toggle-pw-key",
            "allowlisted-pw-key",
            "TOP_SECRET_VALUE",
            "TOP_SECRET_ALLOWLISTED",
        ] {
            assert!(
                !raw.contains(forbidden),
                "live .runecap leaked {forbidden:?}"
            );
        }
        assert!(raw.contains("public_root"));
        assert_eq!(cap.privacy.omitted.unmarked_keys, base_omitted + 2);
    }

    // 2. Stale/paused Clip defense-in-depth: prepare_runecap_core still suppresses names of
    // currently secure nodes even when the Clip retained them from an earlier non-secure frame.
    let mut stale_cap = prepare_runecap_core(
        rt.core(),
        Some(&stale_clip),
        None,
        None,
        None,
        None,
        2,
        &allow_opts,
    );
    let stale_bytes = encode_runecap(&mut stale_cap, allow_opts.max_bytes).expect("encode stale");
    let stale_raw = String::from_utf8_lossy(&stale_bytes);
    for forbidden in ["toggle_pw_trace", "toggle-pw-key", "allowlisted-pw-key"] {
        assert!(
            !stale_raw.contains(forbidden),
            "stale-clip .runecap leaked {forbidden:?}"
        );
    }
    assert!(stale_raw.contains("public_root"));
    let named: Vec<&str> = stale_cap
        .timeline_elements
        .iter()
        .filter_map(|e| e.static_name.as_deref())
        .collect();
    assert_eq!(named, vec!["public_root"]);
    assert_eq!(stale_cap.privacy.omitted.unmarked_keys, base_omitted + 2);
}

fn pack_raw_runecap_for_test(
    raw: &[u8],
    flags: u16,
    frame_count: u32,
    element_count: u32,
    semantic_node_count: u32,
    semantic_delta_count: u32,
) -> Vec<u8> {
    let mut prefix = [0u8; 36];
    prefix[0..8].copy_from_slice(RUNECAP_MAGIC);
    prefix[8..10].copy_from_slice(&RUNECAP_VERSION.to_le_bytes());
    prefix[10..12].copy_from_slice(&flags.to_le_bytes());
    prefix[12..16].copy_from_slice(&(raw.len() as u32).to_le_bytes());
    prefix[16..20].copy_from_slice(&frame_count.to_le_bytes());
    prefix[20..24].copy_from_slice(&element_count.to_le_bytes());
    prefix[24..28].copy_from_slice(&semantic_node_count.to_le_bytes());
    prefix[28..32].copy_from_slice(&semantic_delta_count.to_le_bytes());
    let mut hasher = blake3::Hasher::new();
    hasher.update(&prefix);
    hasher.update(raw);
    let mut out = Vec::with_capacity(RUNECAP_HEADER_LEN + raw.len());
    out.extend_from_slice(&prefix);
    out.extend_from_slice(hasher.finalize().as_bytes());
    out.extend_from_slice(raw);
    out
}

#[test]
fn decode_rejects_crafted_payloads_and_skips_unknown_keys_without_dom() {
    let mut rt = make_runtime(true);
    rt.update(|s, tx| {
        s.y = 48.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    let (orig_cap, valid_bytes) =
        freeze_from_runtime(&rt, None, 2, &CaptureOptions::default()).expect("freeze");
    let header = read_header(&valid_bytes, MAX_DECODE_BYTES).expect("header");
    let base_json = std::str::from_utf8(&valid_bytes[RUNECAP_HEADER_LEN..]).expect("utf8");

    // 1. Huge unknown array is skipped cleanly with zero DOM tree allocation.
    let mut with_extra = String::with_capacity(base_json.len() + 220_000);
    with_extra.push_str(&base_json[..base_json.len() - 1]);
    with_extra.push_str(",\"unknownJunk\":[");
    for i in 0..100_000 {
        if i > 0 {
            with_extra.push(',');
        }
        with_extra.push('0');
    }
    with_extra.push_str("]}");
    let extra_packed = pack_raw_runecap_for_test(
        with_extra.as_bytes(),
        header.flags,
        header.frame_count,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    assert_eq!(
        decode_runecap(&extra_packed).expect("skip unknown array"),
        orig_cap
    );

    // 2. Deeply nested unknown value exceeding MAX_JSON_DEPTH is rejected.
    let mut deep = String::from(&base_json[..base_json.len() - 1]);
    deep.push_str(",\"deep\":");
    for _ in 0..=decode::MAX_JSON_DEPTH {
        deep.push('[');
    }
    for _ in 0..=decode::MAX_JSON_DEPTH {
        deep.push(']');
    }
    deep.push('}');
    let deep_packed = pack_raw_runecap_for_test(
        deep.as_bytes(),
        header.flags,
        header.frame_count,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    match decode_runecap(&deep_packed) {
        Err(CaptureError::InvalidPayload(msg)) => {
            assert!(msg.contains("nesting depth"), "unexpected message: {msg}");
        }
        other => panic!("expected InvalidPayload(nesting depth), got {other:?}"),
    }

    // 3. Delta referencing an element ID outside timelineElements is rejected in both key orders.
    let mut val: serde_json::Value = serde_json::from_str(base_json).expect("json");
    val["timelineFrames"] = serde_json::json!([[0.0, [[999_999, 1, 0, [42]]]]]);
    let bad_delta_raw = serde_json::to_vec(&val).expect("serialize");
    let bad_delta_packed = pack_raw_runecap_for_test(
        &bad_delta_raw,
        header.flags,
        1,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    match decode_runecap(&bad_delta_packed) {
        Err(CaptureError::InvalidPayload(msg)) => {
            assert!(
                msg.contains("not declared in timelineElements"),
                "unexpected message: {msg}"
            );
        }
        other => panic!("expected InvalidPayload(undeclared id), got {other:?}"),
    }

    // Reversed key order: `timelineFrames` precedes `timelineElements`.
    let mut obj = val.as_object().expect("obj").clone();
    obj.remove("timelineFrames");
    let rest_raw = serde_json::to_string(&serde_json::Value::Object(obj)).expect("rest");
    let reversed = format!(
        "{{\"timelineFrames\":[[0.0,[[999999,1,0,[42]]]]],{}",
        &rest_raw[1..]
    );
    let rev_packed = pack_raw_runecap_for_test(
        reversed.as_bytes(),
        header.flags,
        1,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    match decode_runecap(&rev_packed) {
        Err(CaptureError::InvalidPayload(msg)) => {
            assert!(
                msg.contains("not declared in timelineElements"),
                "unexpected message: {msg}"
            );
        }
        other => panic!("expected InvalidPayload(undeclared id reversed), got {other:?}"),
    }

    // 4. Oversized frameIntervals (> MAX_FRAME_INTERVALS) is rejected during streaming parse.
    let mut over_iv: serde_json::Value = serde_json::from_str(base_json).expect("json");
    let ivs: Vec<serde_json::Value> = (0..=MAX_FRAME_INTERVALS)
        .map(|i| serde_json::json!([i, 16.6]))
        .collect();
    over_iv["frameIntervals"] = serde_json::Value::Array(ivs);
    let over_iv_raw = serde_json::to_vec(&over_iv).expect("serialize");
    let over_iv_packed = pack_raw_runecap_for_test(
        &over_iv_raw,
        header.flags,
        header.frame_count,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    assert!(matches!(
        decode_runecap(&over_iv_packed),
        Err(CaptureError::InvalidPayload(_))
    ));

    // 5. Non-finite f64 (`1e400`) and f32 overflow (`1e300`) are rejected.
    let inf_f64 = base_json.replacen("\"observedWindowSecs\":", "\"observedWindowSecs\":1e400,\"_ignored\":", 1);
    let inf_f64_packed = pack_raw_runecap_for_test(
        inf_f64.as_bytes(),
        header.flags,
        header.frame_count,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    assert!(matches!(
        decode_runecap(&inf_f64_packed),
        Err(CaptureError::InvalidPayload(_))
    ));

    let inf_f32 = base_json.replacen("\"deviceScale\":", "\"deviceScale\":1e300,\"_ignored\":", 1);
    let inf_f32_packed = pack_raw_runecap_for_test(
        inf_f32.as_bytes(),
        header.flags,
        header.frame_count,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    assert!(matches!(
        decode_runecap(&inf_f32_packed),
        Err(CaptureError::InvalidPayload(_))
    ));

    // 6. Duplicate object key is rejected.
    let dup = format!(
        "{},\"captureKind\":\"observed_diagnostic\"}}",
        &base_json[..base_json.len() - 1]
    );
    let dup_packed = pack_raw_runecap_for_test(
        dup.as_bytes(),
        header.flags,
        header.frame_count,
        header.element_count,
        header.semantic_node_count,
        header.semantic_delta_count,
    );
    assert!(matches!(
        decode_runecap(&dup_packed),
        Err(CaptureError::InvalidPayload(_))
    ));

    // 7. `format_summary` escapes terminal control characters from untrusted metadata fields.
    let mut ctrl_cap = orig_cap;
    ctrl_cap.capture_kind = "obs\x1b[31m".into();
    ctrl_cap.identity.build_id = Some("rev\u{9b}2J\r\nforged".into());
    let summary = ctrl_cap.format_summary();
    for forbidden in ['\x1b', '\u{9b}', '\r'] {
        assert!(
            !summary.contains(forbidden),
            "format_summary leaked control char {forbidden:?}"
        );
    }
    assert!(summary.contains("\\u{1b}"));
    assert!(summary.contains("\\u{9b}"));
}
