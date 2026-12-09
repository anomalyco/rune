//! Process memory sparkline, split bar, and optional app byte-gauge section shared by
//! [`super::layout_full`]'s `BottomFull` and `RightFull` decks.

use rune::{Direction, El, Side, col, el, row, text};

use crate::ui::charts::{ChartOpts, PerfChartKind};
use crate::ui::format::{
    format_bytes_gauge, format_bytes_mb, format_rest_drop_mb, format_signed_rate,
};
use crate::ui::snapshot::{
    PrimaryMemoryKind, ProcessStatus, is_heap_exceeding_primary, memory_breakdown, primary_memory,
};
use crate::ui::theme::{PerfTheme, typo};
use crate::ui::{PanelViewCtx, PerfByteGauge, chart_el, chart_tray, h_rule, hash_gauges, sep_dot};

pub(crate) fn render_memory_section<S: 'static>(
    ctx: &PanelViewCtx<'_, S>,
    key_prefix: &str,
    spark_w: f32,
    spark_h: f32,
    trailing: Option<El>,
    max_gauges: usize,
) -> El {
    let theme = &ctx.theme;
    let p = &ctx.snapshot.process;
    let pm = p
        .latest()
        .map(|s| primary_memory(s, cfg!(target_os = "windows")));
    let bd = pm.as_ref().and_then(memory_breakdown);
    let non_rss = pm.is_some_and(|m| m.kind != PrimaryMemoryKind::Rss);
    let slope_mb = p.slope_mb_per_sec();
    let climbing = slope_mb.is_some_and(|s| s >= 0.25);
    let rest_drop = p.rest_drop_mb();
    let has_actions = trailing.is_some();
    let show_rest = rest_drop.is_some() && (!has_actions || spark_w >= 340.0);
    let show_slope = !has_actions || spark_w >= if non_rss { 275.0 } else { 255.0 };

    let mut hdr_right = row().gap(5.0).items_center().shrink_by(0.0);
    if show_rest && let Some(drop_mb) = rest_drop {
        let prefix = if non_rss { "RSS rest " } else { "Rest " };
        hdr_right = hdr_right
            .child(
                text(format!("{prefix}{}", format_rest_drop_mb(drop_mb)))
                    .font(typo::MICRO)
                    .color(theme.text_muted)
                    .nowrap()
                    .dir(Direction::Ltr),
            )
            .child(sep_dot(&format!("{key_prefix}-rs"), theme));
    }
    if show_slope {
        let slope_str = slope_mb.map_or_else(
            || "—".to_owned(),
            |v| {
                format!(
                    "{}{}",
                    if non_rss { "RSS " } else { "" },
                    format_signed_rate(Some(v), false)
                )
            },
        );
        hdr_right = hdr_right.child(
            text(slope_str)
                .font(if climbing { typo::META_MED } else { typo::META })
                .color(if climbing {
                    theme.amber
                } else {
                    theme.text_faint
                })
                .nowrap()
                .dir(Direction::Ltr),
        );
    }
    if let Some(tr) = trailing {
        hdr_right = hdr_right.child(tr);
    }

    let header = row()
        .key(format!("{key_prefix}-mhdr"))
        .w_full()
        .h(18.0)
        .items_center()
        .justify_between()
        .gap(6.0)
        .shrink_by(0.0)
        .child(
            text("Memory")
                .font(typo::SECTION_TITLE)
                .color(theme.text_muted)
                .nowrap()
                .dir(Direction::Ltr),
        )
        .child(hdr_right);

    let gauges_digest = hash_gauges(ctx.attribution.gauges);
    let mem_body_ver = (
        ctx.pub_rev,
        p.revision,
        p.status,
        spark_w < 224.0,
        spark_h >= 54.0,
        max_gauges,
        gauges_digest,
        *theme,
    );
    let body = rune::memo(format!("{key_prefix}-mem-body"), mem_body_ver, || {
        let mut sec = col()
            .key(format!("{key_prefix}-mbody"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(5.0);

        if p.status != ProcessStatus::Available {
            let placeholder = if p.status == ProcessStatus::Unsupported {
                "Process memory unavailable on web"
            } else {
                "Waiting for memory sample"
            };
            sec = sec.child(
                chart_tray(
                    &format!("{key_prefix}-mplaceholder"),
                    theme,
                    6.0,
                    8.0,
                    col().w_full().h_full().center().child(
                        text(placeholder)
                            .font(typo::MICRO)
                            .color(theme.text_faint)
                            .nowrap()
                            .dir(Direction::Ltr),
                    ),
                )
                .w_full()
                .grow(1.0)
                .min_h(48.0),
            );
            if max_gauges > 0 && !ctx.attribution.gauges.is_empty() {
                sec = sec.child(render_byte_gauges(
                    key_prefix,
                    ctx.attribution.gauges,
                    max_gauges,
                    theme,
                ));
            }
            return sec;
        }

        let Some(pm) = pm else {
            return sec;
        };
        let show_hero_peak = !(pm.kind == PrimaryMemoryKind::PrivateWs && spark_w < 224.0);
        let mut hero = row()
            .key(format!("{key_prefix}-mhero"))
            .w_full()
            .h(18.0)
            .gap(5.0)
            .items_center()
            .shrink_by(0.0)
            .clip_soft(0.0)
            .child(
                text(format_bytes_mb(pm.bytes, false))
                    .font(typo::KPI_HERO)
                    .color(theme.text_chrome)
                    .nowrap()
                    .dir(Direction::Ltr),
            )
            .child(
                text(pm.label)
                    .font(typo::MICRO)
                    .color(theme.text_faint)
                    .nowrap()
                    .dir(Direction::Ltr),
            );

        if show_hero_peak && let Some(pk) = pm.peak_bytes {
            hero = hero
                .child(sep_dot(&format!("{key_prefix}-mpk"), theme))
                .child(
                    text(format!(
                        "{} {}",
                        pm.peak_label,
                        format_bytes_mb(Some(pk), false)
                    ))
                    .font(typo::MICRO)
                    .color(theme.text_faint)
                    .nowrap()
                    .dir(Direction::Ltr),
                );
        }
        sec = sec.child(hero);

        let spark_help = match pm.kind {
            PrimaryMemoryKind::PrivateWs => "Private WS (solid) and counted live heap (dashed).",
            PrimaryMemoryKind::Footprint => {
                "Physical footprint (solid), peak (dashed), and live heap (dashed)."
            }
            PrimaryMemoryKind::Rss => {
                "Resident working set (solid), peak (dashed), and live heap (dashed)."
            }
        };
        sec = sec.child(
            chart_tray(
                &format!("{key_prefix}-mspark-tray"),
                theme,
                6.0,
                3.0,
                chart_el(
                    &format!("{key_prefix}-mspark"),
                    ctx,
                    PerfChartKind::MemorySpark,
                    ChartOpts::default(),
                ),
            )
            .w_full()
            .grow(1.0)
            .min_h(44.0)
            .help(spark_help),
        );

        if let Some(b) = bd
            && spark_h >= 54.0
        {
            let heap_frac = b.heap_frac.clamp(0.0, 1.0);
            let gap_lbl = if pm.kind == PrimaryMemoryKind::PrivateWs {
                "non-heap private"
            } else {
                "overhead"
            };
            let bar = row()
                .key(format!("{key_prefix}-msplit"))
                .w_full()
                .h(3.0)
                .radius(1.5)
                .clip_rounded(1.5)
                .fill(theme.split_other)
                .shrink_by(0.0)
                .help(format!(
                    "Live heap {}% ({}) vs {gap_lbl} {}% ({})",
                    b.heap_pct,
                    format_bytes_mb(Some(b.heap_bytes), false),
                    b.overhead_pct,
                    format_bytes_mb(Some(b.non_heap_bytes), false),
                ))
                .help_side(Side::Top)
                .child(el().w_frac(heap_frac).h_full().fill(theme.split_heap));
            sec = sec.child(bar);
        }

        let heap_u64 = pm.heap_bytes.and_then(|b| u64::try_from(b).ok());
        let heap_val = match bd {
            Some(b) => format!("{} ({}%)", format_bytes_mb(heap_u64, false), b.heap_pct),
            None if is_heap_exceeding_primary(&pm) => {
                format!("{}*", format_bytes_mb(heap_u64, false))
            }
            None => format_bytes_mb(heap_u64, false),
        };
        let mut rows: Vec<(&'static str, String)> = Vec::with_capacity(4);
        if pm.kind == PrimaryMemoryKind::PrivateWs {
            rows.push(("RSS", format_bytes_mb(pm.rss_bytes, false)));
            if let Some(shared) = pm.shared_bytes {
                rows.push((
                    "Shared WS",
                    format!("≈ {}", format_bytes_mb(Some(shared), false)),
                ));
            }
            if pm.commit_bytes.is_some() {
                rows.push(("Commit", format_bytes_mb(pm.commit_bytes, false)));
            }
        } else if pm.secondary_bytes.is_some() {
            rows.push((
                pm.secondary_label,
                format_bytes_mb(pm.secondary_bytes, false),
            ));
        }
        rows.push(("Heap", heap_val));
        if let Some(b) = bd {
            let lbl = if pm.kind == PrimaryMemoryKind::PrivateWs {
                "Non-heap"
            } else {
                "Overhead"
            };
            rows.push((
                lbl,
                format!(
                    "{} ({}%)",
                    format_bytes_mb(Some(b.non_heap_bytes), false),
                    b.overhead_pct
                ),
            ));
        }

        let row_cap = if !ctx.attribution.gauges.is_empty() && max_gauges > 0 {
            2
        } else {
            3
        };
        let mut mrows = col()
            .key(format!("{key_prefix}-mrows"))
            .w_full()
            .gap(1.5)
            .shrink_by(0.0);
        for (idx, (lbl, val)) in rows.into_iter().take(row_cap).enumerate() {
            mrows = mrows.child(
                row()
                    .key(format!("{key_prefix}-mr-{idx}"))
                    .w_full()
                    .h(14.0)
                    .items_center()
                    .justify_between()
                    .gap(6.0)
                    .child(
                        text(lbl)
                            .font(typo::ROW_LABEL)
                            .color(theme.text_muted)
                            .nowrap()
                            .dir(Direction::Ltr),
                    )
                    .child(
                        text(val)
                            .font(typo::ROW_VALUE)
                            .color(theme.text_chrome)
                            .nowrap()
                            .dir(Direction::Ltr),
                    ),
            );
        }
        sec = sec.child(mrows);

        if max_gauges > 0 && !ctx.attribution.gauges.is_empty() {
            sec = sec.child(render_byte_gauges(
                key_prefix,
                ctx.attribution.gauges,
                max_gauges,
                theme,
            ));
        }

        sec
    });

    col()
        .key(format!("{key_prefix}-memory"))
        .w_full()
        .h_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(5.0)
        .child(header)
        .child(body)
}

fn render_byte_gauges(
    key_prefix: &str,
    gauges: &[PerfByteGauge<'_>],
    max_rows: usize,
    theme: &PerfTheme,
) -> El {
    let mut ranked: Vec<&PerfByteGauge<'_>> = gauges.iter().collect();
    ranked.sort_by_key(|g| std::cmp::Reverse(g.bytes));
    let mut gcol = col()
        .key(format!("{key_prefix}-gauges"))
        .w_full()
        .gap(1.5)
        .shrink_by(0.0)
        .child(h_rule(&format!("{key_prefix}-gr"), theme));
    for (idx, g) in ranked.into_iter().take(max_rows).enumerate() {
        let mut r = row()
            .key(format!("{key_prefix}-g-{idx}"))
            .w_full()
            .h(13.0)
            .items_center()
            .justify_between()
            .gap(6.0)
            .child(
                text(g.name)
                    .font(typo::ROW_LABEL_NARROW)
                    .color(theme.text_muted)
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .dir(Direction::Ltr),
            )
            .child(
                text(format_bytes_gauge(g.bytes))
                    .font(typo::ROW_VALUE_NARROW)
                    .color(theme.text_chrome)
                    .nowrap()
                    .shrink_by(0.0)
                    .dir(Direction::Ltr),
            );
        if let Some(detail) = g.detail {
            r = r.help(detail).help_side(Side::Top);
        }
        gcol = gcol.child(r);
    }
    gcol
}
