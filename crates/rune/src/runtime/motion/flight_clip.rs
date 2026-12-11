//! Per-flight source-to-destination clip interpolation for lifted `El::matched` flights.
use super::*;

/// Half of `NO_CLIP` (`1e6`), well beyond any real window or layout coordinate.
const UNBOUNDED_EDGE: f32 = 5e5;

/// Converts a device-pixel screen clip `[l, t, r, b]` to logical points, preserving unbounded
/// (`NO_CLIP`) edges at `NO_CLIP` regardless of scale.
#[inline]
pub(super) fn clip_px_to_pt(clip_px: [f32; 4], scale: f32) -> [f32; 4] {
    let inv = 1.0 / scale.max(1e-3);
    [
        if clip_px[0] <= -UNBOUNDED_EDGE { NO_CLIP[0] } else { clip_px[0] * inv },
        if clip_px[1] <= -UNBOUNDED_EDGE { NO_CLIP[1] } else { clip_px[1] * inv },
        if clip_px[2] >= UNBOUNDED_EDGE { NO_CLIP[2] } else { clip_px[2] * inv },
        if clip_px[3] >= UNBOUNDED_EDGE { NO_CLIP[3] } else { clip_px[3] * inv },
    ]
}

/// Converts a logical-point screen clip `[l, t, r, b]` to device pixels, preserving unbounded
/// (`NO_CLIP`) edges at `NO_CLIP` regardless of scale.
#[inline]
fn clip_pt_to_px(clip_pt: [f32; 4], scale: f32) -> [f32; 4] {
    [
        if clip_pt[0] <= -UNBOUNDED_EDGE { NO_CLIP[0] } else { clip_pt[0] * scale },
        if clip_pt[1] <= -UNBOUNDED_EDGE { NO_CLIP[1] } else { clip_pt[1] * scale },
        if clip_pt[2] >= UNBOUNDED_EDGE { NO_CLIP[2] } else { clip_pt[2] * scale },
        if clip_pt[3] >= UNBOUNDED_EDGE { NO_CLIP[3] } else { clip_pt[3] * scale },
    ]
}

/// Blends a lifted matched flight's clip edge-by-edge from `from_pt` (where the departing
/// element was seen) to `dest_pt` (the destination parent's live screen clip), paced per axis
/// by `travel` (clamped to `0..=1`) and bounded by `viewport`.
#[inline]
fn blend_clip(
    from_pt: [f32; 4],
    dest_pt: [f32; 4],
    travel: [f32; 2],
    viewport: (f32, f32),
) -> [f32; 4] {
    if from_pt == dest_pt || viewport.0 <= 0.0 || viewport.1 <= 0.0 {
        return dest_pt;
    }
    let tx = if travel[0].is_finite() { travel[0].clamp(0.0, 1.0) } else { 1.0 };
    let ty = if travel[1].is_finite() { travel[1].clamp(0.0, 1.0) } else { 1.0 };
    let (vw, vh) = viewport;
    let blend_lo = |a: f32, b: f32, lim: f32, t: f32| -> f32 {
        if t >= 1.0 || (a <= 0.0 && b <= 0.0) {
            b
        } else {
            let a = a.clamp(0.0, lim);
            let b = b.clamp(0.0, lim);
            a + (b - a) * t
        }
    };
    let blend_hi = |a: f32, b: f32, lim: f32, t: f32| -> f32 {
        if t >= 1.0 || (a >= lim && b >= lim) {
            b
        } else {
            let a = a.clamp(0.0, lim);
            let b = b.clamp(0.0, lim);
            a + (b - a) * t
        }
    };
    [
        blend_lo(from_pt[0], dest_pt[0], vw, tx),
        blend_lo(from_pt[1], dest_pt[1], vh, ty),
        blend_hi(from_pt[2], dest_pt[2], vw, tx),
        blend_hi(from_pt[3], dest_pt[3], vh, ty),
    ]
}

/// Scales destination soft-edge fades in smoothly along `travel` on edges whose active flight
/// clip has not yet reached `dest_clip`, so an unclipped element does not pop into a scroll fade
/// on frame 0 while a flight staying within one scroll viewport keeps its exact fade.
fn adjust_edge_fade(
    fade: &mut [f32; 4],
    origin: &mut [f32; 4],
    dest_clip: [f32; 4],
    blended_clip: [f32; 4],
    travel: [f32; 2],
) {
    if *fade == [0.0; 4] {
        return;
    }
    for edge in 0..4 {
        let w = fade[edge];
        if w == 0.0 || (blended_clip[edge] - dest_clip[edge]).abs() <= 0.5 {
            continue;
        }
        let t = travel[edge % 2];
        let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 1.0 };
        fade[edge] = if w > crate::render::STOP_FADE_BIAS {
            let scaled = (w - crate::render::STOP_FADE_BIAS) * t;
            if scaled > 0.0 { crate::render::STOP_FADE_BIAS + scaled } else { 0.0 }
        } else {
            w * t
        };
        origin[edge] = blended_clip[edge] + (origin[edge] - dest_clip[edge]) * t;
    }
}

#[derive(Clone, Copy, Debug)]
struct FlightClip {
    id: NodeId,
    from: [f32; 4],
    drawn: [f32; 4],
}

/// Active source-to-destination clip transitions for lifted `El::matched` flights.
#[derive(Default)]
pub(in crate::runtime) struct FlightClips {
    entries: Vec<FlightClip>,
}

impl FlightClips {
    pub(super) fn set(&mut self, id: NodeId, from: [f32; 4]) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.from = from;
            entry.drawn = from;
        } else {
            self.entries.push(FlightClip { id, from, drawn: from });
        }
    }

    pub(super) fn remove(&mut self, id: NodeId) {
        self.entries.retain(|e| e.id != id);
    }

    pub(super) fn keep(&mut self, flying: &[(NodeId, MRect)]) {
        if !self.entries.is_empty() {
            self.entries.retain(|e| flying.iter().any(|f| f.0 == e.id));
        }
    }

    #[inline]
    pub(super) fn drawn(&self, id: NodeId) -> Option<[f32; 4]> {
        self.entries.iter().find(|e| e.id == id).map(|e| e.drawn)
    }

    #[inline]
    pub(in crate::runtime) fn drawn_px(&self, id: NodeId, scale: f32) -> Option<[f32; 4]> {
        self.drawn(id).map(|c| clip_pt_to_px(c, scale))
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn apply(
        &mut self,
        id: NodeId,
        travel: [f32; 2],
        clip_scale: f32,
        viewport: (f32, f32),
        live: bool,
        pinh_clips: &mut ([f32; 4], [f32; 4]),
        pcold: &mut InhCold,
    ) {
        let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) else { return };
        let dest_px = pinh_clips.0;
        let dest_pt = clip_px_to_pt(dest_px, clip_scale);
        let blended_pt = blend_clip(entry.from, dest_pt, travel, viewport);
        if live {
            entry.drawn = blended_pt;
        }
        let blended_px = if blended_pt == dest_pt {
            dest_px
        } else {
            clip_pt_to_px(blended_pt, clip_scale)
        };
        adjust_edge_fade(&mut pcold.fade, &mut pcold.fade_origin, dest_px, blended_px, travel);
        pcold.paint_fade = pcold.fade;
        pcold.paint_fade_origin = pcold.fade_origin;
        *pinh_clips = (blended_px, blended_px);
    }

    pub(super) fn rest(&mut self) {
        crate::runtime::rest::shrink_vec(&mut self.entries, 16);
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.entries.capacity().saturating_mul(std::mem::size_of::<FlightClip>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_clip_unclipped_to_clipped_and_back() {
        let vp = (400.0, 300.0);
        let grid = [60.0, 60.0, 400.0, 300.0];
        assert_eq!(blend_clip(NO_CLIP, grid, [0.0, 0.0], vp), [0.0, 0.0, 400.0, 300.0]);
        assert_eq!(blend_clip(NO_CLIP, grid, [0.5, 0.5], vp), [30.0, 30.0, 400.0, 300.0]);
        assert_eq!(blend_clip(NO_CLIP, grid, [1.0, 1.0], vp), grid);
        // Overshoot clamps to destination without tightening past it.
        assert_eq!(blend_clip(NO_CLIP, grid, [1.2, -0.1], vp), [60.0, 0.0, 400.0, 300.0]);
        // Identical clips pass straight through untouched.
        assert_eq!(blend_clip(NO_CLIP, NO_CLIP, [0.5, 0.5], vp), NO_CLIP);
        assert_eq!(blend_clip(grid, grid, [0.5, 0.5], vp), grid);
        // Reverse flight opens smoothly and restores NO_CLIP at t = 1.
        assert_eq!(blend_clip(grid, NO_CLIP, [0.0, 0.0], vp), [60.0, 60.0, NO_CLIP[2], NO_CLIP[3]]);
        assert_eq!(blend_clip(grid, NO_CLIP, [0.5, 0.5], vp), [30.0, 30.0, NO_CLIP[2], NO_CLIP[3]]);
        assert_eq!(blend_clip(grid, NO_CLIP, [1.0, 1.0], vp), NO_CLIP);
    }

    #[test]
    fn blend_clip_between_adjacent_panes_never_inverts() {
        let vp = (400.0, 300.0);
        let left = [0.0, 0.0, 200.0, 300.0];
        let right = [200.0, 0.0, 400.0, 300.0];
        let mid = blend_clip(left, right, [0.5, 0.5], vp);
        assert_eq!(mid, [100.0, 0.0, 300.0, 300.0]);
        assert!(mid[2] > mid[0]);
    }

    #[test]
    fn clip_scale_conversion_preserves_unbounded_edges() {
        assert_eq!(clip_px_to_pt(NO_CLIP, 2.0), NO_CLIP);
        assert_eq!(clip_pt_to_px(NO_CLIP, 2.0), NO_CLIP);
        assert_eq!(clip_px_to_pt([120.0, 120.0, 800.0, 600.0], 2.0), [60.0, 60.0, 400.0, 300.0]);
        assert_eq!(clip_pt_to_px([60.0, 60.0, 400.0, 300.0], 2.0), [120.0, 120.0, 800.0, 600.0]);
    }
}