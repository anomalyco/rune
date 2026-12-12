//! Domain-pure memory helpers: GPU/CPU atlas gauge resolver, platform-aware footer builder, and
//! multi-line process memory tooltip formatters shared across expanded and compact layouts.

use std::fmt::Write as _;

use rune::RendererKind;

use crate::ui::PerfByteGauge;
use crate::ui::format::{
    format_bytes_gauge, format_bytes_mb, write_bytes_mb, write_rest_drop_mb, write_signed_rate,
};
use crate::ui::snapshot::{
    PrimaryMemory, PrimaryMemoryKind, is_heap_exceeding_primary, memory_breakdown,
};
use crate::ui::stage_section::elide_middle_chars;

const HEAP_EXCEEDS_WS_NOTE: &str = "Live heap exceeds resident WS (pages trimmed/paged out)";
const MAX_TOOLTIP_LINE_CHARS: usize = 72;

/// Shared multi-line tooltip for UI frame allocation rate (`*-v-alloc` and `bt-alloc`).
pub(crate) const ALLOC_TOOLTIP: &str =
    "UI frame allocation rate\nMean Rust heap per drawn frame\nAmber above 100 KB/f";

/// Resolved GPU or CPU-atlas readout for Column 3's `2×2` vitals grid and `BottomTape`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GfxGaugeReadout {
    pub label: &'static str,
    pub value: String,
    pub has_value: bool,
    pub tooltip: String,
}

/// Platform-aware footer pair rendered at the bottom of Column 3 (`Memory`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MemoryFooter {
    pub left_label: &'static str,
    pub left_value: String,
    pub right_label: &'static str,
    pub right_value: String,
}

/// Formats the concise multi-line tooltip for live Rust heap cells (`*-v-heap` and `bt-heap`).
pub(crate) fn format_heap_tooltip(pm: &PrimaryMemory) -> String {
    match memory_breakdown(pm) {
        Some(b) => format!(
            "Live Rust heap\n{} ({}% of {})",
            format_bytes_mb(Some(b.heap_bytes), false),
            b.heap_pct,
            pm.label
        ),
        None if is_heap_exceeding_primary(pm) => {
            "Live Rust heap\nExceeds resident WS (pages trimmed/paged out)".to_owned()
        }
        None if pm.heap_bytes.is_none() => {
            "Live Rust heap\nRust heap measurement unavailable".to_owned()
        }
        None => "Live Rust heap\nCounted Rust allocations".to_owned(),
    }
}

/// Formats a platform-accurate multi-line tooltip for the `Native` residual vital cell.
pub(crate) fn format_native_tooltip(pm: &PrimaryMemory) -> String {
    let (title, sources) = match pm.kind {
        PrimaryMemoryKind::PrivateWs => ("Non-heap private memory", "allocator, driver, stacks"),
        PrimaryMemoryKind::Footprint => (
            "Process footprint outside Rust heap",
            "allocator, driver, stacks",
        ),
        PrimaryMemoryKind::Rss => ("Resident outside Rust heap", "shared, driver, stacks"),
    };
    match memory_breakdown(pm) {
        Some(b) => format!(
            "{title}\n{} ({}% — {sources})",
            format_bytes_mb(Some(b.non_heap_bytes), false),
            b.overhead_pct,
        ),
        None if pm.heap_bytes.is_none() => format!("{title}\nRust heap measurement unavailable"),
        None => format!("{title}\nIncludes {sources}"),
    }
}

/// Strips redundant leading `"Logical GPU ..."` / `"Rune CPU ..."` phrases from host gauge detail
/// strings while preserving unique suffixes such as `"(wgpu)"` or backend notes.
fn strip_redundant_gfx_prefix(detail: &str) -> Option<&str> {
    let trimmed = detail.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = if let Some(rest) = trimmed.strip_prefix("Logical GPU") {
        let r = rest.trim_start();
        r.strip_prefix("textures & buffers")
            .or_else(|| r.strip_prefix("memory"))
            .unwrap_or(r)
    } else if let Some(rest) = trimmed.strip_prefix("Rune CPU") {
        let r = rest.trim_start();
        r.strip_prefix("glyph & image atlas")
            .or_else(|| r.strip_prefix("atlas"))
            .unwrap_or(r)
    } else {
        return Some(trimmed);
    };
    let clean = stripped
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '·' | '-' | '—' | ':' | '/'))
        .trim();
    (!clean.is_empty()).then_some(clean)
}

/// Resolves the `GPU` or `CPU atlas` cell from `renderer_kind` and `attribution.gauges`,
/// humanizing `gpu.logical` / `rune.cpu_atlas` and folding `gpu.evictable` (plus any additional
/// host byte gauges) into the hover tooltip without mixing GPU memory into the OS RAM bar.
pub(crate) fn resolve_gfx_gauge(
    renderer: RendererKind,
    gauges: &[PerfByteGauge<'_>],
) -> GfxGaugeReadout {
    let mut gpu_exact: Option<&PerfByteGauge<'_>> = None;
    let mut gpu_fallback: Option<&PerfByteGauge<'_>> = None;
    let mut evict_exact: Option<&PerfByteGauge<'_>> = None;
    let mut evict_fallback: Option<&PerfByteGauge<'_>> = None;
    let mut cpu_exact: Option<&PerfByteGauge<'_>> = None;
    let mut cpu_fallback: Option<&PerfByteGauge<'_>> = None;
    let mut extras: Vec<&PerfByteGauge<'_>> = Vec::new();

    for g in gauges {
        if g.name == "gpu.logical" {
            if let Some(prev) = gpu_exact.replace(g) {
                extras.push(prev);
            }
        } else if g.name == "gpu.evictable" {
            if let Some(prev) = evict_exact.replace(g) {
                extras.push(prev);
            }
        } else if g.name == "rune.cpu_atlas" {
            if let Some(prev) = cpu_exact.replace(g) {
                extras.push(prev);
            }
        } else if gpu_fallback.is_none() && g.name.contains("gpu") && !g.name.contains("evict") {
            gpu_fallback = Some(g);
        } else if evict_fallback.is_none() && g.name.contains("evictable") {
            evict_fallback = Some(g);
        } else if cpu_fallback.is_none() && g.name.contains("cpu_atlas") {
            cpu_fallback = Some(g);
        } else if !g.name.trim().is_empty() {
            extras.push(g);
        }
    }
    let gpu_logical = match (gpu_exact, gpu_fallback) {
        (Some(exact), Some(fb)) => {
            extras.push(fb);
            Some(exact)
        }
        (Some(exact), None) => Some(exact),
        (None, fb) => fb,
    };
    let gpu_evictable = match (evict_exact, evict_fallback) {
        (Some(exact), Some(fb)) => {
            extras.push(fb);
            Some(exact)
        }
        (Some(exact), None) => Some(exact),
        (None, fb) => fb,
    };
    let cpu_atlas = match (cpu_exact, cpu_fallback) {
        (Some(exact), Some(fb)) => {
            extras.push(fb);
            Some(exact)
        }
        (Some(exact), None) => Some(exact),
        (None, fb) => fb,
    };

    let use_cpu =
        renderer.is_cpu() || (gpu_logical.is_none_or(|g| g.bytes == 0) && cpu_atlas.is_some());

    let (label, primary, title, subtitle) = if use_cpu {
        (
            "CPU atlas",
            cpu_atlas,
            "Software rasterizer atlas",
            "Glyph & image surfaces",
        )
    } else {
        (
            "GPU",
            gpu_logical,
            "Logical GPU memory",
            "Textures & buffers (separate from OS RAM)",
        )
    };

    let (value, has_value) = match primary {
        Some(g) => (format_bytes_gauge(g.bytes), true),
        None => ("—".to_owned(), false),
    };

    let mut tooltip = String::with_capacity(128);
    tooltip.push_str(title);
    if let Some(g) = primary {
        write!(tooltip, " · {}", format_bytes_gauge(g.bytes)).ok();
    }
    tooltip.push('\n');
    tooltip.push_str(subtitle);
    if let Some(g) = primary
        && let Some(detail) = g.detail.and_then(strip_redundant_gfx_prefix)
    {
        tooltip.push('\n');
        tooltip.push_str(&elide_middle_chars(detail, MAX_TOOLTIP_LINE_CHARS));
    }
    if !use_cpu && let Some(ev) = gpu_evictable {
        write!(tooltip, "\n{} evictable", format_bytes_gauge(ev.bytes)).ok();
    }
    for g in extras {
        let gname = g.name.trim();
        if gname.is_empty() {
            continue;
        }
        let val = format_bytes_gauge(g.bytes);
        let head = format!("{gname}: {val}");
        let mut line = elide_middle_chars(&head, MAX_TOOLTIP_LINE_CHARS);
        if let Some(detail) = g.detail.map(str::trim).filter(|d| !d.is_empty()) {
            let used = line.chars().count() + 3; // " (" + ")"
            if used + 6 <= MAX_TOOLTIP_LINE_CHARS {
                let d_bounded = elide_middle_chars(detail, MAX_TOOLTIP_LINE_CHARS - used);
                line.push_str(" (");
                line.push_str(&d_bounded);
                line.push(')');
            }
        }
        tooltip.push('\n');
        tooltip.push_str(&line);
    }

    GfxGaugeReadout {
        label,
        value,
        has_value,
        tooltip,
    }
}

/// Builds the platform-aware Column 3 footer:
/// - Left: `RSS {rss}` on Windows (`PrivateWs`), `Peak {peak}` on macOS (`Footprint`) & Linux (`Rss`).
/// - Right: `Rest {delta}` once observed, otherwise `Commit` / `Anon` / `RSS` before first rest.
pub(crate) fn build_memory_footer(pm: &PrimaryMemory, rest_drop_mb: Option<i64>) -> MemoryFooter {
    let (left_label, left_value) = match pm.kind {
        PrimaryMemoryKind::PrivateWs => ("RSS", format_bytes_mb(pm.rss_bytes, false)),
        PrimaryMemoryKind::Footprint | PrimaryMemoryKind::Rss => {
            ("Peak", format_bytes_mb(pm.peak_bytes, false))
        }
    };
    let (right_label, right_value) = if let Some(drop_mb) = rest_drop_mb {
        let mut val = String::with_capacity(12);
        write_rest_drop_mb(&mut val, drop_mb);
        ("Rest", val)
    } else if pm.commit_bytes.is_some() {
        ("Commit", format_bytes_mb(pm.commit_bytes, false))
    } else if pm.anon_bytes.is_some() {
        ("Anon", format_bytes_mb(pm.anon_bytes, false))
    } else if pm.kind == PrimaryMemoryKind::Footprint && pm.rss_bytes.is_some() {
        ("RSS", format_bytes_mb(pm.rss_bytes, false))
    } else {
        ("Rest", "—".to_owned())
    };
    MemoryFooter {
        left_label,
        left_value,
        right_label,
        right_value,
    }
}

/// Formats the multi-line process memory tooltip shared by expanded headers/footers and compact
/// tape readouts (`bt-mem` and `rt-mem`), including primary memory, live heap share/trimmed note,
/// RSS/shared WS, peak, commit, slope, and non-zero rest reclaim delta.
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
                PrimaryMemoryKind::Rss => ("Overhead", "alloc, GPU, stacks, files"),
            };
            out.push_str("\nHeap live ");
            write_bytes_mb(out, Some(b.heap_bytes), false);
            write!(out, " ({}%)\n{gap_label} ", b.heap_pct).ok();
            write_bytes_mb(out, Some(b.non_heap_bytes), false);
            write!(out, " ({}%: {gap_sources})", b.overhead_pct).ok();
        } else if let Some(heap) = pm.heap_bytes.and_then(|v| u64::try_from(v).ok()) {
            out.push_str("\nHeap live ");
            write_bytes_mb(out, Some(heap), false);
            if is_heap_exceeding_primary(pm) {
                out.push('\n');
                out.push_str(HEAP_EXCEEDS_WS_NOTE);
            }
        } else {
            out.push_str("\nHeap live unavailable");
        }
    };

    fn seg(out: &mut String, sep: &str, label: &str, bytes: Option<u64>) -> bool {
        if bytes.is_some() {
            out.push_str(sep);
            out.push_str(label);
            write_bytes_mb(out, bytes, false);
            true
        } else {
            false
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
            if seg(&mut out, "\n", "RSS ", pm.rss_bytes)
                && let Some(s) = pm.shared_bytes
            {
                out.push_str(" (≈ ");
                write_bytes_mb(&mut out, Some(s), false);
                out.push_str(" shared WS)");
            }
            let has_peak = seg(&mut out, "\n", "RSS peak ", pm.peak_bytes);
            seg(
                &mut out,
                if has_peak { " · " } else { "\n" },
                "Commit ",
                pm.commit_bytes,
            );
        }
        PrimaryMemoryKind::Footprint => {
            seg(&mut out, " · ", "Peak ", pm.peak_bytes);
            seg(&mut out, "\n", "RSS ", pm.rss_bytes);
            append_heap(&mut out);
        }
        PrimaryMemoryKind::Rss => {
            seg(&mut out, " · ", "Peak ", pm.peak_bytes);
            seg(&mut out, " · ", "Commit ", pm.commit_bytes);
            let has_anon = seg(&mut out, "\n", "Anon RSS ", pm.anon_bytes);
            seg(
                &mut out,
                if has_anon { " · " } else { "\n" },
                "Shared ",
                pm.shared_bytes,
            );
            append_heap(&mut out);
        }
    }

    let slope = slope_mb.filter(|v| v.is_finite());
    let rest = rest_drop_mb.filter(|&d| d != 0);
    if slope.is_some() || rest.is_some() {
        out.push('\n');
        if let Some(s) = slope {
            out.push_str(if rss { "Slope " } else { "RSS slope " });
            write_signed_rate(&mut out, Some(s), false);
        }
        if let Some(drop_mb) = rest {
            if slope.is_some() {
                out.push_str(" · ");
            }
            out.push_str(if rss { "Rest " } else { "RSS rest " });
            write_rest_drop_mb(&mut out, drop_mb);
        }
    }
    out
}
