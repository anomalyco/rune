//! Pure frame quantization, cursor-anchored horizontal zoom math, adaptive ruler tick generation,
//! and zoom-invariant screen-space snapping.

use super::types::{Frame, FrameDelta, SnapMatch, SnapSource, sanitize_fps_rate};

/// Minimum pixel spacing between adjacent minor ruler ticks.
const MIN_MINOR_TICK_PX: f64 = 10.0;

/// Minimum pixel spacing between adjacent major (labelled) ruler ticks.
const MIN_MAJOR_TICK_PX: f64 = 72.0;

/// Hard upper bound on generated ticks per paint pass to prevent pathological loops.
const MAX_RULER_TICKS: usize = 512;

/// Quantizes a continuous fractional timeline coordinate to a whole non-negative [`Frame`].
#[inline]
pub fn quantize_frame(frame: f64) -> Frame {
    if frame.is_nan() || frame <= 0.0 {
        return 0;
    }
    let rounded = frame.round();
    if rounded >= (i64::MAX as f64) {
        i64::MAX
    } else {
        rounded as Frame
    }
}

/// Quantizes a continuous fractional frame delta to a signed whole [`FrameDelta`].
#[inline]
pub fn quantize_delta(delta: f64) -> FrameDelta {
    if !delta.is_finite() {
        return 0;
    }
    let rounded = delta.round();
    if rounded >= (i64::MAX as f64) {
        i64::MAX
    } else if rounded <= (i64::MIN as f64) {
        i64::MIN
    } else {
        rounded as FrameDelta
    }
}

/// Converts a timeline frame coordinate to a lane-local horizontal position in logical points.
#[inline]
pub fn frame_to_x(frame: f64, scroll_frame: f64, px_per_frame: f64) -> f32 {
    if !frame.is_finite() || !scroll_frame.is_finite() || !px_per_frame.is_finite() {
        return 0.0;
    }
    ((frame - scroll_frame) * px_per_frame) as f32
}

/// Converts a lane-local horizontal position in logical points to a continuous frame coordinate.
#[inline]
pub fn x_to_frame_f64(x: f32, scroll_frame: f64, px_per_frame: f64) -> f64 {
    const MAX_FRAME: f64 = i64::MAX as f64;
    if !x.is_finite()
        || !scroll_frame.is_finite()
        || !px_per_frame.is_finite()
        || px_per_frame <= 0.0
    {
        return if scroll_frame.is_finite() { scroll_frame.clamp(0.0, MAX_FRAME) } else { 0.0 };
    }
    let frame = scroll_frame + f64::from(x) / px_per_frame;
    if frame.is_nan() || frame <= 0.0 { 0.0 } else { frame.min(MAX_FRAME) }
}

/// Converts a lane-local horizontal position in logical points to a quantized whole [`Frame`].
#[inline]
pub fn x_to_frame(x: f32, scroll_frame: f64, px_per_frame: f64) -> Frame {
    quantize_frame(x_to_frame_f64(x, scroll_frame, px_per_frame))
}

/// Computes the inclusive `[start_frame, end_frame]` range visible in a lane viewport of
/// `viewport_width` points plus horizontal `overscan_px` on each side.
pub fn visible_frame_range(
    scroll_frame: f64,
    px_per_frame: f64,
    viewport_width: f32,
    overscan_px: f32,
) -> (Frame, Frame) {
    if !scroll_frame.is_finite()
        || !px_per_frame.is_finite()
        || px_per_frame <= 0.0
        || !viewport_width.is_finite()
    {
        return (0, 0);
    }
    let w = f64::from(viewport_width.max(0.0));
    let pad = if overscan_px.is_finite() { f64::from(overscan_px.max(0.0)) } else { 0.0 };
    let left_f = (scroll_frame - pad / px_per_frame).floor();
    let right_f = (scroll_frame + (w + pad) / px_per_frame).ceil();
    let start = if left_f.is_nan() || left_f <= 0.0 {
        0
    } else if left_f >= (i64::MAX as f64) {
        i64::MAX
    } else {
        left_f as Frame
    };
    let end = if right_f.is_nan() || right_f <= 0.0 {
        start
    } else if right_f >= (i64::MAX as f64) {
        i64::MAX
    } else {
        (right_f as Frame).max(start)
    };
    (start, end)
}

/// Zooms horizontally by `factor` while keeping the frame under lane-local `anchor_x` fixed.
///
/// Returns `(next_scroll_frame, next_px_per_frame)`. When the resulting `next_scroll_frame` is not
/// clamped against frame `0`, `frame_to_x(anchor_frame, next_scroll, next_ppf)` equals `anchor_x`.
pub fn zoom_around_x(
    scroll_frame: f64,
    px_per_frame: f64,
    factor: f64,
    anchor_x: f32,
    min_px_per_frame: f64,
    max_px_per_frame: f64,
) -> (f64, f64) {
    let min_ppf = if min_px_per_frame.is_finite() && min_px_per_frame > 0.0 {
        min_px_per_frame
    } else {
        0.01
    };
    let max_ppf = if max_px_per_frame.is_finite() && max_px_per_frame >= min_ppf {
        max_px_per_frame
    } else {
        min_ppf
    };
    let cur_ppf = if px_per_frame.is_finite() && px_per_frame > 0.0 {
        px_per_frame.clamp(min_ppf, max_ppf)
    } else {
        min_ppf
    };
    let cur_scroll = if scroll_frame.is_finite() { scroll_frame.max(0.0) } else { 0.0 };
    if !factor.is_finite() || factor <= 0.0 {
        return (cur_scroll, cur_ppf);
    }
    let ax = if anchor_x.is_finite() { f64::from(anchor_x) } else { 0.0 };
    let anchor_frame = cur_scroll + ax / cur_ppf;
    let next_ppf = (cur_ppf * factor).clamp(min_ppf, max_ppf);
    let next_scroll = (anchor_frame - ax / next_ppf).max(0.0);
    (next_scroll, next_ppf)
}

/// One visible ruler tick mark generated for the current viewport and zoom scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RulerTick {
    pub frame: Frame,
    pub x: f32,
    pub major: bool,
}

/// Chooses the whole-frame stride between adjacent major ruler ticks so major labels never collide.
pub fn ruler_major_step_frames(px_per_frame: f64, fps: f64) -> Frame {
    if !px_per_frame.is_finite() || px_per_frame <= 0.0 {
        return 1;
    }
    let rate = sanitize_fps_rate(fps);
    let candidates: [Frame; 18] = [
        1,
        2,
        5,
        10,
        rate / 2,
        rate,
        rate.saturating_mul(2),
        rate.saturating_mul(5),
        rate.saturating_mul(10),
        rate.saturating_mul(15),
        rate.saturating_mul(30),
        rate.saturating_mul(60),
        rate.saturating_mul(120),
        rate.saturating_mul(300),
        rate.saturating_mul(600),
        rate.saturating_mul(1800),
        rate.saturating_mul(3600),
        rate.saturating_mul(7200),
    ];
    for step in candidates {
        let step = step.max(1);
        if (step as f64) * px_per_frame >= MIN_MAJOR_TICK_PX {
            return step;
        }
    }
    let needed = (MIN_MAJOR_TICK_PX / px_per_frame).ceil().max(1.0);
    let base = rate.saturating_mul(3600).max(1) as f64;
    let mult = (needed / base).ceil().max(1.0);
    let product = mult * base;
    if !product.is_finite() || product >= (i64::MAX as f64) {
        i64::MAX
    } else {
        (product as Frame).max(1)
    }
}

/// Chooses a clean whole-frame minor tick stride dividing `major_step` where possible.
pub fn ruler_minor_step_frames(major_step: Frame, px_per_frame: f64) -> Frame {
    if major_step <= 1 || !px_per_frame.is_finite() || px_per_frame <= 0.0 {
        return major_step.max(1);
    }
    let divisors = [10, 8, 6, 5, 4, 3, 2];
    for d in divisors {
        if major_step % d == 0 {
            let sub = major_step / d;
            if (sub as f64) * px_per_frame >= MIN_MINOR_TICK_PX {
                return sub;
            }
        }
    }
    let min_frames = (MIN_MINOR_TICK_PX / px_per_frame).ceil().max(1.0) as Frame;
    if min_frames < major_step { min_frames } else { major_step }
}

/// Generates only the visible ruler ticks inside `[0.0, viewport_width]` at the current zoom.
///
/// The tick count is bounded by viewport width regardless of total timeline length.
pub fn compute_ruler_ticks(
    scroll_frame: f64,
    px_per_frame: f64,
    viewport_width: f32,
    fps: f64,
) -> Vec<RulerTick> {
    if !px_per_frame.is_finite()
        || px_per_frame <= 0.0
        || !viewport_width.is_finite()
        || viewport_width <= 0.0
    {
        return Vec::new();
    }
    let major_step = ruler_major_step_frames(px_per_frame, fps).max(1);
    let minor_step = ruler_minor_step_frames(major_step, px_per_frame).max(1);
    let (vis_start, vis_end) = visible_frame_range(scroll_frame, px_per_frame, viewport_width, 2.0);
    let first = (vis_start / minor_step).saturating_mul(minor_step);
    let est = if vis_end >= first {
        usize::try_from(vis_end.saturating_sub(first) / minor_step)
            .unwrap_or(MAX_RULER_TICKS)
            .saturating_add(1)
            .min(MAX_RULER_TICKS)
    } else {
        0
    };
    let mut ticks = Vec::with_capacity(est);
    let mut frame = first;
    while frame <= vis_end && ticks.len() < MAX_RULER_TICKS {
        let x = frame_to_x(frame as f64, scroll_frame, px_per_frame);
        if x >= -2.0 && x <= viewport_width + 2.0 {
            ticks.push(RulerTick { frame, x, major: frame % major_step == 0 });
        }
        match frame.checked_add(minor_step) {
            Some(next) if next > frame => frame = next,
            _ => break,
        }
    }
    ticks
}

/// One candidate whole-frame snap target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapCandidate {
    pub frame: Frame,
    pub source: SnapSource,
}

/// Finds the closest screen-space snap match within `threshold_px` for one or more dragged edges.
///
/// Each entry in `edges` is `(raw_edge_frame_f64, original_edge_frame)`. If `edges` matches a
/// candidate at `candidate.frame`, the returned snapped delta is `candidate.frame - original_edge_frame`.
/// Screen distance is evaluated strictly as `|candidate.frame - raw_edge_frame_f64| * px_per_frame`,
/// making the snap radius invariant in pixels across all zoom levels.
///
/// Passing `alt_bypass = true` immediately disables snapping and returns `None`.
pub fn find_best_snap(
    edges: &[(f64, Frame)],
    candidates: &[SnapCandidate],
    px_per_frame: f64,
    threshold_px: f32,
    alt_bypass: bool,
) -> Option<(FrameDelta, SnapMatch)> {
    if alt_bypass
        || !threshold_px.is_finite()
        || threshold_px <= 0.0
        || !px_per_frame.is_finite()
        || px_per_frame <= 0.0
        || edges.is_empty()
        || candidates.is_empty()
    {
        return None;
    }

    let limit = f64::from(threshold_px);
    let mut best: Option<(f64, FrameDelta, SnapMatch)> = None;

    for &(raw_edge, orig_edge) in edges {
        if !raw_edge.is_finite() {
            continue;
        }
        for cand in candidates {
            let dist_px = ((cand.frame as f64) - raw_edge).abs() * px_per_frame;
            if dist_px <= limit {
                let delta = cand.frame.saturating_sub(orig_edge);
                let replace = match &best {
                    None => true,
                    Some((best_dist, _, best_match)) => {
                        dist_px < *best_dist - 1e-6
                            || ((dist_px - *best_dist).abs() <= 1e-6
                                && snap_priority(&cand.source) < snap_priority(&best_match.source))
                    }
                };
                if replace {
                    best = Some((
                        dist_px,
                        delta,
                        SnapMatch {
                            frame: cand.frame,
                            source: cand.source.clone(),
                            distance_px: dist_px as f32,
                        },
                    ));
                }
            }
        }
    }

    best.map(|(_, delta, m)| (delta, m))
}

fn snap_priority(source: &SnapSource) -> u8 {
    match source {
        SnapSource::Playhead => 0,
        SnapSource::Marker(_) => 1,
        SnapSource::ClipStart(_) | SnapSource::ClipEnd(_) => 2,
        SnapSource::Grid => 3,
    }
}