//! Native GPU vector chart builders (`rune::Shape`) for [`super::PerfPanel`].
//!
//! Emits transparent-background vector primitives directly into Rune's GPU shape pipeline with
//! recycled [`Shape`] buffers via `El::shape_with_rev` for live frame bar charts, zero software
//! rasterization, and zero persistent `.backdrop_blur()`.
//!
//! Vermilion restraint invariants:
//! - Only bar tips strictly `ms > budget` (never `>=`), over-ceiling cap ticks (`ms > ceil`), and
//!   the single verified breach culprit arc (`culprit_key`) on [`PerfChartKind::StageRing`].
//! - Analytic `ShapeGradient::vertical` on full histogram bars for single-quad GPU rendering.

use std::f32::consts::{FRAC_PI_2, TAU};

use rune::{Shape, ShapeGradient};

use crate::ui::format::{group_label, stage_pretty_label, stage_to_group_key};
use crate::ui::ring::{
    LiveBar, LiveRing, PLOT_CAPACITY, PixelGrid, base_ceil_for_budget, ceil_rung_for_max,
    push_collinear_pt, sanitize_budget_ms,
};
use crate::ui::snapshot::{
    FrameDetail, FramePoint, PanelSnapshot, StageBreakdown, VerdictKind, WindowMetrics,
};
use crate::ui::sparkline::build_memory_spark;
use crate::ui::theme::PerfTheme;

const RESIDUAL_EPS_MS: f64 = 0.05;
const RING_FULL_STEPS: usize = 144;
const RING_STEP_DEG: f32 = 2.5;
const RING_KERF_DEG: f32 = 1.5;

/// Six primary stage groups (`key`, `label`, `theme.stages` ramp index).
pub const STAGE_DEFS: [(&str, &str, usize); 6] = [
    ("host", "Runtime", 5),
    ("text", "Text", 4),
    ("layout", "Layout", 3),
    ("paint", "Paint", 2),
    ("view", "View", 1),
    ("encodeSubmit", "Encode", 0),
];

/// GPU vector chart variant rendered inside [`super::PerfPanel`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PerfChartKind {
    /// Full-height vertical frame-time histogram with vertical bar gradients and P99.5 polyline.
    Histogram,
    /// Slim monochrome UI-thread allocation lane synced to the same integer bar grid.
    Alloc,
    /// Compact horizontal seismograph bar tape (`BottomTape`).
    TapeH,
    /// Compact vertical seismograph wall tape (`RightTape`; bars grow left to right, newest bottom).
    TapeV,
    /// Hollow stage attribution donut ring with `1.5°` radial kerfs.
    StageRing,
    /// Full process memory area sparkline with peak, live heap, and rest-reclaim overlays.
    MemorySpark,
    /// Compact process memory sparkline for tall `RightTape` strips.
    MemorySparkMini,
}

impl PerfChartKind {
    /// Returns `true` for charts fed directly by passive [`LiveRing`] revisions.
    #[inline]
    pub const fn is_live_bar(self) -> bool {
        matches!(self, Self::Histogram | Self::Alloc | Self::TapeH | Self::TapeV)
    }

    /// Descriptive accessible label for `.role("img").label(...)`.
    #[inline]
    pub const fn accessible_label(self) -> &'static str {
        match self {
            Self::Histogram => "Frame time histogram",
            Self::Alloc => "UI allocations lane",
            Self::TapeH | Self::TapeV => "Frame time tape",
            Self::StageRing => "Stage attribution ring",
            Self::MemorySpark | Self::MemorySparkMini => "Process memory sparkline",
        }
    }
}

/// Attribution source for [`PerfChartKind::StageRing`] and the stage breakdown table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StageMode {
    /// Rolling mean exclusive stage durations across the latency window.
    #[default]
    Avg,
    /// Worst captured frame (or held peak) exclusive stage breakdown.
    Spike,
}

impl StageMode {
    /// Stable lowercase identifier (`"avg"` or `"spike"`).
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Avg => "avg",
            Self::Spike => "spike",
        }
    }
}

/// Optional chart configuration passed to [`build_live_shape`] and [`build_shape`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChartOpts {
    pub stage_mode: StageMode,
    pub ceil_ms: Option<f32>,
    pub stroke_width: Option<f32>,
    pub culprit_key: Option<&'static str>,
}

/// One resolved non-zero slice in the stage donut ring and breakdown table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StageSlice {
    pub key: &'static str,
    pub label: &'static str,
    pub ramp: usize,
    pub ms: f64,
}

/// Compact stage summary displayed in `BottomTape` and `RightTape`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TapeStageSummary {
    pub label: String,
    pub short_label: &'static str,
    pub short_pct: String,
    pub highlight: bool,
}

/// Auto-expanding Y-axis ceiling shared between histogram/tape charts and axis tick labels.
pub fn compute_frame_ceil(frames: &[FramePoint], budget_ms: f32, latest_p995: Option<f32>) -> f32 {
    let mut max_seen = 0.0f64;
    for pt in tail_slice(frames, PLOT_CAPACITY) {
        if let Some(ms) = pt.work_ms.filter(|v| v.is_finite()) {
            max_seen = max_seen.max(ms);
        }
        if let Some(q) = pt.rolling_p995.map(|b| b.lower_ms).filter(|v| v.is_finite()) {
            max_seen = max_seen.max(q);
        }
    }
    if let Some(lp) = latest_p995.filter(|v| v.is_finite()) {
        max_seen = max_seen.max(f64::from(lp));
    }
    ceil_rung_for_max(max_seen, budget_ms)
}

/// Builds a live GPU vector [`Shape`] into a recycled buffer (`El::shape_with_rev`) directly from
/// [`LiveRing`]. Honors `opts.ceil_ms` so the budget hairline and Y-axis text labels stay aligned.
#[allow(clippy::too_many_arguments)]
pub fn build_live_shape(
    kind: PerfChartKind,
    ring: &LiveRing,
    budget_ms: f32,
    fallback_ceil: f32,
    theme: &PerfTheme,
    size: [f32; 2],
    scale: f32,
    opts: &ChartOpts,
    shape: Shape,
) -> Shape {
    let [w, h] = size;
    if !(w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0) {
        return shape;
    }
    let sc = if scale.is_finite() && scale > 0.0 { scale.max(0.25) } else { 1.0 };
    let budget = sanitize_budget_ms(budget_ms);
    let ceil = match opts.ceil_ms {
        Some(c) if c.is_finite() && c >= budget => c,
        _ if fallback_ceil.is_finite() && fallback_ceil >= budget => fallback_ceil,
        _ => base_ceil_for_budget(budget),
    };
    match kind {
        PerfChartKind::Histogram | PerfChartKind::TapeH => {
            let grid = PixelGrid::for_span(w, sc);
            let count = ring.len().min(grid.visible);
            render_vertical_bars(
                shape,
                ring.iter_tail(count),
                count,
                grid,
                [budget, ceil],
                theme,
                [w, h],
                kind == PerfChartKind::Histogram,
            )
        }
        PerfChartKind::Alloc => {
            let grid = PixelGrid::for_span(w, sc);
            let count = ring.len().min(grid.visible);
            render_alloc_bars(
                shape,
                ring.iter_tail(count),
                count,
                ring.max_alloc_bytes(),
                grid,
                theme,
                h,
            )
        }
        PerfChartKind::TapeV => {
            let grid = PixelGrid::for_span(h, sc);
            let count = ring.len().min(grid.visible);
            render_tape_v_bars(shape, ring.iter_tail(count), count, grid, [budget, ceil], theme, [w, h])
        }
        PerfChartKind::StageRing | PerfChartKind::MemorySpark | PerfChartKind::MemorySparkMini => {
            shape
        }
    }
}

/// Builds a static GPU vector [`Shape`] from an immutable [`PanelSnapshot`] at logical `size` and
/// display `scale`.
pub fn build_shape(
    kind: PerfChartKind,
    snap: &PanelSnapshot,
    theme: &PerfTheme,
    size: [f32; 2],
    scale: f32,
    opts: &ChartOpts,
) -> Shape {
    let [w, h] = size;
    if !(w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0) {
        return Shape::new();
    }
    let sc = if scale.is_finite() && scale > 0.0 { scale.max(0.25) } else { 1.0 };
    match kind {
        PerfChartKind::Histogram | PerfChartKind::TapeH => {
            let range = resolve_budget_and_ceil(snap, opts.ceil_ms);
            let grid = PixelGrid::for_span(w, sc);
            let tail = tail_slice(&snap.window.frames, grid.visible);
            render_vertical_bars(
                Shape::new(),
                tail.iter().map(LiveBar::from_point),
                tail.len(),
                grid,
                range,
                theme,
                [w, h],
                kind == PerfChartKind::Histogram,
            )
        }
        PerfChartKind::Alloc => {
            let retained = tail_slice(&snap.window.frames, PLOT_CAPACITY);
            let max_bytes = retained.iter().filter_map(|pt| pt.ui_alloc_bytes).max().unwrap_or(0);
            let grid = PixelGrid::for_span(w, sc);
            let tail = tail_slice(retained, grid.visible);
            render_alloc_bars(
                Shape::new(),
                tail.iter().map(LiveBar::from_point),
                tail.len(),
                max_bytes,
                grid,
                theme,
                h,
            )
        }
        PerfChartKind::TapeV => {
            let range = resolve_budget_and_ceil(snap, opts.ceil_ms);
            let grid = PixelGrid::for_span(h, sc);
            let tail = tail_slice(&snap.window.frames, grid.visible);
            render_tape_v_bars(
                Shape::new(),
                tail.iter().map(LiveBar::from_point),
                tail.len(),
                grid,
                range,
                theme,
                [w, h],
            )
        }
        PerfChartKind::StageRing => build_stage_ring(&snap.window, theme, w, h, opts),
        PerfChartKind::MemorySpark => {
            build_memory_spark(snap, theme, w, h, sc, false, cfg!(target_os = "windows"))
        }
        PerfChartKind::MemorySparkMini => {
            build_memory_spark(snap, theme, w, h, sc, true, cfg!(target_os = "windows"))
        }
    }
}

#[inline]
fn tail_slice(frames: &[FramePoint], max_len: usize) -> &[FramePoint] {
    &frames[frames.len().saturating_sub(max_len)..]
}

#[inline]
fn resolve_budget_and_ceil(snap: &PanelSnapshot, override_ceil: Option<f32>) -> [f32; 2] {
    let budget = sanitize_budget_ms(snap.window.latency.budget_ms as f32);
    let ceil = match override_ceil.or(snap.window.ceil_ms) {
        Some(c) if c.is_finite() && c >= budget => c,
        _ => compute_frame_ceil(
            &snap.window.frames,
            budget,
            snap.window.latency.p995.map(|b| b.lower_ms as f32),
        ),
    };
    [budget, ceil.max(budget)]
}

#[inline]
pub(crate) fn hairline(px: f32, limit: f32) -> f32 {
    0.75f32.clamp(px.min(limit), limit)
}

#[allow(clippy::too_many_arguments)]
fn render_vertical_bars(
    mut shape: Shape,
    bars: impl Iterator<Item = LiveBar>,
    count: usize,
    grid: PixelGrid,
    [budget, ceil]: [f32; 2],
    theme: &PerfTheme,
    [w, h]: [f32; 2],
    full: bool,
) -> Shape {
    let px = grid.px;
    let pad_top = (if full { 3.0f32 } else { 2.0f32 }).min(h * 0.25);
    let pad_bot = 1.0f32.min(h * 0.25);
    let plot_h = if full && h >= 14.0 { h - 4.0 } else { (h - pad_top - pad_bot).max(1.0) };
    let y_zero = (pad_top + plot_h).min(h);
    let y_budget_f = pad_top + plot_h * (1.0 - budget / ceil);
    let y_budget = y_budget_f.clamp(0.0, (y_zero - px).max(0.0));

    if y_budget > 0.0 {
        shape = shape.rect([0.0, 0.0, w, y_budget], theme.chart_over);
    }

    let bar_w = grid.bar_pt;
    let inv_ceil = 1.0 / ceil;
    let cap_h = (if full { 2.0f32 } else { 1.5f32 }).min(h);
    let calm_span = (y_zero - y_budget).max(1e-3);
    let tip_span = (y_budget - pad_top).max(1e-3);
    let base_max = (y_zero - 1.0).max(y_budget);
    let tip_max = (y_budget - px).max(0.0);
    let mut p995_runs: Vec<Vec<[f32; 2]>> = Vec::new();
    let mut p995_pts = if full { Vec::with_capacity(32) } else { Vec::new() };

    for (i, bar) in bars.enumerate() {
        let x0 = grid.slot_pos(i, count);
        if let Some(ms) = bar.work_ms_pos() {
            let y_base =
                (pad_top + plot_h * (1.0 - ms.min(budget) * inv_ceil)).clamp(y_budget, base_max);
            let bh = y_zero - y_base;
            if bh > 0.0 {
                shape = if full {
                    let t = ((y_base - y_budget) / calm_span).clamp(0.0, 1.0);
                    let top = theme.bar_calm_top.mix(theme.bar_calm, t);
                    shape.rect_gradient(
                        [x0, y_base, bar_w, bh],
                        ShapeGradient::vertical(top, theme.bar_calm),
                    )
                } else {
                    shape.rect([x0, y_base, bar_w, bh], theme.bar_calm_top)
                };
            }
            // Strict geometric boundary: vermilion ONLY for frames strictly `ms > budget`.
            if ms > budget {
                if y_budget > 0.0 {
                    let y_top_f = pad_top + plot_h * (1.0 - ms.min(ceil) * inv_ceil);
                    if y_budget_f - y_top_f > 0.15 {
                        let y_top = y_top_f.clamp(0.0, tip_max);
                        let th = y_budget - y_top;
                        if th > 0.0 {
                            shape = if full {
                                let t = ((y_top - pad_top) / tip_span).clamp(0.0, 1.0);
                                let top = theme.vermilion_top.mix(theme.vermilion, t);
                                shape.rect_gradient(
                                    [x0, y_top, bar_w, th],
                                    ShapeGradient::vertical(top, theme.vermilion),
                                )
                            } else {
                                shape.rect([x0, y_top, bar_w, th], theme.vermilion)
                            };
                        }
                    }
                }
                if ms > ceil {
                    shape = shape.rect([x0, 0.0, bar_w, cap_h], theme.vermilion);
                }
            }
        }
        if full {
            if let Some(q) = bar.p995_ms_opt() {
                push_collinear_pt(
                    &mut p995_pts,
                    x0 + bar_w * 0.5,
                    pad_top + plot_h * (1.0 - q.clamp(0.0, ceil) * inv_ceil),
                );
            } else if p995_pts.len() >= 2 {
                p995_runs.push(std::mem::take(&mut p995_pts));
            } else {
                p995_pts.clear();
            }
        }
    }

    let line_h = hairline(px, h);
    shape = shape.rect([0.0, y_budget.min(h - line_h), w, line_h], theme.chart_budget);
    for run in p995_runs {
        shape = shape.stroke(run, 1.25, theme.p995);
    }
    if p995_pts.len() >= 2 {
        shape = shape.stroke(p995_pts, 1.25, theme.p995);
    }
    shape
}

fn render_alloc_bars(
    mut shape: Shape,
    bars: impl Iterator<Item = LiveBar>,
    count: usize,
    max_bytes: u64,
    grid: PixelGrid,
    theme: &PerfTheme,
    h: f32,
) -> Shape {
    if max_bytes == 0 || count == 0 {
        return shape;
    }
    let pad = 1.0f32.min(h * 0.25);
    let plot_h = (h - pad * 2.0).max(1.0);
    let y_zero = (h - pad).max(1.0);
    let min_bar = 1.0f32.min(plot_h);
    let inv_max = plot_h / (max_bytes as f32);

    for (i, bar) in bars.enumerate() {
        if let Some(b) = bar.alloc_bytes.filter(|&b| b > 0) {
            let bh = ((b as f32) * inv_max).clamp(min_bar, y_zero);
            shape = shape.rect(
                [grid.slot_pos(i, count), (y_zero - bh).max(0.0), grid.bar_pt, bh],
                theme.chart_alloc,
            );
        }
    }
    shape
}

fn render_tape_v_bars(
    mut shape: Shape,
    bars: impl Iterator<Item = LiveBar>,
    count: usize,
    grid: PixelGrid,
    [budget, ceil]: [f32; 2],
    theme: &PerfTheme,
    [w, h]: [f32; 2],
) -> Shape {
    let px = grid.px;
    let pad_left = 1.0f32.min(w * 0.25);
    let plot_w = (w - pad_left - 2.5).max((w - pad_left).clamp(0.5, 1.0));
    let line_w = hairline(px, w);
    let xb_max = (w - line_w).max(0.0);
    let xb_min = (pad_left + px).min(xb_max);
    let x_budget_f = pad_left + (plot_w * budget) / ceil;
    let x_budget = x_budget_f.clamp(xb_min, xb_max);
    let x_tip_start = (x_budget + line_w).min(w);

    if x_tip_start < w {
        shape = shape.rect([x_tip_start, 0.0, w - x_tip_start, h], theme.chart_over);
    }

    let bar_h = grid.bar_pt;
    let inv_ceil = plot_w / ceil;
    let base_min = (pad_left + 1.0).min(x_tip_start);
    let tip_min = (x_tip_start + px).min(w);
    let cap_w = 1.75f32.min((w - x_tip_start).max(0.0));

    for (i, bar) in bars.enumerate() {
        let Some(ms) = bar.work_ms_pos() else {
            continue;
        };
        let y0 = grid.slot_pos(i, count);
        let base_end = (pad_left + ms.min(budget) * inv_ceil).clamp(base_min, x_tip_start);
        if base_end > pad_left {
            shape = shape.rect([pad_left, y0, base_end - pad_left, bar_h], theme.bar_calm_top);
        }
        if ms > budget {
            if x_tip_start < w {
                let x_end_f = pad_left + ms.min(ceil) * inv_ceil;
                if x_end_f - x_budget_f > 0.15 {
                    let tip_end = x_end_f.clamp(tip_min, w);
                    if tip_end > x_tip_start {
                        shape = shape.rect(
                            [x_tip_start, y0, tip_end - x_tip_start, bar_h],
                            theme.vermilion,
                        );
                    }
                }
            }
            if ms > ceil {
                let cw = if cap_w > 0.0 { cap_w } else { 1.75f32.min(w) };
                shape = shape.rect([w - cw, y0, cw, bar_h], theme.vermilion);
            }
        }
    }

    shape.rect([x_budget, 0.0, line_w, h], theme.chart_budget)
}

/// Extracts sorted non-zero stage slices plus residual `Other` and `Unattributed` buckets when
/// present. Includes `Pacing` only when contained inside `ref_work_ms` so post-encode waits do not
/// push percentages past 100%.
pub fn extract_stage_slices(
    stages: &StageBreakdown,
    ref_work_ms: Option<f64>,
) -> (Vec<StageSlice>, f64) {
    let ref_work = ref_work_ms.filter(|v| v.is_finite());
    let mut slices = Vec::with_capacity(9);
    let mut known_sum = 0.0f64;
    for (key, label, ramp) in STAGE_DEFS {
        let ms = stages.group_lookup(key);
        known_sum += ms;
        slices.push(StageSlice { key, label, ramp, ms });
    }
    let explicit_other = stages.group_lookup("other");
    let raw_pacing = stages.group_lookup("pacing");
    let mut pacing_ms = 0.0f64;
    if raw_pacing >= 0.005
        && let Some(rw) = ref_work
        && known_sum + explicit_other + raw_pacing <= rw + RESIDUAL_EPS_MS
    {
        pacing_ms = raw_pacing;
        slices.push(StageSlice { key: "pacing", label: "Pacing", ramp: 6, ms: pacing_ms });
    }
    slices.sort_by(|a, b| b.ms.total_cmp(&a.ms));

    let measured_sum = known_sum + pacing_ms + explicit_other;
    let mut total = known_sum + pacing_ms;
    if explicit_other >= 0.005 {
        slices.push(StageSlice { key: "other", label: "Other", ramp: 7, ms: explicit_other });
        total += explicit_other;
    }
    if measured_sum > 0.0
        && let Some(rw) = ref_work
        && rw > 0.0
    {
        let unattributed = (rw - total).max(0.0);
        if unattributed >= RESIDUAL_EPS_MS {
            slices.push(StageSlice {
                key: "unattributed",
                label: "Unattributed",
                ramp: 8,
                ms: unattributed,
            });
            total += unattributed;
        }
    }
    slices.retain(|s| s.ms > 0.0);
    (slices, total)
}

/// Chooses the heavier frame detail between `held_peak` and `worst`.
pub(crate) fn pick_worst_spike(win: &WindowMetrics) -> Option<&FrameDetail> {
    match (win.held_peak.as_ref(), win.worst.as_ref()) {
        (None, b) => b,
        (a, None) => a,
        (Some(a), Some(b)) => {
            let aw = a.point.work_ms.filter(|v| v.is_finite()).unwrap_or(-1.0);
            let bw = b.point.work_ms.filter(|v| v.is_finite()).unwrap_or(-1.0);
            if bw > aw {
                Some(b)
            } else if aw > bw || a.stages.is_some() {
                Some(a)
            } else {
                Some(b)
            }
        }
    }
}

/// Resolves `(slices, total_ms, center_ms)` for `mode`.
pub(crate) fn resolve_stage_slices(
    win: &WindowMetrics,
    mode: StageMode,
) -> Option<(Vec<StageSlice>, f64, f64)> {
    match mode {
        StageMode::Spike => pick_worst_spike(win).and_then(|frame| {
            let ref_work = frame.point.work_ms.filter(|v| v.is_finite());
            let (slices, total) = extract_stage_slices(frame.stages.as_ref()?, ref_work);
            Some((slices, total, ref_work.unwrap_or(total)))
        }),
        StageMode::Avg => win.mean_stages.as_ref().map(|stages| {
            let ref_work = win.latency.mean_ms.filter(|v| v.is_finite());
            let (slices, total) = extract_stage_slices(stages, ref_work);
            let center = if total > 0.0 { total } else { ref_work.unwrap_or(0.0) };
            (slices, total, center)
        }),
    }
}

/// Computes the compact single-line stage label shown in `BottomTape` and `RightTape`.
pub(crate) fn tape_stage_summary(win: &WindowMetrics) -> TapeStageSummary {
    let is_breach = win.latency.verdict == VerdictKind::Breach;
    let mean_ms = win.latency.mean_ms.filter(|v| v.is_finite());
    let (slices, total) = win
        .mean_stages
        .as_ref()
        .map(|st| extract_stage_slices(st, mean_ms))
        .unwrap_or_else(|| (Vec::new(), 0.0));

    if is_breach && let Some(stage) = win.dominant_breach_stage {
        let grp_key = stage_to_group_key(stage);
        let grp_name = group_label(grp_key);
        if total > 0.0
            && let Some(found) = slices.iter().find(|s| s.key == grp_key && s.ms > 0.0)
        {
            let pct = ((found.ms / total) * 100.0).round() as u32;
            return TapeStageSummary {
                label: format!("{grp_name} {pct}%"),
                short_label: grp_name,
                short_pct: format!("{pct}%"),
                highlight: true,
            };
        }
        let pretty = stage_pretty_label(stage);
        return TapeStageSummary {
            label: pretty.to_owned(),
            short_label: pretty,
            short_pct: String::new(),
            highlight: true,
        };
    }

    if total > 0.0
        && let Some(top) = slices.first().filter(|s| s.ms > 0.0)
    {
        let pct = ((top.ms / total) * 100.0).round() as u32;
        return TapeStageSummary {
            label: format!("{} {pct}%", top.label),
            short_label: top.label,
            short_pct: format!("{pct}%"),
            highlight: false,
        };
    }

    TapeStageSummary {
        label: "—".to_owned(),
        short_label: "—",
        short_pct: String::new(),
        highlight: false,
    }
}

fn annulus_closed(cx: f32, cy: f32, r_in: f32, r_out: f32) -> Vec<[f32; 2]> {
    let ring: Vec<_> = (0..RING_FULL_STEPS)
        .map(|i| {
            let (s, c) = ((i as f32 / RING_FULL_STEPS as f32) * TAU - FRAC_PI_2).sin_cos();
            ([cx + r_in * c, cy + r_in * s], [cx + r_out * c, cy + r_out * s])
        })
        .collect();
    let mut pts = Vec::with_capacity(RING_FULL_STEPS * 6);
    for i in 0..RING_FULL_STEPS {
        let (i0, o0) = ring[i];
        let (i1, o1) = ring[(i + 1) % RING_FULL_STEPS];
        pts.extend_from_slice(&[i0, o0, o1, i0, o1, i1]);
    }
    pts
}

fn annulus_arc(cx: f32, cy: f32, r_in: f32, r_out: f32, a0_deg: f32, a1_deg: f32) -> Vec<[f32; 2]> {
    let sweep = (a1_deg - a0_deg).max(0.0);
    let steps = (sweep / RING_STEP_DEG).ceil().max(1.0) as usize;
    let mut pts = Vec::with_capacity(steps * 6);
    let pt = |deg: f32| {
        let (s, c) = (deg.to_radians() - FRAC_PI_2).sin_cos();
        ([cx + r_in * c, cy + r_in * s], [cx + r_out * c, cy + r_out * s])
    };
    let (mut pi, mut po) = pt(a0_deg);
    for step in 1..=steps {
        let (ci, co) = pt(a0_deg + sweep * (step as f32 / steps as f32));
        pts.extend_from_slice(&[pi, po, co, pi, co, ci]);
        pi = ci;
        po = co;
    }
    pts
}

fn build_stage_ring(
    win: &WindowMetrics,
    theme: &PerfTheme,
    w: f32,
    h: f32,
    opts: &ChartOpts,
) -> Shape {
    let s = w.min(h);
    let sw = opts.stroke_width.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(6.5).min(s * 0.5);
    let half_free = ((s - sw) * 0.5).max(0.0);
    let r = (half_free - 1.0).max(8.0f32.min(half_free));
    let (r_in, r_out) = ((r - sw * 0.5).max(0.0), r + sw * 0.5);
    if r_out <= r_in {
        return Shape::new();
    }
    let (cx, cy) = (w * 0.5, h * 0.5);

    let Some((slices, _, center_ms)) = resolve_stage_slices(win, opts.stage_mode) else {
        return Shape::new().triangles(annulus_closed(cx, cy, r_in, r_out), [theme.ring_track]);
    };
    let slice_sum: f64 = slices.iter().map(|sl| sl.ms).sum();
    let denom = if center_ms.is_finite() && center_ms > slice_sum { center_ms } else { slice_sum };
    if slices.is_empty() || denom <= 0.0 {
        return Shape::new().triangles(annulus_closed(cx, cy, r_in, r_out), [theme.ring_track]);
    }

    let kerf = if slices.len() > 1 { RING_KERF_DEG } else { 0.0 };
    let mut angle = 0.0f32;
    let mut arcs = Vec::with_capacity(slices.len());
    for sl in &slices {
        let sweep = ((sl.ms / denom) * 360.0) as f32;
        let draw = (sweep - kerf).max(0.0);
        if draw >= 0.4 {
            let col = if opts.culprit_key == Some(sl.key) {
                theme.vermilion
            } else {
                theme.stages.get(sl.ramp).copied().unwrap_or(theme.bar_calm)
            };
            let a0 = angle + kerf * 0.5;
            arcs.push((a0, a0 + draw, col, draw >= 359.5));
        }
        angle += sweep;
    }

    if arcs.len() == 1 && arcs[0].3 {
        return Shape::new().triangles(annulus_closed(cx, cy, r_in, r_out), [arcs[0].2]);
    }
    let mut shape = Shape::new().triangles(annulus_closed(cx, cy, r_in, r_out), [theme.ring_track]);
    for (a0, a1, col, _) in arcs {
        shape = shape.triangles(annulus_arc(cx, cy, r_in, r_out, a0, a1), [col]);
    }
    shape
}

