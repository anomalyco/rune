//! Refresh-anchored display pace math, pace cluster rendering, and neutral renderer chip.

use std::fmt::Write as _;

use rune::{Color, Direction, El, Side, TextStyle, row, text};

use crate::ui::format::format_1;
use crate::ui::sections::HEADER_NOTE_GAP;
use crate::ui::snapshot::BinMetrics;
use crate::ui::theme::{PerfTheme, typo};
use crate::{Activity, Capture};

/// Display refresh pacing severity tier derived from `p95` frame work vs display vsync interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PaceTier {
    /// `p95 <= vsync` (or no samples yet): full display refresh capability.
    Calm,
    /// `0.75 * target_hz <= pace_hz < target_hz`: mild refresh slip (amber).
    Slipping,
    /// `pace_hz < 0.75 * target_hz`: sustained refresh lag (vermilion).
    Lagging,
}

/// Refresh-anchored display pace summary for the panel header and compact tape.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayPace {
    pub target_hz: u32,
    pub vsync_ms: f64,
    pub pace_hz: u32,
    pub tier: PaceTier,
    pub p95_ms: Option<f64>,
}

/// Representative millisecond value of a quantile bin (midpoint when bounded, lower when open).
#[inline]
pub(crate) fn bin_rep_ms(bin: Option<BinMetrics>) -> Option<f64> {
    let b = bin.filter(|b| b.lower_ms.is_finite() && b.lower_ms >= 0.0)?;
    match b
        .upper_exclusive_ms
        .filter(|u| u.is_finite() && *u >= b.lower_ms)
    {
        Some(upper) => Some((b.lower_ms + upper) * 0.5),
        None => Some(b.lower_ms),
    }
}

/// Resolves `(target_hz, vsync_ms)` from display refresh rate, falling back to `60 Hz`
/// whenever OS display refresh is unavailable (never deriving refresh rate from `work_budget`).
#[inline]
pub(crate) fn resolve_target_refresh(display_hz: Option<f64>) -> (u32, f64) {
    let raw_hz = display_hz
        .filter(|hz| hz.is_finite() && *hz > 0.0)
        .unwrap_or(60.0);
    let target_hz = raw_hz.round().clamp(1.0, 1_000.0) as u32;
    let vsync_ms = 1_000.0 / f64::from(target_hz);
    (target_hz, vsync_ms)
}

/// Computes refresh-anchored display pace from `display_hz`, sample `count`, and `p95`.
pub(crate) fn compute_display_pace(
    display_hz: Option<f64>,
    count: usize,
    p95: Option<BinMetrics>,
) -> DisplayPace {
    let (target_hz, vsync_ms) = resolve_target_refresh(display_hz);
    let p95_ms = if count == 0 { None } else { bin_rep_ms(p95) };
    let pace_hz = match p95_ms {
        Some(ms) if ms > vsync_ms => {
            let raw = (1_000.0 / ms).floor();
            let capped = if raw.is_finite() && raw >= 1.0 {
                (raw as u32).min(target_hz.saturating_sub(1).max(1))
            } else {
                1
            };
            capped.max(1)
        }
        _ => target_hz,
    };
    let tier = if pace_hz >= target_hz {
        PaceTier::Calm
    } else if f64::from(pace_hz) >= f64::from(target_hz) * 0.75 {
        PaceTier::Slipping
    } else {
        PaceTier::Lagging
    };
    DisplayPace {
        target_hz,
        vsync_ms,
        pace_hz,
        tier,
        p95_ms,
    }
}

/// Formats the primary display pace readout (`"165 Hz"` when calm, `"{pace}/{target} Hz"` when behind).
pub(crate) fn format_pace_primary(pace: DisplayPace) -> String {
    if pace.tier == PaceTier::Calm {
        format!("{} Hz", pace.target_hz)
    } else {
        format!("{}/{} Hz", pace.pace_hz, pace.target_hz)
    }
}

/// Formats the concise multi-line hover tooltip explaining refresh-anchored pace and cadence.
#[cfg(test)]
pub(crate) fn format_pace_tooltip(
    pace: DisplayPace,
    activity: Activity,
    breaches: usize,
    capture: Capture,
) -> String {
    format_pace_tooltip_with_budget(pace, pace.vsync_ms, activity, breaches, capture)
}

/// Formats the pace tooltip while keeping display vsync interval and configured work-budget
/// breach threshold explicitly distinct whenever they differ.
pub(crate) fn format_pace_tooltip_with_budget(
    pace: DisplayPace,
    work_budget_ms: f64,
    activity: Activity,
    breaches: usize,
    capture: Capture,
) -> String {
    let valid_wb = work_budget_ms.is_finite() && work_budget_ms > 0.0;
    let distinct_wb = valid_wb && (work_budget_ms - pace.vsync_ms).abs() >= 0.05;
    let mut out = String::with_capacity(160);
    match pace.tier {
        PaceTier::Calm => {
            write!(out, "Display pace · {} Hz (full refresh)", pace.target_hz).ok();
        }
        PaceTier::Slipping => {
            write!(
                out,
                "Display pace · {} of {} Hz (slipping)",
                pace.pace_hz, pace.target_hz
            )
            .ok();
        }
        PaceTier::Lagging => {
            write!(
                out,
                "Display pace · {} of {} Hz (lagging)",
                pace.pace_hz, pace.target_hz
            )
            .ok();
        }
    }
    write!(out, "\nVsync {} ms", format_1(Some(pace.vsync_ms))).ok();
    if distinct_wb {
        write!(out, " · Work {} ms", format_1(Some(work_budget_ms))).ok();
    }
    if let Some(p95) = pace.p95_ms {
        write!(out, " · p95 {} ms", format_1(Some(p95))).ok();
    }
    match activity {
        Activity::Rest => out.push_str("\nCadence: Rest (window idle)"),
        Activity::Idle => out.push_str("\nCadence: Idle (0 draws/s)"),
        Activity::Active { drawn_hz } if drawn_hz.is_finite() => {
            write!(
                out,
                "\nCadence: {} draws/s on demand",
                drawn_hz.round().max(0.0) as u64
            )
            .ok();
        }
        Activity::Active { .. } => out.push_str("\nCadence: Active on demand"),
        Activity::PhantomWake { unchanged_hz } if unchanged_hz.is_finite() => {
            write!(
                out,
                "\nPhantom wake: {} unchanged wakes/s",
                unchanged_hz.round().max(0.0) as u64
            )
            .ok();
        }
        Activity::PhantomWake { .. } => out.push_str("\nPhantom wake"),
        Activity::Unknown => out.push_str("\nCadence: Warming up"),
    }
    let capture_tag = match capture {
        Capture::Frozen => Some("Frozen"),
        Capture::ArmedTrigger => Some("Armed"),
        Capture::Live => None,
    };
    let breach_label = if breaches > 0 {
        if distinct_wb {
            Some(format!(
                "{breaches} over {} ms work budget",
                format_1(Some(work_budget_ms))
            ))
        } else {
            Some(format!("{breaches} over budget"))
        }
    } else {
        None
    };
    match (breach_label, capture_tag) {
        (Some(b), Some(tag)) => {
            write!(out, "\n{b} · {tag}").ok();
        }
        (Some(b), None) => {
            out.push('\n');
            out.push_str(&b);
        }
        (None, Some(tag)) => {
            out.push('\n');
            out.push_str(tag);
        }
        (None, None) => {}
    }
    out
}

#[inline]
fn ltr(content: impl rune::IntoTextStr, font: TextStyle, color: Color) -> El {
    text(content)
        .font(font)
        .color(color)
        .nowrap()
        .dir(Direction::Ltr)
}

/// Renders the contiguous refresh-anchored pace cluster (`165 Hz`, `58/165 Hz · 42 over`,
/// `165 Hz · Wake 62/s`, `· Frozen`, `· Armed`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_pace_cluster(
    key_prefix: &str,
    pace: DisplayPace,
    work_budget_ms: f64,
    activity: Activity,
    breaches: usize,
    capture: Capture,
    theme: &PerfTheme,
    compact: bool,
    show_notes: bool,
) -> El {
    let primary_color = match pace.tier {
        PaceTier::Calm => theme.text_chrome,
        PaceTier::Slipping => theme.amber,
        PaceTier::Lagging => theme.vermilion,
    };
    let (primary_font, note_font) = if compact {
        (typo::META_MED, typo::META_MED)
    } else {
        (typo::HEADER_VALUE, typo::HEADER_NOTE_MED)
    };
    let tip = format_pace_tooltip_with_budget(pace, work_budget_ms, activity, breaches, capture);
    let mut cluster = row()
        .key([key_prefix, "-pace"].concat())
        .gap(HEADER_NOTE_GAP)
        .items_baseline()
        .shrink_by(0.0)
        .help(tip)
        .help_delay(0.0)
        .help_side(Side::Top)
        .child(ltr(format_pace_primary(pace), primary_font, primary_color));

    if show_notes {
        if pace.tier == PaceTier::Lagging && breaches > 0 {
            cluster = cluster.child(ltr(
                format!("· {breaches} over"),
                note_font,
                theme.vermilion,
            ));
        }
        if let Activity::PhantomWake { unchanged_hz } = activity {
            let hz = if unchanged_hz.is_finite() && unchanged_hz >= 0.0 {
                unchanged_hz.round() as u64
            } else {
                0
            };
            cluster = cluster.child(ltr(format!("· Wake {hz}/s"), note_font, theme.amber));
        }
        match capture {
            Capture::Frozen => {
                cluster = cluster.child(ltr("· Frozen", note_font, theme.text_muted));
            }
            Capture::ArmedTrigger => {
                cluster = cluster.child(ltr("· Armed", note_font, theme.amber));
            }
            Capture::Live => {}
        }
    }
    cluster
}

/// Renders the pure neutral monochrome `GPU` / `CPU` renderer chip (zero colored dot).
pub(crate) fn render_renderer_chip(
    key: &str,
    renderer: rune::RendererKind,
    theme: &PerfTheme,
) -> El {
    let (label, tip) = if renderer.is_cpu() {
        ("CPU", "CPU renderer")
    } else {
        ("GPU", "GPU renderer")
    };
    row()
        .key(key)
        .h(16.0)
        .px(5.0)
        .radius(3.0)
        .fill(theme.surface_2())
        .border(0.5, theme.border_weak)
        .center()
        .shrink_by(0.0)
        .help(tip)
        .help_delay(0.0)
        .help_side(Side::Top)
        .child(ltr(label, typo::CHIP, theme.text_muted))
}
