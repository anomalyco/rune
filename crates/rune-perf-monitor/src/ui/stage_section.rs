//! Column 2 (`Stages`) Budget Waterfall, inline `↳` top host span row(s), and cache footer
//! shared by [`super::layout_full`]'s `BottomFull` and `RightFull` decks.

use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};

use rune::{Color, Direction, El, Side, TextStyle, col, el, row, text};
use rune_perf::live::CacheCounts;

use crate::ui::charts::StageMode;
use crate::ui::dock::PerfLayout;
use crate::ui::format::{format_1, format_1_key, format_2, format_2_key, format_cache_pct_key};
use crate::ui::sections::right_cell;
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
        .truncate()
        .shrink()
        .min_w(0.0)
        .dir(Direction::Ltr)
}

#[inline]
fn pct_of(ms: f64, denom: f64) -> u32 {
    if denom > 0.0 {
        ((ms / denom) * 100.0).round().clamp(0.0, 100.0) as u32
    } else {
        0
    }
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

/// Formats a compact whole-percent cache readout (`"94%"` / `"—"`), cold when `< 85%` at `>= 50`.
pub(crate) fn format_cache_whole(counts: CacheCounts) -> (String, bool) {
    match counts.hit_rate().filter(|r| r.is_finite()) {
        Some(rate) => {
            let pct = (rate * 100.0).clamp(0.0, 100.0);
            let cold = counts.total() >= 50 && pct < 85.0;
            (format!("{pct:.0}%"), cold)
        }
        None => ("—".to_owned(), false),
    }
}

pub(crate) fn format_cache_tooltip(name: &str, counts: CacheCounts) -> String {
    let total = counts.total();
    match counts.hit_rate().filter(|r| r.is_finite()) {
        Some(rate) => {
            let pct = (rate * 100.0).clamp(0.0, 100.0);
            format!("{name} · {}/{total} hits ({pct:.1}%)", counts.hits)
        }
        None => format!("{name} · no samples yet"),
    }
}

/// Ranks spans descending by duration (stable on original index) and formats Top 5 + `topSystem` tooltip.
pub(crate) fn rank_host_spans<'a>(
    spans: &'a [PerfSpanEntry<'a>],
    limit: usize,
) -> Vec<&'a PerfSpanEntry<'a>> {
    let mut indexed: Vec<(usize, &'a PerfSpanEntry<'a>)> = spans.iter().enumerate().collect();
    if limit == 0 || indexed.is_empty() {
        return Vec::new();
    }
    if indexed.len() > limit {
        indexed.select_nth_unstable_by_key(limit - 1, |&(idx, sp)| {
            (std::cmp::Reverse(sp.duration_us), idx)
        });
        indexed.truncate(limit);
    }
    indexed.sort_unstable_by_key(|&(idx, sp)| (std::cmp::Reverse(sp.duration_us), idx));
    indexed.into_iter().map(|(_, sp)| sp).collect()
}

pub(crate) fn format_host_spans_tooltip(
    spans: &[PerfSpanEntry<'_>],
    top_system: Option<(&'static str, u32)>,
) -> String {
    let top5 = rank_host_spans(spans, 5);
    let mut out = String::with_capacity(192);
    out.push_str("Top host spans");
    for sp in &top5 {
        out.push('\n');
        if let Some(st) = sp.stage {
            out.push_str(st);
            out.push('/');
        }
        out.push_str(sp.name);
        write!(out, " — {:.2} ms", sp.duration_ms()).ok();
        if let Some(pct) = sp.share_pct.filter(|v| v.is_finite()) {
            write!(out, " ({}%)", pct.round().clamp(0.0, 100.0) as u32).ok();
        }
    }
    if let Some((sys, us)) = top_system.filter(|(s, _)| !s.is_empty()) {
        write!(
            out,
            "\nTop system: {sys} ({:.2} ms)",
            f64::from(us) / 1_000.0
        )
        .ok();
    }
    out
}

/// Display name for the top span row, appending `› {top_system}` when distinct.
pub(crate) fn format_top_span_label(
    name: &str,
    idx: usize,
    top_system: Option<(&'static str, u32)>,
) -> String {
    if idx == 0
        && let Some((sys, _)) = top_system
        && !sys.is_empty()
        && sys != name
        && !name.contains(sys)
    {
        return format!("{name} › {sys}");
    }
    name.to_owned()
}

#[derive(Hash)]
struct StageColKey {
    theme: PerfTheme,
    layout: PerfLayout,
    mode: StageMode,
    col_w_bits: u32,
    body_h_bits: u32,
    trailing_reserve_bits: u32,
    max_host_spans: usize,
    wf_digest: u64,
    has_host_span_table: bool,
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
    let theme = &ctx.theme;
    let w = &ctx.snapshot.window;
    let mode = ctx.stage_mode;
    let wf = resolve_waterfall(w, mode, ctx.pace.vsync_ms);
    let inner_w = (col_w - 24.0).max(140.0);
    let track_w = (inner_w - LABEL_COL_W - MS_COL_W - ROW_GAP_X * 2.0).max(40.0);
    let wf_digest = hash_waterfall(&wf);
    let spans_digest = hash_spans(ctx.resolved_spans);
    let memo_cache = (
        format_cache_pct_key(w.caches.memo),
        w.caches.memo.hits,
        w.caches.memo.misses,
    );
    let paint_cache = (
        format_cache_pct_key(w.caches.paint),
        w.caches.paint.hits,
        w.caches.paint.misses,
    );
    let app_cache = (
        format_cache_pct_key(w.caches.app),
        w.caches.app.hits,
        w.caches.app.misses,
    );
    let stages_ver = StageColKey {
        theme: *theme,
        layout,
        mode,
        col_w_bits: f32_canon_bits(col_w),
        body_h_bits: f32_canon_bits(avail_body_h),
        trailing_reserve_bits: f32_canon_bits(trailing_reserve.max(0.0)),
        max_host_spans,
        wf_digest,
        has_host_span_table: ctx.has_host_span_table,
        spans_digest,
        top_system: ctx.host_spans_top_system,
        memo_cache,
        paint_cache,
        app_cache,
    };

    rune::memo(stages_key, stages_ver, || {
        // Header (25 pt): `Stages  {total:.1} ms · {budget_pct}%` left; whisper-ghost `Avg | Spike` right.
        let mut hdr_left = row()
            .gap(6.0)
            .items_center()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .clip_soft(0.0)
            .child(nowrap_ltr("Stages", typo::SECTION_TITLE, theme.text_muted).shrink_by(0.0));
        if wf.has_data {
            let total_lbl = format!("{} ms", format_1(Some(wf.total_ms)));
            let pct_color = if wf.budget_pct > 100 {
                theme.vermilion
            } else {
                theme.text_faint
            };
            hdr_left = hdr_left
                .child(nowrap_ltr(total_lbl, typo::META_MED, theme.text_chrome).shrink_by(0.0))
                .child(
                    nowrap_ltr(format!("· {}%", wf.budget_pct), typo::MICRO, pct_color)
                        .shrink_by(0.0),
                );
        }

        let mut hdr_right = row()
            .gap(2.0)
            .items_center()
            .shrink_by(0.0)
            .child(ghost_button(
                &[key_prefix, "-avg"].concat(),
                ctx,
                "Avg",
                "Average stage durations",
                "Rolling mean stage durations",
                Some(mode == StageMode::Avg),
                None,
                PerfAction::SetStageMode(StageMode::Avg),
            ))
            .child(ghost_button(
                &[key_prefix, "-spike"].concat(),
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
            .key([key_prefix, "-shdr"].concat())
            .w_full()
            .h(25.0)
            .px(12.0)
            .items_center()
            .justify_between()
            .gap(6.0)
            .shrink_by(0.0)
            .child(hdr_left)
            .child(hdr_right);

        // Body: Axis + 6 chronological waterfall rows (+ optional Unattr hatch) + continuous vertical
        // dashed vsync hairline + inline `↳` top host span row(s).
        let body_ver = (
            mode,
            wf_digest,
            f32_canon_bits(track_w),
            f32_canon_bits(avail_body_h),
            max_host_spans,
            ctx.has_host_span_table,
            spans_digest,
            ctx.host_spans_top_system,
            *theme,
        );
        let body = rune::memo(body_key, body_ver, || {
            let inner = if !wf.has_data {
                let empty = if mode == StageMode::Spike {
                    "No spike breakdown yet"
                } else {
                    "Waiting for stage samples"
                };
                col().w_full().grow(1.0).center().child(nowrap_ltr(
                    empty,
                    typo::MICRO,
                    theme.text_faint,
                ))
            } else {
                render_waterfall_body(
                    key_prefix,
                    &wf,
                    track_w,
                    avail_body_h,
                    ctx.resolved_spans,
                    ctx.host_spans_top_system,
                    ctx.has_host_span_table,
                    max_host_spans,
                    theme,
                )
            };
            let pad_y = if avail_body_h < 104.0 { 2.0 } else { 3.0 };
            col()
                .key(body_key)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(12.0)
                .py(pad_y)
                .justify_center()
                .child(inner)
        });

        // Footer (24 pt): `Memo {memo}% · Paint {paint}% · App {app}%` with exact hits/total tooltips.
        let caches_ver = (memo_cache, paint_cache, app_cache, *theme);
        let footer = rune::memo(caches_key, caches_ver, || {
            let (memo_s, memo_cold) = format_cache_whole(w.caches.memo);
            let (paint_s, paint_cold) = format_cache_whole(w.caches.paint);
            let (app_s, app_cold) = format_cache_whole(w.caches.app);
            let item = |key: String, lbl: &'static str, val: String, cold: bool, tip: String| {
                row()
                    .key(key)
                    .gap(4.0)
                    .items_center()
                    .shrink_by(0.0)
                    .help(tip)
                    .help_delay(0.0)
                    .help_side(Side::Top)
                    .child(nowrap_ltr(lbl, typo::MICRO, theme.text_faint))
                    .child(nowrap_ltr(
                        val,
                        typo::META_MED,
                        if cold { theme.amber } else { theme.text_chrome },
                    ))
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
    wf: &WaterfallData,
    track_w: f32,
    avail_body_h: f32,
    spans: &[PerfSpanEntry<'_>],
    top_system: Option<(&'static str, u32)>,
    has_span_table: bool,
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
    // Sized so 6 rows + Unattr + inline `↳` span fit inside 105.5 pt at 166 pt BottomFull.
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
        let pct = pct_of(ms, wf.total_ms);
        let tip = if is_culprit {
            format!(
                "{label} · {} ms ({pct}%) · Culprit: removing culprit set brings work ≤ {} ms",
                format_2(Some(ms)),
                format_1(Some(wf.budget_ms))
            )
        } else if has_culprits {
            format!(
                "{label} · {} ms ({pct}%) · Not a budget culprit",
                format_2(Some(ms))
            )
        } else {
            format!(
                "{label} · {} ms ({pct}%) · Within {} ms vsync budget",
                format_2(Some(ms)),
                format_1(Some(wf.budget_ms))
            )
        };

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

        let wf_row = row()
            .key(format!("{key_prefix}-wf-{idx}"))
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
            ));
        rows_shell = rows_shell.child(wf_row);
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
        let pct = pct_of(wf.unattr_ms, wf.total_ms);
        let tip = format!(
            "Unattributed · {} ms ({pct}%) · Frame work outside timed stage boundaries",
            format_2(Some(wf.unattr_ms))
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
        rows_shell = rows_shell.child(
            row()
                .key([key_prefix, "-wf-unattr"].concat())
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
                        .child(nowrap_ltr("Unattr", lbl_font, lbl_color)),
                )
                .child(track)
                .child(right_cell(
                    MS_COL_W,
                    nowrap_ltr(
                        format_2(Some(wf.unattr_ms)),
                        typo::ROW_VALUE_NARROW,
                        val_color,
                    ),
                )),
        );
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

    // Inline `↳` Top Host Span row(s) directly below `Encode`, decimal-aligned with the 38 pt ms column.
    // Sheds gracefully when compressed to the 156 pt floor with an active Unattr row so zero rows clip.
    let eff_max_spans = if has_unattr && tight {
        0
    } else {
        max_host_spans
    };
    let span_row_h = if has_unattr { 11.0f32 } else { 11.5f32 };
    let span_pt = if has_unattr { 0.5f32 } else { 1.0f32 };
    if eff_max_spans > 0 {
        let ranked = rank_host_spans(spans, eff_max_spans);
        if !ranked.is_empty() {
            let tip = format_host_spans_tooltip(spans, top_system);
            let mut sp_col = col()
                .key([key_prefix, "-hspans"].concat())
                .w_full()
                .pt(span_pt)
                .gap(1.0)
                .shrink_by(0.0);
            for (idx, sp) in ranked.into_iter().enumerate() {
                let ms = sp.duration_ms();
                let hot = wf.is_span_hot(sp.stage, ms);
                let arrow_col = if hot {
                    theme.vermilion
                } else {
                    theme.text_faint
                };
                let name_col = if hot {
                    theme.text_chrome
                } else {
                    theme.text_faint
                };
                let name_font = if hot {
                    typo::ROW_LABEL_NARROW_MED
                } else {
                    typo::ROW_LABEL_NARROW
                };
                let val_col = if hot {
                    theme.vermilion
                } else {
                    theme.text_muted
                };
                let display_name = format_top_span_label(sp.name, idx, top_system);
                let left = row()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(3.0)
                    .items_center()
                    .child(nowrap_ltr("↳", typo::ROW_LABEL_NARROW, arrow_col).shrink_by(0.0))
                    .child(truncate_ltr(display_name, name_font, name_col).grow(1.0));
                sp_col = sp_col.child(
                    row()
                        .key(format!("{key_prefix}-hsp-{idx}"))
                        .w_full()
                        .h(span_row_h)
                        .gap(ROW_GAP_X)
                        .items_center()
                        .shrink_by(0.0)
                        .help(tip.clone())
                        .help_delay(0.0)
                        .help_side(Side::Top)
                        .child(left)
                        .child(right_cell(
                            MS_COL_W,
                            nowrap_ltr(format_2(Some(ms)), typo::ROW_VALUE_NARROW, val_col),
                        )),
                );
            }
            wrap = wrap.child(sp_col);
        } else if let Some((sys, us)) = top_system.filter(|(s, u)| !s.is_empty() && *u > 0) {
            let ms = f64::from(us) / 1_000.0;
            let hot = wf.is_span_hot(Some("runtime"), ms);
            let arrow_col = if hot {
                theme.vermilion
            } else {
                theme.text_faint
            };
            let name_col = if hot {
                theme.text_chrome
            } else {
                theme.text_faint
            };
            let val_col = if hot {
                theme.vermilion
            } else {
                theme.text_muted
            };
            let left = row()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .items_center()
                .child(nowrap_ltr("↳", typo::ROW_LABEL_NARROW, arrow_col).shrink_by(0.0))
                .child(truncate_ltr(sys, typo::ROW_LABEL_NARROW, name_col).grow(1.0));
            wrap = wrap.child(
                row()
                    .key([key_prefix, "-hsp-0"].concat())
                    .w_full()
                    .h(span_row_h)
                    .pt(span_pt)
                    .gap(ROW_GAP_X)
                    .items_center()
                    .shrink_by(0.0)
                    .help(format!("Top system: {sys} ({ms:.2} ms)"))
                    .help_delay(0.0)
                    .help_side(Side::Top)
                    .child(left)
                    .child(right_cell(
                        MS_COL_W,
                        nowrap_ltr(format_2(Some(ms)), typo::ROW_VALUE_NARROW, val_col),
                    )),
            );
        } else if has_span_table {
            wrap = wrap.child(
                row()
                    .key([key_prefix, "-hsp-empty"].concat())
                    .w_full()
                    .h(span_row_h)
                    .pt(span_pt)
                    .items_center()
                    .shrink_by(0.0)
                    .child(nowrap_ltr("↳ —", typo::ROW_LABEL_NARROW, theme.text_faint)),
            );
        }
    }

    wrap
}
