//! Unit tests for GPU workload telemetry, async `gpu_us` backfill, `fastPaths.damage` summary
//! serialization, and `ExportMeta` + `GpuMeta` JSON round-trip in `rune.perf.v1`.

use std::sync::Arc;
use std::time::Duration;

use rune::time::Instant;
use rune::{FrameObservation, FrameOutcome};

use crate::export_ring::{EXPORT_FLAG_HAS_GPU_STATS, EXPORT_FLAG_SATURATED, ExportFrameParts};
use crate::export_tests::{Json, JsonParser};
use crate::spans::{EXPORT_TOP_SPANS, HostSpanEntry};
use crate::stages::EXPORT_STAGE_COUNT;
use crate::{
    CompletedGpuTime, Control, DamageFastPathSnapshot, ExportFrame, ExportMeta, FrameFastPaths,
    FrameGpuStats, GpuMeta, MonitorConfig, RemountBlockerCounts, RemountFastPathSnapshot,
    WindowMonitor,
};

fn t(base: Instant, us: u64) -> Instant {
    base + Duration::from_micros(us)
}

#[test]
fn export_frame_packs_gpu_stats_and_backfill_within_184_byte_lock() {
    assert!(std::mem::size_of::<ExportFrame>() <= 184);

    let mut frame = ExportFrame::from_parts(ExportFrameParts {
        seq: 7,
        at_us: 10_000,
        outcome: FrameOutcome::Drawn,
        work_us: Some(2_500),
        pacing_us: 100,
        input_to_frame_us: None,
        poll_count: 1,
        flags: EXPORT_FLAG_HAS_GPU_STATS,
        ui_alloc_bytes: 0,
        ui_alloc_count: 0,
        ui_net_alloc_bytes: 0,
        stages_us: [0; EXPORT_STAGE_COUNT],
        host_spans: [HostSpanEntry::default(); EXPORT_TOP_SPANS],
        host_span_len: 0,
        omitted_host_us: 0,
        runtime_uninstrumented_us: 0,
        top_system_idx: 0,
        top_system_us: 0,
        gpu_us: None,
        draw_calls: 42,
        render_passes: 4,
        damage_pct: Some(19),
        exec_path: crate::FrameExecPath::Unknown,
        whole_why_idx: 0,
        paint_passes: 1,
        pacing_code: crate::FramePacingCode::Unknown,
        present_wait_us: None,
        present_dt_us: None,
        target_lag_us: None,
    });
    assert!(frame.has_gpu_stats());
    assert_eq!(frame.gpu_us(), None);
    assert_eq!(frame.draw_calls(), Some(42));
    assert_eq!(frame.render_passes(), Some(4));
    assert_eq!(frame.damage_pct(), Some(19));
    assert!(!frame.is_saturated());

    // Async backfill populates 24-bit gpu_us without disturbing other fields.
    frame.set_gpu_us(1_850);
    assert_eq!(frame.gpu_us(), Some(1_850));
    assert!(!frame.is_saturated());

    // Saturating gpu_us above 24-bit max sets EXPORT_FLAG_SATURATED without colliding with None.
    frame.set_gpu_us(0x0100_0000);
    assert_eq!(frame.gpu_us(), Some(0x00FF_FFFE));
    assert!(frame.is_saturated());
    assert_ne!(frame.flags & EXPORT_FLAG_SATURATED, 0);
}

#[test]
fn async_gpu_time_backfills_exact_seq_and_exports_20_columns_and_gpu_summary() {
    let base = rune::time::now();
    let mut mon = WindowMonitor::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        export_capacity: 32,
        ..Default::default()
    })
    .unwrap();
    mon.set_visible(true);
    mon.set_export_recording(true);

    // Frame 1 (partial damage), Frame 2 (spike whole frame), Frame 3 (still in-flight on GPU).
    mon.observe_encoded_with_gpu(
        t(base, 1_000),
        1,
        FrameOutcome::Drawn,
        Some(1.0),
        Some(0.5),
        None,
        None,
        Some(FrameGpuStats::new(None, 18, 2, 14, None)),
    );
    mon.observe_encoded_with_gpu(
        t(base, 17_000),
        2,
        FrameOutcome::Drawn,
        Some(4.5),
        Some(2.0),
        None,
        None,
        Some(FrameGpuStats::new(
            None,
            95,
            5,
            100,
            Some("most of it changed"),
        )),
    );
    mon.observe_encoded_with_gpu(
        t(base, 33_000),
        3,
        FrameOutcome::Drawn,
        Some(1.1),
        Some(0.4),
        None,
        None,
        Some(FrameGpuStats::new(None, 12, 1, 6, None)),
    );

    // Async timestamp completions arrive 2 frames later for seq 1 and seq 2; seq 3 remains None.
    mon.observe(FrameObservation::GpuTime(CompletedGpuTime {
        seq: 1,
        gpu_us: 820,
    }));
    mon.observe(FrameObservation::GpuTime(CompletedGpuTime {
        seq: 2,
        gpu_us: 3_450,
    }));

    let raw = mon
        .capture_export_at(t(base, 34_000), ExportMeta::default(), None, "off")
        .to_json_string();
    let parsed = JsonParser::parse(&raw).expect("valid RFC 8259 JSON");

    // Columnar frames header expanded to 20 columns with trailing GPU metrics.
    let cols: Vec<&str> = parsed
        .get("frames")
        .get("cols")
        .as_arr()
        .iter()
        .map(Json::as_str)
        .collect();
    assert_eq!(cols.len(), 27);
    assert_eq!(
        &cols[16..20],
        &["gpuUs", "drawCalls", "renderPasses", "damagePct"]
    );
    assert_eq!(
        &cols[20..],
        &[
            "path",
            "wholeWhy",
            "paintPasses",
            "pacing",
            "presentWaitUs",
            "presentDtUs",
            "targetLagUs"
        ]
    );

    let rows = parsed.get("frames").get("rows").as_arr();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].as_arr()[16].as_f64(), 820.0);
    assert_eq!(rows[0].as_arr()[17].as_f64(), 18.0);
    assert_eq!(rows[0].as_arr()[18].as_f64(), 2.0);
    assert_eq!(rows[0].as_arr()[19].as_f64(), 14.0);

    assert_eq!(rows[1].as_arr()[16].as_f64(), 3_450.0);
    assert_eq!(rows[1].as_arr()[17].as_f64(), 95.0);
    assert_eq!(rows[1].as_arr()[18].as_f64(), 5.0);
    assert_eq!(rows[1].as_arr()[19].as_f64(), 100.0);

    // In-flight seq 3 keeps gpuUs: null while preserving drawCalls/renderPasses/damagePct.
    assert_eq!(rows[2].as_arr()[16], Json::Null);
    assert_eq!(rows[2].as_arr()[17].as_f64(), 12.0);
    assert_eq!(rows[2].as_arr()[18].as_f64(), 1.0);
    assert_eq!(rows[2].as_arr()[19].as_f64(), 6.0);

    // Summary GPU timing block aggregates the 2 completed samples.
    let gpu_sum = parsed.get("summary").get("gpu");
    assert_eq!(gpu_sum.get("samples").as_f64(), 2.0);
    assert_eq!(gpu_sum.get("meanMs").as_f64(), 2.135);
    assert_eq!(gpu_sum.get("p50Ms").as_f64(), 0.82);
    assert_eq!(gpu_sum.get("p95Ms").as_f64(), 3.45);
    assert_eq!(gpu_sum.get("maxMs").as_f64(), 3.45);

    // Breach spike seq 2 also received backfilled gpuMs and GPU workload fields.
    let spikes = parsed.get("spikes").as_arr();
    assert_eq!(spikes.len(), 1);
    assert_eq!(spikes[0].get("seq").as_f64(), 2.0);
    assert_eq!(spikes[0].get("gpuMs").as_f64(), 3.45);
    assert_eq!(spikes[0].get("drawCalls").as_f64(), 95.0);
    assert_eq!(spikes[0].get("renderPasses").as_f64(), 5.0);
    assert_eq!(spikes[0].get("damagePct").as_f64(), 100.0);
}

#[test]
fn fast_paths_damage_summary_serializes_deltas_rates_and_whole_reasons() {
    let base = rune::time::now();
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    mon.set_export_recording(true);

    let rem = RemountFastPathSnapshot::new(77, 10, RemountBlockerCounts::default());
    let mut dmg = DamageFastPathSnapshot::new().with_producer(99);
    // Pre-existing baseline counts before observation started.
    dmg.record_frame(100, Some("first"));
    dmg.record_frame(10, None);

    // Sample 1 seeds the baseline.
    let fp1 = FrameFastPaths::new(1, 1, rem, None).with_damage(Some(dmg));
    mon.observe(FrameObservation::FastPaths(&fp1));
    mon.observe_encoded_with_gpu(
        t(base, 1_000),
        1,
        FrameOutcome::Drawn,
        Some(1.0),
        Some(0.5),
        None,
        None,
        None,
    );

    // Advance by 8 frames: 2 partial (10%, 30%) + 6 whole ("most of it changed", "many changed", "surface forces whole", "layer", "unfocused", "drag resize sync").
    dmg.record_frame(10, None);
    dmg.record_frame(30, None);
    dmg.record_frame(100, Some("most of it changed"));
    dmg.record_frame(100, Some("many changed"));
    dmg.record_frame(100, Some("surface forces whole"));
    dmg.record_frame(100, Some("layer"));
    dmg.record_frame(100, Some("unfocused"));
    dmg.record_frame(100, Some("drag resize sync"));

    let fp2 = FrameFastPaths::new(1, 2, rem, None).with_damage(Some(dmg));
    mon.observe(FrameObservation::FastPaths(&fp2));
    mon.observe_encoded_with_gpu(
        t(base, 2_000),
        2,
        FrameOutcome::Drawn,
        Some(1.0),
        Some(0.5),
        None,
        None,
        None,
    );

    // Freeze pins the report so later observations do not drift it.
    mon.control(Control::Freeze, t(base, 2_500));
    dmg.record_frame(100, Some("image"));
    let fp3 = FrameFastPaths::new(1, 3, rem, None).with_damage(Some(dmg));
    mon.observe(FrameObservation::FastPaths(&fp3));

    let raw = mon
        .capture_export_at(t(base, 3_000), ExportMeta::default(), None, "off")
        .to_json_string();
    let parsed = JsonParser::parse(&raw).expect("valid JSON");
    let dmg_j = parsed.get("fastPaths").get("damage");
    assert_eq!(dmg_j.get("observedSamples").as_f64(), 2.0);
    assert_eq!(dmg_j.get("intervalResets").as_f64(), 0.0);
    assert_eq!(dmg_j.get("partialFrames").as_f64(), 2.0);
    assert_eq!(dmg_j.get("wholeFrames").as_f64(), 6.0);
    assert_eq!(dmg_j.get("totalFrames").as_f64(), 8.0);
    assert!((dmg_j.get("partialRate").as_f64() - (2.0 / 8.0)).abs() < 1e-9);
    // (10 + 30 + 6 * 100) / 8 = 640 / 8 = 80
    assert!((dmg_j.get("meanDamagePct").as_f64() - 80.0).abs() < 1e-9);

    let reasons = dmg_j.get("wholeReasons");
    assert_eq!(reasons.get("mostChanged").as_f64(), 1.0);
    assert_eq!(reasons.get("manyChanged").as_f64(), 1.0);
    assert_eq!(reasons.get("surfaceForcesWhole").as_f64(), 1.0);
    assert_eq!(reasons.get("reordered").as_f64(), 0.0);
    assert_eq!(reasons.get("layerOrEffect").as_f64(), 1.0);
    assert_eq!(reasons.get("keptBehindOrInit").as_f64(), 0.0);
    assert_eq!(reasons.get("glyphAtlas").as_f64(), 0.0);
    assert_eq!(reasons.get("image").as_f64(), 0.0);
    assert_eq!(reasons.get("retainedPose").as_f64(), 0.0);
    assert_eq!(reasons.get("unfocusedGate").as_f64(), 1.0);
    assert_eq!(reasons.get("damageGate").as_f64(), 0.0);
    assert_eq!(reasons.get("tbdrArea").as_f64(), 0.0);
    assert_eq!(reasons.get("tbdrSize").as_f64(), 0.0);
    assert_eq!(reasons.get("scrollFallback").as_f64(), 0.0);
    assert_eq!(reasons.get("dragResize").as_f64(), 1.0);
    assert_eq!(reasons.get("other").as_f64(), 0.0);
}

#[test]
fn export_meta_and_gpu_meta_json_round_trip_and_optional_omission() {
    let base = rune::time::now();
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    // Hidden monitor allocates zero GPU metadata bytes and omits meta.gpu cleanly.
    let without_gpu = mon
        .capture_export_at(base, ExportMeta::default(), None, "off")
        .to_json_string();
    let parsed_no_gpu = JsonParser::parse(&without_gpu).expect("valid JSON");
    assert!(!parsed_no_gpu.get("meta").as_obj().contains_key("gpu"));

    mon.set_visible(true);
    let gpu = GpuMeta {
        adapter_name: Arc::from("NVIDIA GeForce RTX \"4090\" \\ DirectX"),
        vendor_id: 0x10DE,
        device_id: 0x2684,
        backend: "dx12",
        driver: Arc::from("32.0.15.6636"),
        driver_info: Arc::from("NVIDIA\tWDDM 3.2"),
        surface_format: Arc::from("Bgra8UnormSrgb"),
        present_mode: "Mailbox",
        frame_latency: 2,
        forces_whole_frames: true,
    };
    mon.observe(FrameObservation::GpuMeta(&gpu));

    let meta = ExportMeta {
        app: "rune-bench",
        app_version: "1.2.3",
        channel: "dev",
        os: "windows",
        arch: "x86_64",
        route_kind: "session",
        window_kind: "main",
        theme: "dark",
        exported_at_ms: Some(1_796_474_096_789),
        display_hz: Some(144.0),
        scale_factor: 1.5,
        viewport: [2560, 1440],
        window_count: 2,
        tab_count: 5,
        running_plugin_count: 1,
        server_count: 3,
        ..Default::default()
    };

    let exp = mon.capture_export_at(base, meta, None, "active");
    assert_eq!(exp.gpu_meta(), Some(&gpu));

    let raw = exp.to_json_string();
    let parsed = JsonParser::parse(&raw).expect("valid RFC 8259 JSON");
    let m = parsed.get("meta");
    assert_eq!(m.get("app").as_str(), "rune-bench");
    assert_eq!(m.get("appVersion").as_str(), "1.2.3");
    assert_eq!(m.get("channel").as_str(), "dev");
    assert_eq!(m.get("os").as_str(), "windows");
    assert_eq!(m.get("arch").as_str(), "x86_64");
    assert_eq!(m.get("routeKind").as_str(), "session");
    assert_eq!(m.get("windowKind").as_str(), "main");
    assert_eq!(m.get("theme").as_str(), "dark");
    assert_eq!(m.get("displayHz").as_f64(), 144.0);
    assert_eq!(m.get("scaleFactor").as_f64(), 1.5);
    assert_eq!(m.get("viewport").as_arr()[0].as_f64(), 2560.0);
    assert_eq!(m.get("viewport").as_arr()[1].as_f64(), 1440.0);
    assert_eq!(m.get("windowCount").as_f64(), 2.0);
    assert_eq!(m.get("tabCount").as_f64(), 5.0);
    assert_eq!(m.get("runningPluginCount").as_f64(), 1.0);
    assert_eq!(m.get("serverCount").as_f64(), 3.0);

    let g = m.get("gpu");
    assert_eq!(
        g.get("adapterName").as_str(),
        "NVIDIA GeForce RTX \"4090\" \\ DirectX"
    );
    assert_eq!(g.get("vendorId").as_f64(), f64::from(0x10DEu32));
    assert_eq!(g.get("deviceId").as_f64(), f64::from(0x2684u32));
    assert_eq!(g.get("backend").as_str(), "dx12");
    assert_eq!(g.get("driver").as_str(), "32.0.15.6636");
    assert_eq!(g.get("driverInfo").as_str(), "NVIDIA\tWDDM 3.2");
    assert_eq!(g.get("surfaceFormat").as_str(), "Bgra8UnormSrgb");
    assert_eq!(g.get("presentMode").as_str(), "Mailbox");
    assert_eq!(g.get("frameLatency").as_f64(), 2.0);
    assert!(g.get("forcesWholeFrames").as_bool());

    // Builder override works symmetrically (`with_gpu_meta` / `set_gpu_meta`).
    let mut override_gpu = gpu.clone();
    override_gpu.forces_whole_frames = false;
    override_gpu.backend = "metal";
    let overridden = exp.with_gpu_meta(override_gpu);
    let parsed2 = JsonParser::parse(&overridden.to_json_string()).expect("valid JSON");
    assert_eq!(
        parsed2.get("meta").get("gpu").get("backend").as_str(),
        "metal"
    );
    assert!(
        !parsed2
            .get("meta")
            .get("gpu")
            .get("forcesWholeFrames")
            .as_bool()
    );
}

#[test]
fn active_frame_scope_delivers_gpu_meta_same_frame_and_async_gpu_time_through_observation_pipeline()
{
    use std::cell::RefCell;
    use std::rc::Rc;

    use rune_present::timing::encoded::FrameReports;
    use rune_present::timing::stage::{
        FrameStage, HostObservability, ObservationRegistration, StageGuard, WindowObservability,
    };

    let mon = Rc::new(RefCell::new(
        WindowMonitor::new(MonitorConfig {
            work_budget: Duration::from_millis(5),
            export_capacity: 32,
            ..Default::default()
        })
        .unwrap(),
    ));
    let gate = mon.borrow().gate();
    let mon_cb = Rc::clone(&mon);

    let obs = HostObservability::new(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate,
                hook: Box::new(move |ev| mon_cb.borrow_mut().observe(ev)),
            }),
            ..Default::default()
        },
        Some("main"),
    );
    let mut reports = FrameReports::with_observability(
        None,
        obs.wants_stages(),
        obs.observation_slot(),
        Some("main"),
    );

    mon.borrow_mut().set_visible(true);
    mon.borrow_mut().set_export_recording(true);

    let gpu_meta = GpuMeta {
        adapter_name: Arc::from("Apple M4 Pro"),
        vendor_id: 0x106B,
        device_id: 0,
        backend: "metal",
        driver: Arc::from("Metal 3.2"),
        driver_info: Arc::from("Apple GPU"),
        surface_format: Arc::from("Bgra8UnormSrgb"),
        present_mode: "Fifo",
        frame_latency: 2,
        forces_whole_frames: false,
    };

    // Frame 0: emit GpuMeta WHILE the real FrameStageScope (`seq = Some(0)`) is open!
    let base = rune::time::now();
    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        {
            let _encode = StageGuard::enter(FrameStage::Encode);
            reports.deliver_gpu_meta(&gpu_meta);
        }
        scope.end();
        reports.set_gpu_stats(FrameGpuStats::new(None, 22, 2, 15, None));
        let seq0 = reports.drawn_with_present(
            Some(t(base, 1_500)),
            Some(t(base, 1_600)),
            None,
            base,
            0.8,
            false,
        );
        assert_eq!(seq0, Some(0));
        reports.end_attempt(saved);
    }

    // Arm trigger before Frame 1 breach: Frame 0's async GpuTime arrives WHILE Frame 1's scope is
    // open, and Frame 1 itself resolves same-frame gpu_us (640 us) right before armed Freeze!
    mon.borrow_mut().control(Control::Arm, t(base, 5_000));
    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        {
            let _encode = StageGuard::enter(FrameStage::Encode);
            // Active-scope async backfill for seq 0.
            reports.deliver_gpu_time(CompletedGpuTime {
                seq: 0,
                gpu_us: 910,
            });
        }
        scope.end();
        // Same-frame completion attached before `drawn_with_present` freezes the capture.
        reports.set_gpu_stats(FrameGpuStats::new(
            Some(640),
            40,
            3,
            100,
            Some("most of it changed"),
        ));
        let seq1 = reports.drawn_with_present(
            Some(t(base, 26_000)),
            Some(t(base, 26_100)),
            None,
            t(base, 18_000),
            6.5,
            false,
        );
        assert_eq!(seq1, Some(1));
        reports.end_attempt(saved);
    }

    let raw = mon
        .borrow()
        .capture_export_at(t(base, 30_000), ExportMeta::default(), None, "active")
        .to_json_string();
    let parsed = JsonParser::parse(&raw).expect("valid RFC 8259 JSON");

    // 1. meta.gpu delivered while Frame 0's FrameStageScope was open MUST appear in JSON!
    let meta_gpu = parsed.get("meta").get("gpu");
    assert_eq!(meta_gpu.get("adapterName").as_str(), "Apple M4 Pro");
    assert_eq!(meta_gpu.get("backend").as_str(), "metal");
    assert_eq!(meta_gpu.get("presentMode").as_str(), "Fifo");
    assert_eq!(meta_gpu.get("frameLatency").as_f64(), 2.0);
    assert!(!meta_gpu.get("forcesWholeFrames").as_bool());

    // 2. Both Frame 0 (active-scope async backfill = 910 us) and Frame 1 (same-frame pre-freeze =
    //    640 us) appear in frames.rows[*].gpuUs!
    let cols: Vec<&str> = parsed
        .get("frames")
        .get("cols")
        .as_arr()
        .iter()
        .map(Json::as_str)
        .collect();
    assert_eq!(cols.len(), 28);
    assert_eq!(cols[27], "netAllocB");
    let rows = parsed.get("frames").get("rows").as_arr();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].as_arr()[16].as_f64(), 910.0);
    assert_eq!(rows[0].as_arr()[17].as_f64(), 22.0);
    assert_eq!(rows[0].as_arr()[19].as_f64(), 15.0);
    assert_eq!(rows[1].as_arr()[16].as_f64(), 640.0);
    assert_eq!(rows[1].as_arr()[17].as_f64(), 40.0);
    assert_eq!(rows[1].as_arr()[19].as_f64(), 100.0);

    // 3. Frozen breach spike for Frame 1 preserves same-frame gpuMs!
    let spikes = parsed.get("spikes").as_arr();
    assert_eq!(spikes.len(), 1);
    assert_eq!(spikes[0].get("seq").as_f64(), 1.0);
    assert_eq!(spikes[0].get("gpuMs").as_f64(), 0.64);
}

#[test]
fn export_meta_renderer_omitted_when_none_and_serialized_when_set() {
    let mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    let now = rune::time::now();
    assert_eq!(ExportMeta::default().renderer, None);

    let without_raw = mon
        .capture_export_at(now, ExportMeta::default(), None, "idle")
        .to_json_string();
    let without = JsonParser::parse(&without_raw).expect("valid RFC 8259 JSON");
    assert!(!without.get("meta").as_obj().contains_key("renderer"));

    let meta = ExportMeta::default().with_renderer("cpu-canvas");
    assert_eq!(meta.renderer, Some("cpu-canvas"));
    let with_raw = mon
        .capture_export_at(now, meta, None, "idle")
        .to_json_string();
    let with = JsonParser::parse(&with_raw).expect("valid RFC 8259 JSON");
    assert_eq!(with.get("meta").get("renderer").as_str(), "cpu-canvas");
}
