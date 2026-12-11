//! Linux shared-memory rows, tooltips and text summaries for the memory panel.

use super::*;

#[test]
fn windows_heap_live_row_present_with_rss_shared_commit_and_custom_gauges() {
    use crate::ui::memory_section::build_memory_rows;

    let win = MemoryPoint {
        resident_bytes: Some(160 * 1024 * 1024),
        resident_peak_bytes: Some(200 * 1024 * 1024),
        anonymous_resident_bytes: Some(120 * 1024 * 1024),
        private_commit_bytes: Some(140 * 1024 * 1024),
        heap_live_bytes: Some(60 * 1024 * 1024),
        ..MemoryPoint::default()
    };
    let pm_win = primary_memory(&win, true);
    let bd_win = memory_breakdown(&pm_win);
    assert_eq!(pm_win.kind, PrimaryMemoryKind::PrivateWs);

    // Tier 4 (BottomFull default spark_h = 115 pt): all 4 rows stay visible even with custom
    // gauges.
    for has_gauges in [false, true] {
        let rows = build_memory_rows(&pm_win, bd_win.as_ref(), 115.0, true, has_gauges);
        let labels: Vec<&str> = rows.iter().map(|r| r.label).collect();
        assert_eq!(labels, vec!["RSS", "Shared WS", "Commit", "Heap live"]);
        assert_eq!(rows[1].value, "≈ 40 MB");
        assert_eq!(rows[3].value, "60 MB (50%)");
    }

    // Tier 3 (eff_spark_h = 60 pt): drops Shared WS first, keeps RSS, Commit, and Heap live.
    let rows_t3 = build_memory_rows(&pm_win, bd_win.as_ref(), 66.0, true, true);
    assert_eq!(
        rows_t3.iter().map(|r| r.label).collect::<Vec<_>>(),
        vec!["RSS", "Commit", "Heap live"]
    );

    // Tier 2 (tight height cap): drops Shared WS and Commit, never drops Heap live.
    let rows_t2 = build_memory_rows(&pm_win, bd_win.as_ref(), 46.0, false, true);
    assert_eq!(
        rows_t2.iter().map(|r| r.label).collect::<Vec<_>>(),
        vec!["RSS", "Heap live"]
    );
    assert!(
        rows_t2[0]
            .help
            .as_deref()
            .is_some_and(|h| h.contains("RSS peak 200 MB"))
    );

    // Trimmed heap (heap > primary) marks value with "*" and keeps Heap live visible.
    let trimmed = MemoryPoint {
        heap_live_bytes: Some(140 * 1024 * 1024),
        ..win
    };
    let pm_trimmed = primary_memory(&trimmed, true);
    let rows_trim = build_memory_rows(&pm_trimmed, None, 115.0, true, true);
    let heap_row = rows_trim.iter().find(|r| r.label == "Heap live").unwrap();
    assert_eq!(heap_row.value, "140 MB*");
    assert!(
        heap_row
            .help
            .as_deref()
            .is_some_and(|h| h.contains("trimmed/paged out"))
    );

    // Non-Windows (Footprint & RSS): Heap live always kept even with custom gauges, and Linux
    // RSS adds its approximate shared resident row (tier 4 only, like Windows Shared WS) after
    // the secondary metric.
    let pm_linux = primary_memory(&win, false);
    let bd_linux = memory_breakdown(&pm_linux);
    let rows_linux = build_memory_rows(&pm_linux, bd_linux.as_ref(), 115.0, true, false);
    assert_eq!(
        rows_linux.iter().map(|r| r.label).collect::<Vec<_>>(),
        vec!["Commit", "Shared", "Heap live", "Overhead"]
    );
    assert_eq!(rows_linux[1].value, "≈ 40 MB");
    assert!(
        rows_linux[1]
            .help
            .as_deref()
            .is_some_and(|h| h.contains("RSS − RssAnon"))
    );
    // Tier 3 (eff_spark_h = 60 pt) drops Shared first, like Windows dropping Shared WS, and
    // stays at exactly 3 rows: Commit, Heap live and Overhead.
    assert_eq!(
        build_memory_rows(&pm_linux, bd_linux.as_ref(), 66.0, true, false)
            .iter()
            .map(|r| r.label)
            .collect::<Vec<_>>(),
        vec!["Commit", "Heap live", "Overhead"]
    );
    assert_eq!(
        build_memory_rows(&pm_linux, bd_linux.as_ref(), 115.0, true, true)
            .iter()
            .map(|r| r.label)
            .collect::<Vec<_>>(),
        vec!["Commit", "Shared", "Heap live"]
    );

    // Tier 2 (spark_h = 40 pt) omits both Shared and Overhead, never dropping Heap live.
    assert_eq!(
        build_memory_rows(&pm_linux, bd_linux.as_ref(), 40.0, false, false)
            .iter()
            .map(|r| r.label)
            .collect::<Vec<_>>(),
        vec!["Commit", "Heap live"]
    );

    // Real Linux /proc/self/status has no private commit, so the secondary row is Anon RSS.
    let linux_status = MemoryPoint {
        private_commit_bytes: None,
        ..win
    };
    let pm_status = primary_memory(&linux_status, false);
    assert_eq!(pm_status.kind, PrimaryMemoryKind::Rss);
    assert_eq!(pm_status.secondary_label, "Anon RSS");
    assert_eq!(pm_status.shared_bytes, Some(40 * 1024 * 1024));
    let rows_status = build_memory_rows(
        &pm_status,
        memory_breakdown(&pm_status).as_ref(),
        115.0,
        true,
        true,
    );
    assert_eq!(
        rows_status.iter().map(|r| r.label).collect::<Vec<_>>(),
        vec!["Anon RSS", "Shared", "Heap live"]
    );
    assert_eq!(rows_status[1].value, "≈ 40 MB");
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
        assert!(tip_win.contains(needle), "missing {needle:?} in {tip_win:?}");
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
    assert!(tip.contains("Anon RSS 120 MB"), "missing Anon RSS in {tip:?}");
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
    assert!(text.contains("anon rss 120 MB"), "missing anon rss in {text:?}");
    assert!(text.contains("| shared ~40 MB"), "missing shared in {text:?}");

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
