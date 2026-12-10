//! Stages donut ring, breakdown rows, optional host spans, and inline cache strip section
//! shared by [`super::layout_full`]'s `BottomFull` and `RightFull` decks.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rune::{Direction, El, col, el, row, text};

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
        let pct = if denom > 0.0 {
            ((sl.ms / denom) * 100.0).round() as u32
        } else {
            0
        };
        pct.hash(&mut h);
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
    let is_breach = w.latency.verdict == VerdictKind::Breach;
    let culprit_stage = if is_breach {
        w.dominant_breach_stage
    } else {
        None
    };
    let culprit_group = culprit_stage.map(stage_to_group_key);
    let culprit_pretty = culprit_stage.map(stage_pretty_label);
    let show_culprit = culprit_pretty.is_some()
        && (if trailing_reserve > 0.0 {
            section_w >= 250.0
        } else {
            section_w >= 205.0
        });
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
        hdr_left = hdr_left
            .child(sep_dot(&format!("{key_prefix}-cs"), theme))
            .child(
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

    let (slices, total, center_ms) = match resolve_stage_slices(w, mode) {
        Some((sl, t, c)) => (sl, t, Some(c)),
        None => (Vec::new(), 0.0, None),
    };
    let active_culprit = if !slices.is_empty() {
        culprit_group
    } else {
        None
    };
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
    let stage_body = rune::memo(format!("{key_prefix}-sbody"), stage_body_ver, || {
        let main_row = rune::memo(format!("{key_prefix}-smain"), main_ver, || {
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
                .child(chart_el(
                    &format!("{key_prefix}-ring"),
                    ctx,
                    PerfChartKind::StageRing,
                    ring_opts,
                ))
                .child(
                    col()
                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .center()
                        .child(
                            text(center_ms.map_or_else(|| "—".to_owned(), |v| format_1(Some(v))))
                                .font(if rs >= 78.0 {
                                    typo::RING_CENTER_LG
                                } else {
                                    typo::RING_CENTER_SM
                                })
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
                        ),
                );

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
                let max_rows = if has_host_spans {
                    5
                } else if show_fast_paths {
                    6
                } else {
                    8
                };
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
                    let pct = if denom > 0.0 {
                        ((sl.ms / denom) * 100.0).round() as u32
                    } else {
                        0
                    };
                    let lbl_font = match (narrow_rows, is_culprit) {
                        (true, true) => typo::ROW_LABEL_NARROW_MED,
                        (true, false) => typo::ROW_LABEL_NARROW,
                        (false, true) => typo::ROW_LABEL_MED,
                        (false, false) => typo::ROW_LABEL,
                    };
                    let val_font = if narrow_rows {
                        typo::ROW_VALUE_NARROW
                    } else {
                        typo::ROW_VALUE
                    };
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
                                    .color(if is_culprit {
                                        theme.text_chrome
                                    } else {
                                        theme.text_muted
                                    })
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

            row()
                .key(format!("{key_prefix}-smain"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .gap(10.0)
                .items_center()
                .child(ring_box)
                .child(rows_el)
        });

        let mut sec = col()
            .key(format!("{key_prefix}-sbody"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(6.0)
            .child(main_row);

        if let Some(sv) = spans_ver {
            sec = sec.child(rune::memo(format!("{key_prefix}-hspans"), sv, || {
                render_host_spans(key_prefix, ctx.attribution.spans, max_host_spans, theme)
            }));
        }

        if let Some(cv) = caches_ver {
            sec = sec
                .child(h_rule(&format!("{key_prefix}-cr"), theme))
                .child(rune::memo(format!("{key_prefix}-caches"), cv, || {
                    let (memo_s, memo_cold) = format_cache_pct(w.caches.memo);
                    let (paint_s, paint_cold) = format_cache_pct(w.caches.paint);
                    let (app_s, app_cold) = format_cache_pct(w.caches.app);
                    let pair = |key: String, lbl: &'static str, val: String, cold: bool| {
                        row()
                            .key(key)
                            .gap(4.0)
                            .items_center()
                            .shrink_by(0.0)
                            .child(
                                text(lbl)
                                    .font(typo::MICRO)
                                    .color(theme.text_faint)
                                    .nowrap()
                                    .dir(Direction::Ltr),
                            )
                            .child(
                                text(val)
                                    .font(typo::META_MED)
                                    .color(if cold { theme.amber } else { theme.text_chrome })
                                    .nowrap()
                                    .dir(Direction::Ltr),
                            )
                    };
                    let values = row()
                        .gap(6.0)
                        .items_center()
                        .shrink_by(0.0)
                        .child(pair(format!("{key_prefix}-cm"), "Memo", memo_s, memo_cold))
                        .child(sep_dot(&format!("{key_prefix}-c1"), theme))
                        .child(pair(
                            format!("{key_prefix}-cp"),
                            "Paint",
                            paint_s,
                            paint_cold,
                        ))
                        .child(sep_dot(&format!("{key_prefix}-c2"), theme))
                        .child(pair(format!("{key_prefix}-ca"), "App", app_s, app_cold));
                    row()
                        .key(format!("{key_prefix}-caches"))
                        .w_full()
                        .h(17.0)
                        .items_center()
                        .justify_between()
                        .gap(6.0)
                        .shrink_by(0.0)
                        .clip_soft(0.0)
                        .child(
                            text("Cache")
                                .font(typo::MICRO)
                                .color(theme.text_muted)
                                .nowrap()
                                .dir(Direction::Ltr),
                        )
                        .child(values)
                }));
            if let Some(fpv) = fast_paths_ver
                && let Some(fp) = ctx.fast_paths.as_deref()
            {
                sec = sec
                    .child(h_rule(&format!("{key_prefix}-fpr-rule"), theme))
                    .child(rune::memo(
                        format!("{key_prefix}-fast-paths-m"),
                        fpv,
                        || render_fast_paths_strip(key_prefix, fp, theme),
                    ));
            }
        }

        sec
    });

    col()
        .key(format!("{key_prefix}-stages"))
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
        .key(format!("{key_prefix}-hspans"))
        .w_full()
        .gap(1.5)
        .shrink_by(0.0)
        .child(h_rule(&format!("{key_prefix}-hsr"), theme));
    for (idx, (_, sp)) in ranked.into_iter().enumerate() {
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
