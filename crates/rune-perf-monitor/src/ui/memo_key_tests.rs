//! Unit and headless-runtime tests verifying quantized `StageColKey` / `MemoryColKey` memo hits
//! across steady 1 Hz ticks and passive `El::shape_with_rev` revision stability across all 5 HUD
//! vector shapes.

use std::rc::Rc;
use std::time::Duration;

use rune::time::Instant;
use rune::{Cx, El, Env, FrameCacheCounts, FrameOutcome, FrameStage, Runtime, StageBoundary, col};

use super::super::memory_section::{
    QuantizedPrimaryMemory, hash_displayed_gauges, memory_col_builds,
};
use super::super::stage_section::{
    cache_key, hash_waterfall, quantize_half_px, quantize_tenth_ms, quantize_top_spans,
    required_stages_h, stage_col_builds,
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
    obs.observe_stage_parts_for_test(at, stage, StageBoundary::Begin, Some(seq));
    obs.observe_stage_parts_for_test(at + dur, stage, StageBoundary::End, Some(seq));
    obs.observe_encoded_parts_for_test(
        at + dur,
        seq,
        FrameOutcome::Drawn,
        Some(work_ms * 0.7),
        Some(work_ms * 0.3),
        Some(Duration::from_millis(2)),
        Some(FrameCacheCounts {
            memo_hits,
            memo_misses,
            paint_hits: memo_hits,
            paint_misses: memo_misses,
        }),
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

    // Waterfall hash quantizes to 0.1 ms tenths and ignores sub-tenth float drift.
    let mk_wf = |paint_ms: f64, unattr_ms: f64| WaterfallData {
        stages: [0.21, 0.32, 0.11, 0.14, paint_ms, 0.42],
        unattr_ms,
        total_ms: 1.20 + paint_ms + unattr_ms,
        budget_ms: 16.67,
        budget_pct: 14,
        culprit_mask: [false; 7],
        has_data: true,
    };
    assert_eq!(
        hash_waterfall(&mk_wf(1.21, 0.0)),
        hash_waterfall(&mk_wf(1.24, 0.0))
    );
    assert_ne!(
        hash_waterfall(&mk_wf(1.24, 0.0)),
        hash_waterfall(&mk_wf(1.26, 0.0))
    );
    assert_ne!(
        hash_waterfall(&mk_wf(1.20, 0.0)),
        hash_waterfall(&mk_wf(1.20, 0.04))
    );

    // Quantized span helper collapses sub-tenth duration & sub-percent share jitter.
    let spans_a = [PerfSpanEntry::new("view.diff", 1_210)
        .with_stage("view")
        .with_share_pct(42.1)];
    let spans_b = [PerfSpanEntry::new("view.diff", 1_240)
        .with_stage("view")
        .with_share_pct(42.4)];
    let spans_c = [PerfSpanEntry::new("view.diff", 1_260)
        .with_stage("view")
        .with_share_pct(42.4)];
    assert_eq!(quantize_top_spans(&spans_a), quantize_top_spans(&spans_b));
    assert_ne!(quantize_top_spans(&spans_b), quantize_top_spans(&spans_c));

    // Half-pixel quantization & tenth-ms boundaries.
    assert_eq!(quantize_tenth_ms(1.24), 12);
    assert_eq!(quantize_tenth_ms(1.26), 13);
    assert_eq!(quantize_half_px(180.12), quantize_half_px(180.24));
    assert_ne!(quantize_half_px(180.24), quantize_half_px(180.76));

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
    assert!(feed.push_sample(mem_sample_bytes(base, 140 << 20, 64 << 20)));
    assert!(feed.push_sample(mem_sample_bytes(at_ms(base, 1_000), 140 << 20, 64 << 20)));

    let mut panel = PerfPanelState::default()
        .with_origin(base)
        .with_layout(PerfLayout::BottomFull);
    let _out = panel.show(&mut feed, base, 0.0);
    push_drawn_with_cache(&panel, at_ms(base, 200), 1, FrameStage::Paint, 3.01, 74, 26);
    panel.record_cache(0, CacheCounts::new(90, 10));
    let out1 = panel.poll_with_clock(&mut feed, at_ms(base, 400), 0.4, true);
    assert!(out1.changed);

    let mut rt = Runtime::new(
        MemoKeyHarness {
            panel,
            spans: vec![
                PerfSpanEntry::new("view.diff", 1_210)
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
    let stage_revs_1 = obs.stage_shapes().revs();
    let mem_revs_1 = obs.memory_shapes().revs();
    let elems_1 = rt.elements();
    let stages_memo_1 = elem_by_key(&elems_1, "bf-stages").memo.clone();
    let mem_memo_1 = elem_by_key(&elems_1, "bf-memory").memo.clone();

    // Steady 1 Hz tick: proc_rev advances, at_ms advances, cache hits/misses double at the same
    // hit rate, stage duration drifts by 0.02 ms (same 0.1 ms tenth), and bytes jitter by 32 KiB.
    assert!(feed.push_sample(mem_sample_bytes(
        at_ms(base, 2_000),
        (140 << 20) + 32 * 1024,
        (64 << 20) + 16 * 1024,
    )));
    push_drawn_with_cache(
        &rt.state.panel,
        at_ms(base, 1_400),
        2,
        FrameStage::Paint,
        3.03,
        148,
        52,
    );
    rt.state.panel.record_cache(0, CacheCounts::new(180, 20));
    let out2 = rt
        .state
        .panel
        .poll_with_clock(&mut feed, at_ms(base, 2_100), 2.1, true);
    assert!(out2.changed);
    rt.state.spans = vec![
        PerfSpanEntry::new("view.diff", 1_230)
            .with_stage("view")
            .with_share_pct(40.3),
    ];
    rt.state.gauges = vec![PerfByteGauge::new("gpu.logical", 18_604_000)];

    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        stage_col_builds(),
        sb1,
        "steady 1 Hz tick with identical tenths & cache % must hit Stages memo"
    );
    assert_eq!(
        memory_col_builds(),
        mb1,
        "steady 1 Hz tick with monotonic proc_rev & sub-MB jitter must hit Memory memo"
    );
    assert_eq!(elem_by_key(&rt.elements(), "bf-stages").memo, stages_memo_1);
    assert_eq!(elem_by_key(&rt.elements(), "bf-memory").memo, mem_memo_1);
    assert_eq!(
        obs.stage_shapes().revs(),
        stage_revs_1,
        "steady 1 Hz tick must not bump waterfall passive shape revisions"
    );
    assert_eq!(
        obs.memory_shapes().revs(),
        mem_revs_1,
        "steady 1 Hz tick must not bump memory sparkline or composition bar revisions"
    );

    // Same steady tick under STRICT memo verification confirms zero stale reuse.
    rt.verify_memos(rune::memo::MemoVerifyMode::STRICT);
    assert!(feed.push_sample(mem_sample_bytes(
        at_ms(base, 3_000),
        (140 << 20) + 16 * 1024,
        (64 << 20) + 8 * 1024,
    )));
    push_drawn_with_cache(
        &rt.state.panel,
        at_ms(base, 2_600),
        3,
        FrameStage::Paint,
        3.02,
        222,
        78,
    );
    let _out3 = rt
        .state
        .panel
        .poll_with_clock(&mut feed, at_ms(base, 3_100), 3.1, true);
    rt.invalidate();
    rt.frame(2.0 / 60.0);
    assert!(rt.stale_memo_reuses().is_empty());

    // Actual 0.1 ms stage change + 1% cache rate change + primary MB change DO invalidate & bump.
    rt.verify_memos(rune::memo::MemoVerifyMode::OFF);
    assert!(feed.push_sample(mem_sample(at_ms(base, 4_200), 184, 96)));
    push_drawn_with_cache(
        &rt.state.panel,
        at_ms(base, 4_100),
        4,
        FrameStage::Paint,
        9.40,
        95,
        5,
    );
    let _out4 = rt
        .state
        .panel
        .poll_with_clock(&mut feed, at_ms(base, 4_300), 4.3, true);
    rt.invalidate();
    rt.frame(3.0 / 60.0);
    assert_eq!(stage_col_builds(), sb1 + 1);
    assert_eq!(memory_col_builds(), mb1 + 1);
    let stage_revs_2 = obs.stage_shapes().revs();
    let mem_revs_2 = obs.memory_shapes().revs();
    assert!(
        stage_revs_2.0[4] > stage_revs_1.0[4],
        "Paint stage segment rev must bump when duration shifts by > 0.1 ms"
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
fn passive_sparkline_updates_on_early_sample_edit_without_rebuilding_memory_column() {
    let mk_snap = |early_mb: u64, heap_mb: i64| {
        let mut s = PanelSnapshot::default();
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
    let (spark_r1, comp_r1) = obs.memory_shapes().revs();

    // Mutate only the earlier sample (120 MB -> 160 MB) while latest stays 140 MB / 64 MB:
    // MemoryColKey hits (zero El rebuild) while spark_rev bumps passively in place.
    rt.state.panel.install_seeded(mk_snap(160, 64));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(memory_col_builds(), mb1);
    let (spark_r2, comp_r2) = obs.memory_shapes().revs();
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
