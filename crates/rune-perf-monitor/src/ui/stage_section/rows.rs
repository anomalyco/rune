//! Pure Budget Waterfall tooltip, cache readout, and host-span ranking helpers for
//! [`super::render_stage_section`] and [`crate::ui::layout_tape`].

use std::fmt::Write as _;

use rune::{Color, Direction, El, Side, TextStyle, row, text};
use rune_perf::live::CacheCounts;

use crate::ui::PerfSpanEntry;
use crate::ui::format::{format_1, format_2};
use crate::ui::sections::right_cell;
use crate::ui::theme::typo;
use crate::ui::waterfall::{WATERFALL_STAGE_LABELS, WaterfallData};

const MAX_TOOLTIP_LINE_CHARS: usize = 72;

#[inline]
pub(super) fn pct_of(ms: f64, denom: f64) -> u32 {
    if denom > 0.0 {
        ((ms / denom) * 100.0).round().clamp(0.0, 100.0) as u32
    } else {
        0
    }
}

/// Middle-elides `s` to at most `max_chars` Unicode scalar values using `'…'`.
pub(crate) fn elide_middle_chars(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_owned();
    }
    if max_chars <= 1 {
        return "…".to_owned();
    }
    let keep = max_chars - 1;
    let head_len = keep.div_ceil(2);
    let tail_len = keep - head_len;
    let mut out = String::with_capacity(trimmed.len().min(max_chars * 4));
    for ch in trimmed.chars().take(head_len) {
        out.push(ch);
    }
    out.push('…');
    if tail_len > 0 {
        for ch in trimmed.chars().skip(count - tail_len) {
            out.push(ch);
        }
    }
    out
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
/// Formats only the displayed hit-rate tenths and coldness threshold so monotonic hit/miss
/// counter ticks never invalidate the memoized cache footer.
pub(crate) fn format_cache_tooltip(name: &str, counts: CacheCounts) -> String {
    match counts.hit_rate().filter(|r| r.is_finite()) {
        Some(rate) => {
            let pct = (rate * 100.0).clamp(0.0, 100.0);
            if counts.total() >= 50 && pct < 85.0 {
                format!("{name}\n{pct:.1}% hit rate (cold < 85%)")
            } else {
                format!("{name}\n{pct:.1}% hit rate")
            }
        }
        None => format!("{name}\nNo samples yet"),
    }
}

/// Ranks non-empty spans descending by duration (stable on original index).
pub(crate) fn rank_host_spans<'a>(
    spans: &'a [PerfSpanEntry<'a>],
    limit: usize,
) -> Vec<&'a PerfSpanEntry<'a>> {
    let mut indexed: Vec<(usize, &'a PerfSpanEntry<'a>)> = spans
        .iter()
        .enumerate()
        .filter(|(_, sp)| !sp.name.trim().is_empty())
        .collect();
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

/// Bounded single-line formatter for `"Top system: {sys} ({ms:.2} ms)"` (`<= 72` chars).
pub(super) fn format_top_system_line(sys: &str, ms: f64) -> Option<String> {
    let clean = sys.trim();
    if clean.is_empty() {
        return None;
    }
    let prefix = "Top system: ";
    let suffix = format!(" ({ms:.2} ms)");
    let budget =
        MAX_TOOLTIP_LINE_CHARS.saturating_sub(prefix.chars().count() + suffix.chars().count());
    let name = elide_middle_chars(clean, budget.max(8));
    Some(format!("{prefix}{name}{suffix}"))
}

/// Multi-line tooltip listing Top 5 host spans and optional `Top system` attribution (`<= 72` chars/line).
pub(crate) fn format_host_spans_tooltip(
    spans: &[PerfSpanEntry<'_>],
    top_system: Option<(&'static str, u32)>,
) -> String {
    let top5 = rank_host_spans(spans, 5);
    let mut out = String::with_capacity(192);
    out.push_str("Top host spans");
    for sp in &top5 {
        let mut label = String::new();
        if let Some(st) = sp.stage.map(str::trim).filter(|s| !s.is_empty()) {
            label.push_str(st);
            label.push('/');
        }
        label.push_str(sp.name.trim());
        let mut suffix = format!(" — {:.2} ms", sp.duration_ms());
        if let Some(pct) = sp.share_pct.filter(|v| v.is_finite()) {
            write!(suffix, " ({}%)", pct.round().clamp(0.0, 100.0) as u32).ok();
        }
        let budget = MAX_TOOLTIP_LINE_CHARS
            .saturating_sub(suffix.chars().count())
            .max(8);
        let bounded = elide_middle_chars(&label, budget);
        out.push('\n');
        out.push_str(&bounded);
        out.push_str(&suffix);
    }
    if let Some((sys, us)) = top_system
        && let Some(line) = format_top_system_line(sys, f64::from(us) / 1_000.0)
    {
        out.push('\n');
        out.push_str(&line);
    }
    out
}

/// Display name for the top span row, appending `› {top_system}` when distinct and non-empty.
pub(crate) fn format_top_span_label(
    name: &str,
    idx: usize,
    top_system: Option<(&'static str, u32)>,
) -> String {
    let clean_name = name.trim();
    if idx == 0
        && let Some((sys, _)) = top_system
    {
        let clean_sys = sys.trim();
        if !clean_sys.is_empty() && clean_sys != clean_name && !clean_name.contains(clean_sys) {
            return format!("{clean_name} › {clean_sys}");
        }
    }
    clean_name.to_owned()
}

#[inline]
pub(super) fn nowrap_ltr(content: impl rune::IntoTextStr, font: TextStyle, color: Color) -> El {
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
        .nowrap()
        .truncate()
        .shrink()
        .min_w(0.0)
        .dir(Direction::Ltr)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_wf_row(
    key: String,
    label: &'static str,
    lbl_font: TextStyle,
    lbl_color: Color,
    track: El,
    ms: f64,
    val_color: Color,
    tip: String,
    row_h: f32,
    gap_x: f32,
    label_col_w: f32,
    ms_col_w: f32,
) -> El {
    row()
        .key(key)
        .w_full()
        .h(row_h)
        .gap(gap_x)
        .items_center()
        .shrink_by(0.0)
        .help(tip)
        .help_delay(0.0)
        .help_side(Side::Top)
        .child(
            row()
                .w(label_col_w)
                .shrink_by(0.0)
                .items_center()
                .child(nowrap_ltr(label, lbl_font, lbl_color)),
        )
        .child(track)
        .child(right_cell(
            ms_col_w,
            nowrap_ltr(format_2(Some(ms)), typo::ROW_VALUE_NARROW, val_color),
        ))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_blame_row(
    key: String,
    arrow_color: Color,
    label: impl rune::IntoTextStr,
    label_font: TextStyle,
    label_color: Color,
    ms_text: Option<(String, Color)>,
    tooltip: String,
    row_h: f32,
    gap_x: f32,
    ms_col_w: f32,
) -> El {
    let left = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .items_center()
        .child(nowrap_ltr("↳", typo::ROW_LABEL_NARROW, arrow_color).shrink_by(0.0))
        .child(truncate_ltr(label, label_font, label_color).grow(1.0));
    let mut r = row()
        .key(key)
        .w_full()
        .h(row_h)
        .gap(gap_x)
        .items_center()
        .shrink_by(0.0)
        .help(tooltip)
        .help_delay(0.0)
        .help_side(Side::Top)
        .child(left);
    if let Some((val, val_color)) = ms_text {
        r = r.child(right_cell(
            ms_col_w,
            nowrap_ltr(val, typo::ROW_VALUE_NARROW, val_color),
        ));
    }
    r
}
