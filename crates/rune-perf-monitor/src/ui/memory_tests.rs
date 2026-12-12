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

fn seeded_polish_snapshot(with_unattr: bool) -> std::rc::Rc<PanelSnapshot> {
    use crate::{Activity, CacheCounts, Capture, Readiness};

    let frames: Vec<FramePoint> = (0..64u64)
        .map(|i| FramePoint {
            seq: i + 1,
            at_ms: (i as f64) * 6.06,
            work_ms: Some(2.4 + ((i % 7) as f64) * 0.2),
            input_to_frame_ms: Some(3.1),
            ui_alloc_bytes: Some(48 * 1024),
            rolling_p995: Some(BinMetrics {
                lower_ms: 4.0,
                upper_exclusive_ms: Some(4.1),
            }),
        })
        .collect();
    let samples = vec![
        MemoryPoint {
            at_ms: 0.0,
            resident_bytes: Some(180 * 1024 * 1024),
            resident_peak_bytes: Some(210 * 1024 * 1024),
            anonymous_resident_bytes: Some(140 * 1024 * 1024),
            private_commit_bytes: Some(165 * 1024 * 1024),
            heap_live_bytes: Some(60 * 1024 * 1024),
            ..MemoryPoint::default()
        },
        MemoryPoint {
            at_ms: 1_000.0,
            resident_bytes: Some(184 * 1024 * 1024),
            resident_peak_bytes: Some(210 * 1024 * 1024),
            anonymous_resident_bytes: Some(144 * 1024 * 1024),
            private_commit_bytes: Some(168 * 1024 * 1024),
            heap_live_bytes: Some(62 * 1024 * 1024),
            ..MemoryPoint::default()
        },
    ];
    let mean_ms = if with_unattr { 4.2 } else { 2.85 };
    std::rc::Rc::new(PanelSnapshot {
        window: WindowMetrics {
            revision: 1,
            capture: Capture::Live,
            readiness: Readiness::Ready,
            activity: Activity::Active { drawn_hz: 120.0 },
            latency: LatencyMetrics {
                count: 240,
                minimum_samples: 200,
                budget_ms: 6.06,
                breaches: 2,
                verdict: VerdictKind::Calm,
                p50: Some(BinMetrics {
                    lower_ms: 2.1,
                    upper_exclusive_ms: Some(2.2),
                }),
                p95: Some(BinMetrics {
                    lower_ms: 3.4,
                    upper_exclusive_ms: Some(3.5),
                }),
                p99: Some(BinMetrics {
                    lower_ms: 4.1,
                    upper_exclusive_ms: Some(4.2),
                }),
                p995: Some(BinMetrics {
                    lower_ms: 4.8,
                    upper_exclusive_ms: Some(4.9),
                }),
                mean_ms: Some(mean_ms),
                max_ms: Some(7.4),
            },
            ceil_ms: Some(8.0),
            mean_alloc_bytes: Some(48.0 * 1024.0),
            input_to_frame_p95_ms: Some(3.1),
            latest_input_ms: Some(2.8),
            dominant_breach_stage: None,
            eligible_stage_frames: 240,
            mean_stages: Some(StageBreakdown {
                group_ms: [
                    ("host", 0.62),
                    ("view", 0.44),
                    ("layout", 0.36),
                    ("text", 0.25),
                    ("paint", 0.72),
                    ("encodeSubmit", 0.46),
                    ("pacing", 0.0),
                    ("other", 0.0),
                ],
            }),
            held_peak: None,
            worst: None,
            caches: CacheMetrics {
                memo: CacheCounts::new(912, 48),
                paint: CacheCounts::new(880, 32),
                app: CacheCounts::new(410, 14),
            },
            drawn_frame_count: frames.len(),
            frames,
        },
        process: ProcessMetrics {
            revision: 1,
            status: ProcessStatus::Available,
            samples,
            rss_slope_bytes_per_sec: Some(420_000.0),
            last_rest_reclaim_at_ms: None,
            last_rest_drop_bytes: None,
        },
    })
}

struct PolishHarness {
    panel: PerfPanelState,
    spans: Vec<PerfSpanEntry<'static>>,
}

fn polish_view(s: &PolishHarness, cx: &mut rune::Cx<PolishHarness>) -> rune::El {
    let gauges = [
        PerfByteGauge::new("gpu.logical", 20 * 1024 * 1024)
            .with_detail("Logical GPU textures & buffers"),
        PerfByteGauge::new("gpu.evictable", 8 * 1024 * 1024),
    ];
    let panel = PerfPanel::new(&s.panel)
        .theme(PerfTheme::dark())
        .display_hz(165.0)
        .attribution(PerfAttribution {
            spans: &s.spans,
            gauges: &gauges,
        })
        .view(cx, |_, _, _| {});
    rune::col().w_full().h_full().child(panel)
}

fn elem_key<'a>(elems: &'a [rune::ElementInfo], key: &str) -> &'a rune::ElementInfo {
    elems
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn descendant_texts<'a>(elems: &'a [rune::ElementInfo], key: &str) -> Vec<&'a rune::ElementInfo> {
    let root_idx = elems
        .iter()
        .position(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing root key {key:?}"));
    elems
        .iter()
        .enumerate()
        .filter(|(idx, e)| {
            if e.text.is_none() {
                return false;
            }
            let mut cur = Some(*idx);
            while let Some(i) = cur {
                if i == root_idx {
                    return true;
                }
                cur = elems[i].parent;
            }
            false
        })
        .map(|(_, e)| e)
        .collect()
}

#[test]
fn headers_footers_and_vitals_lock_baselines_and_typography_tiers() {
    use rune::{Env, Runtime};

    let mut panel = PerfPanelState::default().with_layout(PerfLayout::BottomFull);
    panel.install_seeded(seeded_polish_snapshot(false));
    let mut rt = Runtime::new(
        PolishHarness {
            panel,
            spans: vec![PerfSpanEntry::new("app.tick", 420).with_stage("runtime")],
        },
        polish_view,
        (1_280.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let elems = rt.elements();

    // 1. All three section header clusters lock to Tier 1 (12.0 pt / 16.0 lh) with identical baseline Y.
    let mut hdr_texts = Vec::new();
    for key in ["bf-fhdr-l", "bf-shdr-l", "bf-mhdr-l"] {
        let ts = descendant_texts(&elems, key);
        assert!(!ts.is_empty(), "header cluster {key} had no text children");
        hdr_texts.extend(ts);
    }
    let ref_y = hdr_texts[0].target[1];
    for t in &hdr_texts {
        let st = t.text_style.as_ref().expect("header text style");
        assert!(
            (st.size - 12.0).abs() < 1e-3 && (st.line_height - 16.0).abs() < 1e-3,
            "header {:?} must be 12/16, got {} / {}",
            t.text,
            st.size,
            st.line_height
        );
        assert!(
            (t.target[1] - ref_y).abs() < 0.05,
            "header {:?} baseline y={} drifted from ref y={}",
            t.text,
            t.target[1],
            ref_y
        );
    }

    // 2. Footers share Tier 2 (11.0 / 14.0), and Col 3 RSS + Commit match weight 500.
    for key in [
        "bf-p50", "bf-p95", "bf-p995", "bf-cm", "bf-cp", "bf-ca", "bf-mf-l", "bf-mf-r",
    ] {
        let pair = descendant_texts(&elems, key);
        assert_eq!(pair.len(), 2, "footer pair {key} expected 2 text children");
        let lbl = pair[0].text_style.as_ref().expect("label style");
        let val = pair[1].text_style.as_ref().expect("value style");
        assert!(
            (lbl.size - 11.0).abs() < 1e-3 && (lbl.weight - 400.0).abs() < 1e-3,
            "{key} label={lbl:?}"
        );
        assert!(
            (val.size - 11.0).abs() < 1e-3 && (val.weight - 500.0).abs() < 1e-3,
            "{key} value={val:?}"
        );
    }

    // 3. Memory 2x2 vitals all use Tier 3 (10.5 / 13.0) with unified text_muted labels.
    let muted = PerfTheme::dark().text_muted;
    for key in ["bf-v-heap", "bf-v-native", "bf-v-gfx", "bf-v-alloc"] {
        let pair = descendant_texts(&elems, key);
        assert_eq!(pair.len(), 2, "vital {key} expected 2 text children");
        assert_eq!(
            pair[0].text_color,
            Some(muted),
            "vital {key} label must use text_muted"
        );
        for t in pair {
            let st = t.text_style.as_ref().expect("vital text style");
            assert!(
                (st.size - 10.5).abs() < 1e-3 && (st.line_height - 13.0).abs() < 1e-3,
                "{key} {:?}: {st:?}",
                t.text
            );
        }
    }

    // 4. RightFull pace header also uses Tier 1 (12.0 pt), while BottomTape uses Tier 2 (11.0 pt).
    rt.state.panel.set_layout(PerfLayout::RightFull);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let rf_elems = rt.elements();
    let rf_pace = descendant_texts(&rf_elems, "rf-pace");
    assert!((rf_pace[0].text_style.as_ref().unwrap().size - 12.0).abs() < 1e-3);

    rt.state.panel.set_layout(PerfLayout::BottomTape);
    rt.invalidate();
    rt.frame(2.0 / 60.0);
    let bt_elems = rt.elements();
    let bt_pace = descendant_texts(&bt_elems, "bt-pace");
    let bt_st = bt_pace[0].text_style.as_ref().unwrap();
    assert!((bt_st.size - 11.0).abs() < 1e-3 && (bt_st.weight - 500.0).abs() < 1e-3);
}

#[test]
fn blame_slot_keeps_zero_vertical_jitter_across_idle_short_and_long_spans() {
    use rune::{Env, Runtime};

    let long_name = "workspace.timeline.markdown.render_very_long_blamed_host_span_identifier_name";
    let states: Vec<Vec<PerfSpanEntry<'static>>> = vec![
        vec![],
        vec![PerfSpanEntry::new("app.tick", 420).with_stage("runtime")],
        vec![
            PerfSpanEntry::new(long_name, 4_200).with_stage("runtime"),
            PerfSpanEntry::new("view.diff_tree_with_long_name_for_truncation", 2_100)
                .with_stage("view"),
            PerfSpanEntry::new("paint.flush_glyph_atlas_surface_upload", 1_400).with_stage("paint"),
        ],
    ];

    for (layout, prefix) in [
        (PerfLayout::BottomFull, "bf"),
        (PerfLayout::RightFull, "rf"),
    ] {
        let mut panel = PerfPanelState::default().with_layout(layout);
        panel.install_seeded(seeded_polish_snapshot(false));
        let mut rt = Runtime::new(
            PolishHarness {
                panel,
                spans: Vec::new(),
            },
            polish_view,
            (1_280.0, 680.0),
            Env::new(true, 1.0),
        );

        let mut baseline_rows: Option<Vec<f32>> = None;
        let mut baseline_mem_y: Option<f32> = None;
        for (state_idx, spans) in states.iter().enumerate() {
            rt.state.spans = spans.clone();
            rt.invalidate();
            rt.frame((state_idx as f64) / 60.0);
            let elems = rt.elements();

            assert!(
                rt.find(&format!("{prefix}-hspans")).is_some(),
                "{layout:?} state={state_idx}: blame slot must stay permanently mounted"
            );
            if spans.is_empty() {
                assert!(
                    rt.find(&format!("{prefix}-hsp-empty")).is_some(),
                    "{layout:?}: idle state must render {prefix}-hsp-empty placeholder"
                );
            }
            if state_idx == 2 {
                let hsp_texts = descendant_texts(&elems, &format!("{prefix}-hsp-0"));
                let name_el = hsp_texts
                    .iter()
                    .find(|e| e.text.as_deref() == Some(long_name))
                    .expect("long blame name element");
                assert!(
                    !name_el.wrap && name_el.truncate,
                    "long blame must stay single-line truncated"
                );
            }

            let ys: Vec<f32> = (0..6)
                .map(|i| elem_key(&elems, &format!("{prefix}-wf-{i}")).target[1])
                .collect();
            if let Some(ref base) = baseline_rows {
                for (i, (&y, &by)) in ys.iter().zip(base.iter()).enumerate() {
                    assert!(
                        (y - by).abs() < 1e-3,
                        "{layout:?} state={state_idx} wf-{i} drifted vertically: {y} vs {by}"
                    );
                }
            } else {
                baseline_rows = Some(ys);
            }
            if layout == PerfLayout::RightFull {
                let mem_y = elem_key(&elems, "rf-mhdr").target[1];
                if let Some(by) = baseline_mem_y {
                    assert!(
                        (mem_y - by).abs() < 1e-3,
                        "RightFull rf-mhdr drifted vertically across blame states: {mem_y} vs {by}"
                    );
                } else {
                    baseline_mem_y = Some(mem_y);
                }
            }
        }
    }
}

#[test]
fn tooltips_are_concise_multiline_and_deduplicate_gfx_prefixes() {
    use crate::ui::memory_section::resolve_gfx_gauge;
    use rune::{Env, RendererKind, Runtime};

    // Strips redundant host detail prefixes while preserving unique suffixes like (wgpu).
    let dup = [PerfByteGauge::new("gpu.logical", 16 * 1024 * 1024)
        .with_detail("Logical GPU textures & buffers (wgpu)")];
    let gpu = resolve_gfx_gauge(RendererKind::Gpu, &dup);
    assert!(
        gpu.tooltip.contains('\n'),
        "gpu tooltip must be multiline: {:?}",
        gpu.tooltip
    );
    assert!(
        gpu.tooltip.contains("(wgpu)"),
        "unique suffix (wgpu) must be preserved: {:?}",
        gpu.tooltip
    );
    assert!(
        !gpu.tooltip.contains("Logical GPU textures & buffers"),
        "redundant prefix must be stripped: {:?}",
        gpu.tooltip
    );
    let fully_redundant = [PerfByteGauge::new("gpu.logical", 16 * 1024 * 1024)
        .with_detail("Logical GPU textures & buffers")];
    assert_eq!(
        resolve_gfx_gauge(RendererKind::Gpu, &fully_redundant)
            .tooltip
            .lines()
            .count(),
        2
    );
    let custom =
        [PerfByteGauge::new("rune.cpu_atlas", 512 * 1024).with_detail("Tile raster cache")];
    let cpu = resolve_gfx_gauge(RendererKind::Cpu, &custom);
    assert!(
        cpu.tooltip.contains("Tile raster cache"),
        "custom detail kept: {:?}",
        cpu.tooltip
    );

    let mut panel = PerfPanelState::default().with_layout(PerfLayout::BottomFull);
    panel.install_seeded(seeded_polish_snapshot(true));
    let mut rt = Runtime::new(
        PolishHarness {
            panel,
            spans: vec![PerfSpanEntry::new("app.tick", 420).with_stage("runtime")],
        },
        polish_view,
        (1_320.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let bf_elems = rt.elements();

    let multiline_keys = [
        "bf-pace",
        "bf-hist-tray",
        "bf-qfoot",
        "bf-shdr-l",
        "bf-avg",
        "bf-spike",
        "bf-wf-0",
        "bf-wf-unattr",
        "bf-hsp-0",
        "bf-cm",
        "bf-cp",
        "bf-ca",
        "bf-mhdr-l",
        "bf-mspark-tray",
        "bf-msplit",
        "bf-v-heap",
        "bf-v-native",
        "bf-v-gfx",
        "bf-v-alloc",
        "bf-mf-l",
        "bf-mf-r",
    ];
    for key in multiline_keys {
        let tip = elem_key(&bf_elems, key)
            .help
            .as_deref()
            .unwrap_or_else(|| panic!("missing tooltip on {key}"));
        assert!(
            tip.contains('\n'),
            "tooltip on {key} must be multiline: {tip:?}"
        );
        for line in tip.lines() {
            assert!(
                line.chars().count() <= 72,
                "tooltip line on {key} exceeded 72 chars ({} chars): {line:?}",
                line.chars().count()
            );
        }
    }

    // BottomTape tooltips also use concise multi-line formatting.
    rt.state.panel.set_layout(PerfLayout::BottomTape);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let bt_elems = rt.elements();
    for key in [
        "bt-pace",
        "bt-quantiles",
        "bt-stg",
        "bt-cache",
        "bt-mem",
        "bt-heap",
        "bt-gfx",
        "bt-alloc",
    ] {
        let tip = elem_key(&bt_elems, key)
            .help
            .as_deref()
            .unwrap_or_else(|| panic!("missing tooltip on {key}"));
        assert!(
            tip.contains('\n'),
            "tooltip on {key} must be multiline: {tip:?}"
        );
        for line in tip.lines() {
            assert!(
                line.chars().count() <= 72,
                "tooltip line on {key} exceeded 72 chars ({} chars): {line:?}",
                line.chars().count()
            );
        }
    }
}

#[test]
fn stages_geometry_is_invariant_across_unattr_empty_and_responsive_edge_viewports() {
    use crate::ui::memory_section::{format_heap_tooltip, format_native_tooltip};
    use crate::ui::pace::{compute_display_pace, format_pace_tooltip_with_budget};
    use crate::ui::stage_section::{format_host_spans_tooltip, rank_host_spans};
    use crate::{Activity, Capture};
    use rune::{Env, Runtime};

    // 1. Toggling has_unattr false <-> true and empty <-> populated keeps Runtime..Encode & blame slot locked.
    let mut panel = PerfPanelState::default().with_layout(PerfLayout::BottomFull);
    let snap_no_unattr = seeded_polish_snapshot(false);
    let snap_with_unattr = seeded_polish_snapshot(true);
    let mut snap_empty = (*snap_no_unattr).clone();
    snap_empty.window.mean_stages = None;
    snap_empty.window.latency.mean_ms = None;

    panel.install_seeded(snap_no_unattr.clone());
    let mut rt = Runtime::new(
        PolishHarness {
            panel,
            spans: vec![PerfSpanEntry::new("app.tick", 420).with_stage("runtime")],
        },
        polish_view,
        (1_280.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let e_base = rt.elements();
    let base_wf_ys: Vec<f32> = (0..6)
        .map(|i| elem_key(&e_base, &format!("bf-wf-{i}")).target[1])
        .collect();
    let base_hspans = elem_key(&e_base, "bf-hspans").target;

    // Flip has_unattr = true: zero drift on Runtime..Encode and bf-hspans Y/height.
    rt.state.panel.install_seeded(snap_with_unattr);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let e_unattr = rt.elements();
    assert!(rt.find("bf-wf-unattr").is_some(), "Unattr row must render");
    for (i, &by) in base_wf_ys.iter().enumerate() {
        let y = elem_key(&e_unattr, &format!("bf-wf-{i}")).target[1];
        assert!(
            (y - by).abs() < 1e-3,
            "bf-wf-{i} drifted when has_unattr flipped: {y} vs {by}"
        );
    }
    let unattr_hspans = elem_key(&e_unattr, "bf-hspans").target;
    assert!(
        (unattr_hspans[1] - base_hspans[1]).abs() < 1e-3
            && (unattr_hspans[3] - base_hspans[3]).abs() < 1e-3,
        "bf-hspans geometry changed on has_unattr toggle: {unattr_hspans:?} vs {base_hspans:?}"
    );

    // Flip to empty waterfall: blame slot stays at the exact same Y and height.
    rt.state.panel.install_seeded(std::rc::Rc::new(snap_empty));
    rt.invalidate();
    rt.frame(2.0 / 60.0);
    let e_empty = rt.elements();
    let empty_hspans = elem_key(&e_empty, "bf-hspans").target;
    assert!(
        (empty_hspans[1] - base_hspans[1]).abs() < 1e-3
            && (empty_hspans[3] - base_hspans[3]).abs() < 1e-3,
        "bf-hspans geometry changed when waterfall emptied: {empty_hspans:?} vs {base_hspans:?}"
    );

    // Restore populated snapshot for narrow & short viewport invariant checks.
    rt.state.panel.install_seeded(snap_no_unattr.clone());

    let mount = |layout: PerfLayout, size: (f32, f32)| {
        let mut p = PerfPanelState::default().with_layout(layout);
        p.install_seeded(snap_no_unattr.clone());
        let mut r = Runtime::new(
            PolishHarness {
                panel: p,
                spans: vec![PerfSpanEntry::new("app.tick", 420).with_stage("runtime")],
            },
            polish_view,
            size,
            Env::new(true, 1.0),
        );
        r.frame(0.0);
        r
    };

    // 2. Short RightFull (280 pt height): Stages never intrudes into cache footer.
    let short_rf = mount(PerfLayout::RightFull, (1_040.0, 280.0));
    let srf_elems = short_rf.elements();
    if let Some(hspans) = srf_elems
        .iter()
        .find(|e| e.key.as_deref() == Some("rf-hspans"))
    {
        let rule = elem_key(&srf_elems, "rf-cr");
        assert!(
            hspans.target[1] + hspans.target[3] <= rule.target[1] + 0.5,
            "short RightFull blame slot overlapped cache footer: {hspans:?} vs {rule:?}"
        );
    }

    // 3. Narrow 2-column BottomFull (556 pt width): Stages header title must not clip.
    let narrow_bf = mount(PerfLayout::BottomFull, (556.0, 680.0));
    let nbf_elems = narrow_bf.elements();
    let shdr_l = elem_key(&nbf_elems, "bf-shdr-l");
    for t in descendant_texts(&nbf_elems, "bf-shdr-l") {
        assert!(
            t.target[0] + t.target[2] <= shdr_l.target[0] + shdr_l.target[2] + 0.5,
            "narrow BottomFull Stages header clipped {:?}: text={:?} box={:?}",
            t.text,
            t.target,
            shdr_l.target
        );
    }

    // 4. Narrow RightFull (card_w = 220 pt at viewport_w = 508 pt): Frame quantiles must not clip.
    let narrow_rf = mount(PerfLayout::RightFull, (508.0, 680.0));
    let nrf_elems = narrow_rf.elements();
    let qfoot = elem_key(&nrf_elems, "rf-qfoot");
    let controls = elem_key(&nrf_elems, "perf-controls");
    assert!(
        qfoot.target[0] + qfoot.target[2] <= controls.target[0] + 0.5,
        "narrow RightFull quantiles overlapped controls: q={:?} ctl={:?}",
        qfoot.target,
        controls.target
    );
    for t in descendant_texts(&nrf_elems, "rf-qfoot") {
        assert!(
            t.target[0] + t.target[2] <= qfoot.target[0] + qfoot.target[2] + 0.5,
            "narrow RightFull quantile text clipped {:?}: text={:?} box={:?}",
            t.text,
            t.target,
            qfoot.target
        );
    }

    // 5. Long span tooltips stay <= 72 chars/line and skip empty span/system names.
    let long_spans = [
        PerfSpanEntry::new("", 9_000).with_stage("runtime"),
        PerfSpanEntry::new(
            "workspace.timeline.markdown.render_very_long_blamed_host_span_identifier_name_that_exceeds_72_chars",
            4_200,
        )
        .with_stage("runtime")
        .with_share_pct(68.0),
    ];
    assert_eq!(rank_host_spans(&long_spans, 3).len(), 1);
    let span_tip = format_host_spans_tooltip(
        &long_spans,
        Some((
            "super_long_host_system_subsystem_identifier_exceeding_seventy_two_characters",
            3_100,
        )),
    );
    for line in span_tip.lines() {
        assert!(
            line.chars().count() <= 72,
            "span tooltip line exceeded 72 chars ({}): {line:?}",
            line.chars().count()
        );
    }

    // 6. Frame pace tooltip separates vsync interval from distinct work-budget threshold.
    let pace_60 = compute_display_pace(
        Some(60.0),
        240,
        Some(BinMetrics {
            lower_ms: 3.45,
            upper_exclusive_ms: Some(3.50),
        }),
    );
    let pace_tip = format_pace_tooltip_with_budget(
        pace_60,
        5.0,
        Activity::Active { drawn_hz: 120.0 },
        2,
        Capture::Live,
    );
    assert!(pace_tip.contains("Vsync 16.7 ms"), "tip={pace_tip:?}");
    assert!(pace_tip.contains("Work 5.0 ms"), "tip={pace_tip:?}");
    assert!(
        pace_tip.contains("2 over 5.0 ms work budget"),
        "must separate work budget from vsync: {pace_tip:?}"
    );

    // 7. Platform-accurate Native wording & missing-heap handling.
    let linux_pm = primary_memory(
        &MemoryPoint {
            resident_bytes: Some(160 * 1024 * 1024),
            heap_live_bytes: Some(60 * 1024 * 1024),
            ..MemoryPoint::default()
        },
        false,
    );
    let linux_native = format_native_tooltip(&linux_pm);
    assert!(
        !linux_native.contains("Non-heap private"),
        "Linux RSS residual must not be labeled private: {linux_native:?}"
    );
    assert!(linux_native.contains("Resident outside Rust heap"));

    let mac_pm = primary_memory(
        &MemoryPoint {
            footprint_bytes: Some(150 * 1024 * 1024),
            heap_live_bytes: Some(75 * 1024 * 1024),
            ..MemoryPoint::default()
        },
        false,
    );
    assert!(format_native_tooltip(&mac_pm).contains("Process footprint outside Rust heap"));

    let no_heap_pm = primary_memory(
        &MemoryPoint {
            resident_bytes: Some(160 * 1024 * 1024),
            heap_live_bytes: None,
            ..MemoryPoint::default()
        },
        false,
    );
    assert!(format_heap_tooltip(&no_heap_pm).contains("unavailable"));
    assert!(format_native_tooltip(&no_heap_pm).contains("unavailable"));
}
