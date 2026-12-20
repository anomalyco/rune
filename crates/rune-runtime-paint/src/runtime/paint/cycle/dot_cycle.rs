//! Single-element wall-clock [`DotCycle`] painting, `PaintKeep` copy/re-sampling, `loop_step`
//! patching, and macOS Core Animation offload eligibility + overlap fallback.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[doc(hidden)] pub use crate::runtime::paint::state::{CaCaretCandidate, CaDotCandidate, HostCaretDraw, HostDotCycleDraw};

/// Recorded `DotCycle` slot inside `CyclePaint` for zero-repaint `loop_step` ticks when painted
/// on the GPU.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct DotCycleSlot {
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub first_inst: usize,
    #[doc(hidden)] pub count: usize,
    #[doc(hidden)] pub spec: crate::DotCycle,
    #[doc(hidden)] pub color: Color,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub srgb: bool,
    #[doc(hidden)] pub first_rect: [f32; 4],
    #[doc(hidden)] pub sampled_clock_bits: u64,
    #[doc(hidden)] pub reduced_motion: bool,
}

impl DotCycleSlot {
    #[inline]
    #[doc(hidden)] pub fn apply(&self, clock: f64, reduced_motion: bool, instances: &mut [Instance]) {
        resample_dot_slice(&mut instances[self.first_inst..self.first_inst + self.count], &self.spec, self.color, self.scale, self.srgb, clock, reduced_motion);
    }

    /// Whether this slot's already-painted GPU dots match `clock` and `reduced_motion` under
    /// [`crate::DotCycle::sample_clock`] quantization.
    #[inline]
    #[doc(hidden)] pub fn matches_sample(&self, clock: f64, reduced_motion: bool) -> bool {
        self.reduced_motion == reduced_motion
            && (self.spec.held(reduced_motion)
                || self.spec.sample_clock(clock).to_bits() == self.sampled_clock_bits)
    }

    /// Whether `self` and `other` represent the exact same painted GPU dot instances at
    /// `(clock, reduced_motion)` with zero shift.
    #[inline]
    #[doc(hidden)] pub fn same_painted_sample(
        &self,
        other: &Self,
        clock: f64,
        reduced_motion: bool,
    ) -> bool {
        self.matches_sample(clock, reduced_motion)
            && other.matches_sample(clock, reduced_motion)
            && self.first_inst == other.first_inst
            && self.count == other.count
            && self.spec == other.spec
            && self.color.r.to_bits() == other.color.r.to_bits()
            && self.color.g.to_bits() == other.color.g.to_bits()
            && self.color.b.to_bits() == other.color.b.to_bits()
            && self.color.a.to_bits() == other.color.a.to_bits()
            && self.scale.to_bits() == other.scale.to_bits()
            && self.srgb == other.srgb
            && self.first_rect.iter().zip(&other.first_rect).all(|(a, b)| a.to_bits() == b.to_bits())
    }

    #[inline]
    #[doc(hidden)] pub fn push_indices(&self, out: &mut Vec<u32>) {
        out.extend((self.first_inst as u32)..((self.first_inst + self.count) as u32));
    }

    #[inline]
    #[doc(hidden)] pub fn holds(&self, instances: &[Instance]) -> bool {
        self.count > 0
            && self.first_inst + self.count <= instances.len()
            && instances[self.first_inst].rect == self.first_rect
            && instances[self.first_inst..self.first_inst + self.count].iter().all(|q| q.kind() == Some(crate::render::Kind::Rect))
    }
}

/// Kept GPU dot-cycle metadata stored in `PaintKeep` for copy-time clock re-sampling.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct KeptGpuDot {
    #[doc(hidden)] pub slot: DotCycleSlot,
    #[doc(hidden)] pub wakes: bool,
    #[doc(hidden)] pub node_time_scale: f32,
    #[doc(hidden)] pub steppable: bool,
}

/// Per-node `DotCycle` record kept by [`PaintKeep`] across frames so unchanged sibling rows copy
/// cleanly and re-sample their dots at the paint clock without forcing an ancestor repaint.
#[derive(Clone)]
#[doc(hidden)] pub struct KeptDotCycle {
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub kind: KeptDotKind,
}

#[derive(Clone)]
#[doc(hidden)] pub enum KeptDotKind {
    Gpu(KeptGpuDot),
    Ca(CaDotCandidate),
}

/// Local paint parameters passed from `primitives.rs` to [`RuntimeCore::paint_dot_cycle`].
#[doc(hidden)] pub struct DotCyclePaint<'a> {
    #[doc(hidden)] pub i: usize,
    #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub w: f32,
    #[doc(hidden)] pub h: f32,
    #[doc(hidden)] pub sc: f32,
    #[doc(hidden)] pub o: f32,
    #[doc(hidden)] pub hairline_alpha: f32,
    #[doc(hidden)] pub effective_opacity: f32,
    #[doc(hidden)] pub base_opacity: f32,
    #[doc(hidden)] pub pinh: &'a Inh,
    #[doc(hidden)] pub pcold: &'a InhCold,
    #[doc(hidden)] pub content_clip: [f32; 4],
    #[doc(hidden)] pub fade: [f32; 4],
    #[doc(hidden)] pub vp: [f32; 4],
    #[doc(hidden)] pub mark: u32,
    #[doc(hidden)] pub isolate: bool,
    #[doc(hidden)] pub in_cache: bool,
    #[doc(hidden)] pub skip_paint: bool,
    #[doc(hidden)] pub in_open_layer: bool,
    #[doc(hidden)] pub loop_vis: bool,
    #[doc(hidden)] pub turn_index: u32,
    #[doc(hidden)] pub direct_shape_turn: Option<(f32, [f32; 2])>,
    #[doc(hidden)] pub cover: Option<(f32, [f32; 2])>,
}

/// Samples one dot's opacity factor in `0.0..=1.0` at `clock`, or its frozen pose when `held`
/// ([`crate::DotCycle::held`]: reduced motion, and the cycle isn't essential).
#[inline]
#[doc(hidden)] pub fn sample_dot_opacity(dot: &crate::DotCycleDot, clock: f64, held: bool) -> f32 {
    match dot.cycle {
        Some(c) if !held => c.sample(clock).clamp(0.0, 1.0),
        Some(c) => c.still.clamp(0.0, 1.0),
        None => dot.still.clamp(0.0, 1.0),
    }
}

/// Re-samples a contiguous GPU slice of dot instances in place at `clock`.
#[inline]
#[doc(hidden)] pub fn resample_dot_slice(
    slice: &mut [Instance],
    spec: &crate::DotCycle,
    color: Color,
    scale: f32,
    srgb: bool,
    clock: f64,
    reduced_motion: bool,
) {
    let held = spec.held(reduced_motion);
    let sampled_clock = spec.sample_clock(clock);
    for (inst, dot) in slice.iter_mut().zip(spec.dots.iter()) {
        let v = sample_dot_opacity(dot, sampled_clock, held);
        let dot_o = scale * v;
        let base = blend::flat_base(color, srgb, color.a * dot_o < 1.0);
        inst.fill = base.map(|c| c * dot_o);
        inst.params[3] = dot_o;
    }
}

/// Anti-aliasing apron (device pixels) matching `shader.wgsl`'s `grow = 1.0` for `KIND_RECT`
/// (`blur == 0.0`), ensuring no dot fragment or AA pixel can touch an active soft-fade ramp or
/// hard-AA clip boundary on a faded edge.
const DOT_FADE_AA_MARGIN: f32 = 1.0;

/// Open-clip sentinel threshold matching `rune_paint::place::OPEN_EDGE`
/// (`NO_CLIP = [-1e6, -1e6, 1e6, 1e6]`).
const OPEN_CLIP_EDGE: f32 = 1e6;

/// Verifies that `bounds` (`[left, top, right, bottom]` in device pixels), padded by
/// [`DOT_FADE_AA_MARGIN`], lies strictly clear of every active soft-fade ramp on `clip`
/// (`[left, top, right, bottom]` matching `pack_fade` and `clip.wgsl`'s `clip_alpha_stops`),
/// returning the packed fade words for reuse on late overlap fallback.
///
/// Fails closed (`None`) if any fade/clip/origin coordinate is non-finite, `clip` is empty, or an
/// active faded edge sits at `NO_CLIP` (`|edge| >= 1e6`). Supports smoothstep (`> 0`), linear
/// (`< 0`), and explicit-stop (`> STOP_FADE_BIAS`) widths as well as partial `scroll_fade` ramps
/// whose `fade_origin` starts outside `clip`. Saturated (`off_u >= 127`) and underflowed
/// (`w_shader == 0.0`) faded edges still enforce full `DOT_FADE_AA_MARGIN` hard-AA clearance.
#[doc(hidden)] pub fn clear_of_soft_fade(
    bounds: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
    fade_origin: [f32; 4],
) -> Option<[u32; 4]> {
    if fade == [0.0; 4] {
        // Pack even on zero fade so `-0.0` sign bits match `pack_fade` bit-for-bit on fallback.
        return Some(crate::render::pack_fade(fade, fade_origin, clip));
    }
    if bounds.iter().any(|v| !v.is_finite())
        || bounds[2] <= bounds[0]
        || bounds[3] <= bounds[1]
        || clip.iter().any(|v| !v.is_finite())
        || clip[2] <= clip[0]
        || clip[3] <= clip[1]
        || fade.iter().any(|v| !v.is_finite())
    {
        return None;
    }
    let packed = crate::render::pack_fade(fade, fade_origin, clip);
    let (unpacked_w, unpacked_off) = crate::render::unpack_fade(packed);
    let pad = DOT_FADE_AA_MARGIN;
    for edge in 0..4 {
        if fade[edge] == 0.0 {
            continue;
        }
        // Active soft-fade edges must be bounded by a real clip and origin (never `NO_CLIP`).
        if !fade_origin[edge].is_finite()
            || clip[edge].abs() >= OPEN_CLIP_EDGE
            || fade_origin[edge].abs() >= OPEN_CLIP_EDGE
        {
            return None;
        }
        let off_u = (packed[2] >> (edge * 8)) & 0x7f;
        let band = if off_u >= 127 {
            // `clip.wgsl` evaluates `off_u >= 127` as a hard clip (`ramp(hard[edge], 0.0)`),
            // which still applies 1 px AA across `clip[edge]`.
            0.0
        } else {
            let w_shader = unpacked_w[edge].abs();
            if !w_shader.is_finite() {
                return None;
            }
            if w_shader == 0.0 {
                // Subnormal / underflowed f16 width also evaluates as a hard clip in `clip.wgsl`.
                0.0
            } else {
                // `clip.wgsl` reaches alpha 1.0 once
                // `hard[edge] + unpacked_off[edge] * w_shader >= w_shader`, i.e.
                // `hard[edge] >= w_shader * (1.0 - unpacked_off[edge])`.
                w_shader * (1.0 - unpacked_off[edge])
            }
        };
        let clear = match edge {
            0 => bounds[0] - pad >= clip[0] + band, // left
            1 => bounds[1] - pad >= clip[1] + band, // top
            2 => bounds[2] + pad <= clip[2] - band, // right
            _ => bounds[3] + pad <= clip[3] - band, // bottom
        };
        if !clear {
            return None;
        }
    }
    Some(packed)
}

/// Validates finite positive geometry (all dots inside `[0, spec.view]`) and keyframe stops for
/// Core Animation offload (>= 1 animated dot).
fn ca_stops_valid(spec: &crate::DotCycle) -> bool {
    if !spec.view.is_finite() || spec.view <= 0.0 || spec.dots.is_empty() { return false; }
    let mut any_anim = false;
    for d in spec.dots {
        if !(d.x.is_finite() && d.y.is_finite() && d.size.is_finite() && d.size > 0.0
            && d.x >= 0.0 && d.y >= 0.0 && d.x + d.size <= spec.view && d.y + d.size <= spec.view
            && d.radius.is_finite() && d.radius >= 0.0 && d.still.is_finite())
        { return false; }
        if let Some(c) = d.cycle {
            if c.stops.is_empty() || !c.period.is_finite() || c.period <= 0.0 || !c.phase.is_finite() { return false; }
            let mut prev = f32::NEG_INFINITY;
            for &(at, a) in c.stops {
                if !(at.is_finite() && (0.0..=1.0).contains(&at) && at >= prev && a.is_finite() && (0.0..=1.0).contains(&a)) {
                    return false;
                }
                prev = at;
            }
            any_anim = true;
        }
    }
    any_anim
}

/// Whether all dots stay strictly above the `0.0005` primitive alpha cull across every stop.
fn all_dots_emitted_stably(spec: &crate::DotCycle, color: Color, scale: f32) -> bool {
    if !(spec.view.is_finite() && spec.view > 0.0) || spec.dots.is_empty() || color.a <= 0.0 || scale <= 0.0 { return false; }
    spec.dots.iter().all(|d| {
        if !(d.size.is_finite() && d.size > 0.0) { return false; }
        match d.cycle {
            Some(c) => valid_stops(c).is_some_and(|(lo, _)| color.a * scale * lo > 0.0005 + 1e-6),
            None => d.still.is_finite() && color.a * scale * d.still.clamp(0.0, 1.0) > 0.0005 + 1e-6,
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn emit_gpu_dots(
    out: &mut Vec<Instance>, spec: &crate::DotCycle, rect_px: [f32; 4], mirror_x: bool, continuous: bool,
    ink: Color, opacity_scale: f32, srgb: bool, clip: [f32; 4], fade: [u32; 4], clock: f64, reduced_motion: bool,
) -> usize {
    if !(spec.view.is_finite() && spec.view > 0.0 && rect_px[2] > 0.0 && rect_px[3] > 0.0) { return 0; }
    let (ux, uy) = (rect_px[2] / spec.view, rect_px[3] / spec.view);
    let ur = ux.min(uy);
    let start = out.len();
    let held = spec.held(reduced_motion);
    let sampled_clock = spec.sample_clock(clock);
    for dot in spec.dots {
        let (dw, dh) = (dot.size * ux, dot.size * uy);
        if !(dw > 0.0 && dh > 0.0) { continue; }
        let dot_o = opacity_scale * sample_dot_opacity(dot, sampled_clock, held);
        let fill = blend::flat_base(ink, srgb, ink.a * dot_o < 1.0).map(|c| c * dot_o);
        if fill[3] <= 0.0005 { continue; }
        let dx = if mirror_x { (spec.view - dot.x - dot.size) * ux } else { dot.x * ux };
        let dy = dot.y * uy;
        let rad = (dot.radius * ur).max(0.0);
        let r = if continuous { -rad } else { rad };
        out.push(Instance {
            rect: [rect_px[0] + dx, rect_px[1] + dy, dw, dh], radii: [r; 4], fill,
            border: [0.0; 4], params: [0.0, KIND_RECT, 0.0, dot_o], uv: [0.0; 4], clip, fade,
        });
    }
    out.len() - start
}

fn instance_overlaps_rect(q: &Instance, vis: [f32; 4]) -> bool {
    // Spatial-tagged instances use content-local coords while `vis` is in window space.
    if q.spatial_id() != 0 { return true; }
    let kind = q.kind();
    if kind == Some(crate::render::Kind::LayerEnd) { return false; }
    if kind == Some(crate::render::Kind::Layer) {
        if q.params[0] == 0.0 && q.params[2] == 0.0 && q.params[3] == 0.0 && q.border[1] == 0.0 && q.radii == [0.0; 4] {
            return false;
        }
        return q.clip[2] > vis[0] && q.clip[0] < vis[2] && q.clip[3] > vis[1] && q.clip[1] < vis[3];
    }
    let raw = if kind == Some(crate::render::Kind::Rect) && q.params[2] == 0.0 && q.uv == [0.0; 4] {
        [q.rect[0], q.rect[1], q.rect[0] + q.rect[2], q.rect[1] + q.rect[3]]
    } else if let Some((x0, y0, x1, y1)) = q.damage_quad_bounds() {
        [x0, y0, x1, y1]
    } else {
        return false;
    };
    let b = intersect(raw, q.clip);
    b[2] > vis[0] && b[0] < vis[2] && b[3] > vis[1] && b[1] < vis[3]
}

fn edges_overlapped(vis: [f32; 4], after_instance: usize, instances: &[Instance], surfaces: &[crate::render::PaintSurfaceDraw]) -> bool {
    if instances[after_instance..].iter().any(|q| instance_overlaps_rect(q, vis)) { return true; }
    #[cfg(feature = "media")]
    {
        surfaces.iter().any(|s| {
            s.before_instance as usize >= after_instance && {
                let b = intersect([s.rect[0], s.rect[1], s.rect[0] + s.rect[2], s.rect[1] + s.rect[3]], s.clip);
                b[2] > vis[0] && b[0] < vis[2] && b[3] > vis[1] && b[1] < vis[3]
            }
        })
    }
    #[cfg(not(feature = "media"))]
    {
        let _ = surfaces;
        false
    }
}

fn candidate_overlapped(cand: &CaDotCandidate, after_instance: usize, instances: &[Instance], surfaces: &[crate::render::PaintSurfaceDraw]) -> bool {
    edges_overlapped(cand.visible_edges, after_instance, instances, surfaces)
}

fn shift_slot_kind(kind: &mut SlotKind, at: usize, delta: usize) {
    let bump = |idx: &mut usize| if *idx >= at { *idx += delta; };
    match kind {
        SlotKind::Rect { at: a, .. } => bump(a),
        SlotKind::Layer { at: a, end, .. } => { bump(a); bump(end); }
        SlotKind::Instances(items) => { for it in items { bump(&mut it.at); } }
    }
}

impl CyclePaint {
    /// Shifts all recorded instance indices at or after `at` upward by `delta` after a late
    /// fallback splice into `RuntimeCore::instances`.
    #[doc(hidden)] pub fn shift_after(&mut self, at: usize, delta: usize) {
        if delta == 0 { return; }
        let bump = |idx: &mut usize| if *idx >= at { *idx += delta; };
        for s in &mut self.slots { shift_slot_kind(&mut s.kind, at, delta); }
        for s in &mut self.sequences { shift_slot_kind(&mut s.kind, at, delta); }
        for s in &mut self.dot_cycles { bump(&mut s.first_inst); }
        for r in &mut self.rotations { bump(&mut r.at); }
        for ic in &mut self.icons { bump(&mut ic.at); }
        for ts in &mut self.track_slots { shift_slot_kind(&mut ts.kind, at, delta); }
        for fs in &mut self.fill_slots { bump(&mut fs.at); }
        if let Some(cp) = self.caret_pulse.as_mut() { for (idx, _) in &mut cp.rects { bump(idx); } }
        for sl in &mut self.slides {
            if sl.instances.start >= at {
                sl.instances.start += delta;
                sl.instances.end += delta;
            } else if sl.instances.end > at {
                sl.instances.end += delta;
            }
        }
        self.scrolls.retain(|sc| sc.inst.end <= at);
    }
}

impl PaintCycleDotCycleCoreExt for RuntimeCore {
    fn arm_dot_cycle_wake(&mut self, spec: &crate::DotCycle, wakes: bool, node_time_scale: f32, ambient_slot: Option<&mut Option<f64>>) {
        if !wakes || spec.held(self.reduced_motion) || !self.frame.live.visible() || !spec.has_animated_dots() { return; }
        self.paint.fast.or_insert().had_painted_loop = true;
        if let Some((hz, dt)) = crate::runtime::paint::helpers::dot_cycle_wake_rate(spec, self.host.renderer_kind.is_cpu()) {
            if node_time_scale > 0.0 {
                match ambient_slot {
                    Some(amb) => *amb = Some(amb.map_or(dt, |a| a.min(dt))),
                    None => self.paint.dot_cycle_ambient = Some(self.paint.dot_cycle_ambient.map_or(dt, |a| a.min(dt))),
                }
                let next_clock = if self.clock >= 0.0 {
                    (((self.clock * hz) + 1e-9).floor() + 1.0) / hz
                } else {
                    self.clock + dt
                };
                let wait = (next_clock - self.clock).max(1e-9);
                self.motion.arm_loop_wake(next_clock, self.t + wait * f64::from(self.time_scale));
            }
        } else if self.time_scale > 0.0 && node_time_scale > 0.0 {
            self.motion.mark_loops_active(true);
        }
    }

    /// Paints an element's [`crate::DotCycle`] either as a macOS Core Animation candidate (0 GPU
    /// dot instances, 0 wakes) or directly as GPU `KIND_RECT` dot instances with `CyclePaint` and
    /// `PaintKeep` tracking.
    #[cold]
    #[inline(never)]
    fn paint_dot_cycle(&mut self, p: DotCyclePaint<'_>) {
        let Some(spec) = self.tree.node(p.i).vis.cold.get().and_then(|c| c.dot_cycle.as_deref()).copied() else { return };
        if !(spec.view.is_finite() && spec.view > 0.0 && p.w > 0.0 && p.h > 0.0 && spec.color.a > 0.0) { return; }
        let n = self.tree.node(p.i);
        let (node_id, continuous, mirror_x) = (n.id, n.vis_flags.continuous_corners(), n.flow() == crate::el::Flow::Rtl);
        let node_time_scale = self.scene.store().node_time_scale(node_id);
        let wakes = !spec.held(self.reduced_motion) && p.loop_vis && p.base_opacity >= 1.0 / 255.0 && spec.has_animated_dots();
        let visible_edges = intersect(p.r, intersect(p.content_clip, p.vp));
        let vis_non_empty = visible_edges[2] > visible_edges[0] && visible_edges[3] > visible_edges[1];
        let no_filter = p.pcold.brightness == 1.0 && n.vis.brightness == 1.0
            && n.vis.hover_brightness.is_none() && n.vis.press_brightness.is_none()
            && !self.scene.store().is_animating(node_id, P_BRIGHTNESS)
            && n.vis.resolve_color_matrix(p.pcold.color_matrix).is_none();

        let in_cached_subtree = p.in_cache || self.paint.cache_inside_scratch.get(p.i).copied().unwrap_or(false);
        let own_mask_or_fold = self.paint.row_mask_at(p.i) >= 0.0
            || self.scene.presented(node_id).is_some_and(|pr| !pr.mask.is_none());
        let fade_origin = p.pcold.paint_fade_origin;
        let ca_base_eligible = self.paint.native_dot_cycles && !self.paint.is_snapshot() && !self.paint.spatial.has_open() && !spec.held(self.reduced_motion)
            && self.frame.live.visible() && self.time_scale > 0.0 && node_time_scale > 0.0 && self.paint.srgb_blend
            && !self.paint.is_capturing_retained() && !self.paint.has_manual_retained_layers() && self.motion.flying.is_empty() && self.motion.flights().is_empty()
            && !self.subtree_exiting(p.i) && self.modal_member(p.i)
            && !p.in_open_layer && !p.isolate && !in_cached_subtree && !p.skip_paint
            && p.turn_index == 0 && p.direct_shape_turn.is_none() && p.cover.is_none() && (p.sc - 1.0).abs() <= 1e-5
            && p.effective_opacity >= 1.0 - 1e-4 && p.o >= 1.0 - 1e-4 && p.pinh.opacity >= 1.0 - 1e-4
            && self.paint.inh_mod_of(p.pinh).paint_opacity >= 1.0 - 1e-4 && n.vis.layer_opacity >= 1.0 - 1e-4
            && n.vis.paint_alpha >= 1.0 - 1e-4 && p.hairline_alpha >= 1.0 - 1e-4
            && p.pcold.blur == 0.0 && n.vis.blur == 0.0 && n.vis.backdrop_blur == 0.0
            && p.pcold.rounded.is_none() && n.vis.clip_radius.is_none() && n.vis.clip_corners.is_none()
            && n.vis.slant == 0.0 && !n.vis.has_layer_affine() && n.vis.rotate == 0.0 && !n.vis.has_3d_static()
            && n.vis.blend_mode.is_normal() && n.vis.layer_filter().is_linear() && !n.vis.layer_mips() && n.vis.cutouts.is_empty() && n.vis.mask.is_none()
            && n.vis.motion_blur.is_none() && n.vis.shader.is_none() && n.vis.effect.is_none() && !n.vis_flags.cache()
            && n.text().is_none_or(|t| !t.truncate_fade && t.cold.live.is_none())
            && no_filter && vis_non_empty && ca_stops_valid(&spec);

        let ca_packed_fade = (ca_base_eligible && (p.fade == [0.0; 4] || !own_mask_or_fold))
            .then(|| clear_of_soft_fade(p.r, p.content_clip, p.fade, fade_origin))
            .flatten();

        if let Some(packed_fade) = ca_packed_fade {
            let ca_seq = self.paint.next_ca_seq();
            let cand = CaDotCandidate {
                ca_seq,
                node: p.i, id: node_id, after_instance: self.instances.len(),
                retained_slot: self.paint.eligible_retained_capture_count(),
                rect: [p.r[0], p.r[1], p.w, p.h], visible_edges, content_clip: p.content_clip,
                packed_fade,
                color: spec.color, opacity: 1.0, srgb: self.paint.srgb_blend,
                continuous, mirror_x, mark: p.mark, wakes, node_time_scale, spec,
            };
            self.paint.ca_dot_candidates.push(cand.clone());
            if self.paint.keep.or_init().recording && !self.paint.keep.or_init().in_lifted {
                self.paint.keep.or_insert().dot_cycles.push(KeptDotCycle { node: p.i, kind: KeptDotKind::Ca(cand) });
            }
            return;
        }

        let srgb = self.paint.srgb_blend;
        let first_inst = self.instances.len();
        let packed_fade = crate::render::pack_fade(p.fade, p.content_clip, p.content_clip);
        let count = emit_gpu_dots(
            &mut self.instances, &spec, [p.r[0], p.r[1], p.w, p.h], mirror_x, continuous,
            spec.color, p.o, srgb, p.content_clip, packed_fade, self.clock, self.reduced_motion,
        );
        self.arm_dot_cycle_wake(&spec, wakes, node_time_scale, None);
        let stable = count == spec.dots.len() && all_dots_emitted_stably(&spec, spec.color, p.o);
        let steppable = stable && wakes && !p.in_cache && !p.skip_paint && !p.isolate
            && p.turn_index == 0 && p.direct_shape_turn.is_none() && p.cover.is_none() && no_filter
            && self.paint.keep.or_init().cycles.open.is_none() && !self.paint.keep.or_init().cycles.has_open_cycle();
        if wakes { self.paint.keep.or_insert().cycles.dot_cycle_count += 1; }
        let sampled_clock_bits = spec.sample_clock(self.clock).to_bits();
        let slot = (count > 0).then(|| DotCycleSlot {
            node: p.i, first_inst, count, spec, color: spec.color, scale: p.o, srgb,
            first_rect: self.instances[first_inst].rect,
            sampled_clock_bits,
            reduced_motion: self.reduced_motion,
        });
        if steppable && let Some(s) = slot { self.paint.keep.or_insert().cycles.dot_cycles.push(s); }
        if self.paint.keep.or_init().recording && !self.paint.keep.or_init().in_lifted {
            if let Some(s) = slot.filter(|_| stable && no_filter) {
                self.paint.keep.or_insert().dot_cycles.push(KeptDotCycle {
                    node: p.i,
                    kind: KeptDotKind::Gpu(KeptGpuDot { slot: s, wakes, node_time_scale, steppable }),
                });
            } else if wakes {
                self.paint.keep.or_insert().recs[p.i].set_keep(false);
            }
        }
    }

    /// Re-samples and re-registers any [`KeptDotCycle`] entries in a subtree copied by `PaintKeep`.
    fn keep_copy_dot_cycles(
        &mut self, i: usize, o: usize, len: usize, was_inst0: u32, new_inst0: usize, shift_px: [f32; 2],
    ) {
        let prev_len = self.paint.keep.or_init().prev_dot_cycles.len();
        if prev_len == 0 { return; }
        let end_o = o + len;
        for idx in 0..prev_len {
            let kd = &self.paint.keep.or_init().prev_dot_cycles[idx];
            if kd.node < o || kd.node >= end_o { continue; }
            let new_node = i + (kd.node - o);
            let kind = kd.kind.clone();
            match kind {
                KeptDotKind::Gpu(mut g) => {
                    g.slot.node = new_node;
                    g.slot.first_inst = g.slot.first_inst - was_inst0 as usize + new_inst0;
                    g.slot.first_rect[0] += shift_px[0];
                    g.slot.first_rect[1] += shift_px[1];
                    if shift_px != [0.0, 0.0] || !g.slot.matches_sample(self.clock, self.reduced_motion) {
                        g.slot.apply(self.clock, self.reduced_motion, &mut self.instances);
                        self.paint.keep.or_insert().invalidate_clean_inst_spans_from(g.slot.first_inst);
                        g.slot.sampled_clock_bits = g.slot.spec.sample_clock(self.clock).to_bits();
                        g.slot.reduced_motion = self.reduced_motion;
                    }
                    self.arm_dot_cycle_wake(&g.slot.spec, g.wakes, g.node_time_scale, None);
                    if g.wakes { self.paint.keep.or_insert().cycles.dot_cycle_count += 1; }
                    if g.steppable { self.paint.keep.or_insert().cycles.dot_cycles.push(g.slot); }
                    self.paint.keep.or_insert().dot_cycles.push(KeptDotCycle { node: new_node, kind: KeptDotKind::Gpu(g) });
                }
                KeptDotKind::Ca(mut cand) => {
                    cand.node = new_node;
                    cand.after_instance = cand.after_instance - was_inst0 as usize + new_inst0;
                    cand.retained_slot = self.paint.eligible_retained_capture_count();
                    cand.rect[0] += shift_px[0];
                    cand.rect[1] += shift_px[1];
                    cand.visible_edges[0] += shift_px[0];
                    cand.visible_edges[1] += shift_px[1];
                    cand.visible_edges[2] += shift_px[0];
                    cand.visible_edges[3] += shift_px[1];
                    let mut replayed = cand.clone();
                    replayed.ca_seq = self.paint.next_ca_seq();
                    self.paint.ca_dot_candidates.push(replayed);
                    self.paint.keep.or_insert().dot_cycles.push(KeptDotCycle { node: new_node, kind: KeptDotKind::Ca(cand) });
                }
            }
        }
    }

    /// Adjusts `PaintKeep::dot_cycles` when a layer opened at `start` with `layer_opacity` folds
    /// into its lone primitive, shifting indices down and preserving the folded opacity scale.
    fn unmark_dot_cycles_after(
        k: &mut PaintKeep, start: usize, owner_slot: u8, layer_opacity: f32,
    ) {
        for kd in &mut k.dot_cycles {
            if k.recs.get(kd.node).is_some_and(|r| r.capture_slot() != owner_slot) { continue; }
            match &mut kd.kind {
                KeptDotKind::Gpu(g) if g.slot.first_inst > start => {
                    g.slot.first_inst -= 1;
                    g.slot.scale *= layer_opacity;
                }
                KeptDotKind::Ca(c) if c.after_instance > start => c.after_instance -= 1,
                _ => {}
            }
        }
    }

    /// Rebases GPU `KeptDotCycle` instance offsets inside a closing eligible retained capture.
    fn rebase_retained_dot_cycles(
        k: &mut PaintKeep, start_node: usize, end_node: usize, inst_start: usize, slot: u8,
    ) {
        for kd in &mut k.dot_cycles {
            if kd.node < start_node || kd.node >= end_node { continue; }
            if k.recs.get(kd.node).is_none_or(|r| r.capture_slot() != slot) { continue; }
            if let KeptDotKind::Gpu(g) = &mut kd.kind {
                g.slot.first_inst = g.slot.first_inst.saturating_sub(inst_start);
                g.steppable = false;
            }
        }
    }

    /// Debug builds: compares `now_insts` against `was_insts`, re-sampling any GPU `KeptDotCycle`
    /// slices inside `o..o + len` at `self.clock` so `keep_check` verifies exact parity.
    #[cfg(debug_assertions)]
    fn keep_check_instances_match(
        &self, o: usize, len: usize, was_inst0: u32, now_insts: &[Instance], was_insts: &[Instance],
    ) -> bool {
        let bytes = bytemuck::cast_slice::<Instance, u8>;
        match self.resampled_was_instances_for_shift(o, len, was_inst0, was_insts) {
            Some(resampled) => bytes(now_insts) == bytes(&resampled),
            None => bytes(now_insts) == bytes(was_insts),
        }
    }

    /// Debug builds: returns a resampled copy of `was_insts` when `o..o + len` holds any GPU
    /// `KeptDotCycle` so `keep_check` and `shift::check_shifted` verify exact parity.
    #[cfg(debug_assertions)]
    fn resampled_was_instances_for_shift(
        &self, o: usize, len: usize, was_inst0: u32, was_insts: &[Instance],
    ) -> Option<Vec<Instance>> {
        if self.paint.keep.or_init().prev_dot_cycles.is_empty() { return None; }
        let end_o = o + len;
        let has_gpu = self.paint.keep.or_init().prev_dot_cycles.iter()
            .any(|kd| kd.node >= o && kd.node < end_o && matches!(kd.kind, KeptDotKind::Gpu(_)));
        if !has_gpu { return None; }
        let mut resampled = was_insts.to_vec();
        for kd in &self.paint.keep.or_init().prev_dot_cycles {
            if kd.node < o || kd.node >= end_o { continue; }
            if let KeptDotKind::Gpu(g) = &kd.kind {
                let rel = g.slot.first_inst - was_inst0 as usize;
                if rel + g.slot.count <= resampled.len() {
                    resample_dot_slice(&mut resampled[rel..rel + g.slot.count], &g.slot.spec, g.slot.color, g.slot.scale, g.slot.srgb, self.clock, self.reduced_motion);
                }
            }
        }
        Some(resampled)
    }

    /// Resolves pending macOS Core Animation dot-cycle candidates after all normal nodes, modals,
    /// popups, sticky headers, tooltips, and drag previews have emitted their instances.
    #[inline]
    fn resolve_ca_dot_cycles(&mut self, ambient: &mut Option<f64>) {
        if let Some(dt) = self.paint.dot_cycle_ambient.take() {
            *ambient = Some(ambient.map_or(dt, |a| a.min(dt)));
        }
        if self.paint.ca_dot_candidates.is_empty() { return; }
        self.resolve_ca_dot_cycles_cold(ambient);
    }

    #[cold]
    #[inline(never)]
    fn resolve_ca_dot_cycles_cold(&mut self, ambient: &mut Option<f64>) {
        let candidates = std::mem::take(&mut self.paint.ca_dot_candidates);
        let retained_active = self.paint.has_active_retained_layers();
        let retained_busy = self.paint.has_busy_retained_layers();
        let mut fallbacks = Vec::new();
        for cand in candidates {
            let base_at = cand.after_instance;
            let comp_at = if retained_active {
                self.paint
                    .present
                    .as_deref()
                    .map_or(base_at, |b| b.composited_offset_for_capture(base_at, cand.retained_slot))
                    .min(self.instances.len())
            } else {
                base_at
            };
            let covered_by_later_caret = self.paint.ca_caret_candidates.iter().any(|cc| {
                cc.ca_seq > cand.ca_seq
                    && cc.visible_edges[2] > cand.visible_edges[0]
                    && cc.visible_edges[0] < cand.visible_edges[2]
                    && cc.visible_edges[3] > cand.visible_edges[1]
                    && cc.visible_edges[1] < cand.visible_edges[3]
            });
            if retained_busy || covered_by_later_caret || candidate_overlapped(&cand, comp_at, &self.instances, &self.surfaces) {
                fallbacks.push((cand, base_at, comp_at));
            } else {
                self.paint.host_dot_cycles.push(cand.to_host_draw());
            }
        }
        if fallbacks.is_empty() { return; }
        let mut scratch = Vec::with_capacity(32);
        for (cand, base_at, at) in fallbacks.into_iter().rev() {
            scratch.clear();
            let count = emit_gpu_dots(
                &mut scratch, &cand.spec, cand.rect, cand.mirror_x, cand.continuous,
                cand.color, cand.opacity, cand.srgb, cand.content_clip, cand.packed_fade, self.clock, self.reduced_motion,
            );
            if count > 0 {
                let first_rect = scratch[0].rect;
                self.splice_ca_fallback(base_at, at, cand.retained_slot, cand.mark, &scratch, retained_active);
                for cc in &mut self.paint.ca_caret_candidates {
                    if (cc.after_instance, cc.retained_slot, cc.ca_seq)
                        > (base_at, cand.retained_slot, cand.ca_seq)
                    {
                        cc.after_instance += count;
                    }
                }
                let stable = count == cand.spec.dots.len() && all_dots_emitted_stably(&cand.spec, cand.color, cand.opacity);
                if cand.wakes {
                    self.paint.keep.or_insert().cycles.dot_cycle_count += 1;
                    if stable {
                        self.paint.keep.or_insert().cycles.dot_cycles.push(DotCycleSlot {
                            node: cand.node, first_inst: at, count, spec: cand.spec,
                            color: cand.color, scale: cand.opacity, srgb: cand.srgb, first_rect,
                            sampled_clock_bits: cand.spec.sample_clock(self.clock).to_bits(),
                            reduced_motion: self.reduced_motion,
                        });
                    }
                }
            }
            self.arm_dot_cycle_wake(&cand.spec, cand.wakes, cand.node_time_scale, Some(ambient));
        }
    }

    fn splice_ca_fallback(
        &mut self,
        base_at: usize,
        at: usize,
        retained_slot: usize,
        mark: u32,
        scratch: &[Instance],
        retained_active: bool,
    ) {
        let count = scratch.len();
        self.instances.splice(at..at, scratch.iter().copied());
        if self.track_marks {
            if self.marks.len() < at { self.marks.resize(at, 0); }
            self.marks.splice(at..at, std::iter::repeat_n(mark, count));
            if mark != 0 { self.paint.has_compositor_markers = true; }
        }
        if retained_active && let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.insert_base_instances_at_capture(
                base_at,
                retained_slot,
                scratch,
                self.track_marks.then_some(mark),
            );
        }
        #[cfg(feature = "media")]
        for s in &mut self.surfaces { if s.before_instance as usize >= at { s.before_instance += count as u32; } }
        for es in &mut self.paint.element_shaders { if es.layer_instance as usize >= at { es.layer_instance += count as u32; } }
        for lm in &mut self.paint.layer_masks { if lm.layer_instance as usize >= at { lm.layer_instance += count as u32; } }
        for mb in &mut self.paint.layer_motion_blurs { if mb.layer_instance as usize >= at { mb.layer_instance += count as u32; } }
        for sfb in &mut self.paint.layer_scroll_fade_blurs { sfb.shift_instances_from(at as u32, count as u32); }
        for ds in &mut self.paint.layer_drop_shadows { ds.shift_instances_from(at as u32, count as u32); }
        for bf in &mut self.paint.backdrop_filters { if bf.instance as usize >= at { bf.instance += count as u32; } }
        for eb in &mut self.paint.effect_backdrops { if eb.at as usize >= at { eb.at += count as u32; } }
        self.paint.keep.or_insert().cycles.shift_after(at, count);
        self.paint.shift_selection_rect_indices_from(at, count);
        let k = self.paint.keep.or_insert();
        (k.off_once, k.recording) = (true, false); k.dot_cycles.clear(); k.clear_clean_inst_spans();
    }

    #[inline]
    fn resolve_ca_carets(&mut self) {
        if !self.paint.ca_caret_candidates.is_empty() {
            self.resolve_ca_carets_cold();
        }
        self.paint.in_paint_build.set(false);
        if let Some(due) = self.paint.caret_blink_wake_due.take()
            && (self.paint.gpu_caret_blink || self.paint.host_carets.is_empty())
        {
            self.wake_for_caret_blink(due);
        }
    }

    #[cold]
    #[inline(never)]
    fn resolve_ca_carets_cold(&mut self) {
        let candidates = std::mem::take(&mut self.paint.ca_caret_candidates);
        let retained_active = self.paint.has_active_retained_layers();
        let retained_busy = self.paint.has_busy_retained_layers();
        let mut overlapped_nodes: Vec<NodeId> = Vec::new();
        let mut comp_ats: Vec<usize> = Vec::with_capacity(candidates.len());
        for cand in &candidates {
            let base_at = cand.after_instance;
            let comp_at = if retained_active {
                self.paint
                    .present
                    .as_deref()
                    .map_or(base_at, |b| b.composited_offset_for_capture(base_at, cand.retained_slot))
                    .min(self.instances.len())
            } else {
                base_at.min(self.instances.len())
            };
            comp_ats.push(comp_at);
            let hits_dot = self.paint.host_dot_cycles.iter().any(|dc| {
                let v = cand.visible_edges;
                dc.clip[0] + dc.clip[2] > v[0] && dc.clip[0] < v[2]
                    && dc.clip[1] + dc.clip[3] > v[1] && dc.clip[1] < v[3]
            });
            if retained_busy
                || hits_dot
                || edges_overlapped(cand.visible_edges, comp_at, &self.instances, &self.surfaces)
            {
                if !overlapped_nodes.contains(&cand.id) {
                    overlapped_nodes.push(cand.id);
                }
            }
        }
        let mut fallbacks: Vec<(CaCaretCandidate, usize)> = Vec::new();
        for (cand, comp_at) in candidates.into_iter().zip(comp_ats) {
            if overlapped_nodes.contains(&cand.id) {
                fallbacks.push((cand, comp_at));
            } else {
                self.paint.host_carets.push(cand.to_host_draw());
            }
        }
        if fallbacks.is_empty() { return; }
        self.paint.gpu_caret_blink = true;
        // Group consecutive fallback carets sharing `(node, after_instance, retained_slot)` and
        // splice in reverse paint order so earlier offsets stay valid.
        let mut end = fallbacks.len();
        let mut scratch = Vec::with_capacity(4);
        while end > 0 {
            let (ref last, comp_at) = fallbacks[end - 1];
            let (node, base_at, retained_slot, mark, target, started, timing, color, opacity, srgb, loop_vis) = (
                last.node, last.after_instance, last.retained_slot, last.mark,
                last.target, last.started, last.timing, last.color, last.opacity, last.srgb, last.loop_vis,
            );
            let mut start = end - 1;
            while start > 0
                && fallbacks[start - 1].0.node == node
                && fallbacks[start - 1].0.after_instance == base_at
                && fallbacks[start - 1].0.retained_slot == retained_slot
            {
                start -= 1;
            }
            scratch.clear();
            for (cand, _) in &fallbacks[start..end] {
                let cc = if cand.blink_alpha <= 0.0 {
                    [0.0; 4]
                } else {
                    premul(cand.color, cand.opacity * cand.blink_alpha, cand.srgb)
                };
                scratch.push(rect_inst(cand.rect, cc, cand.radius, cand.clip, cand.fade));
            }
            self.splice_ca_fallback(base_at, comp_at, retained_slot, mark, &scratch, retained_active);
            if loop_vis && !scratch.is_empty() {
                self.maybe_record_caret_pulse_slot(
                    node,
                    comp_at..comp_at + scratch.len(),
                    target,
                    CaretSlotMode::Hard { started, timing },
                    color,
                    opacity,
                    srgb,
                );
            }
            end = start;
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintCycleDotCycleCoreExt {
    fn arm_dot_cycle_wake(&mut self, spec: &crate::DotCycle, wakes: bool, node_time_scale: f32, ambient_slot: Option<&mut Option<f64>>);
    fn paint_dot_cycle(&mut self, p: DotCyclePaint<'_>);
    fn keep_copy_dot_cycles(&mut self, i: usize, o: usize, len: usize, was_inst0: u32, new_inst0: usize, shift_px: [f32; 2]);
    fn unmark_dot_cycles_after(k: &mut PaintKeep, start: usize, owner_slot: u8, layer_opacity: f32);
    fn rebase_retained_dot_cycles(k: &mut PaintKeep, start_node: usize, end_node: usize, inst_start: usize, slot: u8);
    #[cfg(debug_assertions)]
    fn keep_check_instances_match(&self, o: usize, len: usize, was_inst0: u32, now_insts: &[Instance], was_insts: &[Instance]) -> bool;
    #[cfg(debug_assertions)]
    fn resampled_was_instances_for_shift(&self, o: usize, len: usize, was_inst0: u32, was_insts: &[Instance]) -> Option<Vec<Instance>>;
    fn resolve_ca_dot_cycles(&mut self, ambient: &mut Option<f64>);
    fn resolve_ca_dot_cycles_cold(&mut self, ambient: &mut Option<f64>);
    fn splice_ca_fallback(&mut self, base_at: usize, at: usize, retained_slot: usize, mark: u32, scratch: &[Instance], retained_active: bool);
    fn resolve_ca_carets(&mut self);
    fn resolve_ca_carets_cold(&mut self);
}
