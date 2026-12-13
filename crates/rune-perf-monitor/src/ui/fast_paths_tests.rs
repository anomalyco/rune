use std::time::Duration;

use rune::time::Instant;
use rune::{El, Env, FrameFastPaths, FrameOutcome, Runtime, col};

use super::*;
use crate::{
    Control, FastPathsReport, MemorySample, MonitorConfig, RemountBlockerCounts,
    RemountFastPathSnapshot, RemountFastPathsReport, UploadFastPathSnapshot, UploadFastPathsReport,
    UploadRejectCounts, Usage,
};

fn at_ms(base: Instant, ms: u64) -> Instant {
    base + Duration::from_millis(ms)
}

fn mem_sample(at: Instant) -> MemorySample {
    let mut usage = Usage::default();
    usage.resident = Some(120 * 1024 * 1024);
    usage.anonymous_resident = Some(100 * 1024 * 1024);
    MemorySample {
        at,
        usage,
        heap_live_bytes: Some(50 * 1024 * 1024),
    }
}

#[test]
fn zero_denominator_and_population_formatting_invariants() {
    // 1. Zero classified remounts -> "0/0", zero `%` in inline label or tooltip!
    let zero_rem = RemountFastPathsReport {
        observed_samples: 5,
        ..RemountFastPathsReport::default()
    };
    let (rem_lbl, rem_cold) = format_remount_fast_path(&zero_rem);
    let rem_help = format_remount_fast_path_help(&zero_rem);
    assert_eq!((rem_lbl.as_str(), rem_cold), ("0/0", false));
    assert!(
        !rem_help.contains('%'),
        "zero denominator must omit %: {rem_help}"
    );

    // 2. Non-zero classified remounts -> shows bounded/(bounded+blocked) and blocker counts.
    let active_rem = RemountFastPathsReport {
        observed_samples: 12,
        interval_resets: 0,
        bounded: 6,
        blockers: RemountBlockerCounts {
            boundary_style: 2,
            ..RemountBlockerCounts::default()
        },
    };
    let (act_lbl, act_cold) = format_remount_fast_path(&active_rem);
    let act_help = format_remount_fast_path_help(&active_rem);
    assert_eq!((act_lbl.as_str(), act_cold), ("6/8 (75%)", false));
    assert!(act_help.contains("6/8 classified (75.0%"));
    assert!(act_help.contains("style 2"));

    // 3. Upload with non-zero write_calls (30 no-candidate, 4 patched) but ZERO candidate proofs:
    //    must show hits/fallbacks and no-candidate/patched separately, with ZERO candidate % and
    //    ZERO invented fallback reason!
    let no_cand_up = UploadFastPathsReport {
        observed_samples: 34,
        write_calls: 34,
        no_candidate_calls: 30,
        patched_calls: 4,
        ..UploadFastPathsReport::default()
    };
    let (nc_lbl, nc_cold) = format_upload_fast_path(&no_cand_up);
    let nc_help = format_upload_fast_path_help(&no_cand_up);
    assert_eq!((nc_lbl.as_str(), nc_cold), ("0h/0f · 30nc+4p", false));
    assert!(!nc_lbl.contains('%'));
    assert!(!nc_help.contains("of 0 candidates"));
    assert!(!nc_help.contains("fallbacks:"));
    assert!(nc_help.contains("non-candidate 30 no-proof, 4 patched (0.0% of write calls)"));

    // 4. Upload with ZERO write_calls -> zero `%` anywhere!
    let empty_up = UploadFastPathsReport {
        observed_samples: 1,
        ..UploadFastPathsReport::default()
    };
    let (emp_lbl, _) = format_upload_fast_path(&empty_up);
    let emp_help = format_upload_fast_path_help(&empty_up);
    assert_eq!(emp_lbl, "0h/0f · 0nc");
    assert!(
        !emp_help.contains('%'),
        "zero write_calls must omit %: {emp_help}"
    );

    // 5. Upload with hits, fallbacks, no-candidate, and patched calls.
    let mixed_up = UploadFastPathsReport {
        observed_samples: 40,
        write_calls: 40,
        prefix_hits: 18,
        prefix_fallbacks: 2,
        no_candidate_calls: 15,
        patched_calls: 5,
        reject_reasons: UploadRejectCounts {
            layer_or_effect_active: 2,
            ..UploadRejectCounts::default()
        },
        ..UploadFastPathsReport::default()
    };
    let (mix_lbl, mix_cold) = format_upload_fast_path(&mixed_up);
    let mix_help = format_upload_fast_path_help(&mixed_up);
    assert_eq!(
        (mix_lbl.as_str(), mix_cold),
        ("18h/2f (90%) · 15nc+5p", false)
    );
    assert!(mix_help.contains("90.0% of 20 candidates"));
    assert!(mix_help.contains("45.0% of write calls"));
    assert!(mix_help.contains("fallbacks: layer/effect 2"));
}

#[test]
fn panel_publishes_fast_paths_on_cadence_pins_freeze_and_keeps_summary_schema_unchanged() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    assert!(feed.push_sample(mem_sample(base)));

    let mut panel = PerfPanelState::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        ..MonitorConfig::default()
    })
    .unwrap()
    .with_layout(PerfLayout::BottomFull);

    assert_eq!(panel.fast_paths(), None);
    let open = panel.show(&mut feed, base, 0.0);
    assert!(open.changed);
    assert_eq!(panel.fast_paths(), None);

    let obs = panel.observer();
    let push = |ms: u64, seq: u64, work_ms: f64, b: u64, hits: u64| {
        let at = at_ms(base, ms);
        let fp = FrameFastPaths::new(
            1,
            seq,
            RemountFastPathSnapshot::new(7, b, RemountBlockerCounts::default()),
            Some({
                let mut u = UploadFastPathSnapshot::new();
                u.write_calls = seq;
                u.prefix_hits = hits;
                u.with_producer(1, 1)
            }),
        );
        obs.observe_fast_paths_for_test(&fp);
        obs.observe_encoded_parts_for_test(
            at,
            seq,
            FrameOutcome::Drawn,
            Some(work_ms),
            Some(0.0),
            None,
            None,
        );
    };

    // Frame 1 & 2 arrive at 50 ms & 100 ms (inside 250 ms warmup interval) -> not published yet!
    push(50, 1, 2.0, 10, 4);
    push(100, 2, 2.0, 13, 5);
    let mid = panel.poll_with_clock(&mut feed, at_ms(base, 100), 0.10, true);
    assert!(!mid.changed);
    assert_eq!(
        panel.fast_paths(),
        None,
        "must wait for panel publication cadence"
    );

    // At 250 ms publication fires -> `panel.fast_paths()` reflects Frame 2 - Frame 1!
    let pub1 = panel.poll_with_clock(&mut feed, at_ms(base, 250), 0.25, true);
    assert!(pub1.changed);
    let fp_pub = panel.fast_paths().expect("published at 250 ms");
    assert_eq!(fp_pub.remount.bounded, 3);
    assert_eq!(fp_pub.upload.unwrap().prefix_hits, 1);

    // Frame 3 arrives at 400 ms (now in 1000 ms steady phase) -> published value stays at `fp_pub`
    // until either steady interval elapses or `Freeze` pins immediately!
    push(400, 3, 2.0, 19, 6);
    let mid_steady = panel.poll_with_clock(&mut feed, at_ms(base, 400), 0.40, true);
    assert!(!mid_steady.changed);
    assert_eq!(panel.fast_paths().unwrap().remount.bounded, 3);

    // Freeze at 450 ms pins Frame 3 immediately (`19 - 10 = 9`).
    panel.control(Control::Freeze, at_ms(base, 450), &feed);
    assert_eq!(panel.fast_paths().unwrap().remount.bounded, 9);

    // Render all 4 layouts (both GPU and CPU-only `upload: None`) and verify `rune.perf.summary.v1`
    // remains untouched.
    let snap = panel.snapshot().unwrap();
    let summary_json = format_summary_json(None, &snap, PerfAttribution::default());
    assert!(summary_json.contains(SUMMARY_SCHEMA_VERSION));
    assert!(
        !summary_json.contains("fastPaths"),
        "panel summary schema must remain unchanged"
    );

    let cpu_only = FastPathsReport {
        remount: fp_pub.remount,
        upload: None,
        damage: None,
        ..FastPathsReport::default()
    };
    let gpu_fp = panel.fast_paths().unwrap();
    for layout in [
        PerfLayout::BottomFull,
        PerfLayout::RightFull,
        PerfLayout::BottomTape,
        PerfLayout::RightTape,
    ] {
        let mut seeded = PerfPanelState::default().with_layout(layout);
        seeded.install_seeded_with_fast_paths(snap.clone(), Some(gpu_fp));
        let mut rt = Runtime::new(
            (seeded, Some(gpu_fp)),
            |(st, ov): &(PerfPanelState, Option<FastPathsReport>), cx| -> El {
                col().w_full().h_full().child(
                    PerfPanel::new(st)
                        .viewport(1_280.0, 760.0)
                        .fast_paths(*ov)
                        .view(cx, |_, _, _| {}),
                )
            },
            (1_280.0, 760.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        for removed in [
            "bf-fast-paths",
            "rf-fast-paths",
            "bf-fpu",
            "rf-fpu",
            "bf-fpr",
            "rf-fpr",
        ] {
            assert!(
                rt.find(removed).is_none(),
                "live UI must not render cryptic Paths strip ({removed}) in {layout:?}"
            );
        }
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            !texts.iter().any(|t| t == "Paths"),
            "live UI must not render Paths label in {layout:?}: {texts:?}"
        );
        rt.state.1 = Some(cpu_only);
        rt.invalidate();
        rt.frame(0.0);
        assert!(rt.find("bf-fpu").is_none());
        assert!(rt.find("rf-fpu").is_none());
    }
}
