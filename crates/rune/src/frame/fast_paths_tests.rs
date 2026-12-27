//! Unit tests for per-window `FrameObservation::FastPaths` emission, ordering before `Encoded`,
//! zero disabled/legacy-only overhead, CPU-only upload omission, per-runtime producer isolation,
//! and `.runecap` v1 non-interference.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::*;
use crate::frame::encoded::FrameReports;
use crate::{App, AppSpec, Env, Runtime, el, text};

fn spec() -> AppSpec<()> {
    AppSpec::new("fast-paths-test", (160.0, 120.0), || (), |_, _| el())
}

#[test]
fn fast_paths_orders_after_redraw_end_and_before_encoded_with_zero_disabled_overhead() {
    let gate = FrameGate::new(false);
    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    let log_obs = log.clone();
    let encoded_calls = Rc::new(Cell::new(0u32));
    let enc_cb = encoded_calls.clone();

    let mut app = App::new(spec())
        .on_frame_encoded(move |_| enc_cb.set(enc_cb.get() + 1))
        .on_frame_observation_when(gate.clone(), move |obs| match obs {
            FrameObservation::Stage(ev) => {
                if ev.stage() == FrameStage::Redraw {
                    log_obs
                        .borrow_mut()
                        .push(format!("redraw:{:?}:{:?}", ev.boundary(), ev.seq()));
                }
            }
            FrameObservation::FastPaths(fp) => {
                log_obs.borrow_mut().push(format!(
                    "fast:seq={}:ep={}:b={}:has_up={}",
                    fp.seq(),
                    fp.gate_epoch(),
                    fp.remount().bounded,
                    fp.upload().is_some(),
                ));
            }
            FrameObservation::Encoded(enc) => {
                log_obs
                    .borrow_mut()
                    .push(format!("encoded:seq={}", enc.seq()));
            }
            _ => {}
        });

    let obs = new_host_observability(app.observability.take(), Some("win-a"));
    let mut reports = FrameReports::with_observability(
        app.on_frame_encoded.take(),
        obs.wants_stages(),
        obs.observation_slot(),
        Some("win-a"),
    );

    let mut rt = Runtime::new(
        0u32,
        |n, _| el().child(text(format!("row {n}"))),
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.stats.bounded_remounts = 7;

    // 1. Gate disabled (even with `on_frame_encoded` active!): `obs_fast_path_target` is `None`,
    //    performing zero allocations and emitting zero `FastPaths` observations.
    let alloc_before = procwatch::alloc::thread_allocations();
    {
        let mut scope = obs.enter_frame(&mut reports);
        let started = crate::time::now();
        scope.end();
        assert_eq!(reports.obs_fast_path_target(), None);
        #[cfg(not(target_arch = "wasm32"))]
        crate::window::emit_fast_paths_if_observed(&reports, reports.stamp(), rt.core(), None);
        let stamp = reports.stamp();
        reports.drawn(stamp, None, started, 0.4);
        reports.end_attempt(scope.saved_attempt());
    }
    assert_eq!(procwatch::alloc::thread_allocations(), alloc_before);
    assert_eq!(encoded_calls.get(), 1);
    assert!(log.borrow().is_empty());

    // 2. Enable gate (epoch 0 -> 1): `Redraw::End` fires before `FastPaths`, and `FastPaths` fires
    //    strictly before `Encoded` on the exact same `seq = 1`.
    gate.set_enabled(true);
    {
        let mut scope = obs.enter_frame(&mut reports);
        let started = crate::time::now();
        let stamp = reports.stamp();
        scope.end();
        let (ep, seq) = reports
            .obs_fast_path_target()
            .expect("active gated attempt must expose (gate_epoch, seq)");
        assert_eq!((ep, seq), (1, 1));
        let snap = FrameFastPaths::new(
            ep,
            seq,
            rt.core().fast_path_remount_snapshot(),
            Some({
                let mut u = UploadFastPathSnapshot::new();
                u.write_calls = 4;
                u.prefix_hits = 3;
                u.with_producer(10, 20)
            }),
        );
        reports.deliver_fast_paths(&snap);
        reports.drawn(stamp, None, started, 0.5);
        reports.end_attempt(scope.saved_attempt());
    }

    assert_eq!(
        *log.borrow(),
        vec![
            "redraw:Begin:Some(1)",
            "redraw:End:Some(1)",
            "fast:seq=1:ep=1:b=7:has_up=true",
            "encoded:seq=1",
        ]
    );

    // 3. Disable and re-enable gate across an unobserved frame -> `gate_epoch` advances (1 -> 3).
    log.borrow_mut().clear();
    gate.set_enabled(false);
    {
        let mut scope = obs.enter_frame(&mut reports);
        scope.end();
        assert_eq!(reports.obs_fast_path_target(), None);
        reports.drawn(reports.stamp(), None, crate::time::now(), 0.2);
        reports.end_attempt(scope.saved_attempt());
    }
    gate.set_enabled(true);
    {
        let mut scope = obs.enter_frame(&mut reports);
        let started = crate::time::now();
        let stamp = reports.stamp();
        scope.end();
        let (ep, seq) = reports.obs_fast_path_target().unwrap();
        assert_eq!((ep, seq), (3, 3));
        // CPU-only frame omits upload (`None`).
        let snap = FrameFastPaths::new(ep, seq, rt.core().fast_path_remount_snapshot(), None);
        reports.deliver_fast_paths(&snap);
        reports.drawn(stamp, None, started, 0.3);
        reports.end_attempt(scope.saved_attempt());
    }
    assert_eq!(
        *log.borrow(),
        vec![
            "redraw:Begin:Some(3)",
            "redraw:End:Some(3)",
            "fast:seq=3:ep=3:b=7:has_up=false",
            "encoded:seq=3",
        ]
    );
}

#[test]
fn per_window_runtime_snapshots_isolate_producers_and_preserve_runecap_v1() {
    let mut rt_a = Runtime::new(
        0u32,
        |_, _| el().key("a").size(40.0, 20.0),
        (160.0, 120.0),
        Env::new(true, 1.0),
    );
    let mut rt_b = Runtime::new(
        0u32,
        |_, _| el().key("b").size(60.0, 30.0),
        (160.0, 120.0),
        Env::new(true, 1.0),
    );

    rt_a.stats.bounded_remounts = 11;
    rt_a.stats.remount_blocked_multi_or_items = 1;
    rt_a.stats.remount_blocked_sizing_or_epoch = 2;
    rt_a.stats.remount_blocked_scrollport = 3;
    rt_a.stats.remount_blocked_boundary_style = 4;
    rt_a.stats.remount_blocked_interior_hazard = 5;
    let reasons = crate::CrossBoundaryCounts {
        layout_read: 4,
        shadow_check: 2,
        ..Default::default()
    };
    rt_a.stats.remount_cross_boundary_reasons = reasons;
    rt_a.stats.remount_blocked_cross_boundary = reasons.layout_read + reasons.shadow_check;
    rt_a.stats.remount_blocked_post_check = 7;
    // Last-commit layout visit fields must not affect cumulative remount snapshots.
    rt_a.stats.layout_solver_visits = 99_999;
    rt_a.stats.layout_placed_nodes = 88_888;
    rt_a.stats.layout_text_visited_nodes = 77_777;

    rt_b.stats.bounded_remounts = 3;
    rt_b.stats.remount_blocked_boundary_style = 9;

    let snap_a = rt_a.core().fast_path_remount_snapshot();
    let snap_b = rt_b.core().fast_path_remount_snapshot();
    assert_ne!(
        snap_a.producer_id(),
        snap_b.producer_id(),
        "independent window runtimes must carry distinct producer identities"
    );
    assert_eq!(snap_a.bounded, 11);
    assert_eq!(snap_a.blockers.cross_boundary_reasons, reasons);
    assert_eq!(snap_a.blockers.cross_boundary, 6);
    assert_eq!(
        snap_b.blockers.cross_boundary_reasons,
        crate::CrossBoundaryCounts::default()
    );
    assert_eq!(snap_a.blocked_total(), 28);
    assert_eq!(snap_a.classified_total(), 39);
    assert_eq!(snap_b.bounded, 3);
    assert_eq!(snap_b.blocked_total(), 9);
    assert_eq!(
        snap_b.checked_delta_since(&snap_a),
        None,
        "cross-window subtraction must be rejected"
    );

    // Verify `.runecap` v1 binary envelope and JSON schema stay 100% untouched.
    let opts = crate::rewind::capture::CaptureOptions::default();
    let (cap, bytes) =
        crate::rewind::capture::freeze_from_runtime(&rt_a, None, 12, &opts).expect("runecap v1");
    assert_eq!(cap.schema_version, crate::rewind::capture::RUNECAP_VERSION);
    assert_eq!(crate::rewind::capture::RUNECAP_VERSION, 1);
    assert!(bytes.len() > crate::rewind::capture::RUNECAP_HEADER_LEN);
    let header =
        crate::rewind::capture::read_header(&bytes, bytes.len()).expect("68-byte v1 header");
    assert_eq!(header.version, 1);
    let payload_str =
        std::str::from_utf8(&bytes[crate::rewind::capture::RUNECAP_HEADER_LEN..]).unwrap();
    assert!(
        !payload_str.contains("fastPaths"),
        ".runecap v1 payload must remain unchanged"
    );
    let decoded = crate::rewind::capture::decode_runecap(&bytes).expect("v1 round-trip decode");
    assert_eq!(decoded.schema_version, 1);
    assert!(decoded.perf_observations.is_empty());
}

#[test]
fn paint_keep_miss_reasons_collect_only_when_frame_gate_is_active() {
    let gate = FrameGate::new(false);
    // Standalone stage hook without observation must NOT enable PaintKeep miss-reason tracking.
    let mut app = App::new(spec())
        .on_frame_stage(|_| {})
        .on_frame_observation_when(gate.clone(), |_| {});
    let obs = new_host_observability(app.observability.take(), Some("pk"));

    let mut rt = Runtime::new(
        0u32,
        |count, _| {
            el().key("root")
                .size(160.0, 120.0)
                .child(el().key("steady").size(40.0, 20.0))
                .child(el().key("label").child(text(format!("tick {count}"))))
        },
        (160.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_copies(true);

    // Gate OFF: builds still count hits/misses, but miss_reasons stay all-zero with zero tracking.
    {
        let _scope = obs.scope_stages(Some(0));
        rt.frame(0.0);
    }
    rt.state = 1;
    rt.invalidate();
    {
        let _scope = obs.scope_stages(Some(1));
        rt.frame(1.0 / 60.0);
    }
    let off_snap = rt.core().fast_path_paint_keep_snapshot();
    assert!(!rt.core().keep_track_reasons());
    assert_eq!(off_snap.frames_built, 2);
    assert_eq!(
        off_snap.miss_reasons,
        [0; crate::frame::stage::PaintKeepMissReason::COUNT],
        "disabled FrameGate must not collect per-node PaintKeepMissReason counters"
    );

    // Gate ON: next mutated commit records granular miss reasons and preserves monotonic hits.
    gate.set_enabled(true);
    rt.state = 2;
    rt.invalidate();
    {
        let _scope = obs.scope_stages(Some(2));
        rt.frame(1.0 / 60.0);
    }
    let on_snap = rt.core().fast_path_paint_keep_snapshot();
    assert!(rt.core().keep_track_reasons());
    assert_eq!(on_snap.frames_built, 3);
    assert!(on_snap.hits > 0, "steady sibling must hit paint-keep");
    assert!(
        on_snap.miss_reasons.iter().sum::<u64>() > 0,
        "active FrameGate must populate PaintKeepMissReason counters: {:?}",
        on_snap.miss_reasons
    );
    assert_eq!(
        rt.core().last_frame_exec_path(),
        crate::frame::stage::FrameExecPath::Commit
    );
    assert_eq!(rt.core().last_frame_paint_passes(), 1);
}

#[test]
fn paint_keep_miss_reason_discriminants_and_new_buckets() {
    use crate::frame::stage::PaintKeepMissReason as R;
    use crate::{Color, Live, col};

    assert_eq!(R::COUNT, 19);
    assert_eq!(R::ALL.len(), R::COUNT);
    assert_eq!(R::FirstPaint as usize, 0);
    assert_eq!(R::Other as usize, 14);
    assert_eq!(R::LiveBinding as usize, 15);
    assert_eq!(R::LiftedAncestor as usize, 16);
    assert_eq!(R::NoPrevKey as usize, 17);
    assert_eq!(R::KeepDisabled as usize, 18);
    assert_eq!(R::LiveBinding.as_str(), "live_binding");
    assert_eq!(R::LiftedAncestor.as_str(), "lifted_ancestor");
    assert_eq!(R::NoPrevKey.as_str(), "no_prev_key");
    assert_eq!(R::KeepDisabled.as_str(), "keep_disabled");
    let mut names = std::collections::BTreeSet::new();
    for (idx, reason) in R::ALL.iter().enumerate() {
        assert_eq!(*reason as usize, idx, "ALL order mismatch for {reason:?}");
        assert!(names.insert(reason.as_str()), "duplicate {}", reason.as_str());
    }

    struct State {
        tick: u32,
        fill: Live<Color>,
        opacity: Live<f32>,
    }

    let gate = FrameGate::new(false);
    let mut app = App::new(spec()).on_frame_observation_when(gate.clone(), |_| {});
    let obs = new_host_observability(app.observability.take(), Some("pk-cls"));
    let mut rt = Runtime::new(
        State { tick: 0, fill: Live::new(Color::WHITE), opacity: Live::new(1.0) },
        |s, _| {
            col()
                .key("root")
                .size(200.0, 200.0)
                .child(el().key("live-box").size(20.0, 20.0).fill(Color::WHITE).live_opacity(&s.opacity))
                .child(text("hi").key("live-text").live_opacity(&s.opacity))
                .child(el().key("live-fill-steady").size(20.0, 20.0).fill(Color::WHITE).live_fill(&s.fill))
                .child(
                    col()
                        .key("lifted-parent")
                        .size(40.0, 20.0)
                        .child(el().key("raised").size(10.0, 10.0).fill(Color::WHITE).raise()),
                )
                .child(
                    col()
                        .key("cache-box")
                        .size(40.0, 20.0)
                        .cache()
                        .child(el().key("cached-leaf").size(20.0, 20.0).fill(Color::WHITE)),
                )
                .child(el().key("steady").size(20.0, 20.0).fill(Color::WHITE))
                .child(text(format!("t{}", s.tick)).key("ticker"))
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);

    gate.set_enabled(true);
    rt.state.tick = 1;
    rt.invalidate();
    {
        let _scope = obs.scope_stages(Some(1));
        rt.frame(1.0 / 60.0);
    }
    let mr = rt.core().fast_path_paint_keep_snapshot().miss_reasons;
    assert!(mr[R::LiveBinding as usize] >= 2, "expected live_binding >= 2, got {mr:?}");
    assert!(mr[R::LiftedAncestor as usize] >= 2, "expected lifted_ancestor >= 2, got {mr:?}");
    assert!(mr[R::KeepDisabled as usize] >= 1, "expected keep_disabled >= 1, got {mr:?}");
    assert_eq!(mr[R::Other as usize], 0, "expected other == 0, got {mr:?}");
}
