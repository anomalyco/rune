//! Column 1 (`Frame`) section and shared baseline-locked header/footer primitives reused across
//! [`super::layout_full`], [`super::stage_section`], [`super::memory_section`], and
//! [`super::layout_tape`].

use rune::{Color, Direction, El, Side, TextStyle, col, el, row, text};

use crate::ui::charts::{ChartOpts, PerfChartKind};
use crate::ui::dock::PerfLayout;
use crate::ui::format::{format_1, format_1_key, format_bin_short};
use crate::ui::pace::{PaceTier, render_pace_cluster, render_renderer_chip};
use crate::ui::ring::base_ceil_for_budget;
use crate::ui::snapshot::BinMetrics;
use crate::ui::theme::{PerfTheme, typo};
use crate::ui::{
    PanelViewCtx, chart_el, chart_tray, f32_canon_bits, f64_canon_bits, frame_footer_controls,
    h_rule, sep_dot,
};
use crate::{Activity, Capture};

/// Horizontal gap between a section title (`Frame`, `Stages`, `Memory`) and its primary readout.
pub(crate) const HEADER_LABEL_GAP: f32 = 6.0;

/// Horizontal gap between a header's primary readout and inline note (`· 37%`, `· Wake`, `+0.4/s`).
pub(crate) const HEADER_NOTE_GAP: f32 = 5.0;

/// Horizontal gap between a footer or compact-tape label and its tabular value.
pub(crate) const METRIC_PAIR_GAP: f32 = 4.0;

#[inline]
fn bin_key(bin: Option<BinMetrics>) -> Option<(u64, bool)> {
    let b = bin.filter(|b| b.lower_ms.is_finite())?;
    let lower = if b.lower_ms == 0.0 { 0.0 } else { b.lower_ms };
    Some((lower.to_bits(), b.upper_exclusive_ms.is_none()))
}

#[inline]
fn activity_key(activity: Activity) -> (u8, u64) {
    match activity {
        Activity::Rest => (0, 0),
        Activity::Idle => (1, 0),
        Activity::Active { drawn_hz } if drawn_hz.is_finite() => {
            (2, drawn_hz.round().max(0.0) as u64)
        }
        Activity::Active { .. } => (3, 0),
        Activity::PhantomWake { unchanged_hz } if unchanged_hz.is_finite() => {
            (4, unchanged_hz.round().max(0.0) as u64)
        }
        Activity::PhantomWake { .. } => (5, 0),
        Activity::Unknown => (6, 0),
    }
}

#[inline]
const fn capture_key(capture: Capture) -> u8 {
    match capture {
        Capture::Live => 0,
        Capture::ArmedTrigger => 1,
        Capture::Frozen => 2,
    }
}

#[derive(Hash)]
struct FrameColKey {
    theme: PerfTheme,
    layout: PerfLayout,
    col_w_bits: u32,
    tray_h_bits: u32,
    trailing_reserve_bits: u32,
    observer_id: usize,
    action_sink_id: usize,
    live_bars: bool,
    static_rev: (u64, u64),
    pace_target_hz: u32,
    pace_hz: u32,
    pace_tier: PaceTier,
    vsync_bits: u64,
    pace_p95_present: bool,
    pace_p95_key: u64,
    activity: (u8, u64),
    breaches: usize,
    capture: u8,
    renderer: rune::RendererKind,
    ceil_bits: u32,
    budget_bits: u32,
    work_budget_bits: u64,
    p50: Option<(u64, bool)>,
    p95: Option<(u64, bool)>,
    p99: Option<(u64, bool)>,
    p995: Option<(u64, bool)>,
    max_key: u64,
    input_present: bool,
    input_key: u64,
    show_input: bool,
    q_tier: u8,
}

/// No-wrap left-to-right text in `font` and `color`.
fn ltr(content: impl rune::IntoTextStr, font: TextStyle, color: Color) -> El {
    text(content)
        .font(font)
        .color(color)
        .nowrap()
        .dir(Direction::Ltr)
}

pub(crate) fn right_cell(w: f32, child: El) -> El {
    row()
        .w(w)
        .justify_end()
        .items_center()
        .shrink_by(0.0)
        .child(child)
}

/// Uniform `25 pt` section header chrome shared across `Frame`, `Stages`, and `Memory`.
pub(crate) fn section_header(
    key: impl Into<String>,
    left_cluster: El,
    right_controls: Option<El>,
    trailing_reserve: f32,
) -> El {
    let mut header = row()
        .key(key.into())
        .w_full()
        .h(25.0)
        .px(12.0)
        .items_center()
        .justify_between()
        .gap(6.0)
        .shrink_by(0.0)
        .child(left_cluster);
    if right_controls.is_some() || trailing_reserve > 0.0 {
        let mut right = row().gap(4.0).items_center().shrink_by(0.0);
        if let Some(ctrl) = right_controls {
            right = right.child(ctrl);
        }
        if trailing_reserve > 0.0 {
            right = right.child(el().size(trailing_reserve, 1.0).shrink_by(0.0));
        }
        header = header.child(right);
    }
    header
}

/// Baseline-locked Tier 1 left header cluster (`Title` + `readout`) shared across all three
/// sections so `Frame`, `Stages`, and `Memory` lock to the exact same baseline Y.
pub(crate) fn header_left_cluster(
    key: impl Into<String>,
    title: Option<&'static str>,
    readout: Option<El>,
    theme: &PerfTheme,
) -> El {
    let mut cluster = row()
        .key(key.into())
        .gap(HEADER_LABEL_GAP)
        .items_baseline()
        .shrink()
        .min_w(0.0)
        .clip_soft(0.0);
    if let Some(t) = title {
        cluster = cluster.child(ltr(t, typo::HEADER_LABEL, theme.text_muted).shrink_by(0.0));
    }
    if let Some(r) = readout {
        cluster = cluster.child(r);
    }
    cluster
}

/// Baseline-locked Tier 2 label/value pair (`11.0 pt / lh 14.0`) shared across all three footers
/// and `BottomTape`.
pub(crate) fn metric_pair(
    key: impl Into<String>,
    label: &'static str,
    value: impl rune::IntoTextStr,
    value_color: Color,
    theme: &PerfTheme,
) -> El {
    row()
        .key(key.into())
        .gap(METRIC_PAIR_GAP)
        .items_baseline()
        .shrink_by(0.0)
        .child(ltr(label, typo::META, theme.text_faint))
        .child(ltr(value, typo::META_MED, value_color))
}

/// Concise multi-line hover tooltip for frame work quantiles and input-to-frame latency.
pub(crate) fn format_quantiles_tooltip(
    p50: &str,
    p95: &str,
    p99: &str,
    p995: &str,
    max: &str,
    input_ms: Option<f64>,
) -> String {
    let in_tip = match input_ms {
        Some(v) => format!("{} ms", format_1(Some(v))),
        None => "—".to_owned(),
    };
    format!(
        "Frame work & input latency\np50 {p50} ms · p95 {p95} ms\np99 {p99} ms · p99.5 {p995} ms\nMax {max} ms · Input {in_tip}"
    )
}

pub(crate) fn render_frame_section<S: 'static>(
    ctx: &PanelViewCtx<'_, S>,
    layout: PerfLayout,
    col_w: f32,
    tray_h: f32,
    trailing_reserve: f32,
) -> El {
    let stacked = layout.is_right();
    let (key_prefix, frame_key, tray_key, qfoot_key) = if stacked {
        ("rf", "rf-frame", "rf-hist-tray", "rf-qfoot")
    } else {
        ("bf", "bf-frame", "bf-hist-tray", "bf-qfoot")
    };
    let theme = &ctx.theme;
    let w = &ctx.snapshot.window;
    let l = &w.latency;
    let vsync_ms = ctx.pace.vsync_ms;
    let ceil = w
        .resolved_ceil_ms()
        .max(base_ceil_for_budget(ctx.budget_ms));
    let exact_tray_h = tray_h.round().max(48.0);
    let inner_w = (col_w - 24.0).max(120.0);
    let static_rev = if ctx.live_bars {
        (0, 0)
    } else {
        (ctx.pub_rev, w.revision)
    };
    let input_ms = w
        .input_to_frame_p95_ms
        .filter(|v| v.is_finite())
        .or_else(|| w.latest_input_ms.filter(|v| v.is_finite()));
    // Footer controls take 64 pt + 6 pt gap = 70 pt; shed quantiles explicitly before clipping.
    let q_avail = (inner_w - 70.0).max(0.0);
    let q_tier: u8 = if q_avail >= 178.0 {
        3
    } else if q_avail >= 112.0 {
        2
    } else if q_avail >= 52.0 {
        1
    } else {
        0
    };
    let show_input = !stacked && q_tier == 3 && inner_w >= 310.0 && input_ms.is_some();
    let (p50_k, p95_k, p99_k, p995_k) = (
        bin_key(l.p50),
        bin_key(l.p95),
        bin_key(l.p99),
        bin_key(l.p995),
    );
    let max_key = format_1_key(l.max_ms);
    let input_key = format_1_key(input_ms);
    let vsync_bits = f64_canon_bits(vsync_ms);
    let work_budget_ms = l.budget_ms;
    let work_budget_bits = f64_canon_bits(work_budget_ms);

    let frame_ver = FrameColKey {
        theme: *theme,
        layout,
        col_w_bits: f32_canon_bits(col_w),
        tray_h_bits: f32_canon_bits(exact_tray_h),
        trailing_reserve_bits: f32_canon_bits(trailing_reserve.max(0.0)),
        observer_id: ctx.observer.identity(),
        action_sink_id: ctx.on_action.identity(),
        live_bars: ctx.live_bars,
        static_rev,
        pace_target_hz: ctx.pace.target_hz,
        pace_hz: ctx.pace.pace_hz,
        pace_tier: ctx.pace.tier,
        vsync_bits,
        pace_p95_present: ctx.pace.p95_ms.is_some(),
        pace_p95_key: format_1_key(ctx.pace.p95_ms),
        activity: activity_key(w.activity),
        breaches: l.breaches,
        capture: capture_key(w.capture),
        renderer: ctx.renderer_kind,
        ceil_bits: f32_canon_bits(ceil),
        budget_bits: f32_canon_bits(ctx.budget_ms),
        work_budget_bits,
        p50: p50_k,
        p95: p95_k,
        p99: p99_k,
        p995: p995_k,
        max_key,
        input_present: input_ms.is_some(),
        input_key,
        show_input,
        q_tier,
    };

    rune::memo(frame_key, frame_ver, || {
        // Header (25 pt): `Frame` + baseline-locked pace cluster left; neutral `[GPU]`/`[CPU]` chip right.
        let hdr_left_avail = (inner_w - trailing_reserve - 40.0).max(0.0);
        let show_title = !stacked || hdr_left_avail >= 96.0;
        let show_notes = hdr_left_avail >= 150.0;
        let pace_cluster = render_pace_cluster(
            key_prefix,
            ctx.pace,
            work_budget_ms,
            w.activity,
            l.breaches,
            w.capture,
            theme,
            false,
            show_notes,
        );
        let hdr_left = header_left_cluster(
            [key_prefix, "-fhdr-l"].concat(),
            show_title.then_some("Frame"),
            Some(pace_cluster),
            theme,
        );
        let hdr_right = render_renderer_chip(
            &[key_prefix, "-renderer"].concat(),
            ctx.renderer_kind,
            theme,
        );
        let header = section_header(
            [key_prefix, "-hdr"].concat(),
            hdr_left,
            Some(hdr_right),
            trailing_reserve,
        );

        // Body: clean recessed Histogram tray (ZERO dot grid, horizontal dashed vsync line, subtle top-right vsync cap).
        let hist_ver = (
            ctx.observer.identity(),
            ctx.live_bars,
            static_rev,
            f32_canon_bits(ceil),
            f32_canon_bits(ctx.budget_ms),
            format_1_key(Some(vsync_ms)),
            format_1_key(Some(work_budget_ms)),
            ctx.pace.target_hz,
            exact_tray_h as i32,
            *theme,
        );
        let hist_tray = rune::memo(tray_key, hist_ver, || {
            let hist_opts = ChartOpts {
                ceil_ms: (!ctx.live_bars).then_some(ceil),
                ..ChartOpts::default()
            };
            let inner_h = (exact_tray_h - 6.0).max(16.0);
            let pad_top = 3.0f32.min(inner_h * 0.25);
            let plot_h = if inner_h >= 14.0 {
                inner_h - 4.0
            } else {
                (inner_h - pad_top - 1.0).max(1.0)
            };
            let y_budget = (pad_top + plot_h * (1.0 - (ctx.budget_ms / ceil).clamp(0.0, 1.0)))
                .clamp(0.0, (inner_h - 1.0).max(0.0));
            let cap_top = if y_budget >= 15.0 {
                (y_budget - 14.0).min((inner_h - 14.0).max(0.0))
            } else {
                (y_budget + 2.0).min((inner_h - 14.0).max(0.0))
            };
            let vsync_cap = format!("{} ms", format_1(Some(vsync_ms)));
            // Anchor directly beside the dashed vsync line inside an opaque surface_1 pill so the
            // horizontal p99.5 polyline never slashes through the caption text.
            let cap_overlay = row()
                .key([key_prefix, "-vsync-cap"].concat())
                .pin(None, Some(cap_top), Some(4.0), None)
                .h(13.0)
                .px(3.5)
                .radius(3.0)
                .fill(theme.surface_1)
                .items_center()
                .child(ltr(vsync_cap, typo::AXIS, theme.text_faint));
            let chart_box = el()
                .w_full()
                .h_full()
                .child(chart_el(
                    &[key_prefix, "-hist"].concat(),
                    ctx,
                    PerfChartKind::Histogram,
                    hist_opts,
                ))
                .child(cap_overlay);
            chart_tray(tray_key, theme, 5.0, 3.0, chart_box)
                .w_full()
                .h(exact_tray_h)
                .help({
                    let distinct_wb = work_budget_ms.is_finite()
                        && work_budget_ms > 0.0
                        && (work_budget_ms - vsync_ms).abs() >= 0.05;
                    if distinct_wb {
                        format!(
                            "Frame work histogram\nVsync: {} ms ({} Hz) · Work budget: {} ms\nBars above vsync highlighted",
                            format_1(Some(vsync_ms)),
                            ctx.pace.target_hz,
                            format_1(Some(work_budget_ms)),
                        )
                    } else {
                        format!(
                            "Frame work histogram\nVsync budget: {} ms ({} Hz)\nBars above budget highlighted",
                            format_1(Some(vsync_ms)),
                            ctx.pace.target_hz,
                        )
                    }
                })
                .help_delay(0.0)
                .help_side(Side::Top)
        });

        let body = col()
            .key([key_prefix, "-fbody"].concat())
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(12.0)
            .pt(3.0)
            .pb(4.0)
            .justify_center()
            .child(hist_tray);

        // Footer (24 pt): `p50 {p50} · p95 {p95} · p99.5 {p995}` (+ `In {input}` when wide) left;
        // three crisp 20×20 pt icon buttons right (Auto-freeze, Clear, Copy).
        let q_ver = (
            p50_k,
            p95_k,
            p99_k,
            p995_k,
            max_key,
            input_ms.is_some(),
            input_key,
            vsync_bits,
            show_input,
            q_tier,
            *theme,
        );
        let quantiles = rune::memo(qfoot_key, q_ver, || {
            let p50_s = format_bin_short(l.p50, vsync_ms);
            let p95_s = format_bin_short(l.p95, vsync_ms);
            let p99_s = format_bin_short(l.p99, vsync_ms);
            let p995_s = format_bin_short(l.p995, vsync_ms);
            let max_s = format_1(l.max_ms);
            let tip = format_quantiles_tooltip(&p50_s, &p95_s, &p99_s, &p995_s, &max_s, input_ms);
            let mut q = row()
                .key(qfoot_key)
                .gap(5.0)
                .items_center()
                .shrink()
                .min_w(0.0)
                .clip_soft(0.0)
                .help(tip)
                .help_delay(0.0)
                .help_side(Side::Top);
            if q_tier >= 2 {
                q = q
                    .child(metric_pair(
                        [key_prefix, "-p50"].concat(),
                        "p50",
                        p50_s,
                        theme.text_chrome,
                        theme,
                    ))
                    .child(sep_dot(&[key_prefix, "-qs1"].concat(), theme))
                    .child(metric_pair(
                        [key_prefix, "-p95"].concat(),
                        "p95",
                        p95_s,
                        theme.text_chrome,
                        theme,
                    ));
                if q_tier >= 3 {
                    q = q
                        .child(sep_dot(&[key_prefix, "-qs2"].concat(), theme))
                        .child(metric_pair(
                            [key_prefix, "-p995"].concat(),
                            "p99.5",
                            p995_s,
                            theme.text_chrome,
                            theme,
                        ));
                }
            } else if q_tier == 1 {
                q = q.child(metric_pair(
                    [key_prefix, "-p95"].concat(),
                    "p95",
                    p95_s,
                    theme.text_chrome,
                    theme,
                ));
            }
            if show_input && let Some(v) = input_ms {
                q = q
                    .child(sep_dot(&[key_prefix, "-qs3"].concat(), theme))
                    .child(metric_pair(
                        [key_prefix, "-qin"].concat(),
                        "In",
                        format_1(Some(v)),
                        theme.text_muted,
                        theme,
                    ));
            }
            q
        });

        let footer = row()
            .key([key_prefix, "-ffoot"].concat())
            .w_full()
            .h(24.0)
            .px(12.0)
            .items_center()
            .justify_between()
            .gap(6.0)
            .shrink_by(0.0)
            .child(quantiles)
            .child(frame_footer_controls(ctx, w.capture));

        col()
            .key(frame_key)
            .w_full()
            .h_full()
            .pt(3.0)
            .child(header)
            .child(body)
            .child(h_rule(&[key_prefix, "-frule"].concat(), theme))
            .child(footer)
    })
}
