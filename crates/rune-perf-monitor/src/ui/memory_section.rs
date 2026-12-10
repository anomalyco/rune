//! Process memory sparkline, split bar, and optional app byte-gauge section shared by
//! [`super::layout_full`]'s `BottomFull` and `RightFull` decks.

use std::borrow::Cow;
use std::fmt::Write as _;

use rune::{Direction, El, Side, col, el, row, text};

use crate::ui::charts::{ChartOpts, PerfChartKind};
use crate::ui::format::{
    format_bytes_gauge, format_bytes_mb, format_bytes_mb_key, format_rest_drop_mb,
    format_signed_rate, write_bytes_mb, write_rest_drop_mb, write_signed_rate,
};
use crate::ui::snapshot::{
    MemoryBreakdown, PrimaryMemory, PrimaryMemoryKind, ProcessStatus, is_heap_exceeding_primary,
    memory_breakdown, primary_memory,
};

const HEAP_EXCEEDS_WS_NOTE: &str = "Live heap exceeds resident WS (pages trimmed/paged out)";

/// One secondary key/value metric row rendered beneath the memory sparkline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MemoryMetricRow {
    pub label: &'static str,
    pub value: String,
    pub help: Option<Cow<'static, str>>,
}

#[inline]
fn memory_row_budget_tier(spark_h: f32, has_breakdown: bool) -> u8 {
    let show_split_bar = has_breakdown && spark_h >= 54.0;
    let eff_spark_h = if show_split_bar {
        spark_h - 6.0
    } else {
        spark_h
    };
    if eff_spark_h >= 72.0 {
        4
    } else if eff_spark_h >= 56.0 {
        3
    } else {
        2
    }
}

/// Builds secondary memory rows for expanded layouts, keeping `"Heap live"` always visible
/// (including on Windows `PrivateWs` alongside `RSS`, `Shared WS`, `Commit`, and custom byte
/// gauges).
pub(crate) fn build_memory_rows(
    pm: &PrimaryMemory,
    bd: Option<&MemoryBreakdown>,
    spark_h: f32,
    show_hero_peak: bool,
    has_gauges: bool,
) -> Vec<MemoryMetricRow> {
    let tier = memory_row_budget_tier(spark_h, bd.is_some());
    let heap_u64 = pm.heap_bytes.and_then(|b| u64::try_from(b).ok());
    let heap_trimmed = is_heap_exceeding_primary(pm);
    let is_private_ws = pm.kind == PrimaryMemoryKind::PrivateWs;
    let heap_val = match bd {
        Some(b) => format!("{} ({}%)", format_bytes_mb(heap_u64, false), b.heap_pct),
        None if heap_trimmed => format!("{}*", format_bytes_mb(heap_u64, false)),
        None => format_bytes_mb(heap_u64, false),
    };
    let heap_help: Cow<'static, str> = match bd {
        Some(b) => Cow::Owned(format!(
            "Counted allocator live heap bytes ({}% of {}; {} / {}% {})",
            b.heap_pct,
            pm.label,
            format_bytes_mb(Some(b.non_heap_bytes), false),
            b.overhead_pct,
            if is_private_ws {
                "non-heap private"
            } else {
                "overhead"
            },
        )),
        None if heap_trimmed => Cow::Owned(format!(
            "Counted allocator live heap bytes · {HEAP_EXCEEDS_WS_NOTE}"
        )),
        None => Cow::Borrowed("Counted allocator live heap bytes"),
    };

    let mut rows = Vec::with_capacity(4);
    if is_private_ws {
        let base_rss_help: Cow<'static, str> = match pm.shared_bytes {
            Some(shared) => Cow::Owned(format!(
                "Total working set (Private WS + ≈ {} shareable WS: DLLs, mapped files, and shared memory)",
                format_bytes_mb(Some(shared), false)
            )),
            None => Cow::Borrowed(
                "Total working set (includes shareable DLLs, mapped files, and shared memory)",
            ),
        };
        let rss_help = if !show_hero_peak && let Some(pk) = pm.peak_bytes {
            Cow::Owned(format!(
                "{base_rss_help} · RSS peak {}",
                format_bytes_mb(Some(pk), false)
            ))
        } else {
            base_rss_help
        };
        rows.push(MemoryMetricRow {
            label: "RSS",
            value: format_bytes_mb(pm.rss_bytes, false),
            help: Some(rss_help),
        });
        if tier >= 4
            && let Some(shared) = pm.shared_bytes
        {
            rows.push(MemoryMetricRow {
                label: "Shared WS",
                value: format!("≈ {}", format_bytes_mb(Some(shared), false)),
                help: Some(Cow::Borrowed(
                    "Approximate shareable working set (RSS − Private WS): shared DLLs, mapped files, and shared memory",
                )),
            });
        }
        if tier >= 3 && pm.commit_bytes.is_some() {
            rows.push(MemoryMetricRow {
                label: "Commit",
                value: format_bytes_mb(pm.commit_bytes, false),
                help: Some(Cow::Borrowed(
                    "Private committed virtual memory (PrivateUsage)",
                )),
            });
        }
        rows.push(MemoryMetricRow {
            label: "Heap live",
            value: heap_val,
            help: Some(heap_help),
        });
    } else {
        if pm.secondary_bytes.is_some() {
            let sec_help = (pm.secondary_label == "Anon RSS").then_some(Cow::Borrowed(
                "Anonymous resident memory (RssAnon); excludes file-backed mappings",
            ));
            rows.push(MemoryMetricRow {
                label: pm.secondary_label,
                value: format_bytes_mb(pm.secondary_bytes, false),
                help: sec_help,
            });
        }
        rows.push(MemoryMetricRow {
            label: "Heap live",
            value: heap_val,
            help: Some(heap_help),
        });
        if !has_gauges
            && tier >= 3
            && let Some(b) = bd
        {
            rows.push(MemoryMetricRow {
                label: "Overhead",
                value: format!(
                    "{} ({}%)",
                    format_bytes_mb(Some(b.non_heap_bytes), false),
                    b.overhead_pct
                ),
                help: None,
            });
        }
    }
    rows
}

/// Formats the multi-part process memory tooltip shared by compact tape layouts (`bt-mem` and
/// `rt-mem`), including primary memory, heap live share/trimmed note, RSS/shared WS, peak,
/// commit, slope, and non-zero rest reclaim delta.
pub(crate) fn format_memory_tooltip(
    pm: &PrimaryMemory,
    slope_mb: Option<f64>,
    rest_drop_mb: Option<i64>,
) -> String {
    let bd = memory_breakdown(pm);
    let mut out = String::with_capacity(256);
    let append_heap = |out: &mut String| {
        if let Some(b) = bd {
            let gap_label = if pm.kind == PrimaryMemoryKind::PrivateWs {
                "Non-heap private"
            } else {
                "Overhead"
            };
            let gap_sources = if pm.kind == PrimaryMemoryKind::Rss {
                "alloc, GPU, stacks, shared files"
            } else {
                "alloc, GPU, stacks"
            };
            out.push_str(" · Heap live ");
            write_bytes_mb(out, Some(b.heap_bytes), false);
            write!(out, " ({}%) · {gap_label} ", b.heap_pct).ok();
            write_bytes_mb(out, Some(b.non_heap_bytes), false);
            write!(out, " ({}%: {gap_sources})", b.overhead_pct).ok();
        } else if let Some(heap) = pm.heap_bytes.and_then(|v| u64::try_from(v).ok()) {
            out.push_str(" · Heap live ");
            write_bytes_mb(out, Some(heap), false);
            if is_heap_exceeding_primary(pm) {
                out.push_str(" · ");
                out.push_str(HEAP_EXCEEDS_WS_NOTE);
            }
        }
    };

    match pm.kind {
        PrimaryMemoryKind::PrivateWs => {
            out.push_str("Private WS ");
            write_bytes_mb(&mut out, pm.bytes, false);
            out.push_str(" (Task Manager)");
            append_heap(&mut out);
            if pm.rss_bytes.is_some() {
                out.push_str(" · RSS ");
                write_bytes_mb(&mut out, pm.rss_bytes, false);
                if let Some(s) = pm.shared_bytes {
                    out.push_str(" (≈ ");
                    write_bytes_mb(&mut out, Some(s), false);
                    out.push_str(" shared WS)");
                }
            }
            if pm.peak_bytes.is_some() {
                out.push_str(" · RSS peak ");
                write_bytes_mb(&mut out, pm.peak_bytes, false);
            }
            if pm.commit_bytes.is_some() {
                out.push_str(" · Commit ");
                write_bytes_mb(&mut out, pm.commit_bytes, false);
            }
        }
        PrimaryMemoryKind::Footprint => {
            out.push_str("Footprint ");
            write_bytes_mb(&mut out, pm.bytes, false);
            if pm.peak_bytes.is_some() {
                out.push_str(" · Peak ");
                write_bytes_mb(&mut out, pm.peak_bytes, false);
            }
            if pm.rss_bytes.is_some() {
                out.push_str(" · RSS ");
                write_bytes_mb(&mut out, pm.rss_bytes, false);
            }
            append_heap(&mut out);
        }
        PrimaryMemoryKind::Rss => {
            out.push_str("RSS ");
            write_bytes_mb(&mut out, pm.bytes, false);
            if pm.peak_bytes.is_some() {
                out.push_str(" · Peak ");
                write_bytes_mb(&mut out, pm.peak_bytes, false);
            }
            if pm.commit_bytes.is_some() {
                out.push_str(" · Commit ");
                write_bytes_mb(&mut out, pm.commit_bytes, false);
            }
            if pm.anon_bytes.is_some() {
                out.push_str(" · Anon RSS ");
                write_bytes_mb(&mut out, pm.anon_bytes, false);
            }
            append_heap(&mut out);
        }
    }

    if let Some(slope) = slope_mb.filter(|v| v.is_finite()) {
        out.push_str(if pm.kind == PrimaryMemoryKind::Rss {
            " · Slope "
        } else {
            " · RSS slope "
        });
        write_signed_rate(&mut out, Some(slope), false);
    }
    if let Some(drop_mb) = rest_drop_mb.filter(|&d| d != 0) {
        out.push_str(if pm.kind == PrimaryMemoryKind::Rss {
            " · Rest "
        } else {
            " · RSS rest "
        });
        write_rest_drop_mb(&mut out, drop_mb);
    }
    out
}
use crate::ui::theme::{PerfTheme, typo};
use crate::ui::{
    PanelViewCtx, PerfByteGauge, chart_el, chart_tray, f32_canon_bits, h_rule, hash_gauges, sep_dot,
};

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

    let has_gauges = max_gauges > 0 && !ctx.attribution.gauges.is_empty();
    let show_split_bar = bd.is_some() && spark_h >= 54.0;
    let row_budget_tier = memory_row_budget_tier(spark_h, bd.is_some());
    let gauges_digest = hash_gauges(ctx.attribution.gauges);
    let gauges_ver = has_gauges.then_some((max_gauges, gauges_digest, *theme));

    let body = if p.status != ProcessStatus::Available {
        let wait_ver = (p.status, gauges_ver, *theme);
        rune::memo(format!("{key_prefix}-mbody-wait"), wait_ver, || {
            let placeholder = if p.status == ProcessStatus::Unsupported {
                "Process memory unavailable on web"
            } else {
                "Waiting for memory sample"
            };
            let mut sec = col()
                .key(format!("{key_prefix}-mbody"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .gap(5.0)
                .child(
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
            if let Some(gv) = gauges_ver {
                sec = sec.child(rune::memo(format!("{key_prefix}-gauges"), gv, || {
                    render_byte_gauges(key_prefix, ctx.attribution.gauges, max_gauges, theme)
                }));
            }
            sec
        })
    } else if let Some(pm) = pm {
        let show_hero_peak = !(pm.kind == PrimaryMemoryKind::PrivateWs && spark_w < 224.0);
        let compact_stack = has_gauges
            && pm.kind == PrimaryMemoryKind::PrivateWs
            && row_budget_tier >= 4
            && pm.shared_bytes.is_some()
            && pm.commit_bytes.is_some();
        let heap_u64 = pm.heap_bytes.and_then(|b| u64::try_from(b).ok());

        let hero_ver = (
            pm.kind,
            format_bytes_mb_key(pm.bytes),
            show_hero_peak,
            show_hero_peak.then(|| format_bytes_mb_key(pm.peak_bytes)),
            *theme,
        );
        let latest_spark = p.latest().map(|s| {
            (
                s.at_ms.to_bits(),
                s.footprint_bytes,
                s.footprint_peak_bytes,
                s.resident_bytes,
                s.resident_peak_bytes,
                s.anonymous_resident_bytes,
                s.heap_live_bytes,
            )
        });
        let static_pub = if ctx.live_bars { 0 } else { ctx.pub_rev };
        let spark_ver = (
            static_pub,
            p.revision,
            p.samples.len(),
            latest_spark,
            p.last_rest_reclaim_at_ms.map(f64::to_bits),
            pm.kind,
            compact_stack,
            *theme,
        );
        let split_ver = if show_split_bar {
            bd.map(|b| {
                (
                    pm.kind,
                    b.heap_pct,
                    b.overhead_pct,
                    format_bytes_mb_key(Some(b.heap_bytes)),
                    format_bytes_mb_key(Some(b.non_heap_bytes)),
                    f32_canon_bits(b.heap_frac.clamp(0.0, 1.0)),
                    *theme,
                )
            })
        } else {
            None
        };
        let rows_ver = (
            (
                pm.kind,
                pm.secondary_label,
                format_bytes_mb_key(pm.bytes),
                format_bytes_mb_key(pm.peak_bytes),
                format_bytes_mb_key(pm.rss_bytes),
                format_bytes_mb_key(pm.shared_bytes),
            ),
            (
                format_bytes_mb_key(pm.commit_bytes),
                format_bytes_mb_key(pm.secondary_bytes),
                format_bytes_mb_key(heap_u64),
                is_heap_exceeding_primary(&pm),
                bd.map(|b| {
                    (
                        b.heap_pct,
                        b.overhead_pct,
                        format_bytes_mb_key(Some(b.non_heap_bytes)),
                    )
                }),
            ),
            (
                row_budget_tier,
                show_hero_peak,
                has_gauges,
                compact_stack,
                *theme,
            ),
        );
        let mem_body_ver = (hero_ver, spark_ver, split_ver, rows_ver, gauges_ver);
        rune::memo(format!("{key_prefix}-mbody"), mem_body_ver, || {
            let hero = rune::memo(format!("{key_prefix}-mhero"), hero_ver, || {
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
                hero
            });

            let spark = rune::memo(format!("{key_prefix}-mspark"), spark_ver, || {
                let spark_help = match pm.kind {
                    PrimaryMemoryKind::PrivateWs => {
                        "Private WS (solid) and counted live heap (dashed)."
                    }
                    PrimaryMemoryKind::Footprint => {
                        "Physical footprint (solid), peak (dashed), and live heap (dashed)."
                    }
                    PrimaryMemoryKind::Rss => {
                        "Resident working set (solid), peak (dashed), and live heap (dashed)."
                    }
                };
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
                .min_h(if compact_stack { 32.0 } else { 44.0 })
                .help(spark_help)
            });

            let mut sec = col()
                .key(format!("{key_prefix}-mbody"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .gap(if compact_stack { 4.0 } else { 5.0 })
                .child(hero)
                .child(spark);

            if let Some(sv) = split_ver
                && let Some(b) = bd
            {
                sec = sec.child(rune::memo(format!("{key_prefix}-msplit"), sv, || {
                    let heap_frac = b.heap_frac.clamp(0.0, 1.0);
                    let gap_lbl = if pm.kind == PrimaryMemoryKind::PrivateWs {
                        "non-heap private"
                    } else {
                        "overhead"
                    };
                    row()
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
                        .child(el().w_frac(heap_frac).h_full().fill(theme.split_heap))
                }));
            }

            let mrows = rune::memo(format!("{key_prefix}-mrows"), rows_ver, || {
                let rows = build_memory_rows(&pm, bd.as_ref(), spark_h, show_hero_peak, has_gauges);
                let row_h = if compact_stack { 13.5 } else { 14.0 };
                let mut mrows = col()
                    .key(format!("{key_prefix}-mrows"))
                    .w_full()
                    .gap(1.5)
                    .shrink_by(0.0);
                for (idx, row_def) in rows.into_iter().enumerate() {
                    let mut r = row()
                        .key(format!("{key_prefix}-mr-{idx}"))
                        .w_full()
                        .h(row_h)
                        .items_center()
                        .justify_between()
                        .gap(6.0)
                        .child(
                            text(row_def.label)
                                .font(typo::ROW_LABEL)
                                .color(theme.text_muted)
                                .nowrap()
                                .dir(Direction::Ltr),
                        )
                        .child(
                            text(row_def.value)
                                .font(typo::ROW_VALUE)
                                .color(theme.text_chrome)
                                .nowrap()
                                .dir(Direction::Ltr),
                        );
                    if let Some(help) = row_def.help {
                        r = r.help(help).help_side(Side::Top);
                    }
                    mrows = mrows.child(r);
                }
                mrows
            });
            sec = sec.child(mrows);

            if let Some(gv) = gauges_ver {
                sec = sec.child(rune::memo(format!("{key_prefix}-gauges"), gv, || {
                    render_byte_gauges(key_prefix, ctx.attribution.gauges, max_gauges, theme)
                }));
            }

            sec
        })
    } else {
        col()
            .key(format!("{key_prefix}-mbody"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(5.0)
    };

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
    let mut ranked: Vec<(usize, &PerfByteGauge<'_>)> = gauges.iter().enumerate().collect();
    if max_rows == 0 {
        ranked.clear();
    } else {
        if ranked.len() > max_rows {
            ranked.select_nth_unstable_by_key(max_rows - 1, |&(idx, g)| {
                (std::cmp::Reverse(g.bytes), idx)
            });
            ranked.truncate(max_rows);
        }
        ranked.sort_unstable_by_key(|&(idx, g)| (std::cmp::Reverse(g.bytes), idx));
    }
    let mut gcol = col()
        .key(format!("{key_prefix}-gauges"))
        .w_full()
        .gap(1.5)
        .shrink_by(0.0)
        .child(h_rule(&format!("{key_prefix}-gr"), theme));
    for (idx, (_, g)) in ranked.into_iter().enumerate() {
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
