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

use std::cell::RefCell;

use rune::{LineCap, Shape, ShapeGradient};

/// Off-viewport sentinel rect (`pixel_bounds == [0; 4]`) used for inactive fixed-arity slots in
/// live bar charts so `push_shape` emits a constant instance count across frames without rendering
/// any pixels or expanding partial-damage bounds.
const OFFSCREEN_RECT: [f32; 4] = [-16_384.0, -16_384.0, 4.0, 4.0];
const OFFSCREEN_PT: [f32; 2] = [-16_384.0, -16_384.0];

use crate::ui::donut::build_stage_ring;
use crate::ui::ring::{
    LiveBar, LiveRing, PLOT_CAPACITY, PixelGrid, base_ceil_for_budget, ceil_rung_for_max,
    sanitize_budget_ms,
};
use crate::ui::snapshot::{FramePoint, PanelSnapshot};
use crate::ui::sparkline::build_memory_spark;
use crate::ui::theme::PerfTheme;

struct P995Scratch {
    pts: Vec<[f32; 2]>,
    runs: Vec<(usize, usize)>,
}

impl P995Scratch {
    const fn new() -> Self {
        Self {
            pts: Vec::new(),
            runs: Vec::new(),
        }
    }
}

thread_local! {
    // Reusable UI-thread scratch for histogram rolling-P99.5 polyline runs (bounded by PLOT_CAPACITY).
    static P995_SCRATCH: RefCell<P995Scratch> = const { RefCell::new(P995Scratch::new()) };
}

#[inline]
fn push_collinear_run_pt(pts: &mut Vec<[f32; 2]>, run_start: usize, x: f32, y: f32) {
    let n = pts.len();
    if n.saturating_sub(run_start) >= 2
        && (pts[n - 1][1] - y).abs() <= 1e-4
        && (pts[n - 2][1] - y).abs() <= 1e-4
    {
        pts[n - 1][0] = x;
    } else {
        pts.push([x, y]);
    }
}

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
        matches!(
            self,
            Self::Histogram | Self::Alloc | Self::TapeH | Self::TapeV
        )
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
        if let Some(q) = pt
            .rolling_p995
            .map(|b| b.lower_ms)
            .filter(|v| v.is_finite())
        {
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
    let sc = if scale.is_finite() && scale > 0.0 {
        scale.max(0.25)
    } else {
        1.0
    };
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
                true,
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
                true,
            )
        }
        PerfChartKind::TapeV => {
            let grid = PixelGrid::for_span(h, sc);
            let count = ring.len().min(grid.visible);
            render_tape_v_bars(
                shape,
                ring.iter_tail(count),
                count,
                grid,
                [budget, ceil],
                theme,
                [w, h],
                true,
            )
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
    let sc = if scale.is_finite() && scale > 0.0 {
        scale.max(0.25)
    } else {
        1.0
    };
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
                false,
            )
        }
        PerfChartKind::Alloc => {
            let retained = tail_slice(&snap.window.frames, PLOT_CAPACITY);
            let max_bytes = retained
                .iter()
                .filter_map(|pt| pt.ui_alloc_bytes)
                .max()
                .unwrap_or(0);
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
                false,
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
                false,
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
    fixed_arity: bool,
) -> Shape {
    let px = grid.px;
    let pad_top = (if full { 3.0f32 } else { 2.0f32 }).min(h * 0.25);
    let pad_bot = 1.0f32.min(h * 0.25);
    let plot_h = if full && h >= 14.0 {
        h - 4.0
    } else {
        (h - pad_top - pad_bot).max(1.0)
    };
    let y_zero = (pad_top + plot_h).min(h);
    let y_budget_f = pad_top + plot_h * (1.0 - budget / ceil);
    let y_budget = y_budget_f.clamp(0.0, (y_zero - px).max(0.0));
    let bar_w = grid.bar_pt;
    let inv_ceil = 1.0 / ceil;
    let cap_h = (if full { 2.0f32 } else { 1.5f32 }).min(h);
    let calm_span = (y_zero - y_budget).max(1e-3);
    let tip_span = (y_budget - pad_top).max(1e-3);
    let base_max = (y_zero - 1.0).max(y_budget);
    let tip_max = (y_budget - px).max(0.0);

    if fixed_arity {
        let min_dim = px * 0.125;
        let over_rect = if y_budget >= min_dim {
            [0.0, 0.0, w, y_budget]
        } else {
            OFFSCREEN_RECT
        };
        shape = shape.rect(over_rect, theme.chart_over);

        let slots = grid.visible.min(PLOT_CAPACITY);
        let used = count.min(slots);
        let empty_prefix = slots - used;
        let mut bars = bars;
        let mut p995_pts = [None::<[f32; 2]>; PLOT_CAPACITY];

        for (slot_idx, p995_slot) in p995_pts.iter_mut().enumerate().take(slots) {
            let bar = if slot_idx < empty_prefix {
                None
            } else {
                bars.next()
            };
            let x0 = grid.slot_pos(slot_idx, slots);
            let mut base_rect = OFFSCREEN_RECT;
            let mut base_top = theme.bar_calm_top;
            let mut tip_rect = OFFSCREEN_RECT;
            let mut tip_top = theme.vermilion_top;
            let mut cap_rect = OFFSCREEN_RECT;

            if let Some(bar) = bar {
                if let Some(ms) = bar.work_ms_pos() {
                    let y_base = (pad_top + plot_h * (1.0 - ms.min(budget) * inv_ceil))
                        .clamp(y_budget, base_max);
                    let bh = y_zero - y_base;
                    if bh >= min_dim {
                        base_rect = [x0, y_base, bar_w, bh];
                        if full {
                            let t = ((y_base - y_budget) / calm_span).clamp(0.0, 1.0);
                            base_top = theme.bar_calm_top.mix(theme.bar_calm, t);
                        }
                    }
                    // Strict geometric boundary: vermilion ONLY for frames strictly `ms > budget`.
                    if ms > budget {
                        if y_budget >= min_dim {
                            let y_top_f = pad_top + plot_h * (1.0 - ms.min(ceil) * inv_ceil);
                            if y_budget_f - y_top_f > 0.15 {
                                let y_top = y_top_f.clamp(0.0, tip_max);
                                let th = y_budget - y_top;
                                if th >= min_dim {
                                    tip_rect = [x0, y_top, bar_w, th];
                                    if full {
                                        let t = ((y_top - pad_top) / tip_span).clamp(0.0, 1.0);
                                        tip_top = theme.vermilion_top.mix(theme.vermilion, t);
                                    }
                                }
                            }
                        }
                        if ms > ceil && cap_h >= min_dim {
                            cap_rect = [x0, 0.0, bar_w, cap_h];
                        }
                    }
                }
                if full && let Some(q) = bar.p995_ms_opt() {
                    *p995_slot = Some([
                        x0 + bar_w * 0.5,
                        pad_top + plot_h * (1.0 - q.clamp(0.0, ceil) * inv_ceil),
                    ]);
                }
            }

            shape = if full {
                shape
                    .rect_gradient(base_rect, ShapeGradient::vertical(base_top, theme.bar_calm))
                    .rect_gradient(tip_rect, ShapeGradient::vertical(tip_top, theme.vermilion))
                    .rect(cap_rect, theme.vermilion)
            } else {
                shape
                    .rect(base_rect, theme.bar_calm_top)
                    .rect(tip_rect, theme.vermilion)
                    .rect(cap_rect, theme.vermilion)
            };
        }

        let line_h = hairline(px, h);
        shape = shape.rect(
            [0.0, y_budget.min(h - line_h), w, line_h],
            theme.chart_budget,
        );
        if full {
            for pair in p995_pts[..slots].windows(2) {
                let (a, b) = match (pair[0], pair[1]) {
                    (Some(a), Some(b)) => (a, b),
                    _ => (OFFSCREEN_PT, OFFSCREEN_PT),
                };
                shape = shape.line(a, b, 1.25, LineCap::Round, theme.p995);
            }
        }
        return shape;
    }

    if y_budget > 0.0 {
        shape = shape.rect([0.0, 0.0, w, y_budget], theme.chart_over);
    }

    let emit_bars = |mut shape: Shape, mut scratch: Option<&mut P995Scratch>| -> Shape {
        let mut run_start = 0usize;
        if let Some(sc) = scratch.as_deref_mut() {
            sc.pts.clear();
            sc.runs.clear();
        }

        for (i, bar) in bars.enumerate() {
            let x0 = grid.slot_pos(i, count);
            if let Some(ms) = bar.work_ms_pos() {
                let y_base = (pad_top + plot_h * (1.0 - ms.min(budget) * inv_ceil))
                    .clamp(y_budget, base_max);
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
            if let Some(sc) = scratch.as_deref_mut() {
                if let Some(q) = bar.p995_ms_opt() {
                    push_collinear_run_pt(
                        &mut sc.pts,
                        run_start,
                        x0 + bar_w * 0.5,
                        pad_top + plot_h * (1.0 - q.clamp(0.0, ceil) * inv_ceil),
                    );
                } else if sc.pts.len().saturating_sub(run_start) >= 2 {
                    sc.runs.push((run_start, sc.pts.len()));
                    run_start = sc.pts.len();
                } else {
                    sc.pts.truncate(run_start);
                }
            }
        }

        let line_h = hairline(px, h);
        shape = shape.rect(
            [0.0, y_budget.min(h - line_h), w, line_h],
            theme.chart_budget,
        );
        if let Some(sc) = scratch {
            if sc.pts.len().saturating_sub(run_start) >= 2 {
                sc.runs.push((run_start, sc.pts.len()));
            }
            for &(start, end) in &sc.runs {
                shape = shape.stroke(&sc.pts[start..end], 1.25, theme.p995);
            }
        }
        shape
    };

    if full {
        P995_SCRATCH.with_borrow_mut(|scratch| emit_bars(shape, Some(scratch)))
    } else {
        emit_bars(shape, None)
    }
}

#[allow(clippy::too_many_arguments)]
fn render_alloc_bars(
    mut shape: Shape,
    bars: impl Iterator<Item = LiveBar>,
    count: usize,
    max_bytes: u64,
    grid: PixelGrid,
    theme: &PerfTheme,
    h: f32,
    fixed_arity: bool,
) -> Shape {
    let pad = 1.0f32.min(h * 0.25);
    let plot_h = (h - pad * 2.0).max(1.0);
    let y_zero = (h - pad).max(1.0);
    let min_bar = 1.0f32.min(plot_h);

    if fixed_arity {
        let slots = grid.visible.min(PLOT_CAPACITY);
        let used = count.min(slots);
        let empty_prefix = slots - used;
        let inv_max = if max_bytes > 0 {
            plot_h / (max_bytes as f32)
        } else {
            0.0
        };
        let mut bars = bars;
        for slot_idx in 0..slots {
            let bar = if slot_idx < empty_prefix {
                None
            } else {
                bars.next()
            };
            let rect = if max_bytes > 0
                && let Some(b) = bar.and_then(|bar| bar.alloc_bytes).filter(|&b| b > 0)
            {
                let bh = ((b as f32) * inv_max).clamp(min_bar, y_zero);
                [
                    grid.slot_pos(slot_idx, slots),
                    (y_zero - bh).max(0.0),
                    grid.bar_pt,
                    bh,
                ]
            } else {
                OFFSCREEN_RECT
            };
            shape = shape.rect(rect, theme.chart_alloc);
        }
        return shape;
    }

    if max_bytes == 0 || count == 0 {
        return shape;
    }
    let inv_max = plot_h / (max_bytes as f32);

    for (i, bar) in bars.enumerate() {
        if let Some(b) = bar.alloc_bytes.filter(|&b| b > 0) {
            let bh = ((b as f32) * inv_max).clamp(min_bar, y_zero);
            shape = shape.rect(
                [
                    grid.slot_pos(i, count),
                    (y_zero - bh).max(0.0),
                    grid.bar_pt,
                    bh,
                ],
                theme.chart_alloc,
            );
        }
    }
    shape
}

#[allow(clippy::too_many_arguments)]
fn render_tape_v_bars(
    mut shape: Shape,
    bars: impl Iterator<Item = LiveBar>,
    count: usize,
    grid: PixelGrid,
    [budget, ceil]: [f32; 2],
    theme: &PerfTheme,
    [w, h]: [f32; 2],
    fixed_arity: bool,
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
    let bar_h = grid.bar_pt;
    let inv_ceil = plot_w / ceil;
    let base_min = (pad_left + 1.0).min(x_tip_start);
    let tip_min = (x_tip_start + px).min(w);
    // The over-ceiling cap width is the same for every bar: worked out once, not per bar.
    let cap_w = match (w - x_tip_start).clamp(0.0, 1.75) {
        cw if cw > 0.0 => cw,
        _ => 1.75f32.min(w),
    };

    if fixed_arity {
        let min_dim = px * 0.125;
        let over_rect = if w - x_tip_start >= min_dim {
            [x_tip_start, 0.0, w - x_tip_start, h]
        } else {
            OFFSCREEN_RECT
        };
        shape = shape.rect(over_rect, theme.chart_over);

        let slots = grid.visible.min(PLOT_CAPACITY);
        let used = count.min(slots);
        let empty_prefix = slots - used;
        let mut bars = bars;
        for slot_idx in 0..slots {
            let bar = if slot_idx < empty_prefix {
                None
            } else {
                bars.next()
            };
            let mut base_rect = OFFSCREEN_RECT;
            let mut tip_rect = OFFSCREEN_RECT;
            let mut cap_rect = OFFSCREEN_RECT;
            if let Some(ms) = bar.and_then(LiveBar::work_ms_pos) {
                let y0 = grid.slot_pos(slot_idx, slots);
                let base_end = (pad_left + ms.min(budget) * inv_ceil).clamp(base_min, x_tip_start);
                if base_end - pad_left >= min_dim {
                    base_rect = [pad_left, y0, base_end - pad_left, bar_h];
                }
                if ms > budget {
                    if x_tip_start < w {
                        let x_end_f = pad_left + ms.min(ceil) * inv_ceil;
                        if x_end_f - x_budget_f > 0.15 {
                            let tip_end = x_end_f.clamp(tip_min, w);
                            if tip_end - x_tip_start >= min_dim {
                                tip_rect = [x_tip_start, y0, tip_end - x_tip_start, bar_h];
                            }
                        }
                    }
                    if ms > ceil && cap_w >= min_dim {
                        cap_rect = [w - cap_w, y0, cap_w, bar_h];
                    }
                }
            }
            shape = shape
                .rect(base_rect, theme.bar_calm_top)
                .rect(tip_rect, theme.vermilion)
                .rect(cap_rect, theme.vermilion);
        }
        return shape.rect([x_budget, 0.0, line_w, h], theme.chart_budget);
    }

    if x_tip_start < w {
        shape = shape.rect([x_tip_start, 0.0, w - x_tip_start, h], theme.chart_over);
    }

    for (i, bar) in bars.enumerate() {
        let Some(ms) = bar.work_ms_pos() else {
            continue;
        };
        let y0 = grid.slot_pos(i, count);
        let base_end = (pad_left + ms.min(budget) * inv_ceil).clamp(base_min, x_tip_start);
        if base_end > pad_left {
            shape = shape.rect(
                [pad_left, y0, base_end - pad_left, bar_h],
                theme.bar_calm_top,
            );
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
                shape = shape.rect([w - cap_w, y0, cap_w, bar_h], theme.vermilion);
            }
        }
    }

    shape.rect([x_budget, 0.0, line_w, h], theme.chart_budget)
}

#[cfg(test)]
#[path = "charts_tests.rs"]
mod tests;
