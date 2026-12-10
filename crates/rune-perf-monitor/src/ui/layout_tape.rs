//! Compact tape layouts (`BottomTape` and `RightTape`) for [`super::PerfPanel`].
//!
//! - [`PerfLayout::BottomTape`]: chromeless `46 pt` horizontal seismograph strip (default on open).
//! - [`PerfLayout::RightTape`]: chromeless `52 pt` vertical seismograph wall strip.

use rune::{Direction, El, Side, col, el, row, text};

use crate::ui::charts::{ChartOpts, PerfChartKind};
use crate::ui::dock::PerfLayout;
use crate::ui::donut::tape_stage_summary;
use crate::ui::format::{format_activity, format_bin_short, format_bytes_mb, write_signed_rate};
use crate::ui::memory_section::format_memory_tooltip;
use crate::ui::ring::DEFAULT_BUDGET_MS;
use crate::ui::snapshot::{PrimaryMemoryKind, ProcessStatus, primary_memory};
use crate::ui::theme::{CARD_CORNER_RADIUS, typo};
use crate::ui::{
    PanelViewCtx, chart_el, chart_tray, export_icon_button, f32_canon_bits, freeze_icon_button,
    h_rule, led_dot, pinned_card_controls, sep_dot,
};

/// Default card height (logical points) for [`PerfLayout::BottomTape`].
pub const BOTTOM_TAPE_HEIGHT: f32 = 46.0;

/// Default card width (logical points) for [`PerfLayout::RightTape`].
pub const RIGHT_TAPE_WIDTH: f32 = 52.0;

pub(crate) const BOTTOM_CTL_SIZE: f32 = 20.0;
pub(crate) const BOTTOM_CTL_ICON: f32 = 13.0;
pub(crate) const BOTTOM_CTL_RIGHT: f32 = 12.0;
pub(crate) const BOTTOM_CTL_PAIR_W: f32 = BOTTOM_CTL_SIZE * 2.0 + 2.0;

pub(crate) const RIGHT_CTL_SIZE: f32 = 18.0;
pub(crate) const RIGHT_CTL_ICON: f32 = 12.0;
pub(crate) const RIGHT_CTL_TOP: f32 = 10.0;
pub(crate) const RIGHT_CTL_RIGHT: f32 = 7.0;
pub(crate) const RIGHT_CTL_PAIR_W: f32 = RIGHT_CTL_SIZE * 2.0 + 2.0;

/// Renders [`PerfLayout::BottomTape`]: a `46 pt` chromeless horizontal seismograph card.
pub(crate) fn render_bottom_tape<S: 'static>(ctx: &PanelViewCtx<'_, S>) -> El {
    let theme = &ctx.theme;
    let snap = &ctx.snapshot;
    let w = &snap.window;
    let l = &w.latency;
    let p = &snap.process;
    let budget = if l.budget_ms.is_finite() && l.budget_ms > 0.0 {
        l.budget_ms
    } else {
        f64::from(DEFAULT_BUDGET_MS)
    };
    let ceil = w.resolved_ceil_ms();
    let card_w = (ctx.viewport[0] - 16.0).max(240.0);
    let inner_w = (card_w - BOTTOM_CTL_RIGHT * 2.0).max(0.0);
    let slope_mb = p.slope_mb_per_sec();
    let climbing = slope_mb.is_some_and(|s| s >= 0.25);
    let mem_supported = p.status != ProcessStatus::Unsupported;
    let pm = p
        .latest()
        .map(|s| primary_memory(s, cfg!(target_os = "windows")));

    let ctl_reserve = if ctx.forced_compact {
        BOTTOM_CTL_SIZE
    } else {
        BOTTOM_CTL_PAIR_W
    };
    let show_stage = card_w >= 520.0;
    let show_mem = card_w >= 440.0 && mem_supported;
    let show_slope = climbing && show_mem && card_w >= 660.0;
    let show_act = card_w >= 290.0;
    let show_freeze = card_w >= 560.0;
    let show_export =
        ctx.export_enabled && (inner_w - ctl_reserve - BOTTOM_CTL_SIZE - 12.0) >= 100.0;
    let action_reserve = ctl_reserve
        + if show_export {
            BOTTOM_CTL_SIZE + 2.0
        } else {
            0.0
        }
        + if show_freeze {
            BOTTOM_CTL_SIZE + 2.0
        } else {
            0.0
        };
    let left_est = if show_act { 156.0 } else { 108.0 };
    let show_tray = show_mem || (inner_w - left_est - action_reserve - 20.0) >= 48.0;
    let tape_h = 26.0f32;

    let mut p995_str = format_bin_short(l.p995, budget);
    p995_str.push_str(" ms");
    let mut left = row()
        .key("bt-left")
        .gap(6.0)
        .items_center()
        .min_w(0.0)
        .child(led_dot("bt-led", theme, l.verdict, w.activity))
        .child(
            text(p995_str)
                .font(typo::KPI_TAPE)
                .color(theme.text_chrome)
                .nowrap()
                .dir(Direction::Ltr),
        )
        .child(
            text("p99.5")
                .font(typo::MICRO)
                .color(theme.text_faint)
                .nowrap()
                .dir(Direction::Ltr),
        );
    if !show_tray {
        left = left.shrink().clip_soft(0.0);
    } else {
        left = left.shrink_by(0.0);
    }
    if show_act {
        left = left.child(sep_dot("bt-s0", theme)).child(
            text(format_activity(w.activity, false))
                .font(typo::META)
                .color(theme.text_muted)
                .nowrap()
                .dir(Direction::Ltr),
        );
    }

    let mut right = row().key("bt-right").gap(7.0).items_center().shrink_by(0.0);
    let mut has_right_metric = false;
    if show_stage {
        let stage = tape_stage_summary(w);
        let mut stg_row = row().key("bt-stg").gap(4.0).items_center().shrink_by(0.0);
        if stage.highlight {
            stg_row = stg_row.child(
                el().size(4.5, 4.5)
                    .radius(1.5)
                    .fill(theme.vermilion)
                    .shrink_by(0.0),
            );
        }
        stg_row = stg_row.child(
            text(stage.label)
                .font(if stage.highlight {
                    typo::META_MED
                } else {
                    typo::META
                })
                .color(if stage.highlight {
                    theme.text_chrome
                } else {
                    theme.text_muted
                })
                .nowrap()
                .dir(Direction::Ltr),
        );
        right = right.child(stg_row);
        has_right_metric = true;
    }

    if show_mem {
        if has_right_metric {
            right = right.child(sep_dot("bt-s2", theme));
        }
        let mem_str = pm
            .map(|m| format_bytes_mb(m.bytes, false))
            .unwrap_or_else(|| "—".to_owned());
        let mut mem_row = row()
            .key("bt-mem")
            .gap(4.0)
            .items_center()
            .shrink_by(0.0)
            .child(
                text(mem_str)
                    .font(typo::META_MED)
                    .color(theme.text_chrome)
                    .nowrap()
                    .dir(Direction::Ltr),
            );
        if let Some(m) = pm {
            mem_row = mem_row
                .help(format_memory_tooltip(&m, slope_mb, p.rest_drop_mb()))
                .help_side(Side::Top);
        }
        if show_slope {
            let prefix = if pm.is_some_and(|m| m.kind == PrimaryMemoryKind::PrivateWs) {
                "RSS "
            } else {
                ""
            };
            let mut slope_str = String::with_capacity(prefix.len() + 16);
            slope_str.push_str(prefix);
            write_signed_rate(&mut slope_str, slope_mb, false);
            mem_row = mem_row.child(
                text(slope_str)
                    .font(typo::MICRO_MED)
                    .color(theme.amber)
                    .nowrap()
                    .dir(Direction::Ltr),
            );
        }
        right = right.child(mem_row);
    }

    let mut tail_btns = row().key("bt-act").gap(2.0).items_center().shrink_by(0.0);
    if show_freeze {
        tail_btns = tail_btns.child(freeze_icon_button(
            "bt-freeze",
            ctx,
            w.capture,
            BOTTOM_CTL_SIZE,
            BOTTOM_CTL_ICON,
        ));
    }
    if show_export {
        tail_btns = tail_btns.child(export_icon_button(
            "bt-export",
            ctx,
            w.has_frames(),
            true,
            BOTTOM_CTL_SIZE,
        ));
    }
    tail_btns = tail_btns.child(el().size(ctl_reserve, 1.0).shrink_by(0.0));
    right = right.child(tail_btns);

    let mut body = row()
        .key("perf-bottom-tape")
        .w_full()
        .h_full()
        .px(BOTTOM_CTL_RIGHT)
        .gap(10.0)
        .items_center()
        .clip_soft(0.0)
        .child(left);

    if show_tray {
        let tray_ver = (
            ctx.observer.identity(),
            ctx.live_bars,
            if ctx.live_bars {
                (0, 0)
            } else {
                (ctx.pub_rev, w.revision)
            },
            f32_canon_bits(ceil),
            *theme,
        );
        let tray = rune::memo("bt-tray", tray_ver, || {
            let opts = ChartOpts {
                ceil_ms: (!ctx.live_bars).then_some(ceil),
                ..ChartOpts::default()
            };
            chart_tray(
                "bt-tray",
                theme,
                5.0,
                2.0,
                chart_el("bt-tape-chart", ctx, PerfChartKind::TapeH, opts).h(tape_h),
            )
            .grow(1.0)
            .shrink()
            .min_w(48.0)
            .h(tape_h + 4.0)
        });
        body = body.justify_start().child(tray);
    } else {
        body = body.justify_between();
    }
    body = body.child(right);

    let pinned = pinned_card_controls(
        "perf-bottom",
        ctx,
        PerfLayout::BottomTape,
        (
            None,
            Some((BOTTOM_TAPE_HEIGHT - BOTTOM_CTL_SIZE) * 0.5),
            Some(BOTTOM_CTL_RIGHT),
            None,
        ),
        BOTTOM_CTL_SIZE,
        BOTTOM_CTL_ICON,
    );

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
    let l = &w.latency;
    let p = &snap.process;
    let budget = if l.budget_ms.is_finite() && l.budget_ms > 0.0 {
        l.budget_ms
    } else {
        f64::from(DEFAULT_BUDGET_MS)
    };
    let ceil = w.resolved_ceil_ms();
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

    let head = col()
        .key("rt-head")
        .items_center()
        .gap(1.5)
        .shrink_by(0.0)
        .child(
            el().pb(2.0)
                .center()
                .child(led_dot("rt-led", theme, l.verdict, w.activity)),
        )
        .child(
            text(format_bin_short(l.p995, budget))
                .font(typo::KPI_TAPE_V)
                .color(theme.text_chrome)
                .nowrap()
                .dir(Direction::Ltr),
        )
        .child(
            text("ms")
                .font(typo::TINY)
                .color(theme.text_faint)
                .nowrap()
                .dir(Direction::Ltr),
        )
        .child(
            el().pt(1.0).center().child(
                text(format_activity(w.activity, true))
                    .font(typo::AXIS)
                    .color(theme.text_muted)
                    .nowrap()
                    .dir(Direction::Ltr),
            ),
        );

    let tray_ver = (
        ctx.observer.identity(),
        ctx.live_bars,
        if ctx.live_bars {
            (0, 0)
        } else {
            (ctx.pub_rev, w.revision)
        },
        f32_canon_bits(ceil),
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

    let stage = tape_stage_summary(w);
    let mut stg_top = row().gap(3.0).items_center().shrink_by(0.0);
    if stage.highlight {
        stg_top = stg_top.child(
            el().size(4.0, 4.0)
                .radius(1.0)
                .fill(theme.vermilion)
                .shrink_by(0.0),
        );
    }
    stg_top = stg_top.child(
        text(stage.short_label)
            .font(if stage.highlight {
                typo::TINY_MED
            } else {
                typo::TINY
            })
            .color(if stage.highlight {
                theme.text_chrome
            } else {
                theme.text_muted
            })
            .nowrap()
            .dir(Direction::Ltr),
    );
    let mut stage_col = col()
        .key("rt-stg")
        .items_center()
        .gap(1.0)
        .shrink_by(0.0)
        .child(stg_top);
    if !stage.short_pct.is_empty() {
        stage_col = stage_col.child(
            text(stage.short_pct)
                .font(typo::AXIS)
                .color(theme.text_faint)
                .nowrap()
                .dir(Direction::Ltr),
        );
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
            .child(
                text(mem_short)
                    .font(typo::MEM_TAPE_V)
                    .color(if climbing {
                        theme.amber
                    } else {
                        theme.text_chrome
                    })
                    .nowrap()
                    .dir(Direction::Ltr),
            );
        if let Some(m) = pm {
            mem_col = mem_col
                .help(format_memory_tooltip(&m, slope_mb, p.rest_drop_mb()))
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

    if show_freeze {
        foot = foot.child(freeze_icon_button("rt-freeze", ctx, w.capture, 22.0, 12.0));
    }
    if show_export {
        foot = foot.child(export_icon_button(
            "rt-export",
            ctx,
            w.has_frames(),
            true,
            22.0,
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

    let pinned = pinned_card_controls(
        "perf-right",
        ctx,
        PerfLayout::RightTape,
        (None, Some(RIGHT_CTL_TOP), Some(RIGHT_CTL_RIGHT), None),
        RIGHT_CTL_SIZE,
        RIGHT_CTL_ICON,
    );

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
