//! Domain-pure memory helpers: GPU/CPU atlas gauge resolver, platform-aware footer builder, and
//! multi-part process memory tooltip formatter shared across expanded and compact layouts.

use std::fmt::Write as _;

use rune::RendererKind;

use crate::ui::PerfByteGauge;
use crate::ui::format::{
    format_bytes_gauge, format_bytes_mb, write_bytes_mb, write_rest_drop_mb, write_signed_rate,
};
use crate::ui::snapshot::{
    PrimaryMemory, PrimaryMemoryKind, is_heap_exceeding_primary, memory_breakdown,
};

const HEAP_EXCEEDS_WS_NOTE: &str = "Live heap exceeds resident WS (pages trimmed/paged out)";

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
        } else {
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

    let (label, primary, base_tip) = if use_cpu {
        (
            "CPU atlas",
            cpu_atlas,
            "Software rasterizer glyph & image atlas",
        )
    } else {
        (
            "GPU",
            gpu_logical,
            "Logical GPU textures & buffers (separate from OS RAM)",
        )
    };

    let (value, has_value) = match primary {
        Some(g) => (format_bytes_gauge(g.bytes), true),
        None => ("—".to_owned(), false),
    };

    let mut tooltip = String::with_capacity(128);
    tooltip.push_str(base_tip);
    if let Some(g) = primary {
        write!(tooltip, " · {}", format_bytes_gauge(g.bytes)).ok();
        if let Some(detail) = g.detail.filter(|d| !d.is_empty()) {
            tooltip.push_str(" (");
            tooltip.push_str(detail);
            tooltip.push(')');
        }
    }
    if !use_cpu && let Some(ev) = gpu_evictable {
        write!(tooltip, " · {} evictable", format_bytes_gauge(ev.bytes)).ok();
    }
    for g in extras {
        write!(tooltip, "\n{}: {}", g.name, format_bytes_gauge(g.bytes)).ok();
        if let Some(detail) = g.detail.filter(|d| !d.is_empty()) {
            tooltip.push_str(" (");
            tooltip.push_str(detail);
            tooltip.push(')');
        }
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

/// Formats the multi-part process memory tooltip shared by expanded headers/footers and compact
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
