//! Unit and headless-runtime tests verifying quantized `StageColKey` / `MemoryColKey` memo hits
//! across steady 1 Hz ticks, passive `El::shape_with_rev` revision stability across all 5 HUD
//! vector shapes, resize fraction refresh, exact gauge formatting keys, sub-`0.1 ms` precision,
//! and per-layout HUD shape slot isolation.

use std::rc::Rc;
use std::time::Duration;

use rune::time::Instant;
use rune::{Cx, El, Env, FrameCacheCounts, FrameOutcome, FrameStage, Runtime, StageBoundary, col};

use super::super::format::format_bytes_gauge_key;
use super::super::memory_section::{
    QuantizedPrimaryMemory, hash_displayed_gauges, memory_col_builds,
};
use super::super::stage_section::{
    QuantizedWaterfall, cache_key, hash_waterfall, quantize_half_px, quantize_hundredth_ms,
    quantize_top_spans, required_stages_h, stage_col_builds,
};
use super::super::waterfall::WaterfallData;
use super::super::*;
use super::{at_ms, elem_by_key, mem_sample};
use crate::{CacheCounts, MemorySample, Usage};

struct MemoKeyHarness {
    panel: PerfPanelState,
    spans: Vec<PerfSpanEntry<'static>>,
    gauges: Vec<PerfByteGauge<'static>>,
    viewport: Option<[f32; 2]>,
}

fn memo_key_view(s: &MemoKeyHarness, cx: &mut Cx<MemoKeyHarness>) -> El {
    let mut builder = PerfPanel::new(&s.panel)
        .display_hz(60.0)
        .attribution(PerfAttribution {
            spans: &s.spans,
            gauges: &s.gauges,
        });
    if let Some([w, h]) = s.viewport {
        builder = builder.viewport(w, h);
    }
    col()
        .w_full()
        .h_full()
        .child(builder.view(cx, |_, _, _| {}))
}

fn mem_sample_bytes(at: Instant, resident_bytes: u64, heap_bytes: i64) -> MemorySample {
    let mut usage = Usage::default();
    usage.resident = Some(resident_bytes);
    usage.resident_peak = Some(resident_bytes + 12 * 1024 * 1024);
    usage.anonymous_resident = Some(resident_bytes.saturating_sub(16 * 1024 * 1024));
    usage.private_commit = Some(resident_bytes + 20 * 1024 * 1024);
    MemorySample {
        at,
        usage,
        heap_live_bytes: Some(heap_bytes),
    }
}

fn push_drawn_with_cache(
    panel: &PerfPanelState,
    at: Instant,
    seq: u64,
    stage: FrameStage,
    work_ms: f64,
    memo_hits: u32,
    memo_misses: u32,
) {
    let obs = panel.observer();
    let dur = Duration::from_secs_f64(work_ms / 1_000.0);
    // AttemptReducer requires an enclosing Redraw stage to collect and close per-frame timings.
    if stage != FrameStage::Redraw {
        obs.observe_stage_parts_for_test(at, FrameStage::Redraw, StageBoundary::Begin, Some(seq));
    }
    obs.observe_stage_parts_for_test(at, stage, StageBoundary::Begin, Some(seq));
    obs.observe_stage_parts_for_test(at + dur, stage, StageBoundary::End, Some(seq));
    if stage != FrameStage::Redraw {
        obs.observe_stage_parts_for_test(at + dur, FrameStage::Redraw, StageBoundary::End, Some(seq));
    }
    obs.observe_encoded_parts_for_test(
        at + dur,
        seq,
        FrameOutcome::Drawn,
        Some(work_ms * 0.7),
        Some(work_ms * 0.3),
        Some(Duration::from_millis(2)),
        Some(FrameCacheCounts::new(
            memo_hits,
            memo_misses,
            memo_hits,
            memo_misses,
        )),
    );
}

#[test]
fn quantized_stage_and_memory_key_helpers_collapse_monotonic_and_sub_display_noise() {
    // CacheKey ignores raw monotonic hits/misses when displayed percentage & coldness hold steady.
    assert_eq!(
        cache_key(CacheCounts::new(74, 26)),
        cache_key(CacheCounts::new(740, 260))
    );
    assert_eq!(
        cache_key(CacheCounts::new(94, 6)),
        cache_key(CacheCounts::new(9_400, 600))
    );
    assert_ne!(
        cache_key(CacheCounts::new(0, 0)),
        cache_key(CacheCounts::new(74, 26))
    );
    assert_ne!(
        cache_key(CacheCounts::new(74, 26)),
        cache_key(CacheCounts::new(75, 25))
    );
    // Tie edge around 74.49% ("74%") vs 74.51% ("75%") must invalidate cleanly.
    assert_ne!(
        cache_key(CacheCounts::new(7449, 2551)),
        cache_key(CacheCounts::new(7451, 2549))
    );

    // Waterfall hash quantizes to displayed 0.01 ms hundredths, collapsing sub-0.01 ms noise
    // while preserving genuine sub-0.1 ms stages (such as 0.04 ms vs 0.05 ms).
    let mk_wf = |paint_ms: f64, unattr_ms: f64| WaterfallData {
        stages: [0.21, 0.32, 0.04, 0.14, paint_ms, 0.42],
        unattr_ms,
        total_ms: 1.13 + paint_ms + unattr_ms,
        budget_ms: 16.67,
        budget_pct: 14,
        culprit_mask: [false; 7],
        has_data: true,
    };
    assert_eq!(
        hash_waterfall(&mk_wf(1.211, 0.0)),
        hash_waterfall(&mk_wf(1.214, 0.0))
    );
    assert_ne!(
        hash_waterfall(&mk_wf(1.214, 0.0)),
        hash_waterfall(&mk_wf(1.216, 0.0))
    );
    assert_ne!(
        hash_waterfall(&mk_wf(0.04, 0.0)),
        hash_waterfall(&mk_wf(0.05, 0.0))
    );
    assert_ne!(
        hash_waterfall(&mk_wf(1.20, 0.0)),
        hash_waterfall(&mk_wf(1.20, 0.04))
    );

    // Quantized span helper collapses sub-0.01 ms duration & sub-percent share jitter while
    // keeping sub-0.1 ms spans (40 us = 0.04 ms, 90 us = 0.09 ms) distinct and intact.
    let spans_a = [PerfSpanEntry::new("view.diff", 1_211)
        .with_stage("view")
        .with_share_pct(42.1)];
    let spans_b = [PerfSpanEntry::new("view.diff", 1_214)
        .with_stage("view")
        .with_share_pct(42.4)];
    let spans_c = [PerfSpanEntry::new("view.diff", 1_216)
        .with_stage("view")
        .with_share_pct(42.4)];
    assert_eq!(quantize_top_spans(&spans_a), quantize_top_spans(&spans_b));
    assert_ne!(quantize_top_spans(&spans_b), quantize_top_spans(&spans_c));
    let small_span = [PerfSpanEntry::new("poll.tick", 40)];
    let (small_q, small_len) = quantize_top_spans(&small_span);
    assert_eq!(small_len, 1);
    assert_eq!(small_q[0].duration_us, 40);

    // Hundredth-ms & half-pixel quantization boundaries.
    assert_eq!(quantize_hundredth_ms(0.04), 4);
    assert_eq!(quantize_hundredth_ms(1.214), 121);
    assert_eq!(quantize_hundredth_ms(1.216), 122);
    assert_eq!(quantize_half_px(180.12), quantize_half_px(180.24));
    assert_ne!(quantize_half_px(180.24), quantize_half_px(180.76));

    // Exact format_bytes_gauge_key matches format_bytes_gauge across unit boundaries & ties.
    let gauge_samples = [
        0u64,
        1,
        1023,
        1024,
        1535,
        1536,
        1_048_575,
        1_048_576,
        18_600_000,
        18_608_000,
        18_800_000,
        (1u64 << 30) - 1,
        1u64 << 30,
        (1u64 << 30) + 5_000_000,
        (1u64 << 30) + 25_000_000,
    ];
    for &a in &gauge_samples {
        for &b in &gauge_samples {
            let same_str = format_bytes_gauge(a) == format_bytes_gauge(b);
            let same_zero = (a == 0) == (b == 0);
            assert_eq!(
                same_str && same_zero,
                format_bytes_gauge_key(a) == format_bytes_gauge_key(b),
                "gauge key mismatch for {a} ({}) vs {b} ({})",
                format_bytes_gauge(a),
                format_bytes_gauge(b)
            );
        }
    }

    // QuantizedPrimaryMemory & gauge digests ignore sub-MB / sub-display byte jitter.
    let p_a = MemoryPoint {
        at_ms: 1_000.0,
        resident_bytes: Some(140 << 20),
        resident_peak_bytes: Some(152 << 20),
        anonymous_resident_bytes: Some(124 << 20),
        private_commit_bytes: Some(160 << 20),
        heap_live_bytes: Some(64 << 20),
        ..MemoryPoint::default()
    };
    let p_b = MemoryPoint {
        at_ms: 2_000.0,
        resident_bytes: Some((140 << 20) + 64 * 1024),
        resident_peak_bytes: Some((152 << 20) + 64 * 1024),
        anonymous_resident_bytes: Some((124 << 20) + 64 * 1024),
        private_commit_bytes: Some((160 << 20) + 64 * 1024),
        heap_live_bytes: Some((64 << 20) + 32 * 1024),
        ..MemoryPoint::default()
    };
    let p_c = MemoryPoint {
        resident_bytes: Some(142 << 20),
        anonymous_resident_bytes: Some(126 << 20),
        ..p_a
    };
    assert_eq!(
        QuantizedPrimaryMemory::from_primary(&primary_memory(&p_a, true)),
        QuantizedPrimaryMemory::from_primary(&primary_memory(&p_b, true)),
    );
    assert_ne!(
        QuantizedPrimaryMemory::from_primary(&primary_memory(&p_a, true)),
        QuantizedPrimaryMemory::from_primary(&primary_memory(&p_c, true)),
    );
    assert_eq!(
        hash_displayed_gauges(&[PerfByteGauge::new("gpu.logical", 18_600_000)]),
        hash_displayed_gauges(&[PerfByteGauge::new("gpu.logical", 18_608_000)]),
    );
    assert_ne!(
        hash_displayed_gauges(&[PerfByteGauge::new("gpu.logical", 18_600_000)]),
        hash_displayed_gauges(&[PerfByteGauge::new("gpu.logical", 18_800_000)]),
    );
}

#[test]
fn steady_1hz_publish_hits_stage_and_memory_memos_with_zero_shape_rev_bumps() {
    let base = launch_origin();
    let mut feed = PerfProcessFeed::manual().with_origin(base);
    // Warm up the 3-sample / 2-second RSS trend window before capturing the steady-state
    // baseline so `slope_present` is already `true` (`0.0 MB/s`) on the first render.
    assert!(feed.push_sample(mem_sample_bytes(base, 140 << 20, 64 << 20)));
    assert!(feed.push_sample(mem_sample_bytes(at_ms(base, 1_000), 140 << 20, 64 << 20)));
    assert!(feed.push_sample(mem_sample_bytes(at_ms(base, 2_000), 140 << 20, 64 << 20)));

    let mut panel = PerfPanelState::default()
        .with_origin(base)
        .with_layout(PerfLayout::BottomFull);
    let _out = panel.show(&mut feed, base, 0.0);
    push_drawn_with_cache(
        &panel,
        at_ms(base, 200),
        1,
        FrameStage::Paint,
        3.011,
        74,
        26,
    );
    panel.record_cache(0, CacheCounts::new(90, 10));
    let out1 = panel.poll_with_clock(&mut feed, at_ms(base, 400), 0.4, true);
    assert!(out1.changed);
    assert!(
        panel
            .snapshot()
            .unwrap()
            .process
            .slope_mb_per_sec()
            .is_some(),
        "3-sample / 2 s warmup must establish steady slope before baseline"
    );

    let mut rt = Runtime::new(
        MemoKeyHarness {
            panel,
            spans: vec![
                PerfSpanEntry::new("view.diff", 1_211)
                    .with_stage("view")
                    .with_share_pct(40.1),
            ],
            gauges: vec![PerfByteGauge::new("gpu.logical", 18_600_000)],
            viewport: None,
        },
        memo_key_view,
        (1_280.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(rune::memo::MemoVerifyMode::OFF);
    let sb0 = stage_col_builds();
    let mb0 = memory_col_builds();
    rt.frame(0.0);
    let sb1 = stage_col_builds();
    let mb1 = memory_col_builds();
    assert_eq!(sb1, sb0 + 1);
    assert_eq!(mb1, mb0 + 1);

    let obs = rt.state.panel.observer();
    let stage_revs_1 = obs.stage_shapes(PerfLayout::BottomFull).revs();
    let mem_revs_1 = obs.memory_shapes(PerfLayout::BottomFull).revs();
    let elems_1 = rt.elements();
    let stages_memo_1 = elem_by_key(&elems_1, "bf-stages").memo.clone();
    let mem_memo_1 = elem_by_key(&elems_1, "bf-memory").memo.clone();

    // Steady 1 Hz tick: proc_rev advances, at_ms advances, cache hits/misses double at the same
    // hit rate, stage duration drifts within 0.003 ms (same 0.01 ms bucket), and bytes jitter by
    // 32 KiB.
    assert!(feed.push_sample(mem_sample_bytes(
        at_ms(base, 3_000),
        (140 << 20) + 32 * 1024,
        (64 << 20) + 16 * 1024,
    )));
    push_drawn_with_cache(
        &rt.state.panel,
        at_ms(base, 1_400),
        2,
        FrameStage::Paint,
        3.014,
        148,
        52,
    );
    rt.state.panel.record_cache(0, CacheCounts::new(180, 20));
    let out2 = rt
        .state
        .panel
        .poll_with_clock(&mut feed, at_ms(base, 3_100), 3.1, true);
    assert!(out2.changed);
    rt.state.spans = vec![
        PerfSpanEntry::new("view.diff", 1_214)
            .with_stage("view")
            .with_share_pct(40.3),
    ];
    rt.state.gauges = vec![PerfByteGauge::new("gpu.logical", 18_604_000)];

    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        stage_col_builds(),
        sb1,
        "steady 1 Hz tick with identical 0.01 ms bucket & cache % must hit Stages memo"
    );
    assert_eq!(
        memory_col_builds(),
        mb1,
        "steady 1 Hz tick with monotonic proc_rev & sub-MB jitter must hit Memory memo"
    );
    assert_eq!(elem_by_key(&rt.elements(), "bf-stages").memo, stages_memo_1);
    assert_eq!(elem_by_key(&rt.elements(), "bf-memory").memo, mem_memo_1);
    assert_eq!(
        obs.stage_shapes(PerfLayout::BottomFull).revs(),
        stage_revs_1,
        "steady 1 Hz tick must not bump waterfall passive shape revisions"
    );
    assert_eq!(
        obs.memory_shapes(PerfLayout::BottomFull).revs(),
        mem_revs_1,
        "steady 1 Hz tick must not bump memory sparkline or composition bar revisions"
    );

    // Same steady tick under STRICT memo verification: STRICT intentionally re-executes the memo
    // closure to verify determinism, while memo identities stay identical and stale_memo_reuses
    // stays empty.
    rt.verify_memos(rune::memo::MemoVerifyMode::STRICT);
    assert!(feed.push_sample(mem_sample_bytes(
        at_ms(base, 4_000),
        (140 << 20) + 16 * 1024,
        (64 << 20) + 8 * 1024,
    )));
    push_drawn_with_cache(
        &rt.state.panel,
        at_ms(base, 2_600),
        3,
        FrameStage::Paint,
        3.012,
        222,
        78,
    );
    let _out3 = rt
        .state
        .panel
        .poll_with_clock(&mut feed, at_ms(base, 4_100), 4.1, true);
    rt.invalidate();
    rt.frame(2.0 / 60.0);
    assert!(rt.stale_memo_reuses().is_empty());
    let elems_strict = rt.elements();
    assert_eq!(
        elem_by_key(&elems_strict, "bf-stages").memo,
        stages_memo_1,
        "STRICT verification tick must remain a Stages memo hit"
    );
    assert_eq!(
        elem_by_key(&elems_strict, "bf-memory").memo,
        mem_memo_1,
        "STRICT verification tick must remain a Memory memo hit"
    );

    // Return to OFF and snapshot build counters after STRICT's verification probe before asserting
    // exact +1 invalidation deltas on a genuine value change.
    rt.verify_memos(rune::memo::MemoVerifyMode::OFF);
    let sb_pre_change = stage_col_builds();
    let mb_pre_change = memory_col_builds();
    assert!(feed.push_sample(mem_sample(at_ms(base, 5_200), 184, 96)));
    push_drawn_with_cache(
        &rt.state.panel,
        at_ms(base, 5_100),
        4,
        FrameStage::Paint,
        9.40,
        95,
        5,
    );
    let _out4 = rt
        .state
        .panel
        .poll_with_clock(&mut feed, at_ms(base, 5_300), 5.3, true);
    rt.invalidate();
    rt.frame(3.0 / 60.0);
    assert_eq!(stage_col_builds(), sb_pre_change + 1);
    assert_eq!(memory_col_builds(), mb_pre_change + 1);
    let stage_revs_2 = obs.stage_shapes(PerfLayout::BottomFull).revs();
    let mem_revs_2 = obs.memory_shapes(PerfLayout::BottomFull).revs();
    assert!(
        stage_revs_2.0[4] > stage_revs_1.0[4],
        "Paint stage segment rev must bump when duration shifts"
    );
    assert!(
        mem_revs_2.0 > mem_revs_1.0,
        "Memory sparkline rev must bump when curve geometry changes"
    );
    assert!(
        mem_revs_2.1 > mem_revs_1.1,
        "Memory composition bar rev must bump when heap/primary ratio changes"
    );
    rt.state.panel.close();
}

#[test]
fn passive_shapes_refresh_normalized_fractions_on_resize_with_equal_pixel_width() {
    let panel = PerfPanelState::default().with_layout(PerfLayout::BottomFull);
    let obs = panel.observer();
    let theme = PerfTheme::dark();

    // Composition bar: 50% of 199.5 pt (~99 pt) vs 40% of 249.5 pt (~99 pt) have the same
    // quantized pixel width, yet resizing MUST refresh stored `heap_frac` and bump `comp_rev`.
    let mem_shapes = obs.memory_shapes(PerfLayout::BottomFull);
    mem_shapes.sync_comp_bar(Some(0.50), false, quantize_half_px(199.5), theme);
    let (_, comp_rev_1) = mem_shapes.revs();
    assert!((mem_shapes.comp_heap_frac().unwrap() - 0.50).abs() < 1e-6);

    mem_shapes.sync_comp_bar(Some(0.40), false, quantize_half_px(249.5), theme);
    let (_, comp_rev_2) = mem_shapes.revs();
    assert_eq!(
        comp_rev_2,
        comp_rev_1 + 1,
        "resizing bar with equal pixel width must still bump comp_rev"
    );
    assert!(
        (mem_shapes.comp_heap_frac().unwrap() - 0.40).abs() < 1e-6,
        "stored composition fraction must refresh from 0.50 to 0.40"
    );

    // Waterfall segment & hairline: 50% of 200 pt (100 pt) vs 40% of 250 pt (100 pt) must refresh
    // stored normalized `width_frac` / `line_frac` and bump passive revisions.
    let stage_shapes = obs.stage_shapes(PerfLayout::BottomFull);
    let wf_half = WaterfallData {
        stages: [5.75, 0.0, 0.0, 0.0, 0.0, 0.0],
        unattr_ms: 0.0,
        total_ms: 5.75,
        budget_ms: 10.0,
        budget_pct: 58,
        culprit_mask: [false; 7],
        has_data: true,
    };
    let qwf_half = QuantizedWaterfall::from_waterfall(&wf_half);
    let q_wf_half = qwf_half.to_display_waterfall();
    stage_shapes.sync(
        &wf_half,
        &qwf_half,
        &q_wf_half,
        quantize_half_px(200.0),
        &theme,
    );
    let (seg_revs_1, _, hair_rev_1) = stage_shapes.revs();
    let (_, w_frac_1) = stage_shapes.segment_fracs(0).unwrap();
    let hair_frac_1 = stage_shapes.hairline_frac().unwrap();

    let wf_40 = WaterfallData {
        stages: [4.60, 0.0, 0.0, 0.0, 0.0, 0.0],
        unattr_ms: 0.0,
        total_ms: 4.60,
        budget_ms: 10.0,
        budget_pct: 46,
        culprit_mask: [false; 7],
        has_data: true,
    };
    let qwf_40 = QuantizedWaterfall::from_waterfall(&wf_40);
    let q_wf_40 = qwf_40.to_display_waterfall();
    stage_shapes.sync(&wf_40, &qwf_40, &q_wf_40, quantize_half_px(250.0), &theme);
    let (seg_revs_2, _, hair_rev_2) = stage_shapes.revs();
    let (_, w_frac_2) = stage_shapes.segment_fracs(0).unwrap();
    let hair_frac_2 = stage_shapes.hairline_frac().unwrap();
    assert_eq!(
        seg_revs_2[0],
        seg_revs_1[0] + 1,
        "resizing track with equal pixel bar width must still bump segment rev"
    );
    assert!(
        (w_frac_1 - 0.50).abs() < 1e-3 && (w_frac_2 - 0.40).abs() < 1e-3,
        "segment width_frac must update 0.50 -> 0.40, got {w_frac_1} -> {w_frac_2}"
    );
    assert_eq!(
        hair_rev_2,
        hair_rev_1 + 1,
        "resizing track must bump hairline rev even when normalized budget frac is unchanged"
    );
    assert!((hair_frac_1 - hair_frac_2).abs() < 1e-6);

    // BottomFull and RightFull slots on one observer never clobber each other.
    let right_stage = obs.stage_shapes(PerfLayout::RightFull);
    assert_eq!(right_stage.revs().0[0], 0);
    let right_mem = obs.memory_shapes(PerfLayout::RightFull);
    assert_eq!(right_mem.revs(), (0, 0));
}

#[test]
fn sub_tenth_stage_durations_preserve_text_tooltips_and_passive_sparkline_splicing() {
    let mk_snap = |early_mb: u64, heap_mb: i64| {
        let mut s = PanelSnapshot::default();
        s.window.latency.mean_ms = Some(0.08);
        s.window.mean_stages = Some(StageBreakdown {
            group_ms: [
                ("host", 0.04),
                ("view", 0.04),
                ("layout", 0.0),
                ("text", 0.0),
                ("paint", 0.0),
                ("encodeSubmit", 0.0),
                ("pacing", 0.0),
                ("other", 0.0),
            ],
        });
        s.process.status = ProcessStatus::Available;
        s.process.samples = vec![
            MemoryPoint {
                at_ms: 0.0,
                resident_bytes: Some(early_mb << 20),
                anonymous_resident_bytes: Some(early_mb << 20),
                heap_live_bytes: Some(64 << 20),
                ..MemoryPoint::default()
            },
            MemoryPoint {
                at_ms: 1_000.0,
                resident_bytes: Some(140 << 20),
                anonymous_resident_bytes: Some(140 << 20),
                heap_live_bytes: Some(heap_mb << 20),
                ..MemoryPoint::default()
            },
        ];
        Rc::new(s)
    };

    let mut panel = PerfPanelState::default().with_layout(PerfLayout::BottomFull);
    panel.install_seeded(mk_snap(120, 64));
    let mut rt = Runtime::new(
        MemoKeyHarness {
            panel,
            spans: Vec::new(),
            gauges: Vec::new(),
            viewport: None,
        },
        memo_key_view,
        (1_280.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(rune::memo::MemoVerifyMode::OFF);
    let mb0 = memory_col_builds();
    rt.frame(0.0);
    let mb1 = memory_col_builds();
    assert_eq!(mb1, mb0 + 1);
    let obs = rt.state.panel.observer();
    let (spark_r1, comp_r1) = obs.memory_shapes(PerfLayout::BottomFull).revs();

    // Verify 0.04 ms stages stay visible in tooltips and advance sequentially without overlapping.
    let elems_0 = rt.elements();
    let shdr_tip = elem_by_key(&elems_0, "bf-shdr-l")
        .help
        .as_deref()
        .expect("bf-shdr-l tooltip");
    assert!(
        shdr_tip.contains("Runtime: 0.04 ms") && shdr_tip.contains("View: 0.04 ms"),
        "0.04 ms stages must be preserved in waterfall tooltip: {shdr_tip:?}"
    );
    let (l0, w0) = obs
        .stage_shapes(PerfLayout::BottomFull)
        .segment_fracs(0)
        .unwrap();
    let (l1, w1) = obs
        .stage_shapes(PerfLayout::BottomFull)
        .segment_fracs(1)
        .unwrap();
    assert!(
        w0 > 0.0 && w1 > 0.0 && l1 > l0,
        "0.04 ms bars must advance sequentially"
    );

    // Mutate only the earlier sample (120 MB -> 160 MB) while latest stays 140 MB / 64 MB:
    // MemoryColKey hits (zero El rebuild) while spark_rev bumps passively in place.
    rt.state.panel.install_seeded(mk_snap(160, 64));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(memory_col_builds(), mb1);
    let (spark_r2, comp_r2) = obs.memory_shapes(PerfLayout::BottomFull).revs();
    assert_eq!(spark_r2, spark_r1 + 1, "spark_rev must bump passively");
    assert_eq!(comp_r2, comp_r1, "comp_rev must stay unchanged");

    // Verify #6549 invariants: multiline cache/stage tooltips and required_stages_h geometry.
    assert!(required_stages_h(2) > required_stages_h(1));
    assert!(required_stages_h(1) > required_stages_h(0));
    let elems = rt.elements();
    for key in ["bf-cm", "bf-cp", "bf-ca", "bf-mspark-tray", "bf-msplit"] {
        let tip = elem_by_key(&elems, key)
            .help
            .as_deref()
            .unwrap_or_else(|| panic!("missing tooltip on {key}"));
        assert!(tip.contains('\n'), "tooltip on {key} must be multiline");
        for line in tip.lines() {
            assert!(
                line.chars().count() <= 72,
                "line too long on {key}: {line:?}"
            );
        }
    }
    rt.state.panel.close();
}
