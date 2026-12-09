//! Reusable Frame, Stages (+ host spans), and Memory (+ byte gauges) sections shared by
//! [`super::layout_full`]'s `BottomFull` and `RightFull` instrument decks.

use rune::{Direction, El, col, el, row, text};

use crate::Capture;
use crate::ui::charts::{ChartOpts, PerfChartKind, StageMode, resolve_stage_slices};
use crate::ui::format::{
    format_1, format_2, format_activity, format_alloc_mean, format_bin_short, format_cache_pct,
    format_span_us, stage_pretty_label, stage_to_group_key,
};
use crate::ui::ring::DEFAULT_BUDGET_MS;
use crate::ui::snapshot::VerdictKind;
use crate::ui::theme::{PerfTheme, typo};
use crate::ui::{
    PanelViewCtx, PerfAction, PerfSpanEntry, capture_controls, chart_el, chart_tray,
    ghost_button, h_rule, led_dot, sep_dot,
};

fn right_cell(w: f32, child: El) -> El {
    row().w(w).justify_end().items_center().shrink_by(0.0).child(child)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_frame_section<S: 'static>(
    ctx: &PanelViewCtx<'_, S>,
    key_prefix: &str,
    plot_w: f32,
    plot_h: f32,
    alloc_h: f32,
    stacked: bool,
    trailing: Option<El>,
) -> El {
    let theme = &ctx.theme;
    let w = &ctx.snapshot.window;
    let l = &w.latency;
    let budget = if l.budget_ms.is_finite() && l.budget_ms > 0.0 {
        l.budget_ms
    } else {
        f64::from(DEFAULT_BUDGET_MS)
    };
    let ceil = w.resolved_ceil_ms();
    let exact_plot_h = plot_h.round().max(34.0);
    let ah = alloc_h.round().max(12.0);
    let has_actions = trailing.is_some();
    let export_pad = if ctx.export_enabled { 22.0 } else { 0.0 };
    let tight_ctl = plot_w < 280.0 + export_pad;
    let narrow_title = plot_w < 210.0;
    let show_act = if stacked {
        plot_w >= 210.0
    } else {
        plot_w >= (if has_actions { 360.0 } else { 240.0 }) + export_pad
    };
    let show_status = !stacked && plot_w >= (if has_actions { 470.0 } else { 350.0 }) + export_pad;
    let show_p50_p95 = !stacked || plot_w >= 250.0;
    let show_p99 = plot_w >= 285.0;
    let show_input = !stacked && plot_w >= 390.0;
    let show_stacked_status = plot_w >= 230.0;
    let tight_stacked_ctl = plot_w < 230.0 + if ctx.export_enabled { 26.0 } else { 0.0 };

    let status_text = match w.capture {
        Capture::Frozen => "Frozen".to_owned(),
        Capture::ArmedTrigger => "Armed".to_owned(),
        Capture::Live => match l.verdict {
            VerdictKind::Warming => format!("{}/{}", l.count, l.minimum_samples),
            VerdictKind::Calm | VerdictKind::Breach if l.breaches > 0 => {
                format!("{} over", l.breaches)
            }
            VerdictKind::Calm | VerdictKind::Breach => "Within budget".to_owned(),
        },
    };
    let status_muted = l.breaches > 0 || w.capture != Capture::Live;

    let mut hdr_left = row()
        .gap(5.0)
        .items_center()
        .shrink()
        .min_w(0.0)
        .child(led_dot(&format!("{key_prefix}-led"), theme, l.verdict, w.activity))
        .child(
            text(if narrow_title { "Frame" } else { "Frame time" })
                .font(typo::SECTION_TITLE)
                .color(theme.text_muted)
                .nowrap()
                .dir(Direction::Ltr),
        );
    if show_act {
        hdr_left = hdr_left.child(sep_dot(&format!("{key_prefix}-s0"), theme)).child(
            text(format_activity(w.activity, false))
                .font(typo::META)
                .color(theme.text_muted)
                .nowrap()
                .dir(Direction::Ltr),
        );
    }
    if show_status {
        hdr_left = hdr_left.child(sep_dot(&format!("{key_prefix}-s1"), theme)).child(
            text(status_text.clone())
                .font(typo::MICRO)
                .color(if status_muted { theme.text_muted } else { theme.text_faint })
                .nowrap()
                .dir(Direction::Ltr),
        );
    }

    let hdr_right = if stacked {
        trailing.unwrap_or_else(row)
    } else {
        let mut r = row()
            .gap(6.0)
            .items_center()
            .shrink_by(0.0)
            .child(capture_controls(ctx, w.capture, w.has_frames(), tight_ctl || has_actions));
        if let Some(tr) = trailing {
            r = r.child(tr);
        }
        r
    };

    let header = row()
        .key(format!("{key_prefix}-hdr"))
        .w_full()
        .h(18.0)
        .items_center()
        .justify_between()
        .gap(6.0)
        .shrink_by(0.0)
        .child(hdr_left)
        .child(hdr_right);

    let mut kpi = row()
        .key(format!("{key_prefix}-kpi"))
        .w_full()
        .h(18.0)
        .gap(5.0)
        .items_center()
        .shrink_by(0.0)
        .clip_soft(0.0)
        .child(
            text(format!("{} ms", format_bin_short(l.p995, budget)))
                .font(typo::KPI_HERO)
                .color(theme.text_chrome)
                .nowrap()
                .dir(Direction::Ltr),
        )
        .child(text("p99.5").font(typo::MICRO).color(theme.text_faint).nowrap().dir(Direction::Ltr));

    if show_p50_p95 {
        kpi = kpi
            .child(sep_dot(&format!("{key_prefix}-ks1"), theme))
            .child(text("p50").font(typo::MICRO).color(theme.text_faint).nowrap().dir(Direction::Ltr))
            .child(
                text(format_bin_short(l.p50, budget))
                    .font(typo::META_MED)
                    .color(theme.text_chrome)
                    .nowrap()
                    .dir(Direction::Ltr),
            )
            .child(sep_dot(&format!("{key_prefix}-ks2"), theme))
            .child(text("p95").font(typo::MICRO).color(theme.text_faint).nowrap().dir(Direction::Ltr))
            .child(
                text(format_bin_short(l.p95, budget))
                    .font(typo::META_MED)
                    .color(theme.text_chrome)
                    .nowrap()
                    .dir(Direction::Ltr),
            );
    }
    if show_p99 {
        kpi = kpi
            .child(sep_dot(&format!("{key_prefix}-ks3"), theme))
            .child(text("p99").font(typo::MICRO).color(theme.text_faint).nowrap().dir(Direction::Ltr))
            .child(
                text(format_bin_short(l.p99, budget))
                    .font(typo::META_MED)
                    .color(theme.text_chrome)
                    .nowrap()
                    .dir(Direction::Ltr),
            );
    }
    if show_input && let Some(in_ms) = w.latest_input_ms.filter(|v| v.is_finite()) {
        kpi = kpi
            .child(sep_dot(&format!("{key_prefix}-ks4"), theme))
            .child(
                text("Input").font(typo::MICRO).color(theme.text_faint).nowrap().dir(Direction::Ltr),
            )
            .child(
                text(format!("{} ms", format_1(Some(in_ms))))
                    .font(typo::META)
                    .color(theme.text_muted)
                    .nowrap()
                    .dir(Direction::Ltr),
            );
    }

    let top_label = format!("{}", ceil.round() as i64);
    let budget_f = budget as f32;
    let budget_label = if budget_f.fract().abs() < 1e-3 {
        format!("{}", budget_f.round() as i64)
    } else {
        format!("{budget_f:.1}")
    };
    let axis_w = if budget_label.len() >= 3 {
        21.0
    } else if ceil >= 10.0 {
        17.0
    } else {
        14.0
    };
    let tray_h = exact_plot_h + 6.0;
    let inner_plot_h = (exact_plot_h - 4.0).max(10.0);
    let budget_top = 6.0 + inner_plot_h * (1.0 - budget_f / ceil) - 5.5;
    let show_budget_tick = budget_top >= 14.0 && budget_top <= tray_h - 23.0;

    let mut axis = el()
        .key(format!("{key_prefix}-axis"))
        .w(axis_w)
        .h(tray_h)
        .shrink_by(0.0)
        .child(el().pin(None, Some(3.0), Some(0.0), None).child(right_cell(
            axis_w,
            text(top_label).font(typo::AXIS).color(theme.text_faint).nowrap().dir(Direction::Ltr),
        )));
    if show_budget_tick {
        axis = axis.child(el().pin(None, Some(budget_top), Some(0.0), None).child(right_cell(
            axis_w,
            text(budget_label)
                .font(typo::AXIS)
                .color(theme.text_muted)
                .nowrap()
                .dir(Direction::Ltr),
        )));
    }
    axis = axis.child(
        el().pin(None, Some((tray_h - 11.0).max(14.0)), Some(0.0), None).child(right_cell(
            axis_w,
            text("0").font(typo::AXIS).color(theme.text_faint).nowrap().dir(Direction::Ltr),
        )),
    );

    let hist_opts = ChartOpts { ceil_ms: Some(ceil), ..ChartOpts::default() };
    let hist_tray = chart_tray(
        &format!("{key_prefix}-hist-tray"),
        theme,
        6.0,
        3.0,
        chart_el(&format!("{key_prefix}-hist"), ctx, PerfChartKind::Histogram, hist_opts),
    )
    .grow(1.0)
    .shrink()
    .min_w(40.0)
    .h(tray_h)
    .help(format!(
        "Frame work time vs {} ms budget (bars strictly above budget highlighted)",
        format_1(Some(budget))
    ));

    let hist_row = row()
        .key(format!("{key_prefix}-hist-row"))
        .w_full()
        .h(tray_h)
        .gap(5.0)
        .items_stretch()
        .shrink_by(0.0)
        .child(axis)
        .child(hist_tray);

    let alloc_tray = chart_tray(
        &format!("{key_prefix}-alloc-tray"),
        theme,
        4.0,
        2.0,
        chart_el(&format!("{key_prefix}-alloc"), ctx, PerfChartKind::Alloc, ChartOpts::default()),
    )
    .grow(1.0)
    .shrink()
    .min_w(40.0)
    .h(ah + 4.0)
    .help("Per-frame UI thread allocations");

    let alloc_row = row()
        .key(format!("{key_prefix}-alloc-row"))
        .w_full()
        .h(ah + 4.0)
        .gap(5.0)
        .items_center()
        .shrink_by(0.0)
        .child(el().size(axis_w, 1.0).shrink_by(0.0))
        .child(alloc_tray)
        .child(
            text(format_alloc_mean(w.mean_alloc_bytes))
                .font(typo::AXIS)
                .color(theme.text_faint)
                .nowrap()
                .dir(Direction::Ltr),
        );

    let mut section = col()
        .key(format!("{key_prefix}-frame"))
        .w_full()
        .h_full()
        .gap(5.0)
        .child(header)
        .child(kpi);

    if stacked {
        let mut ctl_row = row()
            .key(format!("{key_prefix}-ctl-row"))
            .w_full()
            .h(18.0)
            .items_center()
            .justify_between()
            .gap(4.0)
            .shrink_by(0.0)
            .child(capture_controls(ctx, w.capture, w.has_frames(), tight_stacked_ctl));
        if show_stacked_status {
            ctl_row = ctl_row.child(
                text(status_text)
                    .font(typo::MICRO)
                    .color(if status_muted { theme.text_muted } else { theme.text_faint })
                    .nowrap()
                    .dir(Direction::Ltr),
            );
        }
        section = section.child(ctl_row);
    }

    section.child(hist_row).child(alloc_row)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_stage_section<S: 'static>(
    ctx: &PanelViewCtx<'_, S>,
    key_prefix: &str,
    ring_size: f32,
    show_caches: bool,
    trailing_reserve: f32,
    section_w: f32,
    max_host_spans: usize,
) -> El {
    let theme = &ctx.theme;
    let w = &ctx.snapshot.window;
    let mode = ctx.stage_mode;
    let resolved = resolve_stage_slices(w, mode);
    let is_breach = w.latency.verdict == VerdictKind::Breach;
    let culprit_stage = if is_breach { w.dominant_breach_stage } else { None };
    let culprit_group = culprit_stage.map(stage_to_group_key);
    let culprit_pretty = culprit_stage.map(stage_pretty_label);
    let show_culprit = culprit_pretty.is_some()
        && (if trailing_reserve > 0.0 { section_w >= 250.0 } else { section_w >= 205.0 });
    let narrow_rows = section_w < 235.0;
    let rs = ring_size.round().max(54.0);
    let sw = if rs >= 78.0 { 7.5 } else { 6.5 };

    let mut hdr_left = row()
        .gap(6.0)
        .items_center()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .clip_soft(0.0)
        .child(
            text("Stages")
                .font(typo::SECTION_TITLE)
                .color(theme.text_muted)
                .nowrap()
                .shrink_by(0.0)
                .dir(Direction::Ltr),
        );
    if show_culprit && let Some(pretty) = culprit_pretty {
        hdr_left = hdr_left.child(sep_dot(&format!("{key_prefix}-cs"), theme)).child(
            text(pretty)
                .font(typo::MICRO_MED)
                .color(theme.text_muted)
                .truncate()
                .shrink()
                .min_w(0.0)
                .dir(Direction::Ltr),
        );
    }

    let mut hdr_right = row()
        .gap(2.0)
        .items_center()
        .shrink_by(0.0)
        .child(ghost_button(
            &format!("{key_prefix}-avg"),
            ctx,
            "Avg",
            "Average stage durations",
            "Rolling mean stage durations",
            Some(mode == StageMode::Avg),
            None,
            PerfAction::SetStageMode(StageMode::Avg),
        ))
        .child(sep_dot(&format!("{key_prefix}-ms"), theme))
        .child(ghost_button(
            &format!("{key_prefix}-spike"),
            ctx,
            "Spike",
            "Spike stage durations",
            "Worst captured frame stage breakdown",
            Some(mode == StageMode::Spike),
            None,
            PerfAction::SetStageMode(StageMode::Spike),
        ));
    if trailing_reserve > 0.0 {
        hdr_right = hdr_right.child(el().size(trailing_reserve, 1.0).shrink_by(0.0));
    }

    let header = row()
        .key(format!("{key_prefix}-shdr"))
        .w_full()
        .h(18.0)
        .items_center()
        .justify_between()
        .gap(6.0)
        .shrink_by(0.0)
        .child(hdr_left)
        .child(hdr_right);

    let (slices, total, center_ms) = match resolved {
        Some((sl, t, c)) => (sl, t, Some(c)),
        None => (Vec::new(), 0.0, None),
    };
    let active_culprit = if !slices.is_empty() { culprit_group } else { None };
    let ring_opts = ChartOpts {
        stage_mode: mode,
        stroke_width: Some(sw),
        culprit_key: active_culprit,
        ..ChartOpts::default()
    };
    let ring_box = el()
        .key(format!("{key_prefix}-ring-box"))
        .size(rs, rs)
        .shrink_by(0.0)
        .child(chart_el(&format!("{key_prefix}-ring"), ctx, PerfChartKind::StageRing, ring_opts))
        .child(
            col()
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .center()
                .child(
                    text(center_ms.map_or_else(|| "—".to_owned(), |v| format_1(Some(v))))
                        .font(if rs >= 78.0 { typo::RING_CENTER_LG } else { typo::RING_CENTER_SM })
                        .color(theme.text_chrome)
                        .nowrap()
                        .dir(Direction::Ltr),
                )
                .child(
                    text("ms").font(typo::TINY).color(theme.text_faint).nowrap().dir(Direction::Ltr),
                ),
        );

    let denom = center_ms.unwrap_or(0.0).max(total);
    let rows_el = if slices.is_empty() {
        col().grow(1.0).min_w(0.0).center().child(
            text(if mode == StageMode::Spike {
                "No spike breakdown yet"
            } else {
                "Waiting for stage samples"
            })
            .font(typo::MICRO)
            .color(theme.text_faint)
            .nowrap()
            .dir(Direction::Ltr),
        )
    } else {
        let row_h = if slices.len() >= 8 {
            13.0
        } else if slices.len() >= 7 {
            14.0
        } else {
            15.0
        };
        let row_gap = if slices.len() >= 7 { 1.5 } else { 2.5 };
        let gap_x = if narrow_rows { 4.0 } else { 6.0 };
        let val_w = if narrow_rows { 42.0 } else { 48.0 };
        let pct_w = if narrow_rows { 22.0 } else { 27.0 };
        let max_rows = if !ctx.attribution.spans.is_empty() && max_host_spans > 0 { 5 } else { 8 };
        let mut rcol = col()
            .key(format!("{key_prefix}-srows"))
            .grow(1.0)
            .min_w(0.0)
            .gap(row_gap)
            .justify_center();
        for (idx, sl) in slices.iter().take(max_rows).enumerate() {
            let is_culprit = active_culprit == Some(sl.key);
            let swatch = if is_culprit {
                theme.vermilion
            } else {
                theme.stages.get(sl.ramp).copied().unwrap_or(theme.bar_calm)
            };
            let pct = if denom > 0.0 { ((sl.ms / denom) * 100.0).round() as u32 } else { 0 };
            let lbl_font = match (narrow_rows, is_culprit) {
                (true, true) => typo::ROW_LABEL_NARROW_MED,
                (true, false) => typo::ROW_LABEL_NARROW,
                (false, true) => typo::ROW_LABEL_MED,
                (false, false) => typo::ROW_LABEL,
            };
            let val_font = if narrow_rows { typo::ROW_VALUE_NARROW } else { typo::ROW_VALUE };
            rcol = rcol.child(
                row()
                    .key(format!("{key_prefix}-sr-{idx}"))
                    .w_full()
                    .h(row_h)
                    .items_center()
                    .gap(gap_x)
                    .child(el().size(5.0, 5.0).radius(1.5).fill(swatch).shrink_by(0.0))
                    .child(
                        text(sl.label)
                            .font(lbl_font)
                            .color(if is_culprit { theme.text_chrome } else { theme.text_muted })
                            .truncate()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .dir(Direction::Ltr),
                    )
                    .child(right_cell(
                        val_w,
                        text(format!("{} ms", format_2(Some(sl.ms))))
                            .font(val_font)
                            .color(theme.text_chrome)
                            .nowrap()
                            .dir(Direction::Ltr),
                    ))
                    .child(right_cell(
                        pct_w,
                        text(format!("{pct}%"))
                            .font(typo::AXIS)
                            .color(theme.text_faint)
                            .nowrap()
                            .dir(Direction::Ltr),
                    )),
            );
        }
        rcol
    };

    let main_row = row()
        .key(format!("{key_prefix}-smain"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .items_center()
        .child(ring_box)
        .child(rows_el);

    let mut sec = col()
        .key(format!("{key_prefix}-stages"))
        .w_full()
        .h_full()
        .gap(6.0)
        .child(header)
        .child(main_row);

    if max_host_spans > 0 && !ctx.attribution.spans.is_empty() {
        sec = sec.child(render_host_spans(key_prefix, ctx.attribution.spans, max_host_spans, theme));
    }

    if show_caches {
        let (memo_s, memo_cold) = format_cache_pct(w.caches.memo);
        let (paint_s, paint_cold) = format_cache_pct(w.caches.paint);
        let (app_s, app_cold) = format_cache_pct(w.caches.app);
        let pair = |lbl: &'static str, val: String, cold: bool| {
            row()
                .gap(4.0)
                .items_center()
                .shrink_by(0.0)
                .child(
                    text(lbl).font(typo::MICRO).color(theme.text_faint).nowrap().dir(Direction::Ltr),
                )
                .child(
                    text(val)
                        .font(typo::MICRO_MED)
                        .color(if cold { theme.amber } else { theme.text_muted })
                        .nowrap()
                        .dir(Direction::Ltr),
                )
        };
        sec = sec.child(h_rule(&format!("{key_prefix}-cr"), theme)).child(
            row()
                .key(format!("{key_prefix}-caches"))
                .w_full()
                .h(14.0)
                .items_center()
                .gap(6.0)
                .shrink_by(0.0)
                .clip_soft(0.0)
                .child(pair("Memo", memo_s, memo_cold))
                .child(sep_dot(&format!("{key_prefix}-c1"), theme))
                .child(pair("Paint", paint_s, paint_cold))
                .child(sep_dot(&format!("{key_prefix}-c2"), theme))
                .child(pair("App", app_s, app_cold)),
        );
    }

    sec
}

fn render_host_spans(
    key_prefix: &str,
    spans: &[PerfSpanEntry<'_>],
    max_rows: usize,
    theme: &PerfTheme,
) -> El {
    let mut ranked: Vec<&PerfSpanEntry<'_>> = spans.iter().collect();
    ranked.sort_by(|a, b| b.duration_us.cmp(&a.duration_us));
    let mut box_col = col()
        .key(format!("{key_prefix}-hspans"))
        .w_full()
        .gap(1.5)
        .shrink_by(0.0)
        .child(h_rule(&format!("{key_prefix}-hsr"), theme));
    for (idx, sp) in ranked.into_iter().take(max_rows).enumerate() {
        let label = match sp.stage {
            Some(st) => format!("{st}/{}", sp.name),
            None => sp.name.to_owned(),
        };
        let mut r = row()
            .key(format!("{key_prefix}-hsp-{idx}"))
            .w_full()
            .h(13.0)
            .items_center()
            .gap(6.0)
            .child(
                text(label)
                    .font(typo::ROW_LABEL_NARROW)
                    .color(theme.text_muted)
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .dir(Direction::Ltr),
            )
            .child(right_cell(
                48.0,
                text(format_span_us(sp.duration_us))
                    .font(typo::ROW_VALUE_NARROW)
                    .color(theme.text_chrome)
                    .nowrap()
                    .dir(Direction::Ltr),
            ));
        if let Some(pct) = sp.share_pct.filter(|v| v.is_finite()) {
            r = r.child(right_cell(
                24.0,
                text(format!("{}%", pct.round().clamp(0.0, 100.0) as u32))
                    .font(typo::AXIS)
                    .color(theme.text_faint)
                    .nowrap()
                    .dir(Direction::Ltr),
            ));
        }
        box_col = box_col.child(r);
    }
    box_col
}

