//! Pure Budget Waterfall tooltip, cache readout, and host-span ranking helpers for
//! [`super::render_stage_section`] and [`crate::ui::layout_tape`].

use std::fmt::Write as _;

use rune_perf::live::CacheCounts;

use crate::ui::PerfSpanEntry;
use crate::ui::format::{format_1, format_2};
use crate::ui::waterfall::{WATERFALL_STAGE_LABELS, WaterfallData};

#[inline]
pub(super) fn pct_of(ms: f64, denom: f64) -> u32 {
    if denom > 0.0 {
        ((ms / denom) * 100.0).round().clamp(0.0, 100.0) as u32
    } else {
        0
    }
}

/// Concise multi-line hover tooltip summarizing waterfall stage totals and budget culprits.
pub(crate) fn format_waterfall_tooltip(wf: &WaterfallData) -> String {
    if !wf.has_data {
        return "Stages\nWaiting for stage samples".to_owned();
    }
    let mut out = String::with_capacity(160);
    write!(
        out,
        "Stages · {} ms ({}% of {} ms vsync)",
        format_1(Some(wf.total_ms)),
        wf.budget_pct,
        format_1(Some(wf.budget_ms))
    )
    .ok();
    let culprits = wf.culprit_names();
    if !culprits.is_empty() {
        out.push_str("\nCulprits: ");
        for (i, c) in culprits.iter().enumerate() {
            if i > 0 {
                out.push_str(" + ");
            }
            out.push_str(c);
        }
    }
    for (idx, &lbl) in WATERFALL_STAGE_LABELS.iter().enumerate() {
        let ms = wf.stages[idx];
        if ms > 0.0 {
            write!(out, "\n{lbl}: {} ms", format_2(Some(ms))).ok();
        }
    }
    if wf.unattr_ms > 0.0 {
        write!(out, "\nUnattributed: {} ms", format_2(Some(wf.unattr_ms))).ok();
    }
    out
}

/// Concise two-line hover tooltip for a single chronological stage row in the Budget Waterfall.
pub(super) fn format_stage_row_tooltip(
    label: &str,
    ms: f64,
    wf: &WaterfallData,
    is_culprit: bool,
    has_culprits: bool,
) -> String {
    let pct = pct_of(ms, wf.total_ms);
    if is_culprit {
        format!(
            "{label} · {} ms ({pct}% of frame)\nBudget culprit (target ≤ {} ms)",
            format_2(Some(ms)),
            format_1(Some(wf.budget_ms)),
        )
    } else if has_culprits {
        format!(
            "{label} · {} ms ({pct}% of frame)\nWithin remaining stage budget",
            format_2(Some(ms)),
        )
    } else {
        format!(
            "{label} · {} ms ({pct}% of frame)\nWithin {} ms vsync budget",
            format_2(Some(ms)),
            format_1(Some(wf.budget_ms)),
        )
    }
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

/// Concise two-line hover tooltip for a single cache readout (`Memo`, `Paint`, `App`).
pub(crate) fn format_cache_tooltip(name: &str, counts: CacheCounts) -> String {
    let total = counts.total();
    match counts.hit_rate().filter(|r| r.is_finite()) {
        Some(rate) => {
            let pct = (rate * 100.0).clamp(0.0, 100.0);
            format!("{name}\n{}/{total} hits ({pct:.1}%)", counts.hits)
        }
        None => format!("{name}\nNo samples yet"),
    }
}

/// Ranks spans descending by duration (stable on original index).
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

/// Multi-line tooltip listing Top 5 host spans and optional `Top system` attribution.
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
