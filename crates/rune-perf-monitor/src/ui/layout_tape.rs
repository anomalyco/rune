//! Compact tape layouts (`BottomTape` and `RightTape`) for [`super::PerfPanel`].
//!
//! - [`PerfLayout::BottomTape`]: chart-free `36 pt` horizontal telemetry strip (default on open)
//!   showing the three North Star pillars (Frame pace + quantiles, Stages total/culprit + top `↳`
//!   host span + caches, Memory + Heap + GPU/CPU atlas + alloc) with graceful width shedding and
//!   a pixel-locked far-right chrome dock (`[GPU]/[CPU]`, `[Pause] [Export] [Expand] [Close]`).
//! - [`PerfLayout::RightTape`]: chromeless `52 pt` vertical wall strip.

use std::fmt::Write as _;

use rune::{Color, Direction, El, Side, TextStyle, col, el, row, text};

use crate::ui::charts::{ChartOpts, PerfChartKind};
use crate::ui::dock::PerfLayout;
use crate::ui::format::{
    format_1, format_2, format_activity, format_alloc_mean, format_bin_short, format_bytes_mb,
};
use crate::ui::memory_section::{ALLOC_WARN_BYTES, format_memory_tooltip, resolve_gfx_gauge};
use crate::ui::pace::{PaceTier, render_pace_cluster, render_renderer_chip};
use crate::ui::ring::base_ceil_for_budget;
use crate::ui::snapshot::{ProcessStatus, primary_memory};
use crate::ui::stage_section::{
    format_cache_tooltip, format_cache_whole, format_host_spans_tooltip, format_top_span_label,
    rank_host_spans,
};
use crate::ui::theme::{CARD_CORNER_RADIUS, typo};
use crate::ui::waterfall::{WATERFALL_STAGE_LABELS, WaterfallData, resolve_waterfall};
use crate::ui::{
    PanelViewCtx, bottom_dock_width, chart_el, chart_tray, export_icon_button, f32_canon_bits,
    freeze_icon_button, h_rule, pinned_bottom_dock, pinned_right_dock, sep_dot, v_rule_h,
};

/// Default card height (logical points) for [`PerfLayout::BottomTape`].
pub const BOTTOM_TAPE_HEIGHT: f32 = 36.0;

/// Default card width (logical points) for [`PerfLayout::RightTape`].
pub const RIGHT_TAPE_WIDTH: f32 = 52.0;

pub(crate) const BOTTOM_CTL_SIZE: f32 = 20.0;
pub(crate) const BOTTOM_CTL_ICON: f32 = 12.5;
pub(crate) const BOTTOM_CTL_RIGHT: f32 = 10.0;

pub(crate) const RIGHT_CTL_SIZE: f32 = 18.0;
pub(crate) const RIGHT_CTL_ICON: f32 = 12.0;
pub(crate) const RIGHT_CTL_TOP: f32 = 6.0;
pub(crate) const RIGHT_CTL_RIGHT: f32 = 7.0;

#[inline]
fn ltr(content: impl rune::IntoTextStr, font: TextStyle, color: Color) -> El {
    text(content)
        .font(font)
        .color(color)
        .nowrap()
        .dir(Direction::Ltr)
}

#[inline]
fn truncate_ltr(content: impl rune::IntoTextStr, font: TextStyle, color: Color) -> El {
    text(content)
        .font(font)
        .color(color)
        .truncate()
        .shrink()
        .min_w(0.0)
        .dir(Direction::Ltr)
}

fn format_waterfall_tooltip(wf: &WaterfallData) -> String {
    if !wf.has_data {
        return "Stages · waiting for stage samples".to_owned();
    }
    let mut out = String::with_capacity(160);
    write!(
        out,
        "Stages · {} ms ({}% of {} ms vsync)",
        format_1(Some(wf.total_ms)),
        wf.budget_pct,
        format_1(Some(wf.budget_ms))
    )
    .ok();
    let culprits = wf.culprit_names();
    if !culprits.is_empty() {
        out.push_str("\nCulprits: ");
        for (i, c) in culprits.iter().enumerate() {
            if i > 0 {
                out.push_str(" + ");
            }
            out.push_str(c);
        }
    }
    for (idx, &lbl) in WATERFALL_STAGE_LABELS.iter().enumerate() {
        let ms = wf.stages[idx];
        if ms > 0.0 {
            write!(out, "\n{lbl}: {} ms", format_2(Some(ms))).ok();
        }
    }
    if wf.unattr_ms > 0.0 {
        write!(out, "\nUnattributed: {} ms", format_2(Some(wf.unattr_ms))).ok();
    }
    out
}

/// Renders [`PerfLayout::BottomTape`]: a chart-free `36 pt` horizontal telemetry strip with
/// graceful width shedding and a pixel-locked far-right chrome dock.
pub(crate) fn render_bottom_tape<S: 'static>(ctx: &PanelViewCtx<'_, S>) -> El {
    let theme = &ctx.theme;
    let snap = &ctx.snapshot;
    let w = &snap.window;
    let l = &w.latency;
    let p = &snap.process;
    let vsync_ms = ctx.pace.vsync_ms;
    let card_w = (ctx.viewport[0] - 16.0).max(240.0);
    let dock_w = bottom_dock_width(ctx, false);

    let mem_supported = p.status != ProcessStatus::Unsupported;
    let pm = p
        .latest()
        .map(|s| primary_memory(s, cfg!(target_os = "windows")));
    let slope_mb = p.slope_mb_per_sec();
    let climbing = slope_mb.is_some_and(|s| s >= 0.25);

    // Conservative shedding thresholds sized for worst-case lagging strings so telemetry and
    // [GPU]/[CPU] stay strictly clear of the pinned right chrome dock across all widths.
    let show_notes = card_w >= 320.0;
    let show_chip = card_w >= 360.0;
    let show_stages = card_w >= 450.0;
    let show_mem = card_w >= 520.0 && mem_supported;
    let show_quantiles = card_w >= 700.0;
    let show_heap = show_mem && card_w >= 780.0;
    let show_span = show_stages && card_w >= 900.0;
    let show_gfx = show_mem && card_w >= 980.0;
    let show_alloc = show_mem && card_w >= 1_080.0;
    let show_input = show_quantiles && card_w >= 1_160.0;
    let show_cache = show_stages && card_w >= 1_240.0;

    // Group 1 (Frame): contiguous pace cluster + `p50  p95  p99.5` (+ `In` on wide viewports).
    let mut g1 = row()
        .key("bt-frame")
        .gap(10.0)
        .items_center()
        .shrink_by(0.0)
        .child(render_pace_cluster(
            "bt", ctx.pace, w.activity, l.breaches, w.capture, theme, true, show_notes,
        ));
    if show_quantiles {
        let p50_s = format_bin_short(l.p50, vsync_ms);
        let p95_s = format_bin_short(l.p95, vsync_ms);
        let p99_s = format_bin_short(l.p99, vsync_ms);
        let p995_s = format_bin_short(l.p995, vsync_ms);
        let max_s = format_1(l.max_ms);
        let input_ms = w
            .input_to_frame_p95_ms
            .filter(|v| v.is_finite())
            .or_else(|| w.latest_input_ms.filter(|v| v.is_finite()));
        let in_tip = match input_ms {
            Some(v) => format!("{} ms", format_1(Some(v))),
            None => "—".to_owned(),
        };
        let q_tip = format!(
            "Frame work & input latency · p50 {p50_s} ms · p95 {p95_s} ms · p99 {p99_s} ms · p99.5 {p995_s} ms · Max {max_s} ms · Input {in_tip}"
        );
        let qpair = |key: &'static str, lbl: &'static str, val: String, col: Color| {
            row()
                .key(key)
                .gap(3.0)
                .items_center()
                .shrink_by(0.0)
                .child(ltr(lbl, typo::MICRO, theme.text_faint))
                .child(ltr(val, typo::META_MED, col))
        };
        let mut qrow = row()
            .key("bt-quantiles")
            .gap(8.0)
            .items_center()
            .shrink_by(0.0)
            .help(q_tip)
            .help_delay(0.0)
            .help_side(Side::Top)
            .child(qpair("bt-p50", "p50", p50_s, theme.text_chrome))
            .child(qpair("bt-p95", "p95", p95_s, theme.text_chrome))
            .child(qpair("bt-p995", "p99.5", p995_s, theme.text_chrome));
        if show_input && let Some(v) = input_ms {
            qrow = qrow.child(qpair(
                "bt-in",
                "In",
                format!("{} ms", format_1(Some(v))),
                theme.text_muted,
            ));
        }
        g1 = g1.child(qrow);
    }

    let mut telemetry = row()
        .key("bt-telemetry")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(10.0)
        .items_center()
        .clip_soft(0.0)
        .child(g1);

    // Group 2 (Stages): `{total:.1} ms` (or vermilion `{total:.1} ms · {culprit}`) + `↳ top_span` + compact cache.
    if show_stages {
        let wf = resolve_waterfall(w, ctx.stage_mode, vsync_ms);
        let stage_tip = format_waterfall_tooltip(&wf);
        let (stg_text, stg_color) = if !wf.has_data {
            ("—".to_owned(), theme.text_faint)
        } else if let Some(culp_tag) = wf.tape_culprit_tag(card_w < 780.0) {
            (
                format!("{} ms · {culp_tag}", format_1(Some(wf.total_ms))),
                theme.vermilion,
            )
        } else {
            (
                format!("{} ms", format_1(Some(wf.total_ms))),
                theme.text_chrome,
            )
        };
        let mut g2 = row()
            .key("bt-stages")
            .gap(8.0)
            .items_center()
            .shrink_by(0.0)
            .child(
                row()
                    .key("bt-stg")
                    .items_center()
                    .shrink_by(0.0)
                    .help(stage_tip)
                    .help_delay(0.0)
                    .help_side(Side::Top)
                    .child(ltr(stg_text, typo::META_MED, stg_color)),
            );

        if show_span {
            let ranked = rank_host_spans(ctx.resolved_spans, 1);
            if let Some(sp) = ranked.first().copied() {
                let ms = sp.duration_ms();
                let hot = wf.is_span_hot(sp.stage, ms);
                let display_name = format_top_span_label(sp.name, 0, ctx.host_spans_top_system);
                let span_tip =
                    format_host_spans_tooltip(ctx.resolved_spans, ctx.host_spans_top_system);
                g2 = g2.child(
                    row()
                        .key("bt-span")
                        .max_w(160.0)
                        .gap(4.0)
                        .items_center()
                        .shrink_by(0.0)
                        .help(span_tip)
                        .help_delay(0.0)
                        .help_side(Side::Top)
                        .child(ltr(
                            "↳",
                            typo::MICRO,
                            if hot {
                                theme.vermilion
                            } else {
                                theme.text_faint
                            },
                        ))
                        .child(truncate_ltr(
                            display_name,
                            if hot { typo::MICRO_MED } else { typo::MICRO },
                            if hot {
                                theme.text_chrome
                            } else {
                                theme.text_muted
                            },
                        ))
                        .child(ltr(
                            format_2(Some(ms)),
                            typo::MICRO_MED,
                            if hot {
                                theme.vermilion
                            } else {
                                theme.text_muted
                            },
                        )),
                );
            }
        }

        if show_cache {
            let (memo_s, memo_cold) = format_cache_whole(w.caches.memo);
            let (paint_s, paint_cold) = format_cache_whole(w.caches.paint);
            let cache_tip = format!(
                "{}\n{}\n{}",
                format_cache_tooltip("View memo cache", w.caches.memo),
                format_cache_tooltip("PaintKeep cache", w.caches.paint),
                format_cache_tooltip("App cache", w.caches.app),
            );
            g2 = g2.child(
                row()
                    .key("bt-cache")
                    .gap(5.0)
                    .items_center()
                    .shrink_by(0.0)
                    .help(cache_tip)
                    .help_delay(0.0)
                    .help_side(Side::Top)
                    .child(ltr("Memo", typo::MICRO, theme.text_faint))
                    .child(ltr(
                        memo_s,
                        typo::MICRO_MED,
                        if memo_cold {
                            theme.amber
                        } else {
                            theme.text_muted
                        },
                    ))
                    .child(sep_dot("bt-csep", theme))
                    .child(ltr("Paint", typo::MICRO, theme.text_faint))
                    .child(ltr(
                        paint_s,
                        typo::MICRO_MED,
                        if paint_cold {
                            theme.amber
                        } else {
                            theme.text_muted
                        },
                    )),
            );
        }

        telemetry = telemetry.child(v_rule_h("bt-div-1", 16.0, theme)).child(g2);
    }

    // Group 3 (Memory): `{primary_mb} MB` (+ conditional amber `+{slope:.1}/s`) + `Heap` + `GPU`/`CPU atlas` + alloc.
    if show_mem {
        let mem_str = pm
            .map(|m| format_bytes_mb(m.bytes, false))
            .unwrap_or_else(|| "—".to_owned());
        let mut mem_primary = row()
            .key("bt-mem")
            .gap(4.0)
            .items_center()
            .shrink_by(0.0)
            .child(ltr(mem_str, typo::META_MED, theme.text_chrome));
        if climbing && let Some(s) = slope_mb {
            mem_primary =
                mem_primary.child(ltr(format!("+{s:.1}/s"), typo::MICRO_MED, theme.amber));
        }
        if let Some(m) = pm {
            mem_primary = mem_primary
                .help(format_memory_tooltip(&m, slope_mb, p.rest_drop_mb()))
                .help_delay(0.0)
                .help_side(Side::Top);
        }
        let mut g3 = row()
            .key("bt-mem-group")
            .gap(8.0)
            .items_center()
            .shrink_by(0.0)
            .child(mem_primary);

        if show_heap
            && let Some(heap_u64) =
                pm.and_then(|m| m.heap_bytes.and_then(|b| u64::try_from(b).ok()))
        {
            g3 = g3.child(
                row()
                    .key("bt-heap")
                    .gap(3.0)
                    .items_center()
                    .shrink_by(0.0)
                    .child(ltr("Heap", typo::MICRO, theme.text_faint))
                    .child(ltr(
                        format_bytes_mb(Some(heap_u64), false),
                        typo::MICRO_MED,
                        theme.text_muted,
                    )),
            );
        }

        if show_gfx {
            let gfx = resolve_gfx_gauge(ctx.renderer_kind, ctx.attribution.gauges);
            if gfx.has_value {
                g3 = g3.child(
                    row()
                        .key("bt-gfx")
                        .gap(3.0)
                        .items_center()
                        .shrink_by(0.0)
                        .help(gfx.tooltip)
                        .help_delay(0.0)
                        .help_side(Side::Top)
                        .child(ltr(gfx.label, typo::MICRO, theme.text_faint))
                        .child(ltr(gfx.value, typo::MICRO_MED, theme.text_muted)),
                );
            }
        }

        if show_alloc && let Some(alloc) = w.mean_alloc_bytes.filter(|v| v.is_finite()) {
            let alloc_warn = alloc > ALLOC_WARN_BYTES;
            g3 = g3.child(
                row()
                    .key("bt-alloc")
                    .items_center()
                    .shrink_by(0.0)
                    .help("UI frame allocation rate (> 100 KB/f amber)")
                    .help_delay(0.0)
                    .help_side(Side::Top)
                    .child(ltr(
                        format_alloc_mean(Some(alloc)),
                        typo::MICRO_MED,
                        if alloc_warn {
                            theme.amber
                        } else {
                            theme.text_muted
                        },
                    )),
            );
        }

        telemetry = telemetry.child(v_rule_h("bt-div-2", 16.0, theme)).child(g3);
    }

    // Far-Right Chrome Dock strictly separate from telemetry: `│ [GPU]/[CPU]` + pixel-locked dock reserve.
    let mut right_chrome = row()
        .key("bt-chrome")
        .gap(6.0)
        .items_center()
        .shrink_by(0.0);
    if show_chip {
        right_chrome =
            right_chrome
                .child(v_rule_h("bt-div-3", 16.0, theme))
                .child(render_renderer_chip(
                    "bt-renderer",
                    ctx.renderer_kind,
                    theme,
                ));
    }
    right_chrome = right_chrome.child(el().size(dock_w, 1.0).shrink_by(0.0));

    let body = row()
        .key("perf-bottom-tape")
        .w_full()
        .h_full()
        .pl(12.0)
        .pr(BOTTOM_CTL_RIGHT)
        .gap(8.0)
        .items_center()
        .child(telemetry)
        .child(right_chrome);

    let dock_top = (BOTTOM_TAPE_HEIGHT - BOTTOM_CTL_SIZE) * 0.5;
    let pinned = pinned_bottom_dock(ctx, PerfLayout::BottomTape, dock_top);

    el().key("perf-bottom-card")
        .role("region")
        .label(ctx.title)
        .w_full()
        .h(BOTTOM_TAPE_HEIGHT)
        .fill(theme.bg_base)
        .border(0.5, theme.border_base)
        .radius(CARD_CORNER_RADIUS)
        .clip_rounded(CARD_CORNER_RADIUS)
        .shrink_by(0.0)
        .child(body)
        .child(pinned)
}

/// Renders [`PerfLayout::RightTape`]: a `52 pt` chromeless full-height vertical strip.
pub(crate) fn render_right_tape<S: 'static>(ctx: &PanelViewCtx<'_, S>) -> El {
    let theme = &ctx.theme;
    let snap = &ctx.snapshot;
    let w = &snap.window;
    let p = &snap.process;
    let vsync_ms = ctx.pace.vsync_ms;
    let ceil = w
        .resolved_ceil_ms()
        .max(base_ceil_for_budget(ctx.budget_ms));
    let card_h = (ctx.viewport[1] - 8.0).max(200.0);
    let track_w = (RIGHT_TAPE_WIDTH - 14.0).clamp(24.0, 36.0);
    let mem_supported = p.status != ProcessStatus::Unsupported;
    let mem_ready = p.status == ProcessStatus::Available;
    let show_mini_spark = mem_ready && card_h >= 360.0;
    let show_freeze = card_h >= 320.0;
    let show_export = ctx.export_enabled && card_h >= 280.0;
    let pm = p
        .latest()
        .map(|s| primary_memory(s, cfg!(target_os = "windows")));
    let slope_mb = p.slope_mb_per_sec();
    let climbing = mem_supported && slope_mb.is_some_and(|s| s >= 0.25);

    let pace_color = match ctx.pace.tier {
        PaceTier::Calm => theme.text_chrome,
        PaceTier::Slipping => theme.amber,
        PaceTier::Lagging => theme.vermilion,
    };
    let head = col()
        .key("rt-head")
        .items_center()
        .gap(1.5)
        .shrink_by(0.0)
        .child(ltr(
            ctx.pace.pace_hz.to_string(),
            typo::KPI_TAPE_V,
            pace_color,
        ))
        .child(ltr("Hz", typo::TINY, theme.text_faint))
        .child(el().pt(1.0).center().child(ltr(
            format_activity(w.activity, true),
            typo::AXIS,
            theme.text_muted,
        )));

    let tray_ver = (
        ctx.observer.identity(),
        ctx.live_bars,
        if ctx.live_bars {
            (0, 0)
        } else {
            (ctx.pub_rev, w.revision)
        },
        f32_canon_bits(ceil),
        f32_canon_bits(ctx.budget_ms),
        track_w as i32,
        *theme,
    );
    let tray = rune::memo("rt-tray", tray_ver, || {
        let tape_opts = ChartOpts {
            ceil_ms: Some(ceil),
            ..ChartOpts::default()
        };
        chart_tray(
            "rt-tray",
            theme,
            5.0,
            2.0,
            chart_el("rt-tape-chart", ctx, PerfChartKind::TapeV, tape_opts),
        )
        .w(track_w + 4.0)
        .grow(1.0)
        .min_h(48.0)
    });

    let wf = resolve_waterfall(w, ctx.stage_mode, vsync_ms);
    let culprits = wf.culprit_names();
    let (stg_label, stg_color) = if let Some(&first) = culprits.first() {
        let short = if first == "Unattributed" {
            "Unattr"
        } else {
            first
        };
        (short, theme.vermilion)
    } else if wf.has_data {
        let best_idx = wf
            .stages
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map_or(0, |(i, _)| i);
        (WATERFALL_STAGE_LABELS[best_idx], theme.text_muted)
    } else {
        ("—", theme.text_faint)
    };
    let mut stage_col = col()
        .key("rt-stg")
        .items_center()
        .gap(1.0)
        .shrink_by(0.0)
        .child(
            truncate_ltr(
                stg_label,
                if !culprits.is_empty() {
                    typo::TINY_MED
                } else {
                    typo::TINY
                },
                stg_color,
            )
            .max_w(RIGHT_TAPE_WIDTH - 10.0),
        );
    if wf.has_data {
        stage_col = stage_col.child(ltr(
            format!("{}%", wf.budget_pct),
            typo::AXIS,
            if wf.budget_pct > 100 {
                theme.vermilion
            } else {
                theme.text_faint
            },
        ));
    }

    let mut foot = col()
        .key("rt-foot")
        .w_full()
        .items_center()
        .gap(5.0)
        .shrink_by(0.0)
        .child(stage_col)
        .child(h_rule("rt-fr-1", theme));

    if mem_supported {
        let mem_short = pm
            .map(|m| format_bytes_mb(m.bytes, true))
            .unwrap_or_else(|| "—".to_owned());
        let mut mem_col = col()
            .key("rt-mem")
            .items_center()
            .gap(4.0)
            .shrink_by(0.0)
            .child(ltr(
                mem_short,
                typo::MEM_TAPE_V,
                if climbing {
                    theme.amber
                } else {
                    theme.text_chrome
                },
            ));
        if let Some(m) = pm {
            mem_col = mem_col
                .help(format_memory_tooltip(&m, slope_mb, p.rest_drop_mb()))
                .help_delay(0.0)
                .help_side(Side::Left);
        }
        if show_mini_spark {
            let latest_spark = p.latest().map(|s| {
                (
                    s.at_ms.to_bits(),
                    s.footprint_bytes,
                    s.footprint_peak_bytes,
                    s.resident_bytes,
                    s.resident_peak_bytes,
                    s.anonymous_resident_bytes,
                )
            });
            let static_pub = if ctx.live_bars { 0 } else { ctx.pub_rev };
            let spark_ver = (
                static_pub,
                p.revision,
                p.status,
                p.samples.len(),
                latest_spark,
                climbing,
                track_w as i32,
                *theme,
            );
            let mini_tray = rune::memo("rt-mem-tray", spark_ver, || {
                chart_tray(
                    "rt-mem-tray",
                    theme,
                    4.0,
                    2.0,
                    chart_el(
                        "rt-mem-chart",
                        ctx,
                        PerfChartKind::MemorySparkMini,
                        ChartOpts::default(),
                    )
                    .size(track_w, 20.0),
                )
                .size(track_w + 4.0, 24.0)
                .shrink_by(0.0)
            });
            mem_col = mem_col.child(mini_tray);
        }
        foot = foot.child(mem_col);
    }

    foot = foot.child(render_renderer_chip(
        "rt-renderer",
        ctx.renderer_kind,
        theme,
    ));

    if show_freeze {
        foot = foot.child(freeze_icon_button("rt-freeze", ctx, w.capture, 22.0, 11.0));
    }
    if show_export {
        foot = foot.child(export_icon_button(
            "rt-export",
            ctx,
            w.has_frames(),
            22.0,
            12.5,
        ));
    }

    let body = col()
        .key("perf-right-tape")
        .w_full()
        .h_full()
        .px(5.0)
        .pt(RIGHT_CTL_TOP + RIGHT_CTL_SIZE + 6.0)
        .pb(8.0)
        .gap(6.0)
        .items_center()
        .child(head)
        .child(tray)
        .child(foot);

    let pinned = pinned_right_dock(ctx, PerfLayout::RightTape);

    el().key("perf-right-card")
        .role("region")
        .label(ctx.title)
        .w(RIGHT_TAPE_WIDTH)
        .h_full()
        .fill(theme.bg_base)
        .border(0.5, theme.border_base)
        .radius(CARD_CORNER_RADIUS)
        .clip_rounded(CARD_CORNER_RADIUS)
        .shrink_by(0.0)
        .child(body)
        .child(pinned)
}
