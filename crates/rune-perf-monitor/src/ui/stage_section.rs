//! Column 2 (`Stages`) Budget Waterfall, permanently reserved inline `↳` host span slot, and
//! cache footer shared by [`super::layout_full`]'s `BottomFull` and `RightFull` decks.

mod rows;
mod shapes;

use rune::{El, Side, col, el, row};

pub(crate) use self::rows::{
    elide_middle_chars, format_cache_tooltip, format_cache_whole, format_host_spans_tooltip,
    format_top_span_label, format_waterfall_tooltip, rank_host_spans,
};
#[cfg(test)]
pub(crate) use self::shapes::{QuantizedWaterfall, cache_key, hash_waterfall, quantize_top_spans};
pub(crate) use self::shapes::{StageShapes, quantize_half_px, quantize_hundredth_ms};

use self::rows::{nowrap_ltr, render_blame_row, render_wf_row};
use self::shapes::{
    CacheKey, QuantizedWaterfall as QWaterfall, cache_key as compute_cache_key,
    quantize_top_spans as compute_top_spans,
};
use crate::ui::charts::StageMode;
use crate::ui::dock::PerfLayout;
use crate::ui::format::{format_1, format_2};
use crate::ui::sections::{HEADER_NOTE_GAP, header_left_cluster, metric_pair, section_header};
use crate::ui::theme::{PerfTheme, typo};
use crate::ui::waterfall::{WATERFALL_STAGE_LABELS, resolve_waterfall};
use crate::ui::{PanelViewCtx, PerfAction, PerfSpanEntry, ghost_button, h_rule, hash_spans};

const LABEL_COL_W: f32 = 48.0;
const MS_COL_W: f32 = 38.0;
const ROW_GAP_X: f32 = 6.0;

// Invariant vertical waterfall geometry so toggling `has_unattr`, empty/populated data, or
// blame states produces `0.00 px` vertical movement across `Runtime`–`Encode` and `*-hspans`.
const WF_BODY_PT: f32 = 1.5;
const WF_BODY_PB: f32 = 1.0;
const WF_AXIS_H: f32 = 10.5;
const WF_WRAP_GAP: f32 = 1.0;
const WF_ROW_H: f32 = 10.0;
const WF_ROW_GAP: f32 = 1.0;
/// Fixed 7-row height (`6` named stages + `1` reserved `Unattr` slot).
const WF_ROWS_SHELL_H: f32 = 7.0 * WF_ROW_H + 6.0 * WF_ROW_GAP;
const WF_UPPER_H: f32 = WF_AXIS_H + WF_WRAP_GAP + WF_ROWS_SHELL_H;
const SPAN_ROW_H: f32 = 11.5;
const SPAN_PT: f32 = 0.5;
const SPAN_GAP: f32 = 1.0;
/// Outer Stages chrome: `3 pt` top pad + `25 pt` header + `0.5 pt` rule + `24 pt` cache footer.
const STAGES_CHROME_H: f32 = 52.5;

#[cfg(test)]
thread_local! {
    static STAGE_COL_BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn stage_col_builds() -> u64 {
    STAGE_COL_BUILDS.get()
}

/// Fixed vertical height reserved for `max_spans` inline `↳` host blame rows.
#[inline]
pub(crate) const fn reserved_blame_h(max_spans: usize) -> f32 {
    if max_spans == 0 {
        0.0
    } else {
        SPAN_PT + (max_spans as f32) * SPAN_ROW_H + (max_spans.saturating_sub(1) as f32) * SPAN_GAP
    }
}

/// Exact minimum vertical height required by [`render_stage_section`] for `max_spans` blame rows
/// so callers never allow the blame slot to intrude into the cache footer.
#[inline]
pub(crate) const fn required_stages_h(max_spans: usize) -> f32 {
    let blame = reserved_blame_h(max_spans);
    let body = WF_BODY_PT
        + WF_UPPER_H
        + if max_spans > 0 {
            WF_WRAP_GAP + blame
        } else {
            0.0
        }
        + WF_BODY_PB;
    STAGES_CHROME_H + body
}

#[derive(Hash)]
struct StageColKey {
    theme: PerfTheme,
    layout: PerfLayout,
    mode: StageMode,
    observer_id: usize,
    action_sink_id: usize,
    col_w_half_px: u32,
    body_h_half_px: u32,
    trailing_reserve_half_px: u32,
    max_host_spans: usize,
    wf_digest: u64,
    spans_digest: u64,
    top_system: Option<(&'static str, u32, bool)>,
    memo_cache: CacheKey,
    paint_cache: CacheKey,
    app_cache: CacheKey,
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
    let qwf = QWaterfall::from_waterfall(&wf);
    let q_wf = qwf.to_display_waterfall();

    let col_w_half_px = quantize_half_px(col_w);
    let body_h_half_px = quantize_half_px(avail_body_h);
    let trailing_reserve_half_px = quantize_half_px(trailing_reserve.max(0.0));
    let q_col_w = (col_w_half_px as f32) * 0.5;
    let q_trailing_reserve = (trailing_reserve_half_px as f32) * 0.5;
    let q_inner_w = (q_col_w - 24.0).max(140.0);
    let track_w_half_px =
        quantize_half_px((q_inner_w - LABEL_COL_W - MS_COL_W - ROW_GAP_X * 2.0).max(40.0));
    let q_track_w = (track_w_half_px as f32) * 0.5;

    if wf.has_data {
        ctx.observer
            .stage_shapes(layout)
            .sync(&wf, &qwf, &q_wf, track_w_half_px, theme);
    }

    let wf_digest = qwf.digest();
    let (q_spans, q_spans_len) = compute_top_spans(ctx.resolved_spans);
    let q_spans_slice = &q_spans[..q_spans_len];
    let spans_digest = hash_spans(q_spans_slice);
    let q_top_system = ctx
        .host_spans_top_system
        .map(|(sys, us)| (sys, quantize_hundredth_ms(f64::from(us) / 1_000.0), us > 0));
    let memo_cache = compute_cache_key(w.caches.memo);
    let paint_cache = compute_cache_key(w.caches.paint);
    let app_cache = compute_cache_key(w.caches.app);
    let observer_id = ctx.observer.identity();

    let stages_ver = StageColKey {
        theme: *theme,
        layout,
        mode,
        observer_id,
        action_sink_id: ctx.on_action.identity(),
        col_w_half_px,
        body_h_half_px,
        trailing_reserve_half_px,
        max_host_spans,
        wf_digest,
        spans_digest,
        top_system: q_top_system,
        memo_cache,
        paint_cache,
        app_cache,
    };

    rune::memo(stages_key, stages_ver, || {
        #[cfg(test)]
        STAGE_COL_BUILDS.with(|c| c.set(c.get().wrapping_add(1)));

        // Header (25 pt): shed secondary `%` and total `ms` cleanly before `Stages` clips.
        // Right side holds `Avg | Spike` (~68 pt) + header gap (6 pt) + optional dock reserve + gap (4 pt).
        let right_overhead = if q_trailing_reserve > 0.0 { 80.0 } else { 76.0 };
        let hdr_left_avail = (q_inner_w - q_trailing_reserve - right_overhead).max(0.0);
        let show_title = hdr_left_avail >= 44.0;
        let show_total = show_title && hdr_left_avail >= 96.0;
        let show_pct = show_total && hdr_left_avail >= 138.0;

        let readout = (qwf.has_data && show_total).then(|| {
            let total_lbl = format!("{} ms", format_1(Some(q_wf.total_ms)));
            let mut r = row()
                .gap(HEADER_NOTE_GAP)
                .items_baseline()
                .shrink_by(0.0)
                .child(nowrap_ltr(total_lbl, typo::HEADER_VALUE, theme.text_chrome));
            if show_pct {
                let (pct_font, pct_color) = if qwf.budget_pct > 100 {
                    (typo::HEADER_NOTE_MED, theme.vermilion)
                } else {
                    (typo::HEADER_NOTE, theme.text_faint)
                };
                r = r.child(nowrap_ltr(
                    format!("· {}%", qwf.budget_pct),
                    pct_font,
                    pct_color,
                ));
            }
            r
        });
        let hdr_left = header_left_cluster(
            [key_prefix, "-shdr-l"].concat(),
            show_title.then_some("Stages"),
            readout,
            theme,
        )
        .grow(1.0)
        .help(format_waterfall_tooltip(&q_wf))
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
            q_trailing_reserve,
        );

        // Body: invariant top-anchored waterfall upper area (fixed `WF_UPPER_H` for empty and
        // populated states, with fixed 7-row `rows_shell`) + permanently reserved blame slot.
        let body_ver = (
            mode,
            observer_id,
            wf_digest,
            track_w_half_px,
            max_host_spans,
            spans_digest,
            q_top_system,
            *theme,
        );
        let body = rune::memo(body_key, body_ver, || {
            let inner = render_waterfall_body(
                key_prefix,
                mode,
                &qwf,
                &q_wf,
                q_track_w,
                ctx.observer.stage_shapes(layout),
                q_spans_slice,
                q_top_system,
                max_host_spans,
                theme,
            );
            col()
                .key(body_key)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(12.0)
                .pt(WF_BODY_PT)
                .pb(WF_BODY_PB)
                .child(inner)
        });

        // Footer (24 pt): `Memo {memo}% · Paint {paint}% · App {app}%` with quantized rate tooltips.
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
fn render_waterfall_body(
    key_prefix: &str,
    mode: StageMode,
    qwf: &QWaterfall,
    q_wf: &crate::ui::waterfall::WaterfallData,
    track_w: f32,
    stage_shapes: &StageShapes,
    q_spans: &[PerfSpanEntry<'_>],
    q_top_system: Option<(&'static str, u32, bool)>,
    max_host_spans: usize,
    theme: &PerfTheme,
) -> El {
    let upper = if !qwf.has_data {
        let empty = if mode == StageMode::Spike {
            "No spike breakdown yet"
        } else {
            "Waiting for stage samples"
        };
        col()
            .key([key_prefix, "-wf-empty"].concat())
            .w_full()
            .h(WF_UPPER_H)
            .shrink_by(0.0)
            .center()
            .child(nowrap_ltr(empty, typo::MICRO, theme.text_faint))
    } else {
        let label_frac = q_wf.budget_label_frac();
        let has_unattr = qwf.has_unattr();
        let has_culprits = q_wf.has_culprits();

        // Axis: `0` flush left of track; `{vsync:.1} ms` centered above clamped label position.
        let vsync_lbl = format!("{} ms", format_1(Some(q_wf.budget_ms)));
        let lbl_box_w = 40.0f32;
        let budget_x = label_frac * track_w;
        let budget_left = (budget_x - lbl_box_w * 0.5).clamp(10.0, (track_w - lbl_box_w).max(10.0));
        let axis_track = el()
            .grow(1.0)
            .min_w(0.0)
            .h(WF_AXIS_H)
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
                    .h(WF_AXIS_H)
                    .center()
                    .child(nowrap_ltr(vsync_lbl, typo::AXIS, theme.text_muted)),
            );
        let axis_row = row()
            .key([key_prefix, "-wf-axis"].concat())
            .w_full()
            .h(WF_AXIS_H)
            .gap(ROW_GAP_X)
            .items_center()
            .shrink_by(0.0)
            .child(el().size(LABEL_COL_W, 1.0).shrink_by(0.0))
            .child(axis_track)
            .child(el().size(MS_COL_W, 1.0).shrink_by(0.0));

        // Fixed 7-row container so showing/hiding `Unattr` never shifts `Runtime`–`Encode` or blame.
        let mut rows_shell = col()
            .key([key_prefix, "-wf-rows"].concat())
            .w_full()
            .h(WF_ROWS_SHELL_H)
            .gap(WF_ROW_GAP)
            .shrink_by(0.0);

        for (idx, &label) in WATERFALL_STAGE_LABELS.iter().enumerate() {
            let ms = q_wf.stages[idx];
            let active = qwf.stage_nonzero(idx);
            let is_culprit = qwf.culprit_mask[idx];
            let (lbl_font, lbl_color) = if is_culprit {
                (typo::ROW_LABEL_NARROW_MED, theme.text_chrome)
            } else if active {
                (typo::ROW_LABEL_NARROW, theme.text_muted)
            } else {
                (typo::ROW_LABEL_NARROW, theme.text_faint)
            };
            let val_color = if is_culprit {
                theme.vermilion
            } else if active {
                theme.text_chrome
            } else {
                theme.text_faint
            };
            let tip = rows::format_stage_row_tooltip(label, ms, q_wf, is_culprit, has_culprits);
            let track = stage_shapes.segment_track_el(idx, theme.surface_1);
            rows_shell = rows_shell.child(render_wf_row(
                format!("{key_prefix}-wf-{idx}"),
                label,
                lbl_font,
                lbl_color,
                track,
                ms,
                val_color,
                tip,
                WF_ROW_H,
                ROW_GAP_X,
                LABEL_COL_W,
                MS_COL_W,
            ));
        }

        if has_unattr {
            let is_culprit = qwf.culprit_mask[6];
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
            let pct = rows::pct_of(q_wf.unattr_ms, q_wf.total_ms);
            let tip = format!(
                "Unattributed · {} ms ({pct}% of frame)\nWork outside timed stage boundaries",
                format_2(Some(q_wf.unattr_ms)),
            );
            let track = stage_shapes.unattr_track_el(theme.surface_1);
            rows_shell = rows_shell.child(render_wf_row(
                [key_prefix, "-wf-unattr"].concat(),
                "Unattr",
                lbl_font,
                lbl_color,
                track,
                q_wf.unattr_ms,
                val_color,
                tip,
                WF_ROW_H,
                ROW_GAP_X,
                LABEL_COL_W,
                MS_COL_W,
            ));
        }

        // ONE continuous vertical dashed vsync hairline spanning active waterfall tracks only.
        let hairline_bottom = if has_unattr { -1.0 } else { WF_ROW_H };
        let budget_overlay = stage_shapes.hairline_overlay_el(
            key_prefix,
            LABEL_COL_W + ROW_GAP_X,
            MS_COL_W + ROW_GAP_X,
            hairline_bottom,
        );
        rows_shell = rows_shell.child(budget_overlay);

        col()
            .w_full()
            .h(WF_UPPER_H)
            .gap(WF_WRAP_GAP)
            .shrink_by(0.0)
            .child(axis_row)
            .child(rows_shell)
    };

    let mut wrap = col()
        .key([key_prefix, "-wf-wrap"].concat())
        .w_full()
        .gap(WF_WRAP_GAP)
        .shrink_by(0.0)
        .child(upper);

    // Permanently reserved fixed-height inline `↳` host span slot across empty, unattributed,
    // calm, and breach states so zero vertical jitter occurs anywhere in Stages.
    if max_host_spans > 0 {
        let reserved_h = reserved_blame_h(max_host_spans);
        let mut sp_col = col()
            .key([key_prefix, "-hspans"].concat())
            .w_full()
            .h(reserved_h)
            .pt(SPAN_PT)
            .gap(SPAN_GAP)
            .shrink_by(0.0)
            .clip_soft(0.0)
            .instant_changes();
        let top_sys_us = q_top_system.map(|(s, c, _)| (s, c.saturating_mul(10)));
        let ranked = if qwf.has_data {
            &q_spans[..q_spans.len().min(max_host_spans)]
        } else {
            &[]
        };
        if !ranked.is_empty() {
            let tip = format_host_spans_tooltip(q_spans, top_sys_us);
            for (idx, sp) in ranked.iter().enumerate() {
                let ms = sp.duration_ms();
                let hot = q_wf.is_span_hot(sp.stage, ms);
                let display_name = format_top_span_label(sp.name, idx, top_sys_us);
                sp_col = sp_col.child(render_blame_row(
                    format!("{key_prefix}-hsp-{idx}"),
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
                    SPAN_ROW_H,
                    ROW_GAP_X,
                    MS_COL_W,
                ));
            }
        } else if qwf.has_data
            && let Some((sys, hundredths, true)) =
                q_top_system.filter(|(s, _, _)| !s.trim().is_empty())
        {
            let ms = f64::from(hundredths) / 100.0;
            let hot = q_wf.is_span_hot(Some("runtime"), ms);
            let sys_line = rows::format_top_system_line(sys, ms)
                .unwrap_or_else(|| format!("Top system ({ms:.2} ms)"));
            sp_col = sp_col.child(render_blame_row(
                [key_prefix, "-hsp-0"].concat(),
                if hot {
                    theme.vermilion
                } else {
                    theme.text_faint
                },
                sys.trim(),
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
                format!("Top host system\n{sys_line}"),
                SPAN_ROW_H,
                ROW_GAP_X,
                MS_COL_W,
            ));
        } else {
            sp_col = sp_col.child(render_blame_row(
                [key_prefix, "-hsp-empty"].concat(),
                theme.text_faint,
                "—",
                typo::ROW_LABEL_NARROW,
                theme.text_faint,
                None,
                "Host span blame\nNo host spans recorded for this frame".to_owned(),
                SPAN_ROW_H,
                ROW_GAP_X,
                MS_COL_W,
            ));
        }
        wrap = wrap.child(sp_col);
    }

    wrap
}
