//! Normalized `[0.0, 1.0]` frame-ghosting visibility rules and aspect-corrected vector eraser
//! geometry.

use super::types::{
    AnnotationId, AnnotationKind, AnnotationStroke, AspectRatio, DEFAULT_GHOST_MAX_OPACITY,
    DEFAULT_GHOST_MIN_OPACITY, DEFAULT_STROKE_WIDTH, EraseMode, GhostConfig, GhostKind,
    GhostVisibility, MediaSlot, NormPoint,
};

use crate::timeline::Frame;

#[inline]
pub(super) fn sanitize_ghost_opacities(max_opacity: f32, min_opacity: f32) -> (f32, f32) {
    let max_o = if max_opacity.is_finite() {
        max_opacity.clamp(0.0, 1.0)
    } else {
        DEFAULT_GHOST_MAX_OPACITY
    };
    let min_o = if min_opacity.is_finite() {
        min_opacity.clamp(0.0, max_o)
    } else {
        DEFAULT_GHOST_MIN_OPACITY.min(max_o)
    };
    (max_o, min_o)
}

/// Evaluates whether an annotation authored at `ann_frame` (with per-stroke `ann_hold`) is
/// visible at `current_frame` under `config`, returning its [`GhostVisibility`] classification
/// and opacity multiplier.
pub fn evaluate_ghost_visibility(
    ann_frame: Frame,
    ann_hold: u32,
    current_frame: Frame,
    config: &GhostConfig,
) -> Option<GhostVisibility> {
    let effective_hold = i64::from(ann_hold.max(config.hold_frames));
    let hold_end = ann_frame.saturating_add(effective_hold);

    if current_frame >= ann_frame && current_frame <= hold_end {
        let kind = if current_frame == ann_frame {
            GhostKind::Active
        } else {
            let age = u32::try_from(current_frame.abs_diff(ann_frame)).unwrap_or(u32::MAX);
            GhostKind::Held { age }
        };
        return Some(GhostVisibility { kind, opacity_scale: 1.0, tint: None });
    }

    if !config.enabled {
        return None;
    }

    let (max_o, min_o) = sanitize_ghost_opacities(config.max_opacity, config.min_opacity);

    if current_frame > hold_end {
        let dist = current_frame.abs_diff(hold_end);
        let max_range = u64::from(config.frames_before);
        if max_range == 0 || dist > max_range {
            return None;
        }
        let distance = dist as u32;
        let opacity_scale = ghost_falloff(distance, config.frames_before, max_o, min_o);
        return Some(GhostVisibility {
            kind: GhostKind::Before { distance },
            opacity_scale,
            tint: config.tint_before,
        });
    }

    // current_frame < ann_frame (future frame)
    let dist = ann_frame.abs_diff(current_frame);
    let max_range = u64::from(config.frames_after);
    if max_range == 0 || dist > max_range {
        return None;
    }
    let distance = dist as u32;
    let opacity_scale = ghost_falloff(distance, config.frames_after, max_o, min_o);
    Some(GhostVisibility {
        kind: GhostKind::After { distance },
        opacity_scale,
        tint: config.tint_after,
    })
}

fn ghost_falloff(distance: u32, max_frames: u32, max_opacity: f32, min_opacity: f32) -> f32 {
    if max_frames <= 1 || distance <= 1 {
        max_opacity
    } else {
        let t = ((distance - 1) as f32 / (max_frames - 1) as f32).clamp(0.0, 1.0);
        max_opacity + (min_opacity - max_opacity) * t
    }
}

/// Collects all annotations visible on `current_frame` (including held and `±N` onion-skin
/// ghosts), ordered back-to-front so distant ghosts paint beneath nearer ghosts, held frames, and
/// active-frame strokes.
pub fn visible_annotations_for_frame<'a>(
    annotations: &'a [AnnotationStroke],
    current_frame: Frame,
    config: &GhostConfig,
) -> Vec<(&'a AnnotationStroke, GhostVisibility)> {
    let mut visible: Vec<(&'a AnnotationStroke, GhostVisibility)> = annotations
        .iter()
        .filter_map(|ann| {
            evaluate_ghost_visibility(ann.frame, ann.hold_frames, current_frame, config)
                .map(|vis| (ann, vis))
        })
        .collect();

    rune_core::sort::small_sort_unstable_by(&mut visible, |(ann_a, a), (ann_b, b)| {
        let rank = |k: GhostKind| -> (u8, i64) {
            match k {
                GhostKind::Before { distance } => (0, -i64::from(distance)),
                GhostKind::After { distance } => (1, -i64::from(distance)),
                GhostKind::Held { age } => (2, -i64::from(age)),
                GhostKind::Active => (3, 0),
            }
        };
        rank(a.kind)
            .cmp(&rank(b.kind))
            .then_with(|| std::ptr::from_ref(*ann_a).addr().cmp(&std::ptr::from_ref(*ann_b).addr()))
            .is_lt()
    });

    visible
}

/// Aspect-corrected distance between two normalized points in media-height units.
///
/// Scaling `dx` by `aspect.ratio()` makes circular brushes (such as the eraser) physically round
/// on screen regardless of aspect ratio.
#[inline]
pub fn aspect_distance(a: [f32; 2], b: [f32; 2], aspect: AspectRatio) -> f32 {
    let dx = (a[0] - b[0]) * aspect.ratio();
    let dy = a[1] - b[1];
    (dx * dx + dy * dy).sqrt()
}

/// Shortest aspect-corrected distance from normalized point `p` to segment `a..=b`.
pub fn distance_to_segment_aspect(
    p: [f32; 2],
    a: [f32; 2],
    b: [f32; 2],
    aspect: AspectRatio,
) -> f32 {
    let ar = aspect.ratio();
    let px = p[0] * ar;
    let py = p[1];
    let ax = a[0] * ar;
    let ay = a[1];
    let bx = b[0] * ar;
    let by = b[1];

    let vx = bx - ax;
    let vy = by - ay;
    let len_sq = vx * vx + vy * vy;
    if len_sq <= 1e-12 {
        let dx = px - ax;
        let dy = py - ay;
        return (dx * dx + dy * dy).sqrt();
    }
    let t = (((px - ax) * vx + (py - ay) * vy) / len_sq).clamp(0.0, 1.0);
    let qx = ax + t * vx;
    let qy = ay + t * vy;
    let dx = px - qx;
    let dy = py - qy;
    (dx * dx + dy * dy).sqrt()
}

/// Shortest aspect-corrected distance between two normalized segments `a0..=a1` and `b0..=b1`.
fn segment_to_segment_distance_aspect(
    a0: [f32; 2],
    a1: [f32; 2],
    b0: [f32; 2],
    b1: [f32; 2],
    aspect: AspectRatio,
) -> f32 {
    if segments_intersect(a0, a1, b0, b1) {
        return 0.0;
    }
    distance_to_segment_aspect(a0, b0, b1, aspect)
        .min(distance_to_segment_aspect(a1, b0, b1, aspect))
        .min(distance_to_segment_aspect(b0, a0, a1, aspect))
        .min(distance_to_segment_aspect(b1, a0, a1, aspect))
}

fn segments_intersect(a0: [f32; 2], a1: [f32; 2], b0: [f32; 2], b1: [f32; 2]) -> bool {
    let cross = |o: [f32; 2], p: [f32; 2], q: [f32; 2]| -> f32 {
        (p[0] - o[0]) * (q[1] - o[1]) - (p[1] - o[1]) * (q[0] - o[0])
    };
    let d1 = cross(a0, a1, b0);
    let d2 = cross(a0, a1, b1);
    let d3 = cross(b0, b1, a0);
    let d4 = cross(b0, b1, a1);
    ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0))
        && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0))
}

/// Returns `true` if the stroke belongs to `target_slot` or is [`MediaSlot::Shared`].
#[inline]
pub fn slot_matches(stroke_slot: MediaSlot, target_slot: MediaSlot) -> bool {
    stroke_slot == MediaSlot::Shared || target_slot == MediaSlot::Shared || stroke_slot == target_slot
}

/// Erases ink from `annotations` on `frame` along the eraser segment `a..=b` (in normalized
/// `[0.0, 1.0]` media space) with aspect-corrected `radius`.
///
/// In [`EraseMode::Segment`], freehand polylines are split cleanly around erased samples so
/// untouched portions remain intact; geometric shapes (`Line`, `Arrow`, `Rect`, `Ellipse`) are
/// removed when their contour intersects the eraser. In [`EraseMode::WholeStroke`], any hit stroke
/// is removed completely. Returns `true` if any annotation was modified or removed.
#[allow(clippy::too_many_arguments)]
pub fn erase_annotations_along_segment(
    annotations: &mut Vec<AnnotationStroke>,
    frame: Frame,
    target_slot: MediaSlot,
    a: [f32; 2],
    b: [f32; 2],
    radius: f32,
    aspect: AspectRatio,
    mode: EraseMode,
    next_id: &mut u64,
) -> bool {
    if !annotations.iter().any(|s| s.frame == frame && slot_matches(s.slot, target_slot)) {
        return false;
    }
    let eff_radius = if radius.is_finite() { radius.max(0.001) } else { 0.025 };
    let mut changed = false;
    let mut updated = Vec::with_capacity(annotations.len());

    for stroke in annotations.drain(..) {
        if stroke.frame != frame || !slot_matches(stroke.slot, target_slot) {
            updated.push(stroke);
            continue;
        }
        let stroke_width = if stroke.stroke_width.is_finite() {
            stroke.stroke_width.max(0.0005)
        } else {
            DEFAULT_STROKE_WIDTH
        };
        let hit_threshold = eff_radius + stroke_width * 0.5;
        match &stroke.kind {
            AnnotationKind::Freehand(points) => {
                if !freehand_hit(points, a, b, hit_threshold, aspect) {
                    updated.push(stroke);
                    continue;
                }
                changed = true;
                if mode == EraseMode::WholeStroke || points.len() <= 1 {
                    continue;
                }
                let runs = split_freehand_points(points, a, b, hit_threshold, aspect);
                for (idx, run) in runs.into_iter().enumerate() {
                    let id = if idx == 0 {
                        stroke.id
                    } else {
                        let id = AnnotationId(*next_id);
                        *next_id = next_id.saturating_add(1);
                        id
                    };
                    updated.push(AnnotationStroke {
                        id,
                        frame: stroke.frame,
                        slot: stroke.slot,
                        kind: AnnotationKind::Freehand(run),
                        color: stroke.color,
                        stroke_width,
                        opacity: stroke.opacity,
                        hold_frames: stroke.hold_frames,
                    });
                }
            }
            AnnotationKind::Line { start, end } | AnnotationKind::Arrow { start, end } => {
                let d = segment_to_segment_distance_aspect(
                    start.xy(),
                    end.xy(),
                    a,
                    b,
                    aspect,
                );
                if d <= hit_threshold {
                    changed = true;
                } else {
                    updated.push(stroke);
                }
            }
            AnnotationKind::Rect { min, max } => {
                let c0 = [min.x, min.y];
                let c1 = [max.x, min.y];
                let c2 = [max.x, max.y];
                let c3 = [min.x, max.y];
                let hit = [(c0, c1), (c1, c2), (c2, c3), (c3, c0)].iter().any(|&(p0, p1)| {
                    segment_to_segment_distance_aspect(p0, p1, a, b, aspect) <= hit_threshold
                });
                if hit {
                    changed = true;
                } else {
                    updated.push(stroke);
                }
            }
            AnnotationKind::Ellipse { center, radius: [rx, ry] } => {
                if ellipse_hits_segment(*center, [*rx, *ry], 24, a, b, hit_threshold, aspect) {
                    changed = true;
                } else {
                    updated.push(stroke);
                }
            }
        }
    }

    *annotations = updated;
    changed
}

fn freehand_hit(
    points: &[NormPoint],
    a: [f32; 2],
    b: [f32; 2],
    threshold: f32,
    aspect: AspectRatio,
) -> bool {
    if points.is_empty() {
        return false;
    }
    if points.len() == 1 {
        return distance_to_segment_aspect(points[0].xy(), a, b, aspect) <= threshold;
    }
    points.windows(2).any(|w| {
        segment_to_segment_distance_aspect(w[0].xy(), w[1].xy(), a, b, aspect) <= threshold
    })
}

fn split_freehand_points(
    points: &[NormPoint],
    a: [f32; 2],
    b: [f32; 2],
    threshold: f32,
    aspect: AspectRatio,
) -> Vec<Vec<NormPoint>> {
    let mut runs: Vec<Vec<NormPoint>> = Vec::new();
    let mut current: Vec<NormPoint> = Vec::new();

    for (idx, &pt) in points.iter().enumerate() {
        let pt_hit = distance_to_segment_aspect(pt.xy(), a, b, aspect) <= threshold;
        let prev_seg_hit = idx > 0
            && !current.is_empty()
            && segment_to_segment_distance_aspect(
                points[idx - 1].xy(),
                pt.xy(),
                a,
                b,
                aspect,
            ) <= threshold;

        if pt_hit {
            if current.len() >= 2 {
                runs.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
        } else if prev_seg_hit {
            if current.len() >= 2 {
                runs.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            current.push(pt);
        } else {
            current.push(pt);
        }
    }

    if current.len() >= 2 {
        runs.push(current);
    }
    runs
}

fn ellipse_hits_segment(
    center: NormPoint,
    radius: [f32; 2],
    segments: usize,
    a: [f32; 2],
    b: [f32; 2],
    threshold: f32,
    aspect: AspectRatio,
) -> bool {
    let count = segments.max(8);
    let rx = radius[0].abs();
    let ry = radius[1].abs();
    let mut prev = [center.x + rx, center.y];
    for i in 1..=count {
        let theta = (i as f32 / count as f32) * std::f32::consts::TAU;
        let (sin, cos) = theta.sin_cos();
        let curr = [center.x + rx * cos, center.y + ry * sin];
        if segment_to_segment_distance_aspect(prev, curr, a, b, aspect) <= threshold {
            return true;
        }
        prev = curr;
    }
    false
}

/// Samples a closed normalized ellipse polyline (with final closing point matching index 0).
pub(crate) fn sample_ellipse_norm(center: NormPoint, radius: [f32; 2], segments: usize) -> Vec<[f32; 2]> {
    let count = segments.max(8);
    let rx = radius[0].abs();
    let ry = radius[1].abs();
    let mut pts = Vec::with_capacity(count + 1);
    for i in 0..=count {
        let theta = (i as f32 / count as f32) * std::f32::consts::TAU;
        let (sin, cos) = theta.sin_cos();
        pts.push([center.x + rx * cos, center.y + ry * sin]);
    }
    pts
}