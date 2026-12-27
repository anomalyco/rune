//! Budget Waterfall greedy multi-culprit analysis and GPU/CPU vector shape primitives.

use rune::{Color, LineCap, Shape};

use crate::ui::charts::{StageMode, hairline};
use crate::ui::donut::pick_worst_spike;
use crate::ui::snapshot::{StageBreakdown, WindowMetrics};

/// Canonical chronological waterfall stage keys matching [`StageBreakdown::group_ms`].
pub(crate) const WATERFALL_STAGE_KEYS: [&str; 6] =
    ["host", "view", "layout", "text", "paint", "encodeSubmit"];

/// Display labels for the 6 fixed chronological Budget Waterfall rows.
pub(crate) const WATERFALL_STAGE_LABELS: [&str; 6] =
    ["Runtime", "View", "Layout", "Text", "Paint", "Encode"];

/// Near-tie fairness multiplier: any stage at least 85% as large as the smallest greedy culprit
/// is highlighted alongside it so tied culprits receive equal attribution.
pub(crate) const CULPRIT_NEAR_TIE_RATIO: f64 = 0.85;

/// Minimum residual unattributed duration (ms) before showing the hatched Unattributed slot.
pub(crate) const UNATTRIBUTED_MIN_MS: f64 = 0.05;

/// Floating-point tolerance (ms) guarding binary64 rounding edges at budget and near-tie bounds.
const FLOAT_EPS: f64 = 1e-6;

/// Greedy minimum culprit set + 85% near-tie fairness rule across the 6 chronological stages plus
/// slot `6` (`Unattributed` when `unattr_ms >= 0.05 ms`).
///
/// - When `total <= budget_ms + 1e-6`, returns `[false; 7]` (zero red).
/// - When `total > budget_ms + 1e-6`, sorts non-zero slots descending (chronological tie-break),
///   removes largest-first until `remaining <= budget_ms + 1e-6`, records `cutoff`, and also
///   highlights any remaining slot with `ms + 1e-6 >= cutoff * 0.85`.
pub(crate) fn waterfall_culprit_mask(
    stages: [f64; 6],
    unattr_ms: f64,
    budget_ms: f64,
) -> [bool; 7] {
    let mut slots = [0.0f64; 7];
    for (dst, src) in slots[..6].iter_mut().zip(stages) {
        *dst = if src.is_finite() && src > 0.0 {
            src
        } else {
            0.0
        };
    }
    slots[6] = if unattr_ms.is_finite() && unattr_ms >= UNATTRIBUTED_MIN_MS - FLOAT_EPS {
        unattr_ms
    } else {
        0.0
    };
    let total: f64 = slots.iter().sum();
    let mut mask = [false; 7];
    if !(budget_ms.is_finite() && budget_ms > 0.0) || total <= budget_ms + FLOAT_EPS {
        return mask;
    }

    let mut order: [(usize, f64); 7] = core::array::from_fn(|i| (i, slots[i]));
    order.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut remaining = total;
    let mut cutoff = 0.0f64;
    for &(idx, ms) in &order {
        if ms <= 0.0 {
            break;
        }
        mask[idx] = true;
        remaining -= ms;
        cutoff = ms;
        if remaining <= budget_ms + FLOAT_EPS {
            break;
        }
    }
    if cutoff > 0.0 {
        let tie_floor = cutoff * CULPRIT_NEAR_TIE_RATIO;
        for &(idx, ms) in &order {
            if ms <= 0.0 {
                break;
            }
            if !mask[idx] && ms + FLOAT_EPS >= tie_floor {
                mask[idx] = true;
            }
        }
    }
    mask
}

/// Resolved chronological waterfall model for either `Avg` or `Spike` mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WaterfallData {
    pub stages: [f64; 6],
    pub unattr_ms: f64,
    pub total_ms: f64,
    pub budget_ms: f64,
    pub budget_pct: u32,
    pub culprit_mask: [bool; 7],
    pub has_data: bool,
}

impl WaterfallData {
    /// Returns `true` when at least one stage or residual slot is flagged as a budget culprit.
    #[inline]
    pub(crate) fn has_culprits(&self) -> bool {
        self.culprit_mask.iter().any(|&c| c)
    }

    /// Horizontal waterfall axis upper bound in milliseconds.
    #[inline]
    pub(crate) fn scale_max(&self) -> f64 {
        (self.budget_ms * 1.15).max(self.total_ms * 1.04).max(0.1)
    }

    /// Exact normalized `[0.0, 1.0]` position of the vertical dashed budget hairline.
    #[inline]
    pub(crate) fn budget_line_frac(&self) -> f32 {
        let f = (self.budget_ms / self.scale_max()) as f32;
        if f.is_finite() {
            f.clamp(0.0, 1.0)
        } else {
            0.5
        }
    }

    /// Clamped `[0.08, 0.92]` position for the axis `"{vsync:.1} ms"` text label so extreme spikes
    /// keep the label readable while the vertical hairline stays at exact `budget_line_frac`.
    #[inline]
    pub(crate) fn budget_label_frac(&self) -> f32 {
        self.budget_line_frac().clamp(0.08, 0.92)
    }

    /// Culprit labels ordered descending by duration (chronological tie-break).
    pub(crate) fn culprit_names(&self) -> Vec<&'static str> {
        let mut pairs: [(usize, f64); 7] = core::array::from_fn(|i| {
            let ms = if i < 6 {
                self.stages[i]
            } else {
                self.unattr_ms
            };
            (i, ms)
        });
        pairs.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        pairs
            .into_iter()
            .filter(|&(i, _)| self.culprit_mask[i])
            .map(|(i, _)| {
                if i < 6 {
                    WATERFALL_STAGE_LABELS[i]
                } else {
                    "Unattributed"
                }
            })
            .collect()
    }

    /// Concise culprit tag for `BottomTape` / `RightTape` (`"View"`, `"Paint + Encode"`, `"View +2"`).
    pub(crate) fn tape_culprit_tag(&self, compact: bool) -> Option<String> {
        let names = self.culprit_names();
        match names.len() {
            0 => None,
            1 => Some(names[0].to_owned()),
            2 if !compact => Some(format!("{} + {}", names[0], names[1])),
            n => Some(format!("{} +{}", names[0], n - 1)),
        }
    }

    /// Returns `true` when the frame exceeds budget and `stage` belongs to a culprit stage or
    /// `duration_ms` alone consumes at least 25% of the vsync budget.
    #[inline]
    pub(crate) fn is_span_hot(&self, stage: Option<&str>, duration_ms: f64) -> bool {
        if !self.has_culprits() {
            return false;
        }
        let stage_hit = stage_name_to_waterfall_idx(stage).is_some_and(|i| self.culprit_mask[i]);
        stage_hit || (duration_ms.is_finite() && duration_ms >= self.budget_ms * 0.25)
    }
}

/// Maps a raw stage wire name or group key onto one of the 6 chronological waterfall rows.
#[inline]
pub(crate) fn stage_name_to_waterfall_idx(stage: Option<&str>) -> Option<usize> {
    match stage? {
        "host" | "runtime" | "redraw" | "input" | "motion" | "a11y" | "poll" => Some(0),
        "view" | "commit" => Some(1),
        "layout" | "apply" => Some(2),
        "text" | "glyph_atlas" | "text_warm" | "system_font_fallback" => Some(3),
        "paint" | "occlude" | "layers" => Some(4),
        "encode" | "submit" | "upload" | "damage" | "encodeSubmit" => Some(5),
        _ => None,
    }
}

fn from_breakdown(
    stages_opt: Option<&StageBreakdown>,
    ref_work_ms: Option<f64>,
    budget_ms: f64,
) -> WaterfallData {
    let budget = if budget_ms.is_finite() && budget_ms > 0.0 {
        budget_ms
    } else {
        5.0
    };
    let Some(bd) = stages_opt else {
        return WaterfallData {
            stages: [0.0; 6],
            unattr_ms: 0.0,
            total_ms: 0.0,
            budget_ms: budget,
            budget_pct: 0,
            culprit_mask: [false; 7],
            has_data: false,
        };
    };
    let mut stages = [0.0f64; 6];
    let mut known_sum = 0.0f64;
    for (dst, key) in stages.iter_mut().zip(WATERFALL_STAGE_KEYS) {
        let v = bd.group_lookup(key);
        *dst = v;
        known_sum += v;
    }
    let explicit_other = bd.group_lookup("other");
    let ref_work = ref_work_ms.filter(|v| v.is_finite() && *v > 0.0);
    let raw_unattr = if known_sum + explicit_other > 0.0 {
        match ref_work {
            Some(rw) => (rw - known_sum).max(explicit_other).max(0.0),
            None => explicit_other,
        }
    } else {
        0.0
    };
    let unattr_ms = if raw_unattr >= UNATTRIBUTED_MIN_MS - FLOAT_EPS {
        raw_unattr
    } else {
        0.0
    };
    let total_ms = known_sum + unattr_ms;
    let has_data = total_ms > 0.0;
    let budget_pct = if has_data {
        ((total_ms / budget) * 100.0).round().max(0.0) as u32
    } else {
        0
    };
    let culprit_mask = waterfall_culprit_mask(stages, unattr_ms, budget);
    WaterfallData {
        stages,
        unattr_ms,
        total_ms,
        budget_ms: budget,
        budget_pct,
        culprit_mask,
        has_data,
    }
}

/// Resolves chronological Budget Waterfall data for `mode` against `budget_ms`.
pub(crate) fn resolve_waterfall(
    win: &WindowMetrics,
    mode: StageMode,
    budget_ms: f64,
) -> WaterfallData {
    match mode {
        StageMode::Avg => from_breakdown(win.mean_stages.as_ref(), win.latency.mean_ms, budget_ms),
        StageMode::Spike => match pick_worst_spike(win) {
            Some(frame) => from_breakdown(frame.stages.as_ref(), frame.point.work_ms, budget_ms),
            None => from_breakdown(None, None, budget_ms),
        },
    }
}

/// Hard cap on generated diagonal hatch stripes or dashed-hairline segments per vector shape.
///
/// Matches the 2,048-segment cap used by `rune-kit-core` (`MAX_DASHES`) and `rune-text-raster`
/// (`MAX_DASH_SEGMENTS`) so large finite rect dimensions cannot stall in `f32` ULP loops or OOM.
pub(crate) const MAX_DASHES: usize = 2048;

/// Computes `(count, eff_pitch, eff_dash)` in `f64` for a dashed span covering `[start, end)`,
/// widening pitch (and dash proportionally) when `span / pitch` exceeds [`MAX_DASHES`].
#[inline]
pub(crate) fn bounded_dash_plan(start: f32, end: f32, dash: f32, pitch: f32) -> (usize, f64, f64) {
    let span = f64::from(end) - f64::from(start);
    let base_pitch = f64::from(pitch);
    let base_dash = f64::from(dash);
    if !(span.is_finite()
        && span > 0.0
        && base_pitch.is_finite()
        && base_pitch > 0.0
        && base_dash.is_finite()
        && base_dash > 0.0)
    {
        return (0, 0.0, 0.0);
    }
    let raw_count = (span / base_pitch).ceil();
    if raw_count.is_finite() && raw_count <= MAX_DASHES as f64 {
        (raw_count as usize, base_pitch, base_dash)
    } else {
        let eff_pitch = span / (MAX_DASHES as f64);
        let eff_dash = eff_pitch * (base_dash / base_pitch);
        (MAX_DASHES, eff_pitch, eff_dash)
    }
}

/// Number of horizontal budget dashes emitted for a full histogram of width `w` at pixel size `px`.
#[inline]
pub(crate) fn budget_dash_count(w: f32, px: f32) -> usize {
    let span = (f64::from(w) - f64::from(px) * 0.125).max(0.0);
    if !span.is_finite() {
        return 1;
    }
    ((span / 7.0).floor().min((MAX_DASHES - 1) as f64) as usize) + 1
}

/// Draws a rounded rectangle filled with `bg` and analytically clipped 45-degree diagonal stripes
/// inset by stroke half-thickness against all four edges and rounded corners so strokes never bleed.
pub(crate) fn push_hatch_rect(
    mut shape: Shape,
    rect: [f32; 4],
    radius: f32,
    bg: Color,
    stroke: Color,
    step: f32,
) -> Shape {
    const STROKE_W: f32 = 0.9;
    const HALF_W: f32 = STROKE_W * 0.5;
    let [x0, y0, w, h] = rect;
    if !(x0.is_finite()
        && y0.is_finite()
        && w.is_finite()
        && h.is_finite()
        && step.is_finite()
        && w > 0.0
        && h > 0.0)
    {
        return shape;
    }
    let r = if radius.is_finite() {
        radius.clamp(0.0, 0.5 * w.min(h))
    } else {
        0.0
    };
    shape = shape.rounded_rect(rect, r, bg);
    let half_w = f64::from(HALF_W);
    let (iw, ih) = (f64::from(w) - 2.0 * half_w, f64::from(h) - 2.0 * half_w);
    if iw <= 0.0 || ih <= 0.0 {
        return shape;
    }
    let rc = (f64::from(r) - half_w).max(0.0);
    let rc2 = rc * rc;
    let span = iw + 2.0 * ih;
    let base_step = f64::from(step.max(2.0));
    let raw_count = (span / base_step).ceil();
    let (count, eff_step) = if raw_count.is_finite() && raw_count <= MAX_DASHES as f64 {
        (raw_count as usize, base_step)
    } else {
        (MAX_DASHES, span / (MAX_DASHES as f64))
    };
    let (x0_64, y0_64, h_64) = (f64::from(x0), f64::from(y0), f64::from(h));
    let limit = iw + ih;
    for idx in 0..count {
        let s = -ih + (idx as f64) * eff_step;
        if s >= limit {
            break;
        }
        let mut t0 = (-s).max(0.0);
        let mut t1 = (iw - s).min(ih);
        let mut skip = false;
        if rc > 0.0 {
            if s.abs() < rc {
                let disc = 0.5 * (rc2 - 0.5 * s * s);
                if disc <= 0.0 {
                    skip = true;
                } else {
                    t0 = t0.max(rc - 0.5 * s - disc.sqrt());
                }
            }
            let s_tr = (iw - ih) - s;
            if !skip && s_tr.abs() < rc {
                let disc = 0.5 * (rc2 - 0.5 * s_tr * s_tr);
                if disc <= 0.0 {
                    skip = true;
                } else {
                    t1 = t1.min((ih - rc) + 0.5 * s_tr + disc.sqrt());
                }
            }
            if !skip && s < rc - ih {
                let p = s + ih - 2.0 * rc;
                let disc = 0.5 * (rc2 - 0.5 * p * p);
                if disc <= 0.0 {
                    skip = true;
                } else {
                    let mid = 0.5 * (ih - s);
                    let delta = disc.sqrt();
                    t0 = t0.max(mid - delta);
                    t1 = t1.min(mid + delta);
                }
            }
            if !skip && s > iw - rc {
                let q = s - (iw - 2.0 * rc);
                let disc = 0.5 * (rc2 - 0.5 * q * q);
                if disc <= 0.0 {
                    skip = true;
                } else {
                    let mid = 0.5 * (iw - s);
                    let delta = disc.sqrt();
                    t0 = t0.max(mid - delta);
                    t1 = t1.min(mid + delta);
                }
            }
        }
        if !skip && t1 > t0 + 0.1 {
            let p0 = [
                (x0_64 + half_w + s + t0) as f32,
                (y0_64 + h_64 - half_w - t0) as f32,
            ];
            let p1 = [
                (x0_64 + half_w + s + t1) as f32,
                (y0_64 + h_64 - half_w - t1) as f32,
            ];
            if p0[0].is_finite() && p0[1].is_finite() && p1[0].is_finite() && p1[1].is_finite() {
                shape = shape.segment(p0, p1, STROKE_W, LineCap::Butt, stroke);
            }
        }
    }
    shape
}

/// Draws one horizontal sequential waterfall segment inside a track of `size`.
pub(crate) fn build_waterfall_segment_shape(
    shape: Shape,
    size: [f32; 2],
    left_frac: f32,
    width_frac: f32,
    fill: Color,
) -> Shape {
    let [w, h] = size;
    if !(w.is_finite()
        && h.is_finite()
        && left_frac.is_finite()
        && width_frac.is_finite()
        && w >= 1.0
        && h >= 1.0
        && width_frac > 0.0)
    {
        return shape;
    }
    let x0 = (left_frac.clamp(0.0, 1.0) * w).clamp(0.0, (w - 1.5).max(0.0));
    let avail = (w - x0).clamp(0.0, w);
    let seg_w = (width_frac.clamp(0.0, 1.0) * w).clamp(2.0f32.min(avail), avail);
    if seg_w <= 0.0 {
        return shape;
    }
    let radius = (h * 0.5).min(2.0);
    shape.rounded_rect([x0, 0.0, seg_w, h], radius, fill)
}

/// Draws a 45-degree hatched horizontal waterfall segment for residual `Unattributed` work.
pub(crate) fn build_waterfall_hatch_shape(
    shape: Shape,
    size: [f32; 2],
    left_frac: f32,
    width_frac: f32,
    bg: Color,
    stroke: Color,
) -> Shape {
    let [w, h] = size;
    if !(w.is_finite()
        && h.is_finite()
        && left_frac.is_finite()
        && width_frac.is_finite()
        && w >= 1.0
        && h >= 1.0
        && width_frac > 0.0)
    {
        return shape;
    }
    let x0 = (left_frac.clamp(0.0, 1.0) * w).clamp(0.0, (w - 1.5).max(0.0));
    let avail = (w - x0).clamp(0.0, w);
    let seg_w = (width_frac.clamp(0.0, 1.0) * w).clamp(2.0f32.min(avail), avail);
    if seg_w <= 0.0 {
        return shape;
    }
    let radius = (h * 0.5).min(2.0);
    push_hatch_rect(shape, [x0, 0.0, seg_w, h], radius, bg, stroke, 4.2)
}

/// Draws ONE continuous vertical dashed vsync hairline spanning all waterfall tracks at `budget_frac`.
pub(crate) fn build_budget_hairline_shape(
    mut shape: Shape,
    size: [f32; 2],
    scale: f32,
    budget_frac: f32,
    color: Color,
) -> Shape {
    let [w, h] = size;
    if !(w.is_finite() && h.is_finite() && budget_frac.is_finite() && w >= 1.0 && h >= 1.0) {
        return shape;
    }
    let sc = if scale.is_finite() && scale > 0.0 {
        scale.max(0.25)
    } else {
        1.0
    };
    let line_w = hairline(1.0 / sc, w).max(1.0);
    let x = (budget_frac.clamp(0.0, 1.0) * w).clamp(0.0, (w - line_w).max(0.0));
    let (count, eff_pitch, eff_dash) = bounded_dash_plan(0.0, h, 3.0, 6.0);
    let h64 = f64::from(h);
    for idx in 0..count {
        let y64 = (idx as f64) * eff_pitch;
        let dh = eff_dash.min(h64 - y64) as f32;
        let y = y64 as f32;
        if y.is_finite() && dh.is_finite() && dh > 0.0 {
            shape = shape.rect([x, y, line_w, dh], color);
        }
    }
    shape
}

/// Draws a tiny 45-degree hatched square legend swatch (`4.5 × 4.5 pt`) for `Native` memory.
pub(crate) fn build_hatch_swatch_shape(size: [f32; 2], bg: Color, stroke: Color) -> Shape {
    push_hatch_rect(
        Shape::new(),
        [0.0, 0.0, size[0], size[1]],
        1.0,
        bg,
        stroke,
        2.5,
    )
}
