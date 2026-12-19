//! Per-flight source-to-destination clip and soft-edge fade interpolation for lifted `El::matched`
//! flights.
use super::*;
use crate::render::SpatialNode;
use crate::runtime::paint::soft_edges::{fade_extent, inherit_fade};
use crate::runtime::paint::spatial::{SpatialTree, has_nonzero_fade, translate_clip};
use crate::runtime::rect::intersect;

/// Half of `NO_CLIP` (`1e6`), well beyond any real window or layout coordinate.
const UNBOUNDED_EDGE: f32 = 5e5;

/// Screen clip and soft-edge fade a lifted flight was seen in (or last drew in), in logical points.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Seen {
    #[doc(hidden)] pub clip: [f32; 4],
    #[doc(hidden)] pub fade: [f32; 4],
    #[doc(hidden)] pub fade_origin: [f32; 4],
}

impl Seen {
    #[doc(hidden)] pub const UNCLIPPED: Self = Self {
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
#[doc(hidden)] pub fn clip_px_to_pt(clip_px: [f32; 4], scale: f32) -> [f32; 4] {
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
#[doc(hidden)] pub fn clip_pt_to_px(clip_pt: [f32; 4], scale: f32) -> [f32; 4] {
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
#[doc(hidden)] pub fn tag_fade(template: f32, extent: f32) -> f32 {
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
#[doc(hidden)] pub fn fade_edge_pt_to_px(w_pt: f32, scale: f32) -> f32 {
    tag_fade(w_pt, fade_extent(w_pt) * scale)
}

#[inline]
#[doc(hidden)] pub fn fade_px_to_pt(fade_px: [f32; 4], scale: f32) -> [f32; 4] {
    let inv = 1.0 / scale.max(1e-3);
    fade_px.map(|w| fade_edge_px_to_pt(w, inv))
}

/// Whether any edge in `fade` carries an explicit piecewise-linear stop curve (`> STOP_FADE_BIAS`).
#[inline]
#[doc(hidden)] pub fn has_stop_fade(fade: [f32; 4]) -> bool {
    fade.iter().any(|&w| w > crate::render::STOP_FADE_BIAS)
}

#[inline]
fn spatial_child_sid(spatial: &SpatialTree, pi: usize) -> u16 {
    let owned = spatial.scroll_scope_owned_by(pi);
    if owned != 0 { owned } else { spatial.cur_sid_of(pi) }
}

/// Flattened spatial offset (logical points) applied to children of built parent `parent`.
#[inline]
pub(super) fn spatial_child_offset_pt(
    parent: Option<usize>,
    paint: &paint_state::PaintState,
    scale: f32,
) -> [f32; 2] {
    let nodes = paint.spatial.nodes();
    let Some(pi) = parent.filter(|_| !nodes.is_empty()) else { return [0.0; 2] };
    let sid = spatial_child_sid(&paint.spatial, pi);
    if sid == 0 {
        return [0.0; 2];
    }
    let s = if scale > 0.0 && scale.is_finite() { scale } else { 1.0 };
    nodes.get(usize::from(sid)).map_or([0.0; 2], |sn| [sn.offset[0] / s, sn.offset[1] / s])
}

#[inline]
fn spatial_child_clip_px(nodes: &[SpatialNode], sid: u16, clip_px: [f32; 4]) -> [f32; 4] {
    let Some(first) = nodes.get(usize::from(sid)) else { return clip_px };
    let mut clip = translate_clip(clip_px, first.offset);
    let mut cur = usize::from(sid);
    for _ in 0..5 {
        let Some(sn) = nodes.get(cur) else { break };
        clip = intersect(clip, sn.clip);
        let next = ((sn.meta >> 8) & 0xFF) as usize;
        if next == 0 || next == cur {
            break;
        }
        cur = next;
    }
    clip
}

/// Captures the clip and soft edges a departing element was seen in (in logical points) from its
/// built parent. Under a turned parent, whose fade lies in its own space, starts hard.
#[doc(hidden)] pub fn seen_of(
    parent: Option<usize>,
    paint: &paint_state::PaintState,
    scale: f32,
) -> Seen {
    let raw_clip_px = screen_clip_of(parent, &paint.inh_scratch, &paint.inh_mods, &paint.inh_clips, &paint.inh_cold, &paint.turn_scratch);
    let nodes = paint.spatial.nodes();
    let child_sid = if nodes.is_empty() { 0 } else { parent.map_or(0, |pi| spatial_child_sid(&paint.spatial, pi)) };
    let clip_px = if child_sid != 0 { spatial_child_clip_px(nodes, child_sid, raw_clip_px) } else { raw_clip_px };
    let clip = clip_px_to_pt(clip_px, scale);
    let Some(h) = parent.and_then(|pi| paint.inh_scratch.get(pi)) else {
        return Seen { clip, fade: [0.0; 4], fade_origin: NO_CLIP };
    };
    if paint.inh_mod_of(h).turn != 0 {
        return Seen { clip, fade: [0.0; 4], fade_origin: NO_CLIP };
    }
    let cold = paint.inh_cold_of(h);
    let (fade_px, fade_origin_px) = if child_sid != 0 {
        let node_off = nodes.get(usize::from(child_sid)).map_or([0.0; 2], |sn| sn.offset);
        let local_origin = translate_clip(cold.fade_origin, node_off);
        if let Some((_, _, mut f, mut o)) = paint.spatial.active_fade_window(child_sid) {
            if has_nonzero_fade(cold.fade) {
                inherit_fade(&mut f, &mut o, clip_px, local_origin, cold.fade);
            }
            (f, o)
        } else {
            (cold.fade, local_origin)
        }
    } else {
        (cold.fade, cold.fade_origin)
    };
    Seen {
        clip,
        fade: fade_px_to_pt(fade_px, scale),
        fade_origin: clip_px_to_pt(fade_origin_px, scale),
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
#[doc(hidden)] pub fn blend_seen(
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
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub from: Seen,
    #[doc(hidden)] pub drawn: Seen,
    /// Packed `ScrollFade::stops` curve captured when `from` carried an explicit-stop fade
    /// (`> STOP_FADE_BIAS`), kept alive while the flight is airborne so unmounting the source
    /// viewport on the match commit does not reset the curve mid-flight.
    #[doc(hidden)] pub fade_stops: Option<[f32; 2]>,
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
#[doc(hidden)] pub struct FlightClips {
    entries: Vec<FlightClip>,
}

impl FlightClips {
    #[doc(hidden)] pub fn set(&mut self, id: NodeId, from: Seen, fade_stops: Option<[f32; 2]>) {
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

    #[doc(hidden)] pub fn remove(&mut self, id: NodeId) {
        self.entries.retain(|e| e.id != id);
    }

    #[doc(hidden)] pub fn keep(&mut self, flying: &[(NodeId, MRect)]) {
        if !self.entries.is_empty() {
            self.entries.retain(|e| flying.iter().any(|f| f.0 == e.id));
        }
    }

    #[inline]
    #[doc(hidden)] pub fn drawn(&self, id: NodeId) -> Option<Seen> {
        self.entries.iter().find(|e| e.id == id).map(|e| e.drawn)
    }

    /// Returns `(drawn, override_stops, fallback_stops)` for an active flight `id`.
    /// `override_stops` is `Some` when this flight's own captured curve takes precedence over
    /// `tree.fade_stops` (`!dest_has_stops && has_stop_fade(drawn.fade)`), so a mid-flight
    /// re-match keeps that curve even while an unrelated viewport with different stops is mounted.
    #[inline]
    #[doc(hidden)] pub fn drawn_with_stops(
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
    #[doc(hidden)] pub fn isolated_fade_stops(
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
    #[doc(hidden)] pub fn fade_stops(&self) -> Option<[f32; 2]> {
        self.entries.iter().rev().find_map(|e| e.fade_stops)
    }

    #[inline]
    #[doc(hidden)] pub fn drawn_px(&self, id: NodeId, scale: f32) -> Option<[f32; 4]> {
        self.drawn(id).map(|s| clip_pt_to_px(s.clip, scale))
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn apply(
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

    #[doc(hidden)] pub fn rest(&mut self) {
        crate::runtime::rest::shrink_vec(&mut self.entries, 16);
    }

    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.entries.capacity().saturating_mul(std::mem::size_of::<FlightClip>())
    }
}
