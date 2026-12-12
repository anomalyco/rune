//! Column 2 (`Stages`) Budget Waterfall, permanently reserved inline `↳` host span slot, and
//! cache footer shared by [`super::layout_full`]'s `BottomFull` and `RightFull` decks.

mod rows;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rune::{Color, Direction, El, Side, TextStyle, col, el, row, text};
use rune_perf::live::CacheCounts;

pub(crate) use self::rows::{
    format_cache_tooltip, format_cache_whole, format_host_spans_tooltip, format_top_span_label,
    format_waterfall_tooltip, rank_host_spans,
};

use crate::ui::charts::StageMode;
use crate::ui::dock::PerfLayout;
use crate::ui::format::{format_1, format_1_key, format_2, format_2_key, format_cache_pct_key};
use crate::ui::sections::{
    HEADER_NOTE_GAP, header_left_cluster, metric_pair, right_cell, section_header,
};
use crate::ui::theme::{PerfTheme, typo};
use crate::ui::waterfall::{
    WATERFALL_STAGE_LABELS, WaterfallData, build_budget_hairline_shape,
    build_waterfall_hatch_shape, build_waterfall_segment_shape, resolve_waterfall,
};
use crate::ui::{
    PanelViewCtx, PerfAction, PerfSpanEntry, f32_canon_bits, ghost_button, h_rule, hash_spans,
};

const LABEL_COL_W: f32 = 48.0;
const MS_COL_W: f32 = 38.0;
const ROW_GAP_X: f32 = 6.0;

#[inline]
fn nowrap_ltr(content: impl rune::IntoTextStr, font: TextStyle, color: Color) -> El {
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
        .nowrap()
        .truncate()
        .shrink()
        .min_w(0.0)
        .dir(Direction::Ltr)
}

fn hash_waterfall(wf: &WaterfallData) -> u64 {
    let mut h = DefaultHasher::new();
    wf.has_data.hash(&mut h);
    wf.budget_pct.hash(&mut h);
    wf.culprit_mask.hash(&mut h);
    wf.budget_ms.to_bits().hash(&mut h);
    wf.total_ms.to_bits().hash(&mut h);
    wf.unattr_ms.to_bits().hash(&mut h);
    format_1_key(Some(wf.budget_ms)).hash(&mut h);
    format_1_key(Some(wf.total_ms)).hash(&mut h);
    format_2_key(Some(wf.unattr_ms)).hash(&mut h);
    for ms in wf.stages {
        ms.to_bits().hash(&mut h);
        format_2_key(Some(ms)).hash(&mut h);
    }
    h.finish()
}

#[inline]
fn cache_key(c: CacheCounts) -> ((u64, bool), u64, u64) {
    (format_cache_pct_key(c), c.hits, c.misses)
}

#[derive(Hash)]
struct StageColKey {
    theme: PerfTheme,
    layout: PerfLayout,
    mode: StageMode,
    action_sink_id: usize,
    col_w_bits: u32,
    body_h_bits: u32,
    trailing_reserve_bits: u32,
    max_host_spans: usize,
    wf_digest: u64,
    spans_digest: u64,
    top_system: Option<(&'static str, u32)>,
    memo_cache: ((u64, bool), u64, u64),
    paint_cache: ((u64, bool), u64, u64),
    app_cache: ((u64, bool), u64, u64),
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_stage_section<S: 'static>(
    ctx: &PanelViewCtx<'_, S>,
    layout: PerfLayout,
    col_w: f32,
    avail_body_h: f32,
    trailing_reserve: f32,
    max_host_spans: usize,
) -> El {
    let (key_prefix, stages_key, body_key, caches_key) = if layout.is_right() {
        ("rf", "rf-stages", "rf-sbody", "rf-caches")
    } else {
        ("bf", "bf-stages", "bf-sbody", "bf-caches")
    };
    // Blame slot stays permanently reserved even when no host span table is registered.
    let _ = ctx.has_host_span_table;
    let theme = &ctx.theme;
    let w = &ctx.snapshot.window;
    let mode = ctx.stage_mode;
    let wf = resolve_waterfall(w, mode, ctx.pace.vsync_ms);
    let inner_w = (col_w - 24.0).max(140.0);
    let track_w = (inner_w - LABEL_COL_W - MS_COL_W - ROW_GAP_X * 2.0).max(40.0);
    let wf_digest = hash_waterfall(&wf);
    let spans_digest = hash_spans(ctx.resolved_spans);
    let memo_cache = cache_key(w.caches.memo);
    let paint_cache = cache_key(w.caches.paint);
    let app_cache = cache_key(w.caches.app);
    let stages_ver = StageColKey {
        theme: *theme,
        layout,
        mode,
        action_sink_id: ctx.on_action.identity(),
        col_w_bits: f32_canon_bits(col_w),
        body_h_bits: f32_canon_bits(avail_body_h),
        trailing_reserve_bits: f32_canon_bits(trailing_reserve.max(0.0)),
        max_host_spans,
        wf_digest,
        spans_digest,
        top_system: ctx.host_spans_top_system,
        memo_cache,
        paint_cache,
        app_cache,
    };

    rune::memo(stages_key, stages_ver, || {
        // Header (25 pt): `Stages  {total:.1} ms · {budget_pct}%` left; whisper-ghost `Avg | Spike` right.
        let readout = wf.has_data.then(|| {
            let total_lbl = format!("{} ms", format_1(Some(wf.total_ms)));
            let (pct_font, pct_color) = if wf.budget_pct > 100 {
                (typo::HEADER_NOTE_MED, theme.vermilion)
            } else {
                (typo::HEADER_NOTE, theme.text_faint)
            };
            row()
                .gap(HEADER_NOTE_GAP)
                .items_baseline()
                .shrink_by(0.0)
                .child(nowrap_ltr(total_lbl, typo::HEADER_VALUE, theme.text_chrome))
                .child(nowrap_ltr(
                    format!("· {}%", wf.budget_pct),
                    pct_font,
                    pct_color,
                ))
        });
        let hdr_left = header_left_cluster(
            [key_prefix, "-shdr-l"].concat(),
            Some("Stages"),
            readout,
            theme,
        )
        .grow(1.0)
        .help(format_waterfall_tooltip(&wf))
        .help_delay(0.0)
        .help_side(Side::Top);

        let hdr_right = row()
            .gap(2.0)
            .items_center()
            .shrink_by(0.0)
            .child(ghost_button(
                &[key_prefix, "-avg"].concat(),
                ctx,
                "Avg",
                "Average stage durations",
                "Average stage breakdown\nRolling mean over recent frames",
                Some(mode == StageMode::Avg),
                None,
                PerfAction::SetStageMode(StageMode::Avg),
            ))
            .child(ghost_button(
                &[key_prefix, "-spike"].concat(),
                ctx,
                "Spike",
                "Spike stage durations",
                "Spike stage breakdown\nWorst captured frame in window",
                Some(mode == StageMode::Spike),
                None,
                PerfAction::SetStageMode(StageMode::Spike),
            ));

        let header = section_header(
            [key_prefix, "-shdr"].concat(),
            hdr_left,
            Some(hdr_right),
            trailing_reserve,
        );

        // Body: top-anchored Axis + 6 chronological waterfall rows (+ optional Unattr hatch) +
        // continuous vertical dashed vsync hairline + permanently reserved fixed-height blame slot.
        let body_ver = (
            mode,
            wf_digest,
            f32_canon_bits(track_w),
            f32_canon_bits(avail_body_h),
            max_host_spans,
            spans_digest,
            ctx.host_spans_top_system,
            *theme,
        );
        let body = rune::memo(body_key, body_ver, || {
            if !wf.has_data {
                let empty = if mode == StageMode::Spike {
                    "No spike breakdown yet"
                } else {
                    "Waiting for stage samples"
                };
                return col()
                    .key(body_key)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .px(12.0)
                    .center()
                    .child(nowrap_ltr(empty, typo::MICRO, theme.text_faint));
            }
            let tight = avail_body_h < 104.0;
            let has_unattr = wf.unattr_ms > 0.0;
            let pt = if tight {
                2.0
            } else if has_unattr {
                3.5
            } else {
                4.5
            };
            col()
                .key(body_key)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(12.0)
                .pt(pt)
                .pb(2.0)
                .child(render_waterfall_body(
                    key_prefix,
                    &wf,
                    track_w,
                    avail_body_h,
                    ctx.resolved_spans,
                    ctx.host_spans_top_system,
                    max_host_spans,
                    theme,
                ))
        });

        // Footer (24 pt): `Memo {memo}% · Paint {paint}% · App {app}%` with exact hits/total tooltips.
        let caches_ver = (memo_cache, paint_cache, app_cache, *theme);
        let footer = rune::memo(caches_key, caches_ver, || {
            let (memo_s, memo_cold) = format_cache_whole(w.caches.memo);
            let (paint_s, paint_cold) = format_cache_whole(w.caches.paint);
            let (app_s, app_cold) = format_cache_whole(w.caches.app);
            let item = |key: String, lbl: &'static str, val: String, cold: bool, tip: String| {
                metric_pair(
                    key,
                    lbl,
                    val,
                    if cold { theme.amber } else { theme.text_chrome },
                    theme,
                )
                .help(tip)
                .help_delay(0.0)
                .help_side(Side::Top)
            };
            row()
                .key(caches_key)
                .w_full()
                .h(24.0)
                .px(12.0)
                .items_center()
                .justify_between()
                .gap(6.0)
                .shrink_by(0.0)
                .clip_soft(0.0)
                .child(item(
                    [key_prefix, "-cm"].concat(),
                    "Memo",
                    memo_s,
                    memo_cold,
                    format_cache_tooltip("View memo cache", w.caches.memo),
                ))
                .child(item(
                    [key_prefix, "-cp"].concat(),
                    "Paint",
                    paint_s,
                    paint_cold,
                    format_cache_tooltip("PaintKeep cache", w.caches.paint),
                ))
                .child(item(
                    [key_prefix, "-ca"].concat(),
                    "App",
                    app_s,
                    app_cold,
                    format_cache_tooltip("App cache", w.caches.app),
                ))
        });

        col()
            .key(stages_key)
            .w_full()
            .h_full()
            .pt(3.0)
            .child(header)
            .child(body)
            .child(h_rule(&[key_prefix, "-cr"].concat(), theme))
            .child(footer)
    })
}

#[allow(clippy::too_many_arguments)]
fn render_wf_row(
    key: String,
    row_h: f32,
    label: &'static str,
    lbl_font: TextStyle,
    lbl_color: Color,
    track: El,
    ms: f64,
    val_color: Color,
    tip: String,
) -> El {
    row()
        .key(key)
        .w_full()
        .h(row_h)
        .gap(ROW_GAP_X)
        .items_center()
        .shrink_by(0.0)
        .help(tip)
        .help_delay(0.0)
        .help_side(Side::Top)
        .child(
            row()
                .w(LABEL_COL_W)
                .shrink_by(0.0)
                .items_center()
                .child(nowrap_ltr(label, lbl_font, lbl_color)),
        )
        .child(track)
        .child(right_cell(
            MS_COL_W,
            nowrap_ltr(format_2(Some(ms)), typo::ROW_VALUE_NARROW, val_color),
        ))
}

#[allow(clippy::too_many_arguments)]
fn render_blame_row(
    key: String,
    row_h: f32,
    arrow_color: Color,
    label: impl rune::IntoTextStr,
    label_font: TextStyle,
    label_color: Color,
    ms_text: Option<(String, Color)>,
    tooltip: String,
) -> El {
    let left = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .items_center()
        .child(nowrap_ltr("↳", typo::ROW_LABEL_NARROW, arrow_color).shrink_by(0.0))
        .child(truncate_ltr(label, label_font, label_color).grow(1.0));
    let mut r = row()
        .key(key)
        .w_full()
        .h(row_h)
        .gap(ROW_GAP_X)
        .items_center()
        .shrink_by(0.0)
        .help(tooltip)
        .help_delay(0.0)
        .help_side(Side::Top)
        .child(left);
    if let Some((val, val_color)) = ms_text {
        r = r.child(right_cell(
            MS_COL_W,
            nowrap_ltr(val, typo::ROW_VALUE_NARROW, val_color),
        ));
    }
    r
}

#[allow(clippy::too_many_arguments)]
fn render_waterfall_body(
    key_prefix: &str,
    wf: &WaterfallData,
    track_w: f32,
    avail_body_h: f32,
    spans: &[PerfSpanEntry<'_>],
    top_system: Option<(&'static str, u32)>,
    max_host_spans: usize,
    theme: &PerfTheme,
) -> El {
    let scale_max = wf.scale_max();
    let line_frac = wf.budget_line_frac();
    let label_frac = wf.budget_label_frac();
    let has_unattr = wf.unattr_ms > 0.0;
    let has_culprits = wf.has_culprits();
    let max_stage_ms = wf.stages.iter().copied().fold(0.0f64, f64::max);
    let tight = avail_body_h < 104.0;
    let axis_h = if has_unattr || tight {
        10.5f32
    } else {
        11.0f32
    };

    // Axis: `0` flush left of track; `{vsync:.1} ms` centered above clamped label position.
    let vsync_lbl = format!("{} ms", format_1(Some(wf.budget_ms)));
    let lbl_box_w = 40.0f32;
    let budget_x = label_frac * track_w;
    let budget_left = (budget_x - lbl_box_w * 0.5).clamp(10.0, (track_w - lbl_box_w).max(10.0));
    let axis_track = el()
        .grow(1.0)
        .min_w(0.0)
        .h(axis_h)
        .child(el().pin(Some(0.0), Some(0.0), None, None).child(nowrap_ltr(
            "0",
            typo::AXIS,
            theme.text_faint,
        )))
        .child(
            row()
                .key([key_prefix, "-wf-budget-lbl"].concat())
                .pin(Some(budget_left), Some(0.0), None, None)
                .w(lbl_box_w)
                .h(axis_h)
                .center()
                .child(nowrap_ltr(vsync_lbl, typo::AXIS, theme.text_muted)),
        );
    let axis_row = row()
        .key([key_prefix, "-wf-axis"].concat())
        .w_full()
        .h(axis_h)
        .gap(ROW_GAP_X)
        .items_center()
        .shrink_by(0.0)
        .child(el().size(LABEL_COL_W, 1.0).shrink_by(0.0))
        .child(axis_track)
        .child(el().size(MS_COL_W, 1.0).shrink_by(0.0));

    // 6 fixed chronological rows (+ optional 7th hatched `Unattr` row when `unattr_ms >= 0.05 ms`).
    let (row_h, row_gap) = if has_unattr {
        (10.0f32, 1.5f32)
    } else if tight {
        (10.5f32, 1.5f32)
    } else {
        (11.5f32, 1.5f32)
    };
    let mut rows_shell = col()
        .key([key_prefix, "-wf-rows"].concat())
        .w_full()
        .gap(row_gap)
        .shrink_by(0.0);

    let mut cursor = 0.0f64;
    for (idx, &label) in WATERFALL_STAGE_LABELS.iter().enumerate() {
        let ms = wf.stages[idx];
        let left_frac = (cursor / scale_max) as f32;
        let width_frac = if ms > 0.0 {
            (ms / scale_max) as f32
        } else {
            0.0
        };
        cursor += ms;

        let is_culprit = wf.culprit_mask[idx];
        let is_calm_peak = !has_culprits && ms > 0.0 && (ms - max_stage_ms).abs() <= 1e-9;
        let seg_fill = if is_culprit {
            theme.vermilion
        } else if is_calm_peak {
            theme.stage_peak()
        } else if ms > 0.25 {
            theme.stage_mid()
        } else {
            theme.stage_low()
        };
        let (lbl_font, lbl_color) = if is_culprit {
            (typo::ROW_LABEL_NARROW_MED, theme.text_chrome)
        } else if ms > 0.0 {
            (typo::ROW_LABEL_NARROW, theme.text_muted)
        } else {
            (typo::ROW_LABEL_NARROW, theme.text_faint)
        };
        let val_color = if is_culprit {
            theme.vermilion
        } else if ms > 0.0 {
            theme.text_chrome
        } else {
            theme.text_faint
        };
        let tip = rows::format_stage_row_tooltip(label, ms, wf, is_culprit, has_culprits);
        let track = el()
            .grow(1.0)
            .min_w(0.0)
            .h(6.5)
            .radius(2.0)
            .clip_rounded(2.0)
            .fill(theme.surface_1)
            .shape_with(move |size, _| {
                build_waterfall_segment_shape(size, left_frac, width_frac, seg_fill)
            });
        rows_shell = rows_shell.child(render_wf_row(
            format!("{key_prefix}-wf-{idx}"),
            row_h,
            label,
            lbl_font,
            lbl_color,
            track,
            ms,
            val_color,
            tip,
        ));
    }

    if has_unattr {
        let left_frac = (cursor / scale_max) as f32;
        let width_frac = (wf.unattr_ms / scale_max) as f32;
        let is_culprit = wf.culprit_mask[6];
        let (bg, stroke) = if is_culprit {
            (theme.vermilion_soft(), theme.vermilion)
        } else {
            (theme.surface_2(), theme.hatch_stroke())
        };
        let (lbl_font, lbl_color) = if is_culprit {
            (typo::ROW_LABEL_NARROW_MED, theme.text_chrome)
        } else {
            (typo::ROW_LABEL_NARROW, theme.text_muted)
        };
        let val_color = if is_culprit {
            theme.vermilion
        } else {
            theme.text_muted
        };
        let pct = rows::pct_of(wf.unattr_ms, wf.total_ms);
        let tip = format!(
            "Unattributed · {} ms ({pct}% of frame)\nWork outside timed stage boundaries",
            format_2(Some(wf.unattr_ms)),
        );
        let track = el()
            .grow(1.0)
            .min_w(0.0)
            .h(6.5)
            .radius(2.0)
            .clip_rounded(2.0)
            .fill(theme.surface_1)
            .shape_with(move |size, _| {
                build_waterfall_hatch_shape(size, left_frac, width_frac, bg, stroke)
            });
        rows_shell = rows_shell.child(render_wf_row(
            [key_prefix, "-wf-unattr"].concat(),
            row_h,
            "Unattr",
            lbl_font,
            lbl_color,
            track,
            wf.unattr_ms,
            val_color,
            tip,
        ));
    }

    // ONE continuous vertical dashed vsync hairline spanning all active waterfall tracks.
    let hairline_color = theme.border_strong();
    let budget_overlay = el()
        .key([key_prefix, "-wf-hairline"].concat())
        .pin(
            Some(LABEL_COL_W + ROW_GAP_X),
            Some(-1.0),
            Some(MS_COL_W + ROW_GAP_X),
            Some(-1.0),
        )
        .shape_with(move |size, scale| {
            build_budget_hairline_shape(size, scale, line_frac, hairline_color)
        });
    rows_shell = rows_shell.child(budget_overlay);

    let mut wrap = col()
        .key([key_prefix, "-wf-wrap"].concat())
        .w_full()
        .gap(1.5)
        .shrink_by(0.0)
        .child(axis_row)
        .child(rows_shell);

    // Permanently reserved fixed-height inline `↳` host span slot directly below `Encode`,
    // eliminating vertical jitter as blame entries appear, disappear, or truncate.
    let eff_max_spans = if has_unattr && tight {
        0
    } else {
        max_host_spans
    };
    let span_row_h = if has_unattr { 11.0f32 } else { 11.5f32 };
    let span_pt = if has_unattr { 0.5f32 } else { 1.0f32 };
    if eff_max_spans > 0 {
        let reserved_h = span_pt
            + (eff_max_spans as f32) * span_row_h
            + (eff_max_spans.saturating_sub(1) as f32) * 1.0;
        let mut sp_col = col()
            .key([key_prefix, "-hspans"].concat())
            .w_full()
            .h(reserved_h)
            .pt(span_pt)
            .gap(1.0)
            .shrink_by(0.0)
            .clip_soft(0.0)
            .instant_changes();
        let ranked = rank_host_spans(spans, eff_max_spans);
        if !ranked.is_empty() {
            let tip = format_host_spans_tooltip(spans, top_system);
            for (idx, sp) in ranked.into_iter().enumerate() {
                let ms = sp.duration_ms();
                let hot = wf.is_span_hot(sp.stage, ms);
                let display_name = format_top_span_label(sp.name, idx, top_system);
                sp_col = sp_col.child(render_blame_row(
                    format!("{key_prefix}-hsp-{idx}"),
                    span_row_h,
                    if hot {
                        theme.vermilion
                    } else {
                        theme.text_faint
                    },
                    display_name,
                    if hot {
                        typo::ROW_LABEL_NARROW_MED
                    } else {
                        typo::ROW_LABEL_NARROW
                    },
                    if hot {
                        theme.text_chrome
                    } else {
                        theme.text_faint
                    },
                    Some((
                        format_2(Some(ms)),
                        if hot {
                            theme.vermilion
                        } else {
                            theme.text_muted
                        },
                    )),
                    tip.clone(),
                ));
            }
        } else if let Some((sys, us)) = top_system.filter(|(s, u)| !s.is_empty() && *u > 0) {
            let ms = f64::from(us) / 1_000.0;
            let hot = wf.is_span_hot(Some("runtime"), ms);
            sp_col = sp_col.child(render_blame_row(
                [key_prefix, "-hsp-0"].concat(),
                span_row_h,
                if hot {
                    theme.vermilion
                } else {
                    theme.text_faint
                },
                sys,
                typo::ROW_LABEL_NARROW,
                if hot {
                    theme.text_chrome
                } else {
                    theme.text_faint
                },
                Some((
                    format_2(Some(ms)),
                    if hot {
                        theme.vermilion
                    } else {
                        theme.text_muted
                    },
                )),
                format!("Top host system\nTop system: {sys} ({ms:.2} ms)"),
            ));
        } else {
            sp_col = sp_col.child(render_blame_row(
                [key_prefix, "-hsp-empty"].concat(),
                span_row_h,
                theme.text_faint,
                "—",
                typo::ROW_LABEL_NARROW,
                theme.text_faint,
                None,
                "Host span blame\nNo host spans recorded for this frame".to_owned(),
            ));
        }
        wrap = wrap.child(sp_col);
    }

    wrap
}
