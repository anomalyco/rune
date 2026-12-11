//! Stages donut ring, breakdown rows, optional host spans, and inline cache strip section
//! shared by [`super::layout_full`]'s `BottomFull` and `RightFull` decks.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rune::{Color, Direction, El, TextStyle, col, el, row, text};

use crate::ui::charts::{ChartOpts, PerfChartKind, StageMode, StageSlice};
use crate::ui::donut::resolve_stage_slices;
use crate::ui::fast_paths::render_fast_paths_strip;
use crate::ui::format::{
    format_1, format_1_key, format_2, format_2_key, format_cache_pct, format_cache_pct_key,
    format_span_us, stage_pretty_label, stage_to_group_key,
};
use crate::ui::sections::right_cell;
use crate::ui::snapshot::VerdictKind;
use crate::ui::theme::{PerfTheme, typo};
use crate::ui::{
    PanelViewCtx, PerfAction, PerfSpanEntry, chart_el, ghost_button, h_rule, hash_spans, sep_dot,
};

/// One unwrapped left-to-right text run in `font` and `color`.
fn nowrap_ltr(content: impl rune::IntoTextStr, font: TextStyle, color: Color) -> El {
    text(content)
        .font(font)
        .color(color)
        .nowrap()
        .dir(Direction::Ltr)
}

/// A left-to-right text run cut with "…" and free to shrink to zero width.
fn truncate_ltr(content: impl rune::IntoTextStr, font: TextStyle, color: Color) -> El {
    text(content)
        .font(font)
        .color(color)
        .truncate()
        .shrink()
        .min_w(0.0)
        .dir(Direction::Ltr)
}

/// `ms` as a whole percentage of `denom`, or 0 without a positive `denom`.
fn pct_of(ms: f64, denom: f64) -> u32 {
    if denom > 0.0 {
        ((ms / denom) * 100.0).round() as u32
    } else {
        0
    }
}

fn hash_stage_slices(
    slices: &[StageSlice],
    center_ms: Option<f64>,
    denom: f64,
    active_culprit: Option<&'static str>,
) -> u64 {
    let mut h = DefaultHasher::new();
    slices.len().hash(&mut h);
    format_1_key(center_ms).hash(&mut h);
    format_2_key(Some(denom)).hash(&mut h);
    active_culprit.hash(&mut h);
    for sl in slices {
        sl.key.hash(&mut h);
        sl.ramp.hash(&mut h);
        format_2_key(Some(sl.ms)).hash(&mut h);
        pct_of(sl.ms, denom).hash(&mut h);
    }
    h.finish()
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
    let culprit_stage = w
        .dominant_breach_stage
        .filter(|_| w.latency.verdict == VerdictKind::Breach);
    let culprit_group = culprit_stage.map(stage_to_group_key);
    let culprit_pretty = culprit_stage.map(stage_pretty_label);
    let culprit_min_w = if trailing_reserve > 0.0 { 250.0 } else { 205.0 };
    let show_culprit = culprit_pretty.is_some() && section_w >= culprit_min_w;
    let narrow_rows = section_w < 235.0;
    let rs = ring_size.round().max(54.0);
    let (sw, center_font) = if rs >= 78.0 {
        (7.5, typo::RING_CENTER_LG)
    } else {
        (6.5, typo::RING_CENTER_SM)
    };

    let mut hdr_left = row()
        .gap(6.0)
        .items_center()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .clip_soft(0.0)
        .child(nowrap_ltr("Stages", typo::SECTION_TITLE, theme.text_muted).shrink_by(0.0));
    if show_culprit && let Some(pretty) = culprit_pretty {
        hdr_left = hdr_left
            .child(sep_dot(&[key_prefix, "-cs"].concat(), theme))
            .child(truncate_ltr(pretty, typo::MICRO_MED, theme.text_muted));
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
        .child(sep_dot(&[key_prefix, "-ms"].concat(), theme))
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
        .h(18.0)
        .items_center()
        .justify_between()
        .gap(6.0)
        .shrink_by(0.0)
        .child(hdr_left)
        .child(hdr_right);

    let (slices, total, center_ms) = match resolve_stage_slices(w, mode) {
        Some((sl, t, c)) => (sl, t, Some(c)),
        None => (Vec::new(), 0.0, None),
    };
    let active_culprit = culprit_group.filter(|_| !slices.is_empty());
    let denom = center_ms.unwrap_or(0.0).max(total);
    let has_host_spans = max_host_spans > 0 && !ctx.attribution.spans.is_empty();
    let slices_digest = hash_stage_slices(&slices, center_ms, denom, active_culprit);
    let show_fast_paths =
        show_caches && ctx.fast_paths.is_some() && ctx.avail_height.is_none_or(|h| h >= 196.0);
    let main_ver = (
        mode,
        rs as i32,
        narrow_rows,
        has_host_spans,
        show_fast_paths,
        slices_digest,
        *theme,
    );
    let spans_ver =
        has_host_spans.then(|| (max_host_spans, hash_spans(ctx.attribution.spans), *theme));
    let caches_ver = show_caches.then(|| {
        (
            format_cache_pct_key(w.caches.memo),
            format_cache_pct_key(w.caches.paint),
            format_cache_pct_key(w.caches.app),
            *theme,
        )
    });
    let fast_paths_ver = show_fast_paths
        .then(|| ctx.fast_paths.as_deref().map(|fp| (*fp, *theme)))
        .flatten();
    let stage_body_ver = (main_ver, spans_ver, caches_ver, fast_paths_ver);
    let stage_body = rune::memo([key_prefix, "-sbody"].concat(), stage_body_ver, || {
        let main_row = rune::memo([key_prefix, "-smain"].concat(), main_ver, || {
            let ring_opts = ChartOpts {
                stage_mode: mode,
                stroke_width: Some(sw),
                culprit_key: active_culprit,
                ..ChartOpts::default()
            };
            let ring_box = el()
                .key([key_prefix, "-ring-box"].concat())
                .size(rs, rs)
                .shrink_by(0.0)
                .child(chart_el(
                    &[key_prefix, "-ring"].concat(),
                    ctx,
                    PerfChartKind::StageRing,
                    ring_opts,
                ))
                .child(
                    col()
                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .center()
                        .child(nowrap_ltr(
                            center_ms.map_or_else(|| "—".to_owned(), |v| format_1(Some(v))),
                            center_font,
                            theme.text_chrome,
                        ))
                        .child(nowrap_ltr("ms", typo::TINY, theme.text_faint)),
                );

            let rows_el = if slices.is_empty() {
                let empty = if mode == StageMode::Spike {
                    "No spike breakdown yet"
                } else {
                    "Waiting for stage samples"
                };
                col().grow(1.0).min_w(0.0).center().child(nowrap_ltr(
                    empty,
                    typo::MICRO,
                    theme.text_faint,
                ))
            } else {
                let row_h = match slices.len() {
                    8.. => 13.0,
                    7 => 14.0,
                    _ => 15.0,
                };
                let row_gap = if slices.len() >= 7 { 1.5 } else { 2.5 };
                let (gap_x, val_w, pct_w, val_font) = if narrow_rows {
                    (4.0, 42.0, 22.0, typo::ROW_VALUE_NARROW)
                } else {
                    (6.0, 48.0, 27.0, typo::ROW_VALUE)
                };
                let max_rows = if has_host_spans {
                    5
                } else if show_fast_paths {
                    6
                } else {
                    8
                };
                let mut rcol = col()
                    .key([key_prefix, "-srows"].concat())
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
                    let pct = pct_of(sl.ms, denom);
                    let (lbl_font, lbl_color) = match (narrow_rows, is_culprit) {
                        (true, true) => (typo::ROW_LABEL_NARROW_MED, theme.text_chrome),
                        (true, false) => (typo::ROW_LABEL_NARROW, theme.text_muted),
                        (false, true) => (typo::ROW_LABEL_MED, theme.text_chrome),
                        (false, false) => (typo::ROW_LABEL, theme.text_muted),
                    };
                    rcol = rcol.child(
                        row()
                            .key(format!("{key_prefix}-sr-{idx}"))
                            .w_full()
                            .h(row_h)
                            .items_center()
                            .gap(gap_x)
                            .child(el().size(5.0, 5.0).radius(1.5).fill(swatch).shrink_by(0.0))
                            .child(truncate_ltr(sl.label, lbl_font, lbl_color).grow(1.0))
                            .child(right_cell(
                                val_w,
                                nowrap_ltr(
                                    {
                                        let mut ms = format_2(Some(sl.ms));
                                        ms.push_str(" ms");
                                        ms
                                    },
                                    val_font,
                                    theme.text_chrome,
                                ),
                            ))
                            .child(right_cell(
                                pct_w,
                                nowrap_ltr(format!("{pct}%"), typo::AXIS, theme.text_faint),
                            )),
                    );
                }
                rcol
            };

            row()
                .key([key_prefix, "-smain"].concat())
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .gap(10.0)
                .items_center()
                .child(ring_box)
                .child(rows_el)
        });

        let mut sec = col()
            .key([key_prefix, "-sbody"].concat())
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(6.0)
            .child(main_row);

        if let Some(sv) = spans_ver {
            sec = sec.child(rune::memo([key_prefix, "-hspans"].concat(), sv, || {
                render_host_spans(key_prefix, ctx.attribution.spans, max_host_spans, theme)
            }));
        }

        if let Some(cv) = caches_ver {
            sec = sec
                .child(h_rule(&[key_prefix, "-cr"].concat(), theme))
                .child(rune::memo([key_prefix, "-caches"].concat(), cv, || {
                    let (memo_s, memo_cold) = format_cache_pct(w.caches.memo);
                    let (paint_s, paint_cold) = format_cache_pct(w.caches.paint);
                    let (app_s, app_cold) = format_cache_pct(w.caches.app);
                    let pair = |key: String, lbl: &'static str, val: String, cold: bool| {
                        row()
                            .key(key)
                            .gap(4.0)
                            .items_center()
                            .shrink_by(0.0)
                            .child(nowrap_ltr(lbl, typo::MICRO, theme.text_faint))
                            .child(nowrap_ltr(
                                val,
                                typo::META_MED,
                                if cold { theme.amber } else { theme.text_chrome },
                            ))
                    };
                    let values = row()
                        .gap(6.0)
                        .items_center()
                        .shrink_by(0.0)
                        .child(pair([key_prefix, "-cm"].concat(), "Memo", memo_s, memo_cold))
                        .child(sep_dot(&[key_prefix, "-c1"].concat(), theme))
                        .child(pair(
                            [key_prefix, "-cp"].concat(),
                            "Paint",
                            paint_s,
                            paint_cold,
                        ))
                        .child(sep_dot(&[key_prefix, "-c2"].concat(), theme))
                        .child(pair([key_prefix, "-ca"].concat(), "App", app_s, app_cold));
                    row()
                        .key([key_prefix, "-caches"].concat())
                        .w_full()
                        .h(17.0)
                        .items_center()
                        .justify_between()
                        .gap(6.0)
                        .shrink_by(0.0)
                        .clip_soft(0.0)
                        .child(nowrap_ltr("Cache", typo::MICRO, theme.text_muted))
                        .child(values)
                }));
            if let Some(fpv) = fast_paths_ver
                && let Some(fp) = ctx.fast_paths.as_deref()
            {
                sec = sec
                    .child(h_rule(&[key_prefix, "-fpr-rule"].concat(), theme))
                    .child(rune::memo(
                        [key_prefix, "-fast-paths-m"].concat(),
                        fpv,
                        || render_fast_paths_strip(key_prefix, fp, theme),
                    ));
            }
        }

        sec
    });

    col()
        .key([key_prefix, "-stages"].concat())
        .w_full()
        .h_full()
        .gap(6.0)
        .child(header)
        .child(stage_body)
}

fn render_host_spans(
    key_prefix: &str,
    spans: &[PerfSpanEntry<'_>],
    max_rows: usize,
    theme: &PerfTheme,
) -> El {
    let mut ranked: Vec<(usize, &PerfSpanEntry<'_>)> = spans.iter().enumerate().collect();
    if max_rows == 0 {
        ranked.clear();
    } else {
        if ranked.len() > max_rows {
            ranked.select_nth_unstable_by_key(max_rows - 1, |&(idx, sp)| {
                (std::cmp::Reverse(sp.duration_us), idx)
            });
            ranked.truncate(max_rows);
        }
        ranked.sort_unstable_by_key(|&(idx, sp)| (std::cmp::Reverse(sp.duration_us), idx));
    }
    let mut box_col = col()
        .key([key_prefix, "-hspans"].concat())
        .w_full()
        .gap(1.5)
        .shrink_by(0.0)
        .child(h_rule(&[key_prefix, "-hsr"].concat(), theme));
    for (idx, (_, sp)) in ranked.into_iter().enumerate() {
        let label = match sp.stage {
            Some(st) => [st, "/", sp.name].concat(),
            None => sp.name.to_owned(),
        };
        let mut r = row()
            .key(format!("{key_prefix}-hsp-{idx}"))
            .w_full()
            .h(13.0)
            .items_center()
            .gap(6.0)
            .child(truncate_ltr(label, typo::ROW_LABEL_NARROW, theme.text_muted).grow(1.0))
            .child(right_cell(
                48.0,
                nowrap_ltr(
                    format_span_us(sp.duration_us),
                    typo::ROW_VALUE_NARROW,
                    theme.text_chrome,
                ),
            ));
        if let Some(pct) = sp.share_pct.filter(|v| v.is_finite()) {
            let pct = format!("{}%", pct.round().clamp(0.0, 100.0) as u32);
            r = r.child(right_cell(
                24.0,
                nowrap_ltr(pct, typo::AXIS, theme.text_faint),
            ));
        }
        box_col = box_col.child(r);
    }
    box_col
}
