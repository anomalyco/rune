//! Secondary memory metric rows and the compact-tape memory tooltip text behind
//! [`super::render_memory_section`] and `crate::ui::layout_tape`.

use std::borrow::Cow;
use std::fmt::Write as _;

use crate::ui::format::{format_bytes_mb, write_bytes_mb, write_rest_drop_mb, write_signed_rate};
use crate::ui::snapshot::{
    MemoryBreakdown, PrimaryMemory, PrimaryMemoryKind, is_heap_exceeding_primary, memory_breakdown,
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
pub(super) fn prefixed(prefix: &str, write: impl FnOnce(&mut String)) -> String {
    let mut out = String::with_capacity(prefix.len() + 16);
    out.push_str(prefix);
    write(&mut out);
    out
}

fn metric(label: &'static str, value: String, help: Option<Cow<'static, str>>) -> MemoryMetricRow {
    MemoryMetricRow { label, value, help }
}

#[inline]
pub(super) fn memory_row_budget_tier(spark_h: f32, has_breakdown: bool) -> u8 {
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
        if tier >= 4
            && pm.kind == PrimaryMemoryKind::Rss
            && let Some(shared) = pm.shared_bytes
        {
            rows.push(metric(
                "Shared",
                prefixed("≈ ", |s| write_bytes_mb(s, Some(shared), false)),
                Some(Cow::Borrowed(
                    "Approximate file-backed and shared resident memory (RSS − RssAnon): shared libraries, mapped files, and shmem",
                )),
            ));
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
            seg(&mut out, " · Shared ", pm.shared_bytes);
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
