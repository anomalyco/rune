//! Reusable Frame, Stages (+ host spans), and Memory (+ byte gauges) sections shared by
//! [`super::layout_full`]'s `BottomFull` and `RightFull` instrument decks.

use rune::{Color, Direction, El, TextStyle, col, el, row, text};

use crate::Capture;
use crate::ui::charts::{ChartOpts, PerfChartKind};
use crate::ui::format::{
    format_1, format_1_key, format_activity, format_alloc_mean, format_alloc_mean_key,
    format_bin_short,
};
use crate::ui::ring::DEFAULT_BUDGET_MS;
use crate::ui::snapshot::{BinMetrics, VerdictKind};
use crate::ui::theme::typo;
use crate::ui::{
    PanelViewCtx, capture_controls, chart_el, chart_tray, f32_canon_bits, led_dot, sep_dot,
};

#[inline]
fn bin_key(bin: Option<BinMetrics>) -> Option<(u64, bool)> {
    let b = bin.filter(|b| b.lower_ms.is_finite())?;
    let lower = if b.lower_ms == 0.0 { 0.0 } else { b.lower_ms };
    Some((lower.to_bits(), b.upper_exclusive_ms.is_none()))
}

/// No-wrap left-to-right text in `font` and `color`.
fn ltr(content: impl rune::IntoTextStr, font: TextStyle, color: Color) -> El {
    text(content)
        .font(font)
        .color(color)
        .nowrap()
        .dir(Direction::Ltr)
}

/// Right-aligned axis label pinned `top` px below the axis column's top edge.
fn axis_tick(axis_w: f32, top: f32, label: impl rune::IntoTextStr, color: Color) -> El {
    el().pin(None, Some(top), Some(0.0), None)
        .child(right_cell(axis_w, ltr(label, typo::AXIS, color)))
}

pub(crate) fn right_cell(w: f32, child: El) -> El {
    row()
        .w(w)
        .justify_end()
        .items_center()
        .shrink_by(0.0)
        .child(child)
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
    let status_color = if l.breaches > 0 || w.capture != Capture::Live {
        theme.text_muted
    } else {
        theme.text_faint
    };

    let mut hdr_left = row()
        .gap(5.0)
        .items_center()
        .shrink()
        .min_w(0.0)
        .child(led_dot(
            &[key_prefix, "-led"].concat(),
            theme,
            l.verdict,
            w.activity,
        ))
        .child(ltr(
            if narrow_title { "Frame" } else { "Frame time" },
            typo::SECTION_TITLE,
            theme.text_muted,
        ));
    if show_act {
        hdr_left = hdr_left
            .child(sep_dot(&[key_prefix, "-s0"].concat(), theme))
            .child(ltr(
                format_activity(w.activity, false),
                typo::META,
                theme.text_muted,
            ));
    }
    if show_status {
        hdr_left = hdr_left
            .child(sep_dot(&[key_prefix, "-s1"].concat(), theme))
            .child(ltr(status_text.clone(), typo::MICRO, status_color));
    }

    let hdr_right = if stacked {
        trailing.unwrap_or_else(row)
    } else {
        let mut r = row()
            .gap(6.0)
            .items_center()
            .shrink_by(0.0)
            .child(capture_controls(
                ctx,
                w.capture,
                w.has_frames(),
                tight_ctl || has_actions,
            ));
        if let Some(tr) = trailing {
            r = r.child(tr);
        }
        r
    };

    let header = row()
        .key([key_prefix, "-hdr"].concat())
        .w_full()
        .h(18.0)
        .items_center()
        .justify_between()
        .gap(6.0)
        .shrink_by(0.0)
        .child(hdr_left)
        .child(hdr_right);

    let budget_f = budget as f32;
    let kpi_ver = (
        bin_key(l.p995),
        budget.to_bits(),
        show_p50_p95,
        show_p50_p95.then(|| bin_key(l.p50)),
        show_p50_p95.then(|| bin_key(l.p95)),
        show_p99,
        show_p99.then(|| bin_key(l.p99)),
        show_input
            .then(|| {
                w.latest_input_ms
                    .filter(|v| v.is_finite())
                    .map(|v| format_1_key(Some(v)))
            })
            .flatten(),
        *theme,
    );
    let kpi = rune::memo([key_prefix, "-kpi"].concat(), kpi_ver, || {
        let mut kpi = row()
            .key([key_prefix, "-kpi"].concat())
            .w_full()
            .h(18.0)
            .gap(5.0)
            .items_center()
            .shrink_by(0.0)
            .clip_soft(0.0)
            .child(ltr(
                {
                    let mut p995 = format_bin_short(l.p995, budget);
                    p995.push_str(" ms");
                    p995
                },
                typo::KPI_HERO,
                theme.text_chrome,
            ))
            .child(ltr("p99.5", typo::MICRO, theme.text_faint));
        let pair = |kpi: El, sep: &str, label: &str, value: El| {
            kpi.child(sep_dot(&[key_prefix, "-", sep].concat(), theme))
                .child(ltr(label, typo::MICRO, theme.text_faint))
                .child(value)
        };
        let pct = |bin| {
            ltr(
                format_bin_short(bin, budget),
                typo::META_MED,
                theme.text_chrome,
            )
        };
        if show_p50_p95 {
            kpi = pair(kpi, "ks1", "p50", pct(l.p50));
            kpi = pair(kpi, "ks2", "p95", pct(l.p95));
        }
        if show_p99 {
            kpi = pair(kpi, "ks3", "p99", pct(l.p99));
        }
        if show_input && let Some(in_ms) = w.latest_input_ms.filter(|v| v.is_finite()) {
            let mut input_ms = format_1(Some(in_ms));
            input_ms.push_str(" ms");
            let input = ltr(input_ms, typo::META, theme.text_muted);
            kpi = pair(kpi, "ks4", "Input", input);
        }
        kpi
    });

    let budget_has_frac = budget_f.fract().abs() >= 1e-3;
    let budget_int = budget_f.round() as i64;
    let axis_w = if budget_has_frac || budget_int >= 100 || budget_int <= -10 {
        21.0
    } else if ceil >= 10.0 {
        17.0
    } else {
        14.0
    };
    let tray_h = exact_plot_h + 6.0;
    let inner_plot_h = (exact_plot_h - 4.0).max(10.0);
    let budget_top = 6.0 + inner_plot_h * (1.0 - budget_f / ceil) - 5.5;
    let show_budget_tick = (14.0..=tray_h - 23.0).contains(&budget_top);

    // Live bar charts update passively via `El::shape_with_rev`; keep `(pub_rev, w.revision)`
    // strictly for static frozen/seeded snapshots so 1 Hz ticks never rebuild stable chart chrome.
    let static_rev = if ctx.live_bars {
        (0, 0)
    } else {
        (ctx.pub_rev, w.revision)
    };
    let hist_ver = (
        ctx.observer.identity(),
        ctx.live_bars,
        static_rev,
        f32_canon_bits(ceil),
        budget.to_bits(),
        f32_canon_bits(ctx.budget_ms),
        exact_plot_h as i32,
        *theme,
    );
    let alloc_ver = (
        ctx.observer.identity(),
        ctx.live_bars,
        static_rev,
        ah as i32,
        *theme,
    );
    let alloc_mean_ver = (format_alloc_mean_key(w.mean_alloc_bytes), *theme);
    let charts_ver = (hist_ver, alloc_ver, alloc_mean_ver, f32_canon_bits(axis_w));
    let hist_and_alloc = rune::memo([key_prefix, "-fplots"].concat(), charts_ver, || {
        let hist_row = rune::memo([key_prefix, "-hist-row"].concat(), hist_ver, || {
            let top_label = (ceil.round() as i64).to_string();
            let budget_label = if !budget_has_frac {
                budget_int.to_string()
            } else {
                format!("{budget_f:.1}")
            };
            let mut axis = el()
                .key([key_prefix, "-axis"].concat())
                .w(axis_w)
                .h(tray_h)
                .shrink_by(0.0)
                .child(axis_tick(axis_w, 3.0, top_label, theme.text_faint));
            if show_budget_tick {
                axis = axis.child(axis_tick(
                    axis_w,
                    budget_top,
                    budget_label,
                    theme.text_muted,
                ));
            }
            let zero_top = (tray_h - 11.0).max(14.0);
            axis = axis.child(axis_tick(axis_w, zero_top, "0", theme.text_faint));
            let hist_opts = ChartOpts {
                ceil_ms: (!ctx.live_bars).then_some(ceil),
                ..ChartOpts::default()
            };
            let hist_tray = chart_tray(
                &[key_prefix, "-hist-tray"].concat(),
                theme,
                6.0,
                3.0,
                chart_el(
                    &[key_prefix, "-hist"].concat(),
                    ctx,
                    PerfChartKind::Histogram,
                    hist_opts,
                ),
            )
            .grow(1.0)
            .shrink()
            .min_w(40.0)
            .h(tray_h)
            .help(format!(
                "Frame work time vs {} ms budget (bars strictly above budget highlighted)",
                format_1(Some(budget))
            ));

            row()
                .key([key_prefix, "-hist-row"].concat())
                .w_full()
                .h(tray_h)
                .gap(5.0)
                .items_stretch()
                .shrink_by(0.0)
                .child(axis)
                .child(hist_tray)
        });

        let alloc_tray = rune::memo([key_prefix, "-atray"].concat(), alloc_ver, || {
            chart_tray(
                &[key_prefix, "-alloc-tray"].concat(),
                theme,
                4.0,
                2.0,
                chart_el(
                    &[key_prefix, "-alloc"].concat(),
                    ctx,
                    PerfChartKind::Alloc,
                    ChartOpts::default(),
                ),
            )
            .grow(1.0)
            .shrink()
            .min_w(40.0)
            .h(ah + 4.0)
            .help("Per-frame UI thread allocations")
        });

        let alloc_mean = rune::memo([key_prefix, "-amean"].concat(), alloc_mean_ver, || {
            ltr(
                format_alloc_mean(w.mean_alloc_bytes),
                typo::AXIS,
                theme.text_faint,
            )
        });

        let alloc_row = row()
            .key([key_prefix, "-alloc-row"].concat())
            .w_full()
            .h(ah + 4.0)
            .gap(5.0)
            .items_center()
            .shrink_by(0.0)
            .child(el().size(axis_w, 1.0).shrink_by(0.0))
            .child(alloc_tray)
            .child(alloc_mean);

        col()
            .key([key_prefix, "-fplots"].concat())
            .w_full()
            .gap(5.0)
            .shrink_by(0.0)
            .child(hist_row)
            .child(alloc_row)
    });

    let mut section = col()
        .key([key_prefix, "-frame"].concat())
        .w_full()
        .h_full()
        .gap(5.0)
        .child(header)
        .child(kpi);

    if stacked {
        let mut ctl_row = row()
            .key([key_prefix, "-ctl-row"].concat())
            .w_full()
            .h(18.0)
            .items_center()
            .justify_between()
            .gap(4.0)
            .shrink_by(0.0)
            .child(capture_controls(
                ctx,
                w.capture,
                w.has_frames(),
                tight_stacked_ctl,
            ));
        if show_stacked_status {
            ctl_row = ctl_row.child(ltr(status_text, typo::MICRO, status_color));
        }
        section = section.child(ctl_row);
    }

    section.child(hist_and_alloc)
}
