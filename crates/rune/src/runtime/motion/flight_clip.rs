//! Per-flight source-to-destination clip and soft-edge fade interpolation for lifted `El::matched`
//! flights.
use super::*;
use crate::runtime::paint::soft_edges::fade_extent;

/// Half of `NO_CLIP` (`1e6`), well beyond any real window or layout coordinate.
const UNBOUNDED_EDGE: f32 = 5e5;

/// Screen clip and soft-edge fade a lifted flight was seen in (or last drew in), in logical points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Seen {
    pub(super) clip: [f32; 4],
    pub(super) fade: [f32; 4],
    pub(super) fade_origin: [f32; 4],
}

impl Seen {
    pub(super) const UNCLIPPED: Self = Self {
        clip: NO_CLIP,
        fade: [0.0; 4],
        fade_origin: NO_CLIP,
    };
}

/// Converts a single device-pixel edge coordinate to logical points, preserving unbounded
/// (`NO_CLIP`) edges at `NO_CLIP` regardless of scale.
#[inline]
fn edge_px_to_pt(v: f32, edge: usize, inv_scale: f32) -> f32 {
    if edge < 2 {
        if v <= -UNBOUNDED_EDGE { NO_CLIP[edge] } else { v * inv_scale }
    } else if v >= UNBOUNDED_EDGE {
        NO_CLIP[edge]
    } else {
        v * inv_scale
    }
}

/// Converts a single logical-point edge coordinate to device pixels, preserving unbounded
/// (`NO_CLIP`) edges at `NO_CLIP` regardless of scale.
#[inline]
fn edge_pt_to_px(v: f32, edge: usize, scale: f32) -> f32 {
    if edge < 2 {
        if v <= -UNBOUNDED_EDGE { NO_CLIP[edge] } else { v * scale }
    } else if v >= UNBOUNDED_EDGE {
        NO_CLIP[edge]
    } else {
        v * scale
    }
}

/// Converts a device-pixel screen clip `[l, t, r, b]` to logical points, preserving unbounded
/// (`NO_CLIP`) edges at `NO_CLIP` regardless of scale.
#[inline]
fn clip_px_to_pt(clip_px: [f32; 4], scale: f32) -> [f32; 4] {
    let inv = 1.0 / scale.max(1e-3);
    [
        edge_px_to_pt(clip_px[0], 0, inv),
        edge_px_to_pt(clip_px[1], 1, inv),
        edge_px_to_pt(clip_px[2], 2, inv),
        edge_px_to_pt(clip_px[3], 3, inv),
    ]
}

/// Converts a logical-point screen clip `[l, t, r, b]` to device pixels, preserving unbounded
/// (`NO_CLIP`) edges at `NO_CLIP` regardless of scale.
#[inline]
fn clip_pt_to_px(clip_pt: [f32; 4], scale: f32) -> [f32; 4] {
    [
        edge_pt_to_px(clip_pt[0], 0, scale),
        edge_pt_to_px(clip_pt[1], 1, scale),
        edge_pt_to_px(clip_pt[2], 2, scale),
        edge_pt_to_px(clip_pt[3], 3, scale),
    ]
}

/// Re-applies `template`'s ramp-kind tag (`< 0` = linear, `> STOP_FADE_BIAS` = explicit stops)
/// to a non-negative `extent`, normalizing zero and non-finite extents to `+0.0`.
#[inline]
fn tag_fade(template: f32, extent: f32) -> f32 {
    if !extent.is_finite() || extent <= 0.0 {
        return 0.0;
    }
    let e = extent.min(65504.0);
    if template > crate::render::STOP_FADE_BIAS {
        let tagged = crate::render::STOP_FADE_BIAS + e;
        if tagged > crate::render::STOP_FADE_BIAS { tagged } else { e }
    } else if template < 0.0 {
        -e
    } else {
        e
    }
}

#[inline]
fn fade_edge_px_to_pt(w_px: f32, inv_scale: f32) -> f32 {
    tag_fade(w_px, fade_extent(w_px) * inv_scale)
}

#[inline]
fn fade_edge_pt_to_px(w_pt: f32, scale: f32) -> f32 {
    tag_fade(w_pt, fade_extent(w_pt) * scale)
}

#[inline]
fn fade_px_to_pt(fade_px: [f32; 4], scale: f32) -> [f32; 4] {
    let inv = 1.0 / scale.max(1e-3);
    fade_px.map(|w| fade_edge_px_to_pt(w, inv))
}

/// Whether any edge in `fade` carries an explicit piecewise-linear stop curve (`> STOP_FADE_BIAS`).
#[inline]
pub(super) fn has_stop_fade(fade: [f32; 4]) -> bool {
    fade.iter().any(|&w| w > crate::render::STOP_FADE_BIAS)
}

/// Captures the clip and soft edges a departing element was seen in (in logical points) from its
/// built parent. Under a turned parent, whose fade lies in its own space, starts hard.
pub(super) fn seen_of(
    parent: Option<usize>,
    paint: &paint_state::PaintState,
    scale: f32,
) -> Seen {
    let clip = clip_px_to_pt(
        screen_clip_of(parent, &paint.inh_scratch, &paint.inh_clips, &paint.inh_cold, &paint.turn_scratch),
        scale,
    );
    let Some(h) = parent.and_then(|pi| paint.inh_scratch.get(pi)) else {
        return Seen { clip, fade: [0.0; 4], fade_origin: NO_CLIP };
    };
    if h.turn != 0 {
        return Seen { clip, fade: [0.0; 4], fade_origin: NO_CLIP };
    }
    let cold = paint.inh_cold_of(h);
    Seen {
        clip,
        fade: fade_px_to_pt(cold.fade, scale),
        fade_origin: clip_px_to_pt(cold.fade_origin, scale),
    }
}

/// Blends one clip edge from `a` to `b` within `[0, lim]`. When `keep_edge` is true (an active
/// soft-edge fade is still anchored on this edge), keeps the viewport-clamped edge until `t >= 1`
/// so a fade sitting flush with the window boundary does not jump to `NO_CLIP` mid-flight.
#[inline]
fn blend_clip_edge(a: f32, b: f32, lim: f32, t: f32, is_hi: bool, keep_edge: bool) -> f32 {
    if t >= 1.0 {
        return b;
    }
    if !keep_edge && (if is_hi { a >= lim && b >= lim } else { a <= 0.0 && b <= 0.0 }) {
        return b;
    }
    let a = a.clamp(0.0, lim);
    let b = b.clamp(0.0, lim);
    a + (b - a) * t
}

/// Blends a lifted matched flight's clip and soft-edge fade edge-by-edge from `from` (where the
/// departing element was seen) to `dest` (the destination parent's live screen clip and fade),
/// paced per axis by `travel` (clamped to `0..=1`) and bounded by `viewport`.
fn blend_seen(
    from: Seen,
    dest: Seen,
    travel: [f32; 2],
    viewport: (f32, f32),
) -> Seen {
    if from == dest || viewport.0 <= 0.0 || viewport.1 <= 0.0 {
        return dest;
    }
    let tx = if travel[0].is_finite() { travel[0].clamp(0.0, 1.0) } else { 1.0 };
    let ty = if travel[1].is_finite() { travel[1].clamp(0.0, 1.0) } else { 1.0 };
    let ts = [tx, ty];
    let lims = [viewport.0, viewport.1];

    let mut clip = [0.0f32; 4];
    let mut fade = [0.0f32; 4];
    let mut fade_origin = [0.0f32; 4];

    for edge in 0..4 {
        let axis = edge % 2;
        let t = ts[axis];
        let lim = lims[axis];
        let a_clip = from.clip[edge];
        let b_clip = dest.clip[edge];
        let fw = fade_extent(from.fade[edge]);
        let dw = fade_extent(dest.fade[edge]);
        let has_from = fw > 0.0 && fw.is_finite();
        let has_dest = dw > 0.0 && dw.is_finite();

        if t >= 1.0 || (!has_from && !has_dest) {
            clip[edge] = blend_clip_edge(a_clip, b_clip, lim, t, edge >= 2, false);
            fade[edge] = dest.fade[edge];
            fade_origin[edge] = dest.fade_origin[edge];
            continue;
        }
        if a_clip == b_clip
            && from.fade[edge] == dest.fade[edge]
            && from.fade_origin[edge] == dest.fade_origin[edge]
        {
            clip[edge] = b_clip;
            fade[edge] = dest.fade[edge];
            fade_origin[edge] = dest.fade_origin[edge];
            continue;
        }

        let fw_s = if has_from { fw } else { 0.0 };
        let dw_s = if has_dest { dw } else { 0.0 };
        let w = fw_s + (dw_s - fw_s) * t;
        let template = if has_dest { dest.fade[edge] } else { from.fade[edge] };
        let tagged_w = tag_fade(template, w);
        fade[edge] = tagged_w;

        let active_fade = fade_extent(tagged_w) > 0.0;
        clip[edge] = blend_clip_edge(a_clip, b_clip, lim, t, edge >= 2, active_fade);

        if !active_fade {
            fade_origin[edge] = NO_CLIP[edge];
        } else {
            let from_orig = if has_from
                && from.fade_origin[edge].is_finite()
                && from.fade_origin[edge].abs() < UNBOUNDED_EDGE
            {
                from.fade_origin[edge]
            } else {
                a_clip.clamp(0.0, lim)
            };
            let dest_orig = if has_dest
                && dest.fade_origin[edge].is_finite()
                && dest.fade_origin[edge].abs() < UNBOUNDED_EDGE
            {
                dest.fade_origin[edge]
            } else {
                b_clip.clamp(0.0, lim)
            };
            fade_origin[edge] = from_orig + (dest_orig - from_orig) * t;
        }
    }

    Seen { clip, fade, fade_origin }
}

#[derive(Clone, Copy, Debug)]
struct FlightClip {
    id: NodeId,
    from: Seen,
    drawn: Seen,
    /// Packed `ScrollFade::stops` curve captured when `from` carried an explicit-stop fade
    /// (`> STOP_FADE_BIAS`), kept alive while the flight is airborne so unmounting the source
    /// viewport on the match commit does not reset the curve mid-flight.
    fade_stops: Option<[f32; 2]>,
    /// Whether the destination parent itself carried an explicit-stop fade (`> STOP_FADE_BIAS`)
    /// on the last live [`FlightClips::apply`] pass. When `false` and `drawn.fade` still carries
    /// a stop-tagged edge, `fade_stops` takes precedence over an unrelated viewport's
    /// `tree.fade_stops`.
    dest_has_stops: bool,
}

impl FlightClip {
    #[inline]
    fn active_override_stops(&self) -> Option<[f32; 2]> {
        if !self.dest_has_stops && has_stop_fade(self.drawn.fade) {
            self.fade_stops
        } else {
            None
        }
    }
}

/// Active source-to-destination clip and soft-edge fade transitions for lifted `El::matched`
/// flights.
#[derive(Default)]
pub(in crate::runtime) struct FlightClips {
    entries: Vec<FlightClip>,
}

impl FlightClips {
    pub(super) fn set(&mut self, id: NodeId, from: Seen, fade_stops: Option<[f32; 2]>) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.from = from;
            entry.drawn = from;
            entry.fade_stops = fade_stops;
            entry.dest_has_stops = false;
        } else {
            self.entries.push(FlightClip {
                id,
                from,
                drawn: from,
                fade_stops,
                dest_has_stops: false,
            });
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
    pub(super) fn drawn(&self, id: NodeId) -> Option<Seen> {
        self.entries.iter().find(|e| e.id == id).map(|e| e.drawn)
    }

    /// Returns `(drawn, override_stops, fallback_stops)` for an active flight `id`.
    /// `override_stops` is `Some` when this flight's own captured curve takes precedence over
    /// `tree.fade_stops` (`!dest_has_stops && has_stop_fade(drawn.fade)`), so a mid-flight
    /// re-match keeps that curve even while an unrelated viewport with different stops is mounted.
    #[inline]
    pub(super) fn drawn_with_stops(
        &self,
        id: NodeId,
    ) -> Option<(Seen, Option<[f32; 2]>, Option<[f32; 2]>)> {
        self.entries
            .iter()
            .find(|e| e.id == id)
            .map(|e| (e.drawn, e.active_override_stops(), e.fade_stops))
    }

    /// Per-flight explicit `ScrollFade::stops` curve that must be isolated onto its own
    /// `Kind::Layer` (`LAYER_FADE_STOPS_PARAM`) when flight `id` still carries a stop-tagged edge
    /// in `fade`, its destination has no stop fade, and its captured curve differs from this
    /// frame's global `frame_stops`. Returns `None` when the flight already matches `frame_stops`
    /// so single-curve frames incur zero extra isolation layers.
    #[inline]
    pub(in crate::runtime) fn isolated_fade_stops(
        &self,
        id: NodeId,
        fade: [f32; 4],
        frame_stops: [f32; 2],
    ) -> Option<[f32; 2]> {
        if !has_stop_fade(fade) {
            return None;
        }
        let entry = self.entries.iter().find(|e| e.id == id)?;
        if entry.dest_has_stops {
            return None;
        }
        let stops = entry.fade_stops?;
        (stops[0] != frame_stops[0] || stops[1] != frame_stops[1]).then_some(stops)
    }

    /// Packed explicit `ScrollFade::stops` curve retained by an active flight, if any.
    #[inline]
    pub(in crate::runtime) fn fade_stops(&self) -> Option<[f32; 2]> {
        self.entries.iter().rev().find_map(|e| e.fade_stops)
    }

    #[inline]
    pub(in crate::runtime) fn drawn_px(&self, id: NodeId, scale: f32) -> Option<[f32; 4]> {
        self.drawn(id).map(|s| clip_pt_to_px(s.clip, scale))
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
        let dest_fade_px = pcold.fade;
        let dest_origin_px = pcold.fade_origin;
        let dest_pt = Seen {
            clip: clip_px_to_pt(dest_px, clip_scale),
            fade: fade_px_to_pt(dest_fade_px, clip_scale),
            fade_origin: clip_px_to_pt(dest_origin_px, clip_scale),
        };
        let blended_pt = blend_seen(entry.from, dest_pt, travel, viewport);
        if live {
            entry.drawn = blended_pt;
            entry.dest_has_stops = has_stop_fade(dest_pt.fade);
        }
        let (blended_px, blended_fade_px, blended_origin_px) = if blended_pt == dest_pt {
            (dest_px, dest_fade_px, dest_origin_px)
        } else {
            (
                std::array::from_fn(|e| {
                    if blended_pt.clip[e] == dest_pt.clip[e] {
                        dest_px[e]
                    } else {
                        edge_pt_to_px(blended_pt.clip[e], e, clip_scale)
                    }
                }),
                std::array::from_fn(|e| {
                    if blended_pt.fade[e] == dest_pt.fade[e] {
                        dest_fade_px[e]
                    } else {
                        fade_edge_pt_to_px(blended_pt.fade[e], clip_scale)
                    }
                }),
                std::array::from_fn(|e| {
                    if blended_pt.fade_origin[e] == dest_pt.fade_origin[e] {
                        dest_origin_px[e]
                    } else {
                        edge_pt_to_px(blended_pt.fade_origin[e], e, clip_scale)
                    }
                }),
            )
        };
        pcold.fade = blended_fade_px;
        pcold.fade_origin = blended_origin_px;
        pcold.paint_fade = blended_fade_px;
        pcold.paint_fade_origin = blended_origin_px;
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

    fn blend_clip(
        from_pt: [f32; 4],
        dest_pt: [f32; 4],
        travel: [f32; 2],
        viewport: (f32, f32),
    ) -> [f32; 4] {
        blend_seen(
            Seen { clip: from_pt, fade: [0.0; 4], fade_origin: NO_CLIP },
            Seen { clip: dest_pt, fade: [0.0; 4], fade_origin: NO_CLIP },
            travel,
            viewport,
        )
        .clip
    }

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

    #[test]
    fn blend_seen_carries_source_fade_and_anchors_shared_viewport_edges() {
        let vp = (400.0, 300.0);
        let grid = Seen {
            clip: [60.0, 60.0, 400.0, 300.0],
            fade: [16.0; 4],
            fade_origin: [60.0, 60.0, 400.0, 300.0],
        };
        // Out of soft-edged grid into unfaded window: frame 0 matches source on all 4 edges.
        let out0 = blend_seen(grid, Seen::UNCLIPPED, [0.0, 0.0], vp);
        assert_eq!(out0, grid);
        let out_mid = blend_seen(grid, Seen::UNCLIPPED, [0.5, 0.5], vp);
        assert_eq!(out_mid.clip, [30.0, 30.0, 400.0, 300.0]);
        assert_eq!(out_mid.fade, [8.0; 4]);
        assert_eq!(out_mid.fade_origin, [30.0, 30.0, 400.0, 300.0]);
        assert_eq!(blend_seen(grid, Seen::UNCLIPPED, [1.0, 1.0], vp), Seen::UNCLIPPED);

        // Into soft-edged grid from unfaded window: shared right/bottom edges start at 0, not 16.
        let in0 = blend_seen(Seen::UNCLIPPED, grid, [0.0, 0.0], vp);
        assert_eq!(in0.clip, [0.0, 0.0, 400.0, 300.0]);
        assert_eq!(in0.fade, [0.0; 4]);
        let in_mid = blend_seen(Seen::UNCLIPPED, grid, [0.5, 0.5], vp);
        assert_eq!(in_mid.clip, [30.0, 30.0, 400.0, 300.0]);
        assert_eq!(in_mid.fade, [8.0; 4]);
        assert_eq!(in_mid.fade_origin, [30.0, 30.0, 400.0, 300.0]);
        assert_eq!(blend_seen(Seen::UNCLIPPED, grid, [1.0, 1.0], vp), grid);
    }

    #[test]
    fn blend_seen_fade_kinds_and_stops_scale_roundtrip() {
        let vp = (400.0, 300.0);
        let stop = crate::render::STOP_FADE_BIAS;
        let from = Seen {
            clip: [0.0, 60.0, 60.0, 300.0],
            fade: [-8.0, stop + 8.0, 8.0, stop + 12.0],
            fade_origin: [0.0, 60.0, 60.0, 300.0],
        };
        let dest = Seen {
            clip: [60.0, 60.0, 400.0, 300.0],
            fade: [16.0, -16.0, stop + 16.0, 0.0],
            fade_origin: [60.0, 60.0, 400.0, NO_CLIP[3]],
        };
        let mid = blend_seen(from, dest, [0.5, 0.5], vp);
        // Destination kind wins where destination has a fade; source kind holds where dest is 0.
        assert_eq!(mid.fade, [12.0, -12.0, stop + 12.0, stop + 6.0]);
        assert_eq!(mid.fade_origin, [30.0, 60.0, 230.0, 300.0]);

        // Scale conversion preserves linear and STOP_FADE_BIAS tags across HiDPI scales.
        let px = [32.0, -24.0, stop + 16.0, 0.0];
        let pt = fade_px_to_pt(px, 2.0);
        assert_eq!(pt, [16.0, -12.0, stop + 8.0, 0.0]);
        assert_eq!(pt.map(|w| fade_edge_pt_to_px(w, 2.0)), px);
        // Sub-ULP explicit-stop extent never collapses onto `STOP_FADE_BIAS` itself.
        let tiny = tag_fade(stop + 16.0, 1e-4);
        assert!(tiny > 0.0 && tiny < 1.0);
    }

    #[test]
    fn apply_preserves_bitwise_dest_at_non_dyadic_scale_and_tracks_live_drawn() {
        let mut clips = FlightClips::default();
        let id = NodeId(7);
        let scale = 1.5f32;
        let dest_px = [90.0, 90.0, 600.0, 450.0];
        let dest_fade_px = [24.0; 4];
        let dest_origin_px = [90.0, 90.0, 600.0, 450.0];
        let same_from = Seen {
            clip: clip_px_to_pt(dest_px, scale),
            fade: fade_px_to_pt(dest_fade_px, scale),
            fade_origin: clip_px_to_pt(dest_origin_px, scale),
        };
        clips.set(id, same_from, None);

        let mut pinh_clips = (dest_px, dest_px);
        let mut pcold = InhCold {
            fade: dest_fade_px,
            fade_origin: dest_origin_px,
            paint_fade: dest_fade_px,
            paint_fade_origin: dest_origin_px,
            ..InhCold::DEFAULT
        };
        clips.apply(id, [0.5, 0.5], scale, (400.0, 300.0), true, &mut pinh_clips, &mut pcold);
        assert_eq!(pinh_clips.0.map(f32::to_bits), dest_px.map(f32::to_bits));
        assert_eq!(pcold.fade.map(f32::to_bits), dest_fade_px.map(f32::to_bits));
        assert_eq!(pcold.fade_origin.map(f32::to_bits), dest_origin_px.map(f32::to_bits));

        // Non-live apply (`paint_at_scale`) leaves `drawn` unchanged (using isolated pass state).
        clips.set(id, Seen::UNCLIPPED, None);
        let before_drawn = clips.drawn(id).unwrap();
        let (mut non_live_clips, mut non_live_cold) = (pinh_clips, pcold);
        clips.apply(id, [0.5, 0.5], scale, (400.0, 300.0), false, &mut non_live_clips, &mut non_live_cold);
        assert_eq!(clips.drawn(id).unwrap(), before_drawn);
        clips.apply(id, [0.5, 0.5], scale, (400.0, 300.0), true, &mut pinh_clips, &mut pcold);
        let after_drawn = clips.drawn(id).unwrap();
        assert!((after_drawn.fade[0] - 8.0).abs() < 1e-4);
    }

    #[test]
    fn flight_clips_retains_and_releases_explicit_fade_stops() {
        let mut clips = FlightClips::default();
        let id = NodeId(9);
        let stops = [1234.0, 5678.0];
        let other = [4321.0, 8765.0];
        let stop_seen = Seen {
            clip: [0.0, 60.0, 280.0, 260.0],
            fade: [0.0, crate::render::STOP_FADE_BIAS + 20.0, 0.0, 0.0],
            fade_origin: [NO_CLIP[0], 60.0, NO_CLIP[2], NO_CLIP[3]],
        };
        assert!(has_stop_fade(stop_seen.fade));
        assert!(!has_stop_fade([16.0, -16.0, 0.0, 0.0]));
        assert_eq!(clips.fade_stops(), None);
        assert_eq!(clips.isolated_fade_stops(id, stop_seen.fade, other), None);

        clips.set(id, stop_seen, Some(stops));
        assert_eq!(clips.fade_stops(), Some(stops));
        assert_eq!(clips.isolated_fade_stops(id, stop_seen.fade, stops), None);
        assert_eq!(clips.isolated_fade_stops(id, stop_seen.fade, other), Some(stops));
        assert_eq!(clips.drawn_with_stops(id), Some((stop_seen, Some(stops), Some(stops))));

        // Unfaded destination mid-flight: differs from `other` -> isolates flight's own curve.
        let mut pinh_clips = (NO_CLIP, NO_CLIP);
        let mut pcold = InhCold::DEFAULT;
        clips.apply(id, [0.25, 0.25], 1.0, (400.0, 300.0), true, &mut pinh_clips, &mut pcold);
        let mid_drawn = clips.drawn(id).unwrap();
        assert!(has_stop_fade(mid_drawn.fade));
        assert_eq!(clips.isolated_fade_stops(id, mid_drawn.fade, stops), None);
        assert_eq!(clips.isolated_fade_stops(id, mid_drawn.fade, other), Some(stops));
        assert_eq!(clips.drawn_with_stops(id), Some((mid_drawn, Some(stops), Some(stops))));

        // Non-live apply (`paint_at_scale`) with a stop-faded destination leaves live state intact.
        let stop_dest_fade = [0.0, crate::render::STOP_FADE_BIAS + 16.0, 0.0, 0.0];
        let mut stop_clips = ([0.0, 40.0, 280.0, 260.0], [0.0, 40.0, 280.0, 260.0]);
        let mut stop_cold = InhCold {
            fade: stop_dest_fade,
            fade_origin: [NO_CLIP[0], 40.0, NO_CLIP[2], NO_CLIP[3]],
            paint_fade: stop_dest_fade,
            paint_fade_origin: [NO_CLIP[0], 40.0, NO_CLIP[2], NO_CLIP[3]],
            ..InhCold::DEFAULT
        };
        clips.apply(id, [0.25, 0.25], 1.0, (400.0, 300.0), false, &mut stop_clips, &mut stop_cold);
        assert_eq!(clips.isolated_fade_stops(id, mid_drawn.fade, other), Some(stops));

        // Live apply into a stop-faded destination yields to the destination's curve.
        stop_clips = ([0.0, 40.0, 280.0, 260.0], [0.0, 40.0, 280.0, 260.0]);
        stop_cold = InhCold {
            fade: stop_dest_fade,
            fade_origin: [NO_CLIP[0], 40.0, NO_CLIP[2], NO_CLIP[3]],
            paint_fade: stop_dest_fade,
            paint_fade_origin: [NO_CLIP[0], 40.0, NO_CLIP[2], NO_CLIP[3]],
            ..InhCold::DEFAULT
        };
        clips.apply(id, [0.25, 0.25], 1.0, (400.0, 300.0), true, &mut stop_clips, &mut stop_cold);
        let dest_stop_drawn = clips.drawn(id).unwrap();
        assert_eq!(clips.isolated_fade_stops(id, dest_stop_drawn.fade, other), None);
        assert_eq!(clips.fade_stops(), Some(stops));
        assert_eq!(clips.drawn_with_stops(id), Some((dest_stop_drawn, None, Some(stops))));

        // Reaching t = 1 against an unfaded destination clears the stop tag.
        pinh_clips = (NO_CLIP, NO_CLIP);
        pcold = InhCold::DEFAULT;
        clips.apply(id, [1.0, 1.0], 1.0, (400.0, 300.0), true, &mut pinh_clips, &mut pcold);
        assert_eq!(clips.isolated_fade_stops(id, pcold.fade, other), None);

        clips.keep(&[]);
        assert_eq!(clips.fade_stops(), None);
        assert_eq!(clips.isolated_fade_stops(id, stop_seen.fade, other), None);
        assert_eq!(clips.drawn_with_stops(id), None);
    }
}