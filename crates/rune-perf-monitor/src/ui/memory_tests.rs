//! Memory vitals, platform-aware footers, GPU/CPU atlas gauge resolver, tooltips and summaries.

use super::*;

#[test]
fn domain_pure_memory_footer_and_gfx_gauge_resolver() {
    use crate::ui::memory_section::{build_memory_footer, resolve_gfx_gauge};
    use rune::RendererKind;

    let win = MemoryPoint {
        resident_bytes: Some(160 * 1024 * 1024),
        resident_peak_bytes: Some(200 * 1024 * 1024),
        anonymous_resident_bytes: Some(120 * 1024 * 1024),
        private_commit_bytes: Some(140 * 1024 * 1024),
        heap_live_bytes: Some(60 * 1024 * 1024),
        ..MemoryPoint::default()
    };
    // Windows Private WS: RSS left, Rest right once observed, Commit before first rest.
    let pm_win = primary_memory(&win, true);
    let f_win_rest = build_memory_footer(&pm_win, Some(14));
    assert_eq!(
        (
            f_win_rest.left_label,
            f_win_rest.left_value.as_str(),
            f_win_rest.right_label,
            f_win_rest.right_value.as_str()
        ),
        ("RSS", "160 MB", "Rest", "-14 MB")
    );
    let f_win_pre = build_memory_footer(&pm_win, None);
    assert_eq!(
        (
            f_win_pre.left_label,
            f_win_pre.left_value.as_str(),
            f_win_pre.right_label,
            f_win_pre.right_value.as_str()
        ),
        ("RSS", "160 MB", "Commit", "140 MB")
    );

    // macOS Footprint: Peak left, Rest right once observed, RSS before first rest.
    let mac = MemoryPoint {
        footprint_bytes: Some(150 * 1024 * 1024),
        footprint_peak_bytes: Some(180 * 1024 * 1024),
        resident_bytes: Some(210 * 1024 * 1024),
        heap_live_bytes: Some(75 * 1024 * 1024),
        ..MemoryPoint::default()
    };
    let pm_mac = primary_memory(&mac, false);
    let f_mac_rest = build_memory_footer(&pm_mac, Some(6));
    assert_eq!(
        (
            f_mac_rest.left_label,
            f_mac_rest.left_value.as_str(),
            f_mac_rest.right_label,
            f_mac_rest.right_value.as_str()
        ),
        ("Peak", "180 MB", "Rest", "-6 MB")
    );
    let f_mac_pre = build_memory_footer(&pm_mac, None);
    assert_eq!(
        (
            f_mac_pre.left_label,
            f_mac_pre.left_value.as_str(),
            f_mac_pre.right_label,
            f_mac_pre.right_value.as_str()
        ),
        ("Peak", "180 MB", "RSS", "210 MB")
    );

    // Linux RSS without private commit: Peak left, Anon right before first rest.
    let linux = MemoryPoint {
        private_commit_bytes: None,
        ..win
    };
    let pm_linux = primary_memory(&linux, false);
    let f_linux = build_memory_footer(&pm_linux, None);
    assert_eq!(
        (
            f_linux.left_label,
            f_linux.left_value.as_str(),
            f_linux.right_label,
            f_linux.right_value.as_str()
        ),
        ("Peak", "200 MB", "Anon", "120 MB")
    );

    // GPU mode humanizes gpu.logical and folds gpu.evictable + extra gauges into the GPU tooltip.
    let gauges = [
        PerfByteGauge::new("gpu.logical", 18_600_000),
        PerfByteGauge::new("gpu.evictable", 15_200_000),
        PerfByteGauge::new("rune.cpu_atlas", 520 * 1024),
        PerfByteGauge::new("app.extra", 2 * 1024 * 1024),
    ];
    let gpu = resolve_gfx_gauge(RendererKind::Gpu, &gauges);
    assert_eq!(gpu.label, "GPU");
    assert!(gpu.has_value);
    assert!(
        gpu.value.contains("MB"),
        "expected MB readout: {}",
        gpu.value
    );
    assert!(
        gpu.tooltip.contains("evictable"),
        "gpu.evictable must fold into GPU tooltip: {}",
        gpu.tooltip
    );
    assert!(
        gpu.tooltip.contains("app.extra"),
        "extra host gauges must remain in tooltip: {}",
        gpu.tooltip
    );

    // CPU mode switches to "CPU atlas" from rune.cpu_atlas (ignoring GPU gauges).
    let cpu = resolve_gfx_gauge(RendererKind::Cpu, &gauges);
    assert_eq!(cpu.label, "CPU atlas");
    assert_eq!(cpu.value, "520 KB");
    assert!(!cpu.tooltip.contains("evictable"));

    // GPU mode with zero GPU bytes falls back to CPU atlas when present.
    let cpu_only_gauges = [PerfByteGauge::new("rune.cpu_atlas", 640 * 1024)];
    let fallback = resolve_gfx_gauge(RendererKind::Gpu, &cpu_only_gauges);
    assert_eq!(fallback.label, "CPU atlas");
    assert_eq!(fallback.value, "640 KB");

    // Fallback "*gpu*" gauge appearing BEFORE exact "gpu.logical" is preserved in tooltip extras.
    let reordered = [
        PerfByteGauge::new("custom.gpu_cache", 3 * 1024 * 1024),
        PerfByteGauge::new("gpu.logical", 18_600_000),
    ];
    let exact_wins = resolve_gfx_gauge(RendererKind::Gpu, &reordered);
    assert_eq!(exact_wins.label, "GPU");
    assert!(
        exact_wins.value.contains("17.7 MB"),
        "got {}",
        exact_wins.value
    );
    assert!(
        exact_wins.tooltip.contains("custom.gpu_cache"),
        "displaced fallback gauge must be kept in tooltip: {}",
        exact_wins.tooltip
    );
}

#[test]
fn tape_memory_tooltip_includes_heap_rss_peak_commit_slope_and_rest_delta() {
    use crate::ui::memory_section::format_memory_tooltip;

    let win = MemoryPoint {
        resident_bytes: Some(160 * 1024 * 1024),
        resident_peak_bytes: Some(200 * 1024 * 1024),
        anonymous_resident_bytes: Some(120 * 1024 * 1024),
        private_commit_bytes: Some(140 * 1024 * 1024),
        heap_live_bytes: Some(60 * 1024 * 1024),
        ..MemoryPoint::default()
    };
    let tip_win = format_memory_tooltip(&primary_memory(&win, true), Some(0.5), Some(4));
    for needle in [
        "Private WS 120 MB (Task Manager)",
        "Heap live 60 MB (50%)",
        "Non-heap private 60 MB (50%: alloc, GPU, stacks)",
        "RSS 160 MB (≈ 40 MB shared WS)",
        "RSS peak 200 MB",
        "Commit 140 MB",
        "RSS slope +0.5 MB/s",
        "RSS rest -4 MB",
    ] {
        assert!(
            tip_win.contains(needle),
            "missing {needle:?} in {tip_win:?}"
        );
    }

    // Zero rest delta is omitted to avoid noisy "Rest 0 MB" hints.
    let tip_linux = format_memory_tooltip(&primary_memory(&win, false), Some(-0.2), Some(0));
    for needle in [
        "RSS 160 MB",
        "Peak 200 MB",
        "Commit 140 MB",
        "Anon RSS 120 MB",
        "Shared 40 MB",
        "Heap live 60 MB (38%)",
        "Slope -0.2 MB/s",
    ] {
        assert!(
            tip_linux.contains(needle),
            "missing {needle:?} in {tip_linux:?}"
        );
    }
    assert!(!tip_linux.contains("Rest "));

    let mac = MemoryPoint {
        footprint_bytes: Some(150 * 1024 * 1024),
        footprint_peak_bytes: Some(180 * 1024 * 1024),
        resident_bytes: Some(210 * 1024 * 1024),
        heap_live_bytes: Some(75 * 1024 * 1024),
        ..MemoryPoint::default()
    };
    let tip_mac = format_memory_tooltip(&primary_memory(&mac, false), None, Some(-3));
    assert!(tip_mac.contains("Footprint 150 MB"));
    assert!(tip_mac.contains("Peak 180 MB"));
    assert!(tip_mac.contains("RSS 210 MB"));
    assert!(tip_mac.contains("Heap live 75 MB (50%)"));
    assert!(tip_mac.contains("RSS rest +3 MB"));
}

#[test]
fn linux_shared_memory_surfaces_in_tooltip_and_summary_without_touching_other_platforms() {
    use crate::ui::memory_section::format_memory_tooltip;

    let linux = MemoryPoint {
        resident_bytes: Some(160 * 1024 * 1024),
        anonymous_resident_bytes: Some(120 * 1024 * 1024),
        private_commit_bytes: None,
        heap_live_bytes: Some(60 * 1024 * 1024),
        ..MemoryPoint::default()
    };
    let tip = format_memory_tooltip(&primary_memory(&linux, false), None, None);
    assert!(tip.contains("RSS 160 MB"), "missing RSS in {tip:?}");
    assert!(
        tip.contains("Anon RSS 120 MB"),
        "missing Anon RSS in {tip:?}"
    );
    assert!(tip.contains("Shared 40 MB"), "missing Shared in {tip:?}");

    let snap = PanelSnapshot {
        process: ProcessMetrics {
            revision: 1,
            status: ProcessStatus::Available,
            samples: vec![linux],
            ..ProcessMetrics::default()
        },
        ..PanelSnapshot::default()
    };
    let text =
        super::export::format_summary_text_for_os(None, &snap, PerfAttribution::default(), false);
    assert!(
        text.contains("anon rss 120 MB"),
        "missing anon rss in {text:?}"
    );
    assert!(
        text.contains("| shared ~40 MB"),
        "missing shared in {text:?}"
    );

    // macOS keeps its footprint pairing and never shows a shared figure.
    let mac = MemoryPoint {
        footprint_bytes: Some(150 * 1024 * 1024),
        resident_bytes: Some(210 * 1024 * 1024),
        anonymous_resident_bytes: Some(180 * 1024 * 1024),
        heap_live_bytes: Some(75 * 1024 * 1024),
        ..MemoryPoint::default()
    };
    let pm_mac = primary_memory(&mac, false);
    assert_eq!(pm_mac.kind, PrimaryMemoryKind::Footprint);
    assert_eq!(pm_mac.shared_bytes, None);
    assert!(!format_memory_tooltip(&pm_mac, None, None).contains("Shared "));

    // Windows Private WS keeps its own tooltip and summary segments.
    let win = MemoryPoint {
        resident_bytes: Some(160 * 1024 * 1024),
        anonymous_resident_bytes: Some(120 * 1024 * 1024),
        private_commit_bytes: Some(140 * 1024 * 1024),
        heap_live_bytes: Some(60 * 1024 * 1024),
        ..MemoryPoint::default()
    };
    let pm_win = primary_memory(&win, true);
    assert_eq!(pm_win.kind, PrimaryMemoryKind::PrivateWs);
    assert_eq!(pm_win.shared_bytes, Some(40 * 1024 * 1024));
    let tip_win = format_memory_tooltip(&pm_win, None, None);
    assert!(
        tip_win.contains("RSS 160 MB (≈ 40 MB shared WS)"),
        "windows tooltip changed: {tip_win:?}"
    );
    assert!(!tip_win.contains("Shared "));

    let win_snap = PanelSnapshot {
        process: ProcessMetrics {
            revision: 1,
            status: ProcessStatus::Available,
            samples: vec![win],
            ..ProcessMetrics::default()
        },
        ..PanelSnapshot::default()
    };
    let win_text = super::export::format_summary_text_for_os(
        None,
        &win_snap,
        PerfAttribution::default(),
        true,
    );
    assert!(
        win_text.contains("| sharedWs ~40 MB"),
        "windows summary changed: {win_text:?}"
    );
    assert!(!win_text.contains("| shared ~"));
}
