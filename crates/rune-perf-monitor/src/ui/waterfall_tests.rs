//! Unit and headless runtime tests for the Budget Waterfall (`166 pt`), chart-free `BottomTape`
//! (`36 pt`), refresh-anchored display pace, neutral `GPU`/`CPU` chip, and mode-matched host span
//! retention.

use std::rc::Rc;
use std::time::Duration;

use rune::time::Instant;
use rune::{
    Cx, El, Env, FrameOutcome, FrameStage, RendererKind, Runtime, Shape, StageBoundary, col,
};

use super::pace::{
    PaceTier, compute_display_pace, format_pace_primary, format_pace_tooltip,
    resolve_target_refresh,
};
use super::waterfall::{
    build_budget_hairline_shape, build_waterfall_hatch_shape, build_waterfall_segment_shape,
    resolve_waterfall, waterfall_culprit_mask,
};
use super::*;
use crate::{
    Activity, CacheCounts, Capture, Control, HostSpanId, HostSpanTable, MemorySample,
    MonitorConfig, Readiness, Usage,
};

fn at_ms(base: Instant, ms: u64) -> Instant {
    base + Duration::from_millis(ms)
}

fn elem_by_key<'a>(elems: &'a [rune::ElementInfo], key: &str) -> &'a rune::ElementInfo {
    elems
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
}

fn mem_sample(at: Instant, resident_mb: u64, heap_mb: i64) -> MemorySample {
    let mut usage = Usage::default();
    usage.resident = Some(resident_mb * 1024 * 1024);
    usage.resident_peak = Some((resident_mb + 18) * 1024 * 1024);
    usage.anonymous_resident = Some(resident_mb.saturating_sub(24) * 1024 * 1024);
    usage.private_commit = Some((resident_mb + 20) * 1024 * 1024);
    MemorySample {
        at,
        usage,
        heap_live_bytes: Some(heap_mb * 1024 * 1024),
    }
}

#[test]
fn waterfall_culprit_mask_covers_all_five_cases() {
    let budget = 1_000.0 / 165.0; // 6.0606 ms

    // 1. Calm: total <= budget -> ZERO red!
    assert_eq!(
        waterfall_culprit_mask([0.14, 0.12, 0.04, 0.24, 0.68, 0.62], 0.0, budget),
        [false; 7]
    );

    // 2. Single culprit: View 4.5 ms of 7.0 ms leaves 2.5 ms <= 6.06 ms -> ONLY View red.
    assert_eq!(
        waterfall_culprit_mask([0.20, 4.50, 0.14, 0.16, 1.10, 0.90], 0.0, budget),
        [false, true, false, false, false, false, false]
    );

    // 3. Two near-tie culprits: Paint (3.50) + Encode (3.40 >= 3.50 * 0.85) -> BOTH red.
    assert_eq!(
        waterfall_culprit_mask([0.30, 0.05, 0.02, 0.03, 3.50, 3.40], 0.0, budget),
        [false, false, false, false, true, true, false]
    );

    // 4. Three heavy stages + innocent trailing Encode (2.0 ms at 15..17 ms):
    //    View + Text + Paint red; trailing Encode stays calm neutral!
    assert_eq!(
        waterfall_culprit_mask([0.00, 5.00, 0.00, 5.00, 5.00, 2.00], 0.0, budget),
        [false, true, false, true, true, false, false]
    );

    // 5. Unattributed hatch >= 0.05 ms dominates overflow -> ONLY slot 6 red; < 0.05 ignored.
    assert_eq!(
        waterfall_culprit_mask([0.20, 0.30, 0.10, 0.10, 0.20, 0.10], 7.00, budget),
        [false, false, false, false, false, false, true]
    );
    assert_eq!(
        waterfall_culprit_mask([0.20, 0.30, 0.10, 0.10, 0.20, 0.10], 0.04, budget),
        [false; 7]
    );

    // 6. Float epsilon precision (1e-6), decoupled hairline vs label frac, and NaN shape guards.
    assert_eq!(
        waterfall_culprit_mask([budget, 0.0, 0.0, 0.0, 0.0, 0.0], 0.0, budget - 5e-7),
        [false; 7]
    );
    assert_eq!(
        waterfall_culprit_mask([0.0, 3.50, 0.0, 0.0, 3.50 * 0.85 - 5e-7, 0.0], 0.0, budget),
        [false, true, false, false, true, false, false]
    );
    assert_eq!(
        waterfall_culprit_mask([0.0, 0.0, 0.0, 0.0, 0.0, 0.0], 0.05 - 1e-16, 0.02),
        [false, false, false, false, false, false, true]
    );
    let mut spike_win = WindowMetrics::default();
    spike_win.latency.mean_ms = Some(100.0);
    spike_win.mean_stages = Some(StageBreakdown {
        group_ms: [
            ("host", 0.0),
            ("view", 100.0),
            ("layout", 0.0),
            ("text", 0.0),
            ("paint", 0.0),
            ("encodeSubmit", 0.0),
            ("pacing", 0.0),
            ("other", 0.0),
        ],
    });
    let extreme_wf = resolve_waterfall(&spike_win, StageMode::Avg, 5.0);
    assert!(
        extreme_wf.budget_line_frac() < 0.06,
        "exact hairline at ~4.8%"
    );
    assert!(
        (extreme_wf.budget_label_frac() - 0.08).abs() < 1e-5,
        "label clamped to 8%"
    );
    let c = PerfTheme::dark().vermilion;
    assert!(build_waterfall_segment_shape(Shape::new(), [100.0, 6.5], f32::NAN, 0.5, c).is_empty());
    assert!(
        build_waterfall_hatch_shape(Shape::new(), [100.0, 6.5], 0.1, f32::NAN, c, c).is_empty()
    );
    assert!(build_budget_hairline_shape(Shape::new(), [100.0, 80.0], 1.0, f32::NAN, c).is_empty());
}

#[test]
fn display_pace_math_covers_165hz_60hz_calm_rest_slipping_lagging_and_phantom_wake() {
    let bin = |lo: f64, hi: Option<f64>| {
        Some(BinMetrics {
            lower_ms: lo,
            upper_exclusive_ms: hi,
        })
    };

    // 165 Hz Calm at 30 draws/s and at Rest: single clean "165 Hz", cadence in tooltip.
    let calm_165 = compute_display_pace(Some(165.0), 240, bin(2.10, Some(2.15)));
    assert_eq!(
        (calm_165.target_hz, calm_165.pace_hz, calm_165.tier),
        (165, 165, PaceTier::Calm)
    );
    assert_eq!(format_pace_primary(calm_165), "165 Hz");
    let tip_30 = format_pace_tooltip(
        calm_165,
        Activity::Active { drawn_hz: 30.0 },
        0,
        Capture::Live,
    );
    assert!(tip_30.contains("30 draws/s"), "tip={tip_30}");
    let tip_rest = format_pace_tooltip(calm_165, Activity::Rest, 0, Capture::Live);
    assert!(tip_rest.contains("Rest"), "tip={tip_rest}");

    // count == 0 stays Calm at target_hz.
    let empty_165 = compute_display_pace(Some(165.0), 0, bin(25.0, None));
    assert_eq!((empty_165.pace_hz, empty_165.tier), (165, PaceTier::Calm));

    // 165 Hz Slipping: p95 = 7.0 ms -> floor(1000 / 7.025) = 142 >= 165 * 0.75 (123.75).
    let slip_165 = compute_display_pace(Some(165.0), 240, bin(7.00, Some(7.05)));
    assert_eq!((slip_165.pace_hz, slip_165.tier), (142, PaceTier::Slipping));
    assert_eq!(format_pace_primary(slip_165), "142/165 Hz");

    // 165 Hz Lagging: p95 = 17.0 ms -> floor(1000 / 17.025) = 58 < 123.75.
    let lag_165 = compute_display_pace(Some(165.0), 240, bin(17.00, Some(17.05)));
    assert_eq!((lag_165.pace_hz, lag_165.tier), (58, PaceTier::Lagging));
    assert_eq!(format_pace_primary(lag_165), "58/165 Hz");

    // 60 Hz Calm / Slipping / Lagging.
    let calm_60 = compute_display_pace(Some(60.0), 100, bin(15.0, Some(16.0)));
    assert_eq!((calm_60.pace_hz, calm_60.tier), (60, PaceTier::Calm));
    let slip_60 = compute_display_pace(Some(60.0), 100, bin(20.0, Some(20.0)));
    assert_eq!((slip_60.pace_hz, slip_60.tier), (50, PaceTier::Slipping));
    let lag_60 = compute_display_pace(Some(60.0), 100, bin(30.0, Some(30.0)));
    assert_eq!((lag_60.pace_hz, lag_60.tier), (33, PaceTier::Lagging));

    // Missing/invalid display_hz falls back strictly to 60 Hz (never 200 Hz from 5 ms work_budget!).
    assert_eq!(resolve_target_refresh(None).0, 60);
    assert_eq!(resolve_target_refresh(Some(f64::NAN)).0, 60);
    assert_eq!(resolve_target_refresh(Some(-12.0)).0, 60);
    let fallback_60 = compute_display_pace(None, 240, bin(2.10, Some(2.15)));
    assert_eq!(format_pace_primary(fallback_60), "60 Hz");

    // Static/frozen Histogram with 60 Hz display budget override (16.67 ms) keeps a 10 ms frame calm
    // (zero vermilion fill!) even when snapshot latency.budget_ms is 5.0 ms.
    let mut snap60 = PanelSnapshot::default();
    snap60.window.latency.budget_ms = 5.0;
    snap60.window.frames = vec![FramePoint {
        seq: 1,
        at_ms: 0.0,
        work_ms: Some(10.0),
        input_to_frame_ms: None,
        ui_alloc_bytes: None,
        rolling_p995: None,
    }];
    let theme = PerfTheme::dark();
    let frozen_60 = super::charts::build_shape_with_budget(
        PerfChartKind::Histogram,
        &snap60,
        Some((1_000.0 / 60.0) as f32),
        &theme,
        [240.0, 80.0],
        1.0,
        &ChartOpts::default(),
    );
    let has_vermilion = frozen_60
        .ops
        .iter()
        .any(|op| format!("{op:?}").contains(&format!("{:?}", theme.vermilion)));
    assert!(
        !has_vermilion,
        "10 ms frame under 60 Hz vsync override must stay calm when frozen"
    );

    // PhantomWake keeps Calm pace while reporting unchanged wakes/s in tooltip.
    let tip_wake = format_pace_tooltip(
        calm_165,
        Activity::PhantomWake { unchanged_hz: 62.0 },
        0,
        Capture::Live,
    );
    assert!(tip_wake.contains("62 unchanged wakes/s"), "tip={tip_wake}");
}

#[test]
fn host_span_retention_survives_unchanged_and_pins_spike_culprit_in_spike_mode() {
    let origin = launch_origin();
    let table = HostSpanTable::new(&["timeline.markdown", "poll.panels_native"]).unwrap();
    let (sp_slow, sp_fast) = (HostSpanId::new(0).unwrap(), HostSpanId::new(1).unwrap());
    let mut feed = PerfProcessFeed::manual().with_origin(origin);
    assert!(feed.push_sample(mem_sample(origin, 140, 50)));
    let mut panel = PerfPanelState::new(MonitorConfig {
        work_budget: Duration::from_micros(6_060),
        minimum_samples: 2,
        ..Default::default()
    })
    .unwrap()
    .with_origin(origin)
    .with_host_span_table(table)
    .with_layout(PerfLayout::BottomFull);
    let _out = panel.show(&mut feed, origin, 0.0);
    let obs = panel.observer();
    let spans = panel.host_spans();

    // Frame 1 (slow spike 12.0 ms): timeline.markdown = 4.2 ms + top_system "sys.md_parse".
    let f1 = at_ms(origin, 100);
    obs.observe_stage_parts_for_test(f1, FrameStage::Redraw, StageBoundary::Begin, Some(1));
    obs.observe_stage_parts_for_test(f1, FrameStage::View, StageBoundary::Begin, Some(1));
    let tok = spans
        .enter_span_at(sp_slow, f1 + Duration::from_micros(100))
        .expect("gate enabled");
    spans.record_system_sample("sys.md_parse", Duration::from_micros(3_100));
    spans.exit_span_at(tok, f1 + Duration::from_micros(4_300));
    obs.observe_stage_parts_for_test(
        f1 + Duration::from_micros(10_000),
        FrameStage::View,
        StageBoundary::End,
        Some(1),
    );
    obs.observe_stage_parts_for_test(
        f1 + Duration::from_micros(12_000),
        FrameStage::Redraw,
        StageBoundary::End,
        Some(1),
    );
    obs.observe_encoded_parts_for_test(
        f1 + Duration::from_micros(12_000),
        1,
        FrameOutcome::Drawn,
        Some(10.0),
        Some(2.0),
        None,
        None,
    );

    // 5 Unchanged attempts arrive with zero spans: must NOT overwrite last_drawn_host_attribution!
    for i in 0..5u64 {
        obs.observe_encoded_parts_for_test(
            at_ms(origin, 120 + i * 6),
            2 + i,
            FrameOutcome::Unchanged,
            None,
            None,
            None,
            None,
        );
    }
    let after_unchanged = panel.recent_host_spans();
    assert_eq!(after_unchanged.len(), 1);
    assert_eq!(after_unchanged[0].name, "timeline.markdown");
    assert_eq!(after_unchanged[0].duration_us, 4_200);

    // Frame 2 (fast calm 1.6 ms): poll.panels_native = 0.09 ms.
    let f2 = at_ms(origin, 200);
    obs.observe_stage_parts_for_test(f2, FrameStage::Redraw, StageBoundary::Begin, Some(10));
    obs.observe_stage_parts_for_test(f2, FrameStage::Runtime, StageBoundary::Begin, Some(10));
    let tok2 = spans
        .enter_span_at(sp_fast, f2 + Duration::from_micros(10))
        .expect("gate enabled");
    spans.exit_span_at(tok2, f2 + Duration::from_micros(100));
    obs.observe_stage_parts_for_test(
        f2 + Duration::from_micros(1_000),
        FrameStage::Runtime,
        StageBoundary::End,
        Some(10),
    );
    obs.observe_stage_parts_for_test(
        f2 + Duration::from_micros(1_600),
        FrameStage::Redraw,
        StageBoundary::End,
        Some(10),
    );
    obs.observe_encoded_parts_for_test(
        f2 + Duration::from_micros(1_600),
        10,
        FrameOutcome::Drawn,
        Some(1.0),
        Some(0.6),
        None,
        None,
    );

    let _out = panel.poll_with_clock(&mut feed, at_ms(origin, 400), 0.4, true);

    // In Avg mode, live view shows recent drawn span (poll.panels_native).
    // In Spike mode, live view pins the slow spike's actual culprit span (timeline.markdown › sys.md_parse)!
    let mut rt = Runtime::new(
        panel,
        |p: &PerfPanelState, cx: &mut Cx<PerfPanelState>| {
            col()
                .w_full()
                .h_full()
                .child(PerfPanel::new(p).display_hz(165.0).view(cx, |_, _, _| {}))
        },
        (1_160.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let avg_texts: Vec<String> = rt
        .elements()
        .iter()
        .filter_map(|e| e.text.clone())
        .collect();
    assert!(
        avg_texts.iter().any(|t| t.contains("poll.panels_native")),
        "Avg mode should show recent drawn span: {avg_texts:?}"
    );

    rt.state.set_stage_mode(StageMode::Spike);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let spike_elems = rt.elements();
    let spike_texts: Vec<String> = spike_elems.iter().filter_map(|e| e.text.clone()).collect();
    assert!(
        spike_texts
            .iter()
            .any(|t| t == "timeline.markdown › sys.md_parse"),
        "Spike mode must pin slow frame culprit span + top_system: {spike_texts:?}"
    );
    let span_tip = elem_by_key(&spike_elems, "bf-hsp-0")
        .help
        .as_deref()
        .expect("spike host span tooltip");
    assert!(span_tip.contains("timeline.markdown"), "tip={span_tip}");
    assert!(
        span_tip.contains("Top system: sys.md_parse"),
        "tip={span_tip}"
    );
    rt.state.close();
}

struct DeckHarness {
    panel: PerfPanelState,
    renderer_override: Option<RendererKind>,
    display_hz: f64,
    viewport_w: f32,
}

fn deck_view(s: &DeckHarness, cx: &mut Cx<DeckHarness>) -> El {
    let spans = [
        PerfSpanEntry::new("view.large_diff_tree", 4_450)
            .with_stage("view")
            .with_share_pct(26.0),
        PerfSpanEntry::new("text.shape_paragraphs", 4_100)
            .with_stage("text")
            .with_share_pct(24.0),
        PerfSpanEntry::new("paint.walk_full", 3_850)
            .with_stage("paint")
            .with_share_pct(23.0),
    ];
    let gauges = [
        PerfByteGauge::new("gpu.logical", 18_600_000),
        PerfByteGauge::new("gpu.evictable", 15_200_000),
        PerfByteGauge::new("rune.cpu_atlas", 520 * 1024),
    ];
    let mut builder = PerfPanel::new(&s.panel)
        .display_hz(s.display_hz)
        .viewport(s.viewport_w, 680.0)
        .attribution(PerfAttribution {
            spans: &spans,
            gauges: &gauges,
        });
    if let Some(r) = s.renderer_override {
        builder = builder.renderer(r);
    }
    col()
        .w_full()
        .h_full()
        .child(builder.view(cx, |_, _, _| {}))
}

fn seeded_three_culprit_snapshot() -> Rc<PanelSnapshot> {
    let mean_stages = StageBreakdown {
        group_ms: [
            ("host", 0.0),
            ("view", 5.0),
            ("layout", 0.0),
            ("text", 5.0),
            ("paint", 5.0),
            ("encodeSubmit", 2.0),
            ("pacing", 0.0),
            ("other", 0.0),
        ],
    };
    let samples = vec![
        MemoryPoint {
            at_ms: 0.0,
            resident_bytes: Some(220 * 1024 * 1024),
            resident_peak_bytes: Some(260 * 1024 * 1024),
            anonymous_resident_bytes: Some(118 * 1024 * 1024),
            private_commit_bytes: Some(200 * 1024 * 1024),
            heap_live_bytes: Some(31 * 1024 * 1024),
            ..MemoryPoint::default()
        },
        MemoryPoint {
            at_ms: 1_000.0,
            resident_bytes: Some(247 * 1024 * 1024),
            resident_peak_bytes: Some(260 * 1024 * 1024),
            anonymous_resident_bytes: Some(120 * 1024 * 1024),
            private_commit_bytes: Some(233 * 1024 * 1024),
            heap_live_bytes: Some(32 * 1024 * 1024),
            ..MemoryPoint::default()
        },
    ];
    Rc::new(PanelSnapshot {
        window: WindowMetrics {
            revision: 1,
            capture: Capture::Live,
            readiness: Readiness::Ready,
            activity: Activity::Active { drawn_hz: 60.0 },
            latency: LatencyMetrics {
                count: 240,
                minimum_samples: 200,
                budget_ms: 1_000.0 / 165.0,
                breaches: 42,
                verdict: VerdictKind::Breach,
                p50: Some(BinMetrics {
                    lower_ms: 11.4,
                    upper_exclusive_ms: Some(11.45),
                }),
                p95: Some(BinMetrics {
                    lower_ms: 17.0,
                    upper_exclusive_ms: Some(17.05),
                }),
                p99: Some(BinMetrics {
                    lower_ms: 19.8,
                    upper_exclusive_ms: Some(19.85),
                }),
                p995: Some(BinMetrics {
                    lower_ms: 21.4,
                    upper_exclusive_ms: Some(21.45),
                }),
                mean_ms: Some(17.0),
                max_ms: Some(24.0),
            },
            ceil_ms: Some(24.0),
            mean_alloc_bytes: Some(148.0 * 1024.0),
            input_to_frame_p95_ms: Some(24.6),
            latest_input_ms: Some(24.6),
            dominant_breach_stage: Some(FrameStage::View),
            eligible_stage_frames: 240,
            mean_stages: Some(mean_stages),
            held_peak: None,
            worst: None,
            caches: CacheMetrics {
                memo: CacheCounts::new(480, 520),
                paint: CacheCounts::new(520, 480),
                app: CacheCounts::new(660, 340),
            },
            drawn_frame_count: 1,
            frames: vec![FramePoint {
                seq: 1,
                at_ms: 0.0,
                work_ms: Some(17.0),
                input_to_frame_ms: Some(24.6),
                ui_alloc_bytes: Some(148 * 1024),
                rolling_p995: None,
            }],
        },
        process: ProcessMetrics {
            revision: 1,
            status: ProcessStatus::Available,
            samples,
            rss_slope_bytes_per_sec: Some(1.4 * 1024.0 * 1024.0),
            last_rest_reclaim_at_ms: Some(500.0),
            last_rest_drop_bytes: Some(14 * 1024 * 1024),
        },
    })
}

#[test]
fn headless_budget_waterfall_renders_all_layouts_chart_free_tape_neutral_chip_and_pixel_lock() {
    let snap = seeded_three_culprit_snapshot();
    let wf = resolve_waterfall(&snap.window, StageMode::Avg, 1_000.0 / 165.0);
    assert_eq!(wf.tape_culprit_tag(false).as_deref(), Some("View +2"));

    let mut panel = PerfPanelState::default().with_layout(PerfLayout::BottomFull);
    panel.install_seeded(snap);
    let mut rt = Runtime::new(
        DeckHarness {
            panel,
            renderer_override: None,
            display_hz: 165.0,
            viewport_w: 1_280.0,
        },
        deck_view,
        (1_280.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. BottomFull (166 pt): neutral GPU chip (zero dot), 58/165 Hz + 42 over, p50/p95/p99.5,
    //    6 waterfall rows + continuous hairline + 1 inline `↳` span, zero Paths strip.
    let full_elems = rt.elements();
    assert!((elem_by_key(&full_elems, "perf-bottom-card").target[3] - 166.0).abs() < 0.5);
    let full_texts: Vec<String> = full_elems.iter().filter_map(|e| e.text.clone()).collect();
    for needle in [
        "58/165 Hz",
        "· 42 over",
        "GPU",
        "p50",
        "p95",
        "p99.5",
        "Runtime",
        "View",
        "Layout",
        "Text",
        "Paint",
        "Encode",
        "↳",
        "view.large_diff_tree",
        "Memo",
        "Paint",
        "App",
        "Heap",
        "Native",
        "Alloc",
    ] {
        assert!(
            full_texts.iter().any(|t| t == needle),
            "BottomFull missing {needle:?}: {full_texts:?}"
        );
    }
    assert!(!full_texts.iter().any(|t| t == "Paths"));
    assert!(rt.find("bf-wf-hairline").is_some());
    assert!(rt.find("bf-hsp-0").is_some());
    assert!(
        rt.find("bf-hsp-1").is_none(),
        "BottomFull shows 1 host span row"
    );
    assert_eq!(
        elem_by_key(&full_elems, "bf-renderer").help.as_deref(),
        Some("GPU renderer")
    );
    // Neutral chip contains ONLY the text child (ZERO colored dot child!).
    let chip_idx = full_elems
        .iter()
        .position(|e| e.key.as_deref() == Some("bf-renderer"))
        .unwrap();
    let chip_children = full_elems
        .iter()
        .filter(|e| e.parent == Some(chip_idx))
        .count();
    assert_eq!(
        chip_children, 1,
        "renderer chip must contain zero dot child"
    );

    // Capture exact X coordinates of BottomFull dock buttons for pixel-lock assertion.
    let full_x = [
        elem_by_key(&full_elems, "ctl-pause").target[0],
        elem_by_key(&full_elems, "ctl-export").target[0],
        elem_by_key(&full_elems, "perf-bottom-toggle").target[0],
        elem_by_key(&full_elems, "perf-bottom-close").target[0],
    ];

    // 2. BottomTape (36 pt): chart-free telemetry strip + exact pixel-locked right dock!
    rt.state.panel.set_layout(PerfLayout::BottomTape);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let tape_elems = rt.elements();
    assert!((elem_by_key(&tape_elems, "perf-bottom-card").target[3] - 36.0).abs() < 0.5);
    assert!(
        rt.find("bt-tray").is_none(),
        "BottomTape must not render frame bar tray"
    );
    assert!(
        rt.find("bt-tape-chart").is_none(),
        "BottomTape must not render TapeH chart"
    );
    let tape_texts: Vec<String> = tape_elems.iter().filter_map(|e| e.text.clone()).collect();
    for needle in [
        "58/165 Hz",
        "· 42 over",
        "p50",
        "p95",
        "p99.5",
        "17.0 ms · View +2",
        "view.large_diff_tree",
        "Memo",
        "Paint",
        "Heap",
        "GPU",
        "+1.4/s",
    ] {
        assert!(
            tape_texts.iter().any(|t| t == needle),
            "BottomTape missing {needle:?}: {tape_texts:?}"
        );
    }
    let tape_x = [
        elem_by_key(&tape_elems, "bt-freeze").target[0],
        elem_by_key(&tape_elems, "bt-export").target[0],
        elem_by_key(&tape_elems, "perf-bottom-toggle").target[0],
        elem_by_key(&tape_elems, "perf-bottom-close").target[0],
    ];
    for (idx, (fx, tx)) in full_x.into_iter().zip(tape_x).enumerate() {
        assert!(
            (fx - tx).abs() < 0.5,
            "dock button #{idx} X drifted between BottomFull ({fx}) and BottomTape ({tx})"
        );
    }

    // 3. CPU renderer propagation via cx.renderer_kind() and .renderer(...) override!
    rt.set_renderer_kind(RendererKind::Cpu);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let cpu_elems = rt.elements();
    assert_eq!(
        elem_by_key(&cpu_elems, "bt-renderer").help.as_deref(),
        Some("CPU renderer")
    );
    let cpu_texts: Vec<String> = cpu_elems.iter().filter_map(|e| e.text.clone()).collect();
    assert!(cpu_texts.iter().any(|t| t == "CPU"));
    assert!(cpu_texts.iter().any(|t| t == "CPU atlas"));

    rt.state.renderer_override = Some(RendererKind::Gpu);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        elem_by_key(&rt.elements(), "bt-renderer").help.as_deref(),
        Some("GPU renderer")
    );
    rt.state.renderer_override = None;
    rt.set_renderer_kind(RendererKind::Gpu);

    // 4. BottomTape laid out at actual narrow window widths (480, 620, 880, 1140 pt):
    //    telemetry never collides with [GPU], and [GPU] stays strictly left of Pause.
    for narrow_w in [480.0f32, 620.0, 880.0, 1_140.0] {
        let mut p = PerfPanelState::default().with_layout(PerfLayout::BottomTape);
        p.install_seeded(seeded_three_culprit_snapshot());
        let mut nrt = Runtime::new(
            DeckHarness {
                panel: p,
                renderer_override: None,
                display_hz: 165.0,
                viewport_w: narrow_w,
            },
            deck_view,
            (narrow_w, 680.0),
            Env::new(true, 1.0),
        );
        nrt.frame(0.0);
        assert!(nrt.find("perf-bottom-tape").is_some());
        assert!(nrt.find("bt-tray").is_none());
        let ne = nrt.elements();
        let chip = elem_by_key(&ne, "bt-renderer");
        let pause = elem_by_key(&ne, "bt-freeze");
        let tel = elem_by_key(&ne, "bt-telemetry");
        let close = elem_by_key(&ne, "perf-bottom-close");
        assert!(
            chip.target[0] + chip.target[2] <= pause.target[0] + 0.5,
            "w={narrow_w}: bt-renderer ({:?}) overlapped bt-freeze ({:?})",
            chip.target,
            pause.target
        );
        assert!(
            tel.target[0] + tel.target[2] <= chip.target[0] + 0.5,
            "w={narrow_w}: bt-telemetry ({:?}) overlapped bt-renderer ({:?})",
            tel.target,
            chip.target
        );
        assert!(
            close.target[0] + close.target[2] <= narrow_w + 0.5,
            "w={narrow_w}: close button overflowed right edge ({:?})",
            close.target
        );
        nrt.state.panel.close();
    }

    // 5. RightFull renders up to 3 `↳` host spans when tall, anchors Memory sparkline cleanly
    //    right beneath Memory header (zero dead vertical gap), and shows neutral chip.
    rt.state.viewport_w = 1_280.0;
    rt.state.panel.set_layout(PerfLayout::RightFull);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let rf_elems = rt.elements();
    assert!(rt.find("rf-hsp-0").is_some());
    assert!(rt.find("rf-hsp-1").is_some());
    assert!(rt.find("rf-hsp-2").is_some());
    assert!(rt.find("rf-wf-hairline").is_some());
    assert!(rt.find("rf-renderer").is_some());
    let rf_mhdr = elem_by_key(&rf_elems, "rf-mhdr");
    let rf_spark = elem_by_key(&rf_elems, "rf-mspark-tray");
    let hdr_to_spark = rf_spark.target[1] - (rf_mhdr.target[1] + rf_mhdr.target[3]);
    assert!(
        (0.0..=10.0).contains(&hdr_to_spark),
        "RightFull Memory sparkline must anchor cleanly beneath header (gap={hdr_to_spark})"
    );

    // 6. BottomFull (166 pt) with Unattr + `↳` span fits strictly above footer rule (0 pt overflow),
    //    and RightTape shortens Unattributed culprit to "Unattr".
    let mut unattr_snap = (*seeded_three_culprit_snapshot()).clone();
    unattr_snap.window.latency.mean_ms = Some(10.0);
    unattr_snap.window.mean_stages = Some(StageBreakdown {
        group_ms: [
            ("host", 0.2),
            ("view", 0.3),
            ("layout", 0.1),
            ("text", 0.1),
            ("paint", 0.2),
            ("encodeSubmit", 0.1),
            ("pacing", 0.0),
            ("other", 0.0),
        ],
    });
    rt.state.panel.set_layout(PerfLayout::BottomFull);
    rt.state.panel.install_seeded(Rc::new(unattr_snap));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let ue = rt.elements();
    let hsp = elem_by_key(&ue, "bf-hsp-0");
    let rule = elem_by_key(&ue, "bf-cr");
    assert!(
        hsp.target[1] + hsp.target[3] <= rule.target[1] + 0.5,
        "Unattr + span must not overflow Stages footer rule: span={:?}, rule={:?}",
        hsp.target,
        rule.target
    );
    rt.state.panel.set_layout(PerfLayout::RightTape);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let rt_texts: Vec<String> = rt
        .elements()
        .iter()
        .filter_map(|e| e.text.clone())
        .collect();
    assert!(
        rt_texts.iter().any(|t| t == "Unattr"),
        "RightTape should shorten Unattributed: {rt_texts:?}"
    );
    rt.state.panel.close();
}

#[test]
fn spike_host_spans_eviction_keeps_runner_up_and_never_falls_back_to_avg() {
    let origin = launch_origin();
    let table = HostSpanTable::new(&["span.worst", "span.runner_up", "span.recent"]).unwrap();
    let (s_worst, s_runner, s_recent) = (
        HostSpanId::new(0).unwrap(),
        HostSpanId::new(1).unwrap(),
        HostSpanId::new(2).unwrap(),
    );
    let mut feed = PerfProcessFeed::manual().with_origin(origin);
    assert!(feed.push_sample(mem_sample(origin, 140, 50)));
    let mut panel = PerfPanelState::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        peak_hold: Duration::from_millis(50),
        ..Default::default()
    })
    .unwrap()
    .with_origin(origin)
    .with_host_span_table(table)
    .with_layout(PerfLayout::BottomFull);
    let _out = panel.show(&mut feed, origin, 0.0);
    let obs = panel.observer();
    let spans = panel.host_spans();

    let push_frame = |seq: u64, t_ms: u64, work_ms: f64, sp: Option<HostSpanId>| {
        let f = at_ms(origin, t_ms);
        let dur_us = (work_ms * 1_000.0) as u64;
        obs.observe_stage_parts_for_test(f, FrameStage::Redraw, StageBoundary::Begin, Some(seq));
        obs.observe_stage_parts_for_test(f, FrameStage::View, StageBoundary::Begin, Some(seq));
        if let Some(id) = sp {
            let tok = spans
                .enter_span_at(id, f + Duration::from_micros(50))
                .unwrap();
            spans.exit_span_at(tok, f + Duration::from_micros(500));
        }
        obs.observe_stage_parts_for_test(
            f + Duration::from_micros(dur_us),
            FrameStage::View,
            StageBoundary::End,
            Some(seq),
        );
        obs.observe_stage_parts_for_test(
            f + Duration::from_micros(dur_us),
            FrameStage::Redraw,
            StageBoundary::End,
            Some(seq),
        );
        obs.observe_encoded_parts_for_test(
            f + Duration::from_micros(dur_us),
            seq,
            FrameOutcome::Drawn,
            Some(work_ms),
            Some(0.0),
            None,
            None,
        );
    };

    // Frame 1 is #1 worst (20 ms, span.worst); Frame 2 is #2 runner-up (14 ms, span.runner_up).
    push_frame(1, 10, 20.0, Some(s_worst));
    push_frame(2, 20, 14.0, Some(s_runner));
    // Push 179 calm frames (seq 3..=181) to evict Frame 1 from the 180-slot ring while keeping Frame 2!
    for i in 0..179u64 {
        push_frame(3 + i, 30 + i * 2, 1.5, Some(s_recent));
    }
    let now = at_ms(origin, 500);
    let _out = panel.poll_with_clock(&mut feed, now, 0.5, true);
    panel.set_stage_mode(StageMode::Spike);
    let mut rt = Runtime::new(
        panel,
        |p: &PerfPanelState, cx: &mut Cx<PerfPanelState>| {
            let caller = [PerfSpanEntry::new("caller.recent", 900).with_stage("runtime")];
            col().w_full().h_full().child(
                PerfPanel::new(p)
                    .display_hz(165.0)
                    .attribution(PerfAttribution {
                        spans: &caller,
                        gauges: &[],
                    })
                    .view(cx, |_, _, _| {}),
            )
        },
        (1_160.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let texts: Vec<String> = rt
        .elements()
        .iter()
        .filter_map(|e| e.text.clone())
        .collect();
    assert!(
        texts.iter().any(|t| t == "span.runner_up"),
        "evicting #1 worst must preserve #2 runner-up host spans: {texts:?}"
    );

    // Frame 200 is a new worst spike (30 ms) with NO host spans: Spike mode must NOT fall back to avg spans!
    push_frame(200, 600, 30.0, None);
    let _out = rt
        .state
        .poll_with_clock(&mut feed, at_ms(origin, 1_700), 1.7, true);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let texts2: Vec<String> = rt
        .elements()
        .iter()
        .filter_map(|e| e.text.clone())
        .collect();
    assert!(
        !texts2
            .iter()
            .any(|t| t == "span.recent" || t == "span.runner_up" || t == "caller.recent"),
        "Spike mode must never fall back to avg/older spans when active spike has none: {texts2:?}"
    );
    rt.state.close();
}

fn push_drawn_with_stage(
    panel: &PerfPanelState,
    at: Instant,
    seq: u64,
    stage: FrameStage,
    work_ms: f64,
) {
    let obs = panel.observer();
    let dur = Duration::from_secs_f64(work_ms / 1_000.0);
    obs.observe_stage_parts_for_test(at, stage, StageBoundary::Begin, Some(seq));
    obs.observe_stage_parts_for_test(at + dur, stage, StageBoundary::End, Some(seq));
    obs.observe_encoded_parts_for_test(
        at + dur,
        seq,
        FrameOutcome::Drawn,
        Some(work_ms * 0.7),
        Some(work_ms * 0.3),
        Some(Duration::from_millis(2)),
        None,
    );
}

#[test]
fn charts_build_for_all_kinds_themes_and_edge_sizes() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    assert!(feed.push_sample(mem_sample(base, 120, 60)));
    assert!(feed.push_sample(mem_sample(at_ms(base, 1_000), 124, 62)));
    assert!(feed.push_sample(mem_sample(at_ms(base, 2_000), 122, 61)));
    feed.record_rest_reclaim(at_ms(base, 1_500), 124 * 1024 * 1024, 120 * 1024 * 1024);

    let mut panel = PerfPanelState::default();
    let _out = panel.show(&mut feed, base, 0.0);
    push_drawn_with_stage(&panel, at_ms(base, 10), 1, FrameStage::Layout, 2.5);
    push_drawn_with_stage(&panel, at_ms(base, 20), 2, FrameStage::Paint, 9.2);
    let _out = panel.poll_with_clock(&mut feed, at_ms(base, 400), 0.4, true);
    let snap = panel.snapshot().unwrap();

    let kinds = [
        PerfChartKind::Histogram,
        PerfChartKind::Alloc,
        PerfChartKind::TapeH,
        PerfChartKind::TapeV,
        PerfChartKind::StageRing,
        PerfChartKind::MemorySpark,
        PerfChartKind::MemorySparkMini,
    ];
    for theme in [PerfTheme::dark(), PerfTheme::light()] {
        for kind in kinds {
            assert!(
                build_shape(kind, &snap, &theme, [0.0, 0.0], 1.0, &ChartOpts::default()).is_empty()
            );
            assert!(
                build_shape(
                    kind,
                    &snap,
                    &theme,
                    [f32::NAN, 40.0],
                    2.0,
                    &ChartOpts::default()
                )
                .is_empty()
            );
            let sh = build_shape(
                kind,
                &snap,
                &theme,
                [240.0, 80.0],
                2.0,
                &ChartOpts::default(),
            );
            if kind != PerfChartKind::Alloc {
                assert!(!sh.is_empty(), "{kind:?} should emit geometry");
            }
        }
    }
}

#[test]
fn bottom_full_win_rev_only_update_hits_memory_memo_and_invalidates_on_col3_inputs() {
    struct Col3Harness {
        panel: PerfPanelState,
        theme: PerfTheme,
        export_busy: bool,
    }

    let base = launch_origin();
    let mut feed = PerfProcessFeed::manual().with_origin(base);
    assert!(feed.push_sample(mem_sample(base, 140, 64)));

    let mut panel = PerfPanelState::default()
        .with_origin(base)
        .with_layout(PerfLayout::BottomFull);
    let _out = panel.show(&mut feed, base, 0.0);
    push_drawn_with_stage(&panel, at_ms(base, 100), 1, FrameStage::Paint, 3.0);
    let out1 = panel.poll_with_clock(&mut feed, at_ms(base, 300), 0.3, true);
    assert!(out1.changed);
    let snap1 = panel.snapshot().unwrap();
    let (win_rev_1, proc_rev_1) = (snap1.window.revision, snap1.process.revision);

    let mut rt = Runtime::new(
        Col3Harness {
            panel,
            theme: PerfTheme::dark(),
            export_busy: false,
        },
        |h: &Col3Harness, cx: &mut Cx<Col3Harness>| {
            let gauges = [PerfByteGauge::new("gpu.logical", 18_600_000)];
            col().w_full().h_full().child(
                PerfPanel::new(&h.panel)
                    .theme(h.theme)
                    .export_busy(h.export_busy)
                    .display_hz(165.0)
                    .attribution(PerfAttribution {
                        spans: &[],
                        gauges: &gauges,
                    })
                    .view(cx, |_, _, _| {}),
            )
        },
        (1_280.0, 680.0),
        Env::new(true, 1.0),
    );
    // Disable debug stale-reuse probe while counting true cache misses.
    rt.verify_memos(rune::memo::MemoVerifyMode::OFF);
    let b0 = super::memory_section::memory_col_builds();
    rt.frame(0.0);
    let b1 = super::memory_section::memory_col_builds();
    assert_eq!(b1, b0 + 1, "initial BottomFull render builds Col 3 once");
    let elems1 = rt.elements();
    let mem_memo_1 = elem_by_key(&elems1, "bf-memory").memo.clone();
    assert_eq!(
        mem_memo_1.as_ref().map(|(id, _)| id.as_str()),
        Some("bf-memory")
    );
    assert_eq!(
        elem_by_key(&elems1, "bf-frame")
            .memo
            .as_ref()
            .map(|(id, _)| id.as_str()),
        Some("bf-frame")
    );
    assert_eq!(
        elem_by_key(&elems1, "bf-stages")
            .memo
            .as_ref()
            .map(|(id, _)| id.as_str()),
        Some("bf-stages")
    );

    // 1. win_rev-only update (proc_rev unchanged): Col 3 hits its cached memo without rebuilding.
    push_drawn_with_stage(
        &rt.state.panel,
        at_ms(base, 1_350),
        2,
        FrameStage::View,
        7.5,
    );
    let out2 = rt
        .state
        .panel
        .poll_with_clock(&mut feed, at_ms(base, 1_400), 1.4, true);
    assert!(out2.changed);
    let snap2 = rt.state.panel.snapshot().unwrap();
    assert!(snap2.window.revision > win_rev_1);
    assert_eq!(snap2.process.revision, proc_rev_1);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        super::memory_section::memory_col_builds(),
        b1,
        "win_rev-only update must hit cached Col 3 memo without rebuilding"
    );
    assert_eq!(
        elem_by_key(&rt.elements(), "bf-memory").memo,
        mem_memo_1,
        "Col 3 memo version must stay identical across win_rev-only update"
    );

    // 2. proc_rev update invalidates Col 3 immediately.
    assert!(feed.push_sample(mem_sample(at_ms(base, 2_400), 176, 80)));
    let out3 = rt
        .state
        .panel
        .poll_with_clock(&mut feed, at_ms(base, 2_500), 2.5, true);
    assert!(out3.changed);
    assert!(rt.state.panel.snapshot().unwrap().process.revision > proc_rev_1);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        super::memory_section::memory_col_builds(),
        b1 + 1,
        "proc_rev update must invalidate Col 3"
    );
    let mem_memo_proc = elem_by_key(&rt.elements(), "bf-memory").memo.clone();
    assert_ne!(mem_memo_proc, mem_memo_1);

    // 3. export_busy toggle invalidates Col 3 (and updates pinned export button disabled state).
    rt.state.export_busy = true;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        super::memory_section::memory_col_builds(),
        b1 + 2,
        "export_busy change must invalidate Col 3"
    );
    let elems_busy = rt.elements();
    assert!(elem_by_key(&elems_busy, "ctl-export").disabled);
    assert_ne!(elem_by_key(&elems_busy, "bf-memory").memo, mem_memo_proc);

    // 4. theme change invalidates Col 3 immediately.
    rt.state.theme = PerfTheme::light();
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        super::memory_section::memory_col_builds(),
        b1 + 3,
        "theme change must invalidate Col 3"
    );

    // 4b. Switching live PerfPanelState (new observer_id with matching proc_rev/samples) invalidates Col 3.
    let mut panel2 = PerfPanelState::default()
        .with_origin(base)
        .with_layout(PerfLayout::BottomFull);
    let _out = panel2.show(&mut feed, base, 0.0);
    assert_eq!(
        panel2.snapshot().unwrap().process.revision,
        rt.state.panel.snapshot().unwrap().process.revision
    );
    let mut prev_panel = std::mem::replace(&mut rt.state.panel, panel2);
    prev_panel.close();
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        super::memory_section::memory_col_builds(),
        b1 + 4,
        "switching live PerfPanelState observer must invalidate Col 3"
    );

    // 5. layout change (BottomFull -> RightFull) invalidates Col 3 immediately.
    rt.state.panel.set_layout(PerfLayout::RightFull);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        super::memory_section::memory_col_builds(),
        b1 + 5,
        "layout change must invalidate Col 3"
    );
    let elems_rf = rt.elements();
    assert_eq!(
        elem_by_key(&elems_rf, "rf-memory")
            .memo
            .as_ref()
            .map(|(id, _)| id.as_str()),
        Some("rf-memory")
    );

    // 6. Strict memo verification confirms zero stale reuse across another win_rev-only tick.
    rt.verify_memos(rune::memo::MemoVerifyMode::STRICT);
    rt.state.panel.set_layout(PerfLayout::BottomFull);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    push_drawn_with_stage(
        &rt.state.panel,
        at_ms(base, 3_550),
        3,
        FrameStage::Layout,
        2.4,
    );
    let out4 = rt
        .state
        .panel
        .poll_with_clock(&mut feed, at_ms(base, 3_600), 3.6, true);
    assert!(out4.changed);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(rt.stale_memo_reuses().is_empty());
    rt.state.panel.close();
}

#[test]
fn memoized_buttons_invoke_updated_on_action_callback_on_memo_hit() {
    struct CallbackHarness {
        panel: PerfPanelState,
        use_second_cb: bool,
        first_hits: Vec<PerfAction>,
        second_hits: Vec<PerfAction>,
    }

    let base = launch_origin();
    let mut feed = PerfProcessFeed::manual().with_origin(base);
    assert!(feed.push_sample(mem_sample(base, 140, 64)));
    let mut panel = PerfPanelState::default()
        .with_origin(base)
        .with_layout(PerfLayout::BottomFull);
    let _out = panel.show(&mut feed, base, 0.0);
    push_drawn_with_stage(&panel, at_ms(base, 100), 1, FrameStage::Paint, 3.0);
    let out1 = panel.poll_with_clock(&mut feed, at_ms(base, 300), 0.3, true);
    assert!(out1.changed);

    let mut rt = Runtime::new(
        CallbackHarness {
            panel,
            use_second_cb: false,
            first_hits: Vec::new(),
            second_hits: Vec::new(),
        },
        |h: &CallbackHarness, cx: &mut Cx<CallbackHarness>| {
            let panel = PerfPanel::new(&h.panel).display_hz(165.0);
            let child = if h.use_second_cb {
                panel.view(cx, |s: &mut CallbackHarness, act, _| {
                    s.second_hits.push(act);
                })
            } else {
                panel.view(cx, |s: &mut CallbackHarness, act, _| {
                    s.first_hits.push(act);
                })
            };
            col().w_full().h_full().child(child)
        },
        (1_280.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(rune::memo::MemoVerifyMode::STRICT);
    rt.frame(0.0);
    let elems_before = rt.elements();
    let frame_memo = elem_by_key(&elems_before, "bf-frame").memo.clone();
    let stages_memo = elem_by_key(&elems_before, "bf-stages").memo.clone();
    let dock_memo = elem_by_key(&elems_before, "perf-bottom-controls")
        .memo
        .clone();

    let (x, y) = rt.find("ctl-copy").expect("ctl-copy button");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.first_hits, vec![PerfAction::CopySummary]);
    assert!(rt.state.second_hits.is_empty());

    // Replace ONLY `on_action` while all displayed values hold steady: memos must hit and buttons
    // across Frame, Stages, and the pinned dock must invoke the newly installed callback.
    rt.state.first_hits.clear();
    rt.state.use_second_cb = true;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(rt.stale_memo_reuses().is_empty());
    let elems_after = rt.elements();
    assert_eq!(elem_by_key(&elems_after, "bf-frame").memo, frame_memo);
    assert_eq!(elem_by_key(&elems_after, "bf-stages").memo, stages_memo);
    assert_eq!(
        elem_by_key(&elems_after, "perf-bottom-controls").memo,
        dock_memo
    );

    for (key, expected) in [
        ("ctl-copy", PerfAction::CopySummary),
        ("bf-spike", PerfAction::SetStageMode(StageMode::Spike)),
        ("ctl-pause", PerfAction::Control(Control::Freeze)),
    ] {
        rt.state.second_hits.clear();
        let (bx, by) = rt
            .find(key)
            .unwrap_or_else(|| panic!("missing memoized button {key}"));
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.state.first_hits.is_empty(),
            "stale callback #1 must not fire on {key}"
        );
        assert_eq!(
            rt.state.second_hits,
            vec![expected],
            "updated callback #2 must fire on memoized button {key}"
        );
    }
    rt.state.panel.close();
}
