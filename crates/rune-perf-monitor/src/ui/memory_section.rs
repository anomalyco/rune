//! Process memory sparkline, split bar, and optional app byte-gauge section shared by
//! [`super::layout_full`]'s `BottomFull` and `RightFull` decks.

use std::borrow::Cow;
use std::fmt::Write as _;

use rune::{Color, Direction, El, Side, TextStyle, col, el, row, text};

use crate::ui::charts::{ChartOpts, PerfChartKind};
use crate::ui::format::{
    format_bytes_gauge, format_bytes_mb, format_bytes_mb_key, write_bytes_mb, write_rest_drop_mb,
    write_signed_rate,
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

/// `prefix` followed by whatever `write` appends, built in one `String` instead of a
/// `format!` over a separately formatted value.
fn prefixed(prefix: &str, write: impl FnOnce(&mut String)) -> String {
    let mut out = String::with_capacity(prefix.len() + 16);
    out.push_str(prefix);
    write(&mut out);
    out
}

fn metric(label: &'static str, value: String, help: Option<Cow<'static, str>>) -> MemoryMetricRow {
    MemoryMetricRow { label, value, help }
}

/// No-wrap left-to-right text in `font` and `color`.
fn ltr(content: impl rune::IntoTextStr, font: TextStyle, color: Color) -> El {
    text(content)
        .font(font)
        .color(color)
        .nowrap()
        .dir(Direction::Ltr)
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
    let mut heap_val = format_bytes_mb(heap_u64, false);
    match bd {
        Some(b) => {
            write!(heap_val, " ({}%)", b.heap_pct).ok();
        }
        None if heap_trimmed => heap_val.push('*'),
        None => {}
    }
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
        None if heap_trimmed => {
            Cow::Owned(["Counted allocator live heap bytes · ", HEAP_EXCEEDS_WS_NOTE].concat())
        }
        None => Cow::Borrowed("Counted allocator live heap bytes"),
    };

    let mut rows = Vec::with_capacity(4);
    if is_private_ws {
        let base_rss_help: Cow<'static, str> = match pm.shared_bytes {
            Some(shared) => Cow::Owned(prefixed("Total working set (Private WS + ≈ ", |s| {
                write_bytes_mb(s, Some(shared), false);
                s.push_str(" shareable WS: DLLs, mapped files, and shared memory)");
            })),
            None => Cow::Borrowed(
                "Total working set (includes shareable DLLs, mapped files, and shared memory)",
            ),
        };
        let rss_help = if !show_hero_peak && let Some(pk) = pm.peak_bytes {
            let mut help = base_rss_help.into_owned();
            help.push_str(" · RSS peak ");
            write_bytes_mb(&mut help, Some(pk), false);
            Cow::Owned(help)
        } else {
            base_rss_help
        };
        rows.push(metric(
            "RSS",
            format_bytes_mb(pm.rss_bytes, false),
            Some(rss_help),
        ));
        if tier >= 4
            && let Some(shared) = pm.shared_bytes
        {
            rows.push(metric(
                "Shared WS",
                prefixed("≈ ", |s| write_bytes_mb(s, Some(shared), false)),
                Some(Cow::Borrowed(
                    "Approximate shareable working set (RSS − Private WS): shared DLLs, mapped files, and shared memory",
                )),
            ));
        }
        if tier >= 3 && pm.commit_bytes.is_some() {
            let help = Cow::Borrowed("Private committed virtual memory (PrivateUsage)");
            rows.push(metric(
                "Commit",
                format_bytes_mb(pm.commit_bytes, false),
                Some(help),
            ));
        }
        rows.push(metric("Heap live", heap_val, Some(heap_help)));
    } else {
        if pm.secondary_bytes.is_some() {
            let sec_help = (pm.secondary_label == "Anon RSS").then_some(Cow::Borrowed(
                "Anonymous resident memory (RssAnon); excludes file-backed mappings",
            ));
            let value = format_bytes_mb(pm.secondary_bytes, false);
            rows.push(metric(pm.secondary_label, value, sec_help));
        }
        rows.push(metric("Heap live", heap_val, Some(heap_help)));
        if !has_gauges
            && tier >= 3
            && let Some(b) = bd
        {
            let mut value = format_bytes_mb(Some(b.non_heap_bytes), false);
            write!(value, " ({}%)", b.overhead_pct).ok();
            rows.push(metric("Overhead", value, None));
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
            let (gap_label, gap_sources) = match pm.kind {
                PrimaryMemoryKind::PrivateWs => ("Non-heap private", "alloc, GPU, stacks"),
                PrimaryMemoryKind::Footprint => ("Overhead", "alloc, GPU, stacks"),
                PrimaryMemoryKind::Rss => ("Overhead", "alloc, GPU, stacks, shared files"),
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

    fn seg(out: &mut String, label: &str, bytes: Option<u64>) {
        if bytes.is_some() {
            out.push_str(label);
            write_bytes_mb(out, bytes, false);
        }
    }
    let rss = pm.kind == PrimaryMemoryKind::Rss;
    out.push_str(match pm.kind {
        PrimaryMemoryKind::PrivateWs => "Private WS ",
        PrimaryMemoryKind::Footprint => "Footprint ",
        PrimaryMemoryKind::Rss => "RSS ",
    });
    write_bytes_mb(&mut out, pm.bytes, false);
    match pm.kind {
        PrimaryMemoryKind::PrivateWs => {
            out.push_str(" (Task Manager)");
            append_heap(&mut out);
            seg(&mut out, " · RSS ", pm.rss_bytes);
            if pm.rss_bytes.is_some()
                && let Some(s) = pm.shared_bytes
            {
                out.push_str(" (≈ ");
                write_bytes_mb(&mut out, Some(s), false);
                out.push_str(" shared WS)");
            }
            seg(&mut out, " · RSS peak ", pm.peak_bytes);
            seg(&mut out, " · Commit ", pm.commit_bytes);
        }
        PrimaryMemoryKind::Footprint => {
            seg(&mut out, " · Peak ", pm.peak_bytes);
            seg(&mut out, " · RSS ", pm.rss_bytes);
            append_heap(&mut out);
        }
        PrimaryMemoryKind::Rss => {
            seg(&mut out, " · Peak ", pm.peak_bytes);
            seg(&mut out, " · Commit ", pm.commit_bytes);
            seg(&mut out, " · Anon RSS ", pm.anon_bytes);
            append_heap(&mut out);
        }
    }

    if let Some(slope) = slope_mb.filter(|v| v.is_finite()) {
        out.push_str(if rss { " · Slope " } else { " · RSS slope " });
        write_signed_rate(&mut out, Some(slope), false);
    }
    if let Some(drop_mb) = rest_drop_mb.filter(|&d| d != 0) {
        out.push_str(if rss { " · Rest " } else { " · RSS rest " });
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
            .child(ltr(
                prefixed(prefix, |s| write_rest_drop_mb(s, drop_mb)),
                typo::MICRO,
                theme.text_muted,
            ))
            .child(sep_dot(&[key_prefix, "-rs"].concat(), theme));
    }
    if show_slope {
        let slope_str = slope_mb.map_or_else(
            || "—".to_owned(),
            |v| {
                prefixed(if non_rss { "RSS " } else { "" }, |s| {
                    write_signed_rate(s, Some(v), false);
                })
            },
        );
        let (font, color) = if climbing {
            (typo::META_MED, theme.amber)
        } else {
            (typo::META, theme.text_faint)
        };
        hdr_right = hdr_right.child(ltr(slope_str, font, color));
    }
    if let Some(tr) = trailing {
        hdr_right = hdr_right.child(tr);
    }

    let header = row()
        .key([key_prefix, "-mhdr"].concat())
        .w_full()
        .h(18.0)
        .items_center()
        .justify_between()
        .gap(6.0)
        .shrink_by(0.0)
        .child(ltr("Memory", typo::SECTION_TITLE, theme.text_muted))
        .child(hdr_right);

    let has_gauges = max_gauges > 0 && !ctx.attribution.gauges.is_empty();
    let show_split_bar = bd.is_some() && spark_h >= 54.0;
    let row_budget_tier = memory_row_budget_tier(spark_h, bd.is_some());
    let gauges_digest = hash_gauges(ctx.attribution.gauges);
    let gauges_ver = has_gauges.then_some((max_gauges, gauges_digest, *theme));
    let body_col = || {
        col()
            .key([key_prefix, "-mbody"].concat())
            .w_full()
            .grow(1.0)
            .min_h(0.0)
    };
    let gauges_el = |gv: (usize, u64, PerfTheme)| {
        rune::memo([key_prefix, "-gauges"].concat(), gv, || {
            render_byte_gauges(key_prefix, ctx.attribution.gauges, max_gauges, theme)
        })
    };

    let body = if p.status != ProcessStatus::Available {
        let wait_ver = (p.status, gauges_ver, *theme);
        rune::memo([key_prefix, "-mbody-wait"].concat(), wait_ver, || {
            let placeholder = if p.status == ProcessStatus::Unsupported {
                "Process memory unavailable on web"
            } else {
                "Waiting for memory sample"
            };
            let tray_key = [key_prefix, "-mplaceholder"].concat();
            let label = ltr(placeholder, typo::MICRO, theme.text_faint);
            let tray = col().w_full().h_full().center().child(label);
            let tray = chart_tray(&tray_key, theme, 6.0, 8.0, tray);
            let sec = body_col()
                .gap(5.0)
                .child(tray.w_full().grow(1.0).min_h(48.0));
            match gauges_ver {
                Some(gv) => sec.child(gauges_el(gv)),
                None => sec,
            }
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
        rune::memo([key_prefix, "-mbody"].concat(), mem_body_ver, || {
            let hero = rune::memo([key_prefix, "-mhero"].concat(), hero_ver, || {
                let mut hero = row()
                    .key([key_prefix, "-mhero"].concat())
                    .w_full()
                    .h(18.0)
                    .gap(5.0)
                    .items_center()
                    .shrink_by(0.0)
                    .clip_soft(0.0)
                    .child(ltr(
                        format_bytes_mb(pm.bytes, false),
                        typo::KPI_HERO,
                        theme.text_chrome,
                    ))
                    .child(ltr(pm.label, typo::MICRO, theme.text_faint));
                if show_hero_peak && let Some(pk) = pm.peak_bytes {
                    let peak = prefixed(pm.peak_label, |s| {
                        s.push(' ');
                        write_bytes_mb(s, Some(pk), false);
                    });
                    hero = hero
                        .child(sep_dot(&[key_prefix, "-mpk"].concat(), theme))
                        .child(ltr(peak, typo::MICRO, theme.text_faint));
                }
                hero
            });

            let spark = rune::memo([key_prefix, "-mspark"].concat(), spark_ver, || {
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
                    &[key_prefix, "-mspark-tray"].concat(),
                    theme,
                    6.0,
                    3.0,
                    chart_el(
                        &[key_prefix, "-mspark"].concat(),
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

            let mut sec = body_col()
                .gap(if compact_stack { 4.0 } else { 5.0 })
                .child(hero)
                .child(spark);

            if let Some(sv) = split_ver
                && let Some(b) = bd
            {
                sec = sec.child(rune::memo([key_prefix, "-msplit"].concat(), sv, || {
                    let heap_frac = b.heap_frac.clamp(0.0, 1.0);
                    let gap_lbl = if pm.kind == PrimaryMemoryKind::PrivateWs {
                        "non-heap private"
                    } else {
                        "overhead"
                    };
                    row()
                        .key([key_prefix, "-msplit"].concat())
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

            let mrows = rune::memo([key_prefix, "-mrows"].concat(), rows_ver, || {
                let rows = build_memory_rows(&pm, bd.as_ref(), spark_h, show_hero_peak, has_gauges);
                let row_h = if compact_stack { 13.5 } else { 14.0 };
                let mut mrows = col()
                    .key([key_prefix, "-mrows"].concat())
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
                        .child(ltr(row_def.label, typo::ROW_LABEL, theme.text_muted))
                        .child(ltr(row_def.value, typo::ROW_VALUE, theme.text_chrome));
                    if let Some(help) = row_def.help {
                        r = r.help(help).help_side(Side::Top);
                    }
                    mrows = mrows.child(r);
                }
                mrows
            });
            sec = sec.child(mrows);

            if let Some(gv) = gauges_ver {
                sec = sec.child(gauges_el(gv));
            }
            sec
        })
    } else {
        body_col().gap(5.0)
    };

    col()
        .key([key_prefix, "-memory"].concat())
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
        .key([key_prefix, "-gauges"].concat())
        .w_full()
        .gap(1.5)
        .shrink_by(0.0)
        .child(h_rule(&[key_prefix, "-gr"].concat(), theme));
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
