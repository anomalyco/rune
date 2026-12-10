//! A loop-only step: what a loop changes on screen, without the scene being built again. The
//! ordinary paint records the instances each eligible loop drew: an opacity cycle (`El::cycle`,
//! either a hidden plain-fill leaf, a hidden un-isolated leaf with text/icon/border/pixels, or a
//! hidden subtree isolated into its own `KIND_LAYER` — including when `end_layer` folds a single
//! primitive), a turning icon leaf (`LoopKind::Rotation`, outside any cached, turned or
//! self-isolated layer), and a shimmer's sliding window (`slide.rs`). A step samples the loops
//! into those instances, and nothing else runs. Every paint starts the record again. The host
//! draws only what changed (`Renderer::arm_cycle` on the web, `Renderer::arm_loop` in a window).

use super::*;

#[derive(Default)]
pub(in crate::runtime) struct CyclePaint {
    /// Counts paints: a renderer told the instances are the same paint's as last frame's knows
    /// only the slots can differ.
    paint: u64,
    generation: u64,
    /// Loops in `MotionState::loops` that paint reached in view (or painted into a layer/cache),
    /// which `loop_step` must account for; loops culled out of view are omitted.
    drawn_loops: Vec<usize>,
    slots: Vec<Slot>,
    pub(in crate::runtime::paint) dot_cycles: Vec<dot_cycle::DotCycleSlot>,
    pub(in crate::runtime::paint) dot_cycle_count: usize,
    rotations: Vec<RotationSlot>,
    pub(super) slides: Vec<super::slide::Slide>,
    pub(super) slide_shown: Vec<([f32; 4], bool)>,
    pub(super) slide_glyphs: Vec<([f32; 4], bool)>,
    pub(super) slide_poses: Vec<super::slide::SlidePose>,
    pub(in crate::runtime::paint) icons: Vec<IconSlot>,
    track_slots: Vec<fast::OpacityTrackSlot>,
    scrolls: Vec<scroll::ScrollSlot>,
    mixed: bool,
    pub(super) retained_conflict: bool,
    pub(super) retained_capture_counts: [usize; 5],
    /// The node paint last reached, and how many instances it had drawn by then.
    pub(super) opened: (usize, usize),
    /// The sliding window whose subtree paints now.
    pub(in crate::runtime::paint) open: Option<usize>,
    /// The isolated opacity-cycle subtree whose `KIND_LAYER` is currently open.
    pub(super) open_cycle: Option<OpenCycle>,
    /// The isolated `prop::OPACITY` track / direct-live subtree whose `KIND_LAYER` is open.
    open_track: Option<fast::OpenTrackLayer>,
    /// Why this paint recorded no window, rotation, or cycle slot for a loop it drew, if it didn't.
    pub(super) missed: Option<&'static str>,
    /// What the last step would have drawn, while `RUNE_LOOP_CHECK=1` runs ordinary frames instead.
    check: Option<Vec<Instance>>,
    /// The clock and animation time the checked step sampled at: the ordinary frame that runs
    /// instead samples there too (`Runtime::frame`), so the two compare one instant.
    pub(in crate::runtime) check_clock: Option<f64>,
    pub(in crate::runtime) check_t: Option<f64>,
    /// Sliding windows' anchors from the last paint, those this paint posed from, and the one it
    /// posed last (`slide_anchor`).
    pub(super) anchors: Vec<super::slide::Anchor>,
    pub(super) next_anchors: Vec<super::slide::Anchor>,
    pub(super) anchor: Option<(usize, super::slide::Anchor)>,
}

/// Minimum and maximum opacity stops of `curve` when its period and phase are finite, period is
/// positive, stop positions are finite and non-decreasing, and every stop opacity lies in
/// `(0.001, 1.0]`.
#[inline]
pub(in crate::runtime::paint) fn valid_stops(curve: crate::Cycle) -> Option<(f32, f32)> {
    if curve.stops.is_empty() || !curve.period.is_finite() || curve.period <= 0.0 || !curve.phase.is_finite() {
        return None;
    }
    let (mut lo, mut hi) = (f32::INFINITY, 0.0f32);
    let mut prev_at = f32::NEG_INFINITY;
    for &(at, a) in curve.stops {
        if !(at.is_finite() && at >= prev_at && a.is_finite() && a > 0.001 && a <= 1.0) {
            return None;
        }
        prev_at = at;
        lo = lo.min(a);
        hi = hi.max(a);
    }
    Some((lo, hi))
}

/// Whether `n` carries an active hidden `OpacityCycle` whose stops dip below `1.0`, so paint
/// keeps its isolation layer even at a peak stop `v == 1.0` for structural parity with `loop_step`.
#[inline]
pub(in crate::runtime::paint) fn cycle_isolates(
    n: &Node,
    reduced_motion: bool,
    loop_value: Option<f32>,
) -> bool {
    !reduced_motion
        && n.a11y.hidden
        && loop_value.is_some()
        && matches!(
            n.looping.as_ref().map(|l| l.kind),
            Some(rune_motion::LoopKind::OpacityCycle(c))
                if valid_stops(c).is_some_and(|(lo, _)| lo < 1.0)
        )
}

pub(super) struct OpenCycle {
    node: usize,
    /// One past `node`'s subtree in storage order (`slide::subtree_end`).
    end: usize,
    layer_start: usize,
    curve: crate::Cycle,
    scale: f32,
    opacity_scale: f32,
    painted_v: f32,
    min_stop: f32,
    max_stop: f32,
    icon_start: usize,
    surface_start: usize,
    material_start: usize,
    shader_start: usize, mask_start: usize, motion_blur_start: usize, scroll_fade_blur_start: usize,
    rect: [f32; 4],
    disqualified: Option<&'static str>,
}

/// Parameters for [`RuntimeCore::maybe_open_cycle_layer`] when an isolated opacity-cycle node
/// opens its `KIND_LAYER`.
pub(in crate::runtime::paint) struct CycleLayerOpen {
    pub(in crate::runtime::paint) node: usize,
    pub(in crate::runtime::paint) layer_start: usize,
    pub(in crate::runtime::paint) rect: [f32; 4],
    pub(in crate::runtime::paint) base_own: f32,
    pub(in crate::runtime::paint) base_opacity: f32,
    pub(in crate::runtime::paint) pinh_opacity: f32,
    pub(in crate::runtime::paint) pinh_paint_opacity: f32,
    pub(in crate::runtime::paint) loop_value: Option<f32>,
    pub(in crate::runtime::paint) visible: bool,
    pub(in crate::runtime::paint) loop_vis: bool,
    pub(in crate::runtime::paint) blocked_layer: bool,
}

/// Parameters for [`RuntimeCore::maybe_record_leaf_cycle`] for an un-isolated leaf node.
pub(in crate::runtime::paint) struct LeafCycleInfo {
    pub(in crate::runtime::paint) node: usize,
    pub(in crate::runtime::paint) primitive_start: usize,
    pub(in crate::runtime::paint) content_start: usize,
    pub(in crate::runtime::paint) icon_start: usize,
    pub(in crate::runtime::paint) o: f32,
    pub(in crate::runtime::paint) base_own: f32,
    pub(in crate::runtime::paint) base_opacity: f32,
    pub(in crate::runtime::paint) pinh_paint_opacity: f32,
    pub(in crate::runtime::paint) hairline_alpha: f32,
    pub(in crate::runtime::paint) loop_value: Option<f32>,
    pub(in crate::runtime::paint) has_area: bool,
    pub(in crate::runtime::paint) fill_base: [f32; 4],
    pub(in crate::runtime::paint) border_base_a: f32,
    pub(in crate::runtime::paint) eligible: bool,
}

struct Slot {
    node: usize,
    curve: crate::Cycle,
    /// What else fades the drawn instance(s): its own and its ancestors' opacity besides the
    /// cycle, including any ancestor layer folded by `render::end_layer`.
    scale: f32,
    /// Its own and every ancestor's opacity besides the cycle (`effective_opacity / loop_value`),
    /// for `inh_scratch[node].opacity`.
    opacity_scale: f32,
    /// Its `hit_opacity / loop_value`, for `inh_scratch[node].hit_opacity`.
    hit_scale: f32,
    /// Its unfolded `paint_opacity / loop_value` for un-isolated leaves (`Some`), or `None` for
    /// isolated layers whose `inh_scratch[node].paint_opacity` stays `1.0`.
    paint_scale: Option<f32>,
    kind: SlotKind,
    /// Descendants `(node, opacity_scale, hit_scale)` whose inherited opacity scales with this
    /// cycle (`paint_opacity` stays untouched inside the cycle's isolated layer).
    descendants: Vec<(usize, f32, f32)>,
}

enum SlotKind {
    /// Classic single plain-fill `KIND_RECT`: stores exact premultiplied `ink` so `ink * (v * scale)`
    /// stays bit-identical to an ordinary paint.
    Rect { at: usize, ink: [f32; 4], rect: [f32; 4] },
    /// Isolated `KIND_LAYER` scope (`at..=end`): only `instances[at].fill[3]` varies with `v`.
    Layer { at: usize, end: usize, rect: [f32; 4] },
    /// Non-layer instances scaled directly (un-isolated leaf with text/icon/border/pixels, a
    /// cycle layer that `end_layer` folded into its lone primitive, or an empty 0-instance cycle).
    Instances(Vec<SavedInst>),
}

#[derive(Clone, Copy)]
struct SavedInst {
    at: usize,
    kind: f32,
    rect: [f32; 4],
    fill: [f32; 4],
    border: [f32; 4],
    uv: [f32; 4],
    params_w: f32,
    scale_params_w: bool,
}

#[inline]
fn scalable_kind(inst: &Instance) -> Option<crate::render::Kind> {
    let kind = inst.kind()?;
    use crate::render::Kind;
    (!matches!(kind, Kind::Layer | Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur)).then_some(kind)
}

#[inline]
fn node_takes_input(m: &Node) -> bool {
    m.handlers.get().is_some() || m.focus.get().is_some() || m.vis_flags.hit()
        || m.input.is_some() || m.help.is_some() || m.sticky.is_some() || m.scroll.is_some()
        || m.vis.tracks_hover_paint() || m.vis.tracks_hover_scale() || m.vis.tracks_press()
        || m.text_spec().is_some_and(|t| t.selectable || !t.cold.links.is_empty() || !t.cold.helps.is_empty())
}

#[inline]
fn node_blocks_cycle(m: &Node) -> bool {
    m.vis_flags.cache() || m.vis.effect.is_some() || m.vis.backdrop_blur > 0.0
        || m.material.is_some() || m.native_view.is_some() || m.vis.surface.is_some() || m.vis.web_image.is_some()
        || m.vis.cold.get().is_some_and(|c| c.shader.is_some() || c.mask.is_some() || !c.blend_mode.is_normal())
}

impl SavedInst {
    fn from_unscaled(at: usize, inst: &Instance) -> Option<Self> {
        let f = scalable_kind(inst)?.opacity_fields();
        Some(Self {
            at, kind: inst.params[1], rect: inst.rect,
            fill: inst.fill, border: inst.border, uv: inst.uv,
            params_w: inst.params[3], scale_params_w: f.params_w,
        })
    }

    fn from_scaled(at: usize, inst: &Instance, painted_alpha: f32, scale_params_w: bool, is_box_ring: bool) -> Option<Self> {
        if !(painted_alpha > 0.0 && painted_alpha.is_finite()) { return None; }
        let f = scalable_kind(inst)?.opacity_fields();
        let fill = if f.fill { inst.fill.map(|c| c / painted_alpha) } else { inst.fill };
        let border = if f.border { inst.border.map(|c| c / painted_alpha) } else { inst.border };
        let uv = if f.uv { inst.uv.map(|c| c / painted_alpha) } else { inst.uv };
        let spw = f.params_w && scale_params_w;
        let params_w = if spw { if is_box_ring { 1.0 } else { inst.params[3] / painted_alpha } } else { inst.params[3] };
        if !fill.iter().chain(&border).chain(&uv).chain(&[params_w]).all(|v| v.is_finite()) { return None; }
        Some(Self { at, kind: inst.params[1], rect: inst.rect, fill, border, uv, params_w, scale_params_w: spw })
    }

    #[inline]
    fn apply(&self, q: &mut Instance, a: f32) {
        let Some(kind) = crate::render::Kind::from_f32(self.kind) else { return };
        let f = kind.opacity_fields();
        if f.fill { q.fill = self.fill.map(|c| c * a); }
        if f.border { q.border = self.border.map(|c| c * a); }
        if f.uv { q.uv = self.uv.map(|c| c * a); }
        if f.params_w { q.params[3] = if self.scale_params_w { self.params_w * a } else { self.params_w }; }
    }
}

impl Slot {
    #[inline]
    fn apply(&self, v: f32, instances: &mut [Instance]) {
        let a = v * self.scale;
        match &self.kind {
            SlotKind::Rect { at, ink, .. } => {
                let q = &mut instances[*at];
                q.fill = ink.map(|c| c * a);
                q.params[3] = a;
            }
            SlotKind::Layer { at, .. } => {
                instances[*at].fill[3] = a.clamp(0.0, 1.0);
            }
            SlotKind::Instances(items) => {
                for item in items {
                    item.apply(&mut instances[item.at], a);
                }
            }
        }
    }

    #[inline]
    fn push_indices(&self, out: &mut Vec<u32>) {
        match &self.kind {
            SlotKind::Rect { at, .. } | SlotKind::Layer { at, .. } => out.push(*at as u32),
            SlotKind::Instances(items) => out.extend(items.iter().map(|it| it.at as u32)),
        }
    }

    #[inline]
    fn holds(&self, instances: &[Instance]) -> bool {
        match &self.kind {
            SlotKind::Rect { at, rect, .. } => {
                instances.get(*at).is_some_and(|q| q.rect == *rect && q.params[1] == KIND_RECT)
            }
            SlotKind::Layer { at, end, rect } => {
                instances.get(*at).is_some_and(|q| q.rect == *rect && q.params[1] == crate::render::KIND_LAYER)
                    && instances.get(*end).is_some_and(|q| q.params[1] == crate::render::KIND_LAYER_END)
            }
            SlotKind::Instances(items) => items.iter().all(|it| {
                instances.get(it.at).is_some_and(|q| q.rect == it.rect && q.params[1] == it.kind)
            }),
        }
    }

    #[inline]
    fn has_index(&self, target: usize) -> bool {
        match &self.kind {
            SlotKind::Rect { at, .. } | SlotKind::Layer { at, .. } => *at == target,
            SlotKind::Instances(items) => items.iter().any(|it| it.at == target),
        }
    }
}

struct RotationSlot {
    node: usize,
    node_id: NodeId,
    at: usize,
    /// Resting `El::icon_rotation` (radians) added to the rotation loop's sampled angle.
    base_turn: f32,
    rect: [f32; 4],
    uv: [f32; 4],
}

#[derive(Clone)]
pub(in crate::runtime) struct IconSlot {
    pub(in crate::runtime) at: usize,
    pub(in crate::runtime) node_id: NodeId,
    pub(in crate::runtime) scope_id: u64,
    pub(in crate::runtime) ic: crate::text::IconSource,
    pub(in crate::runtime) sized: (u32, f32),
    pub(in crate::runtime) origin: [f32; 2],
    pub(in crate::runtime) draw_side: f32,
    pub(in crate::runtime) turn: f32,
    pub(in crate::runtime) facing: crate::text::Facing,
    pub(in crate::runtime) stroke_scale: f32,
    pub(in crate::runtime) rate: crate::AnimRate,
    pub(in crate::runtime) playback: crate::AnimPlayback,
    pub(in crate::runtime) rect: [f32; 4],
}

impl CyclePaint {
    #[inline]
    pub(in crate::runtime::paint) fn bump_paint(&mut self) {
        self.paint = self.paint.wrapping_add(1);
    }

    pub(in crate::runtime) fn rest(&mut self) {
        use crate::runtime::rest::shrink_vec;
        shrink_vec(&mut self.drawn_loops, 32);
        shrink_vec(&mut self.slots, 16);
        shrink_vec(&mut self.dot_cycles, 16);
        shrink_vec(&mut self.rotations, 16);
        shrink_vec(&mut self.slides, 16);
        shrink_vec(&mut self.slide_shown, 64);
        shrink_vec(&mut self.slide_glyphs, 256);
        shrink_vec(&mut self.slide_poses, 16);
        shrink_vec(&mut self.icons, 16);
        shrink_vec(&mut self.track_slots, 16);
        shrink_vec(&mut self.scrolls, 8);
        shrink_vec(&mut self.anchors, 16);
        shrink_vec(&mut self.next_anchors, 16);
        if let Some(check) = self.check.as_mut() { shrink_vec(check, 64); }
    }

    pub(in crate::runtime) fn begin(&mut self, generation: u64) {
        self.paint += 1;
        self.generation = generation;
        self.drawn_loops.clear();
        self.slots.clear();
        self.dot_cycles.clear();
        self.dot_cycle_count = 0;
        self.rotations.clear();
        self.slides.clear();
        self.slide_shown.clear();
        self.slide_glyphs.clear();
        self.slide_poses.clear();
        self.icons.clear();
        self.track_slots.clear();
        self.scrolls.clear();
        self.open = None;
        self.open_cycle = None;
        self.open_track = None;
        self.missed = None;
        self.opened = (usize::MAX, 0);
        self.mixed = false;
        self.retained_conflict = false;
        self.retained_capture_counts = [0; 5];
        std::mem::swap(&mut self.anchors, &mut self.next_anchors);
        self.next_anchors.clear();
        self.anchor = None;
    }

    pub(in crate::runtime) fn other_deadline(&mut self) { self.mixed = true; }

    pub(in crate::runtime) fn record(
        &mut self,
        node: usize,
        at: usize,
        curve: crate::Cycle,
        (ink, scale, opacity_scale, paint_scale): ([f32; 4], f32, f32, f32),
        rect: [f32; 4],
    ) {
        self.slots.push(Slot {
            node,
            curve,
            scale,
            opacity_scale,
            hit_scale: opacity_scale,
            paint_scale: Some(paint_scale),
            kind: SlotKind::Rect { at, ink, rect },
            descendants: Vec::new(),
        });
    }

    #[inline]
    pub(in crate::runtime::paint) fn has_open_cycle(&self) -> bool {
        self.open_cycle.is_some() || self.open_track.is_some()
    }

    pub(in crate::runtime::paint) fn disqualify_open(&mut self, why: &'static str) {
        if let Some(oc) = self.open_cycle.as_mut() { oc.disqualified.get_or_insert(why); }
        if let Some(ot) = self.open_track.as_mut() { ot.disqualified = true; }
    }

    /// Notes a node that finished painting while an isolated opacity-cycle or track layer is open.
    pub(in crate::runtime::paint) fn observe_node(&mut self, node: usize, animated_icon: bool) {
        if let Some(oc) = self.open_cycle.as_mut() {
            if node >= oc.end { oc.disqualified.get_or_insert("a cycle with an exiting child"); }
            else if animated_icon { oc.disqualified.get_or_insert("a cycle with a nested loop"); }
        }
        if let Some(ot) = self.open_track.as_mut() && (node >= ot.end || animated_icon) {
            ot.disqualified = true;
        }
    }

    /// Drops a leaf slot recorded for `node` when post-primitive effects (such as non-unit
    /// brightness) altered its emitted colours after recording.
    pub(in crate::runtime::paint) fn drop_slot_for(&mut self, node: usize) {
        if self.slots.last().is_some_and(|s| s.node == node) { self.slots.pop(); }
        if self.dot_cycles.last().is_some_and(|s| s.node == node) { self.dot_cycles.pop(); }
        if self.track_slots.last().is_some_and(|s| s.node == node) { self.track_slots.pop(); }
    }

    /// Updates the just-recorded leaf slot's `hit_scale` when `hit_opacity` differs from
    /// `effective_opacity` (for example under `El::group_opacity`).
    pub(in crate::runtime::paint) fn sync_leaf_hit_scale(&mut self, node: usize, effective_opacity: f32, hit_opacity: f32) {
        if hit_opacity == effective_opacity { return; }
        if let Some(s) = self.slots.last_mut().filter(|s| s.node == node) {
            let ratio = if effective_opacity > 0.0 { hit_opacity / effective_opacity } else { 1.0 };
            let next = s.opacity_scale * ratio;
            if next.is_finite() { s.hit_scale = next; }
        }
        if let Some(s) = self.track_slots.last_mut().filter(|s| s.node == node) {
            s.sync_hit_scale(effective_opacity, hit_opacity);
        }
    }

    pub(in crate::runtime) fn record_rotation(&mut self, node: usize, node_id: NodeId, at: usize, base_turn: f32, rect: [f32; 4], uv: [f32; 4]) {
        self.rotations.push(RotationSlot { node, node_id, at, base_turn, rect, uv });
    }

    /// A scope opened at instance `start` with layer opacity `opacity` folded into its one
    /// primitive (`render::end_layer`), removing the marker and shifting the primitive at
    /// `start + 1` down to `start` (and scaling its opacity by `opacity`).
    pub(in crate::runtime) fn layer_folded(&mut self, start: usize, opacity: f32) {
        for slot in self.slots.iter_mut().rev() {
            match &mut slot.kind {
                SlotKind::Rect { at, .. } if *at == start + 1 => {
                    *at = start;
                    slot.scale *= opacity;
                    break;
                }
                SlotKind::Instances(items) if items.len() == 1 && items[0].at == start + 1 => {
                    items[0].at = start;
                    slot.scale *= opacity;
                    if !items[0].scale_params_w
                        && crate::render::Kind::from_f32(items[0].kind).is_some_and(|k| k.opacity_fields().params_w)
                    {
                        items[0].params_w *= opacity;
                    }
                    break;
                }
                _ => {}
            }
        }
        if let Some(slot) = self.dot_cycles.last_mut() && slot.count == 1 && slot.first_inst == start + 1 { slot.first_inst = start; slot.scale *= opacity; }
        for slot in self.track_slots.iter_mut().rev() {
            if slot.layer_folded(start, opacity) { break; }
        }
        if let Some(slot) = self.rotations.last_mut() && slot.at == start + 1 {
            slot.at = start;
        }
        if let Some(slot) = self.icons.last_mut() && slot.at == start + 1 {
            slot.at = start;
        }
        for (k, sl) in self.slides.iter_mut().enumerate() {
            if sl.instances.start > start {
                sl.instances.start -= 1;
            }
            if self.open != Some(k) && sl.instances.end > start {
                sl.instances.end -= 1;
            }
        }
        debug_assert!(self.slots.iter().all(|s| !s.has_index(start + 1)));
        debug_assert!(self.track_slots.iter().all(|s| !s.has_index(start + 1)));
        debug_assert!(self.rotations.iter().all(|s| s.at != start + 1));
        debug_assert!(self.icons.iter().all(|s| s.at != start + 1));
    }

    pub(in crate::runtime) fn note_missed(&mut self, why: &'static str) {
        self.missed.get_or_insert(why);
    }

    pub(in crate::runtime) fn record_icon(&mut self, slot: IconSlot) {
        self.icons.push(slot);
    }

    /// A glyph at `quad` (x0, y0, x1, y1), drawn or left out: a sliding window over it notes it.
    pub(in crate::runtime) fn glyph(&mut self, quad: [f32; 4], drawn: bool) {
        if let Some(k) = self.open {
            self.slide_glyphs.push((quad, drawn));
            self.slides[k].glyphs.end = self.slide_glyphs.len();
        }
    }
}

/// `RUNE_LOOP_CHECK=1`: a frame a loop-only step could draw runs as an ordinary one, and the
/// two are compared (`loop_checked`). A headless run (`--frames`, on the virtual clock) asks
/// too, before every frame no script event reached (`tooling::headless`), on any platform.
/// `RUNE_LOOP_CHECK_DETAIL=1`: `loop_checked` prints each differing instance.
fn detail() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_LOOP_CHECK_DETAIL").is_some())
}

pub(crate) fn checking() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_LOOP_CHECK").is_some_and(|v| v == "1"))
}

/// Whether `base_a` stays strictly on one side of the `0.0005` primitive alpha cull across
/// `[min_stop, max_stop]`, with a tiny `1e-6` margin for float rounding.
#[inline]
fn alpha_stable(base_a: f32, scale: f32, min_stop: f32, max_stop: f32) -> bool {
    base_a <= 0.0 || base_a * scale * min_stop > 0.0005 + 1e-6 || base_a * scale * max_stop < 0.0005 - 1e-6
}

impl paint_state::PaintState {
    /// Closes an ordinary layer at `start`: captures its lone primitive before `end_layer` when
    /// it belongs to the open opacity-cycle subtree, runs `end_layer`, and either completes the
    /// cycle slot or shifts recorded slots on a fold. Returns `true` when `end_layer` removed the
    /// layer marker (`instances.len() < before`).
    pub(in crate::runtime::paint) fn end_paint_layer(
        &mut self,
        nodes: &[Node],
        instances: &mut Vec<Instance>,
        surfaces: &mut [crate::native_surface::SurfaceDraw],
        marks: &mut Vec<u32>,
        start: usize,
        surface_start: usize,
    ) -> bool {
        let before = instances.len();
        let opacity = instances[start].fill[3];
        let is_cycle = self.keep.cycles.open_cycle.as_ref().is_some_and(|oc| oc.layer_start == start);
        let is_track = !is_cycle && self.keep.cycles.open_track.as_ref().is_some_and(|ot| ot.layer_start == start);
        let primitives = before - start - 1;
        if primitives == 0 && surfaces.len() == surface_start {
            if instances[start].params[3] == crate::render::LAYER_MASK_PARAM {
                instances.pop(); if marks.len() > start { marks.pop(); }
                if self.layer_masks.last().is_some_and(|m| m.layer_instance as usize == start) { self.layer_masks.pop(); }
                return true;
            }
            if instances[start].params[3] == crate::render::LAYER_MOTION_BLUR_PARAM {
                instances.pop(); if marks.len() > start { marks.pop(); }
                if self.layer_motion_blurs.last().is_some_and(|m| m.layer_instance as usize == start) { self.layer_motion_blurs.pop(); }
                return true;
            }
            if instances[start].params[3] == crate::render::LAYER_SCROLL_FADE_BLUR_PARAM {
                instances.pop(); if marks.len() > start { marks.pop(); }
                if self.layer_scroll_fade_blurs.last().is_some_and(|m| m.layer_instance as usize == start) { self.layer_scroll_fade_blurs.pop(); }
                return true;
            }
        }
        if instances[start].params[3] == crate::render::LAYER_SCROLL_FADE_BLUR_PARAM
            && let Some(draw) = self.layer_scroll_fade_blurs.iter_mut().rev().find(|d| d.layer_instance as usize == start)
            && !draw.exempt_ranges.is_empty()
        {
            draw.refresh_hash();
            instances[start].uv = crate::render::pack_u64_f32(draw.state_hash);
        }
        let lone_unscaled = ((is_cycle || is_track) && primitives == 1).then(|| instances[start + 1]);
        crate::render::end_layer(instances, surfaces, marks, start, surface_start);
        let folded = instances.len() < before;
        if is_cycle {
            self.finish_cycle_layer(nodes, instances, surfaces.len(), start, before, primitives, folded, lone_unscaled);
        } else if is_track {
            self.finish_track_layer(nodes, instances, surfaces.len(), start, before, primitives, folded, lone_unscaled);
        } else if folded {
            self.keep.cycles.layer_folded(start, opacity);
        }
        folded
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_cycle_layer(
        &mut self,
        nodes: &[Node],
        instances: &[Instance],
        surfaces_len: usize,
        start: usize,
        before: usize,
        primitives: usize,
        folded: bool,
        lone_unscaled: Option<Instance>,
    ) {
        let Some(oc) = self.keep.cycles.open_cycle.take() else { return };
        if let Some(why) = oc.disqualified {
            self.keep.cycles.note_missed(why);
            return;
        }
        if self.keep.cycles.icons.len() != oc.icon_start {
            self.keep.cycles.note_missed("a cycle with a nested loop");
            return;
        }
        if surfaces_len != oc.surface_start
            || self.materials.len() != oc.material_start
            || self.element_shaders.len() != oc.shader_start || self.layer_masks.len() != oc.mask_start || self.layer_motion_blurs.len() != oc.motion_blur_start || self.layer_scroll_fade_blurs.len() != oc.scroll_fade_blur_start
        {
            self.keep.cycles.note_missed("a cycle in a layer");
            return;
        }
        let mut descendants = Vec::with_capacity(oc.end.saturating_sub(oc.node + 1));
        for (j, m) in nodes.iter().enumerate().take(oc.end).skip(oc.node + 1) {
            if m.looping.is_some() || m.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some()) {
                self.keep.cycles.note_missed("a cycle with a nested loop");
                return;
            }
            if m.vis_flags.raise() || m.above.is_some() || m.matched.is_some() || self.is_lifted_anchor(j) {
                self.keep.cycles.note_missed("a cycle with a lifted child");
                return;
            }
            if node_takes_input(m) {
                self.keep.cycles.note_missed("a cycle that takes input");
                return;
            }
            let inh = self.inh_scratch[j];
            if node_blocks_cycle(m) || inh.in_cache() || inh.skip_paint() || inh.turn != 0 || self.inh_cold_of(&inh).blur != 0.0 {
                self.keep.cycles.note_missed("a cycle in a layer");
                return;
            }
            let op_scale = inh.opacity / oc.painted_v;
            let hit_scale = if inh.hit_opacity == inh.opacity { op_scale } else { inh.hit_opacity / oc.painted_v };
            if !op_scale.is_finite() || !hit_scale.is_finite() {
                return;
            }
            if !inh.anchor_hidden() {
                let shown = inh.opacity > 0.001;
                let stable = if shown { op_scale * oc.min_stop > 0.001 } else { op_scale * oc.max_stop <= 0.001 };
                if !stable {
                    self.keep.cycles.note_missed("a cycle that shows or hides a child");
                    return;
                }
            }
            descendants.push((j, op_scale, hit_scale));
        }
        let kind = if folded {
            if primitives == 0 {
                SlotKind::Instances(Vec::new())
            } else if let Some(unscaled) = lone_unscaled.and_then(|u| SavedInst::from_unscaled(start, &u)) {
                SlotKind::Instances(vec![unscaled])
            } else {
                self.keep.cycles.note_missed("a cycle in a layer");
                return;
            }
        } else {
            // Layer remained open: ensure every primitive inside is a plain GPU record (no cached,
            // shaded, blurred, or turned nested layer, effect slot, or backdrop blur).
            let ok = instances.get(start).is_some_and(|q| q.params[1] == crate::render::KIND_LAYER)
                && instances.get(before).is_some_and(|q| q.params[1] == crate::render::KIND_LAYER_END)
                && instances[start + 1..before].iter().all(|q| match q.kind() {
                    Some(crate::render::Kind::Effect | crate::render::Kind::BackdropBlur) | None => false,
                    Some(crate::render::Kind::Layer) => {
                        q.params[3] == 0.0 && q.params[2] == 0.0 && q.border[1] == 0.0
                    }
                    Some(_) => true,
                });
            if !ok {
                self.keep.cycles.note_missed("a cycle in a layer");
                return;
            }
            SlotKind::Layer { at: start, end: before, rect: oc.rect }
        };
        let root_inh = self.inh_scratch[oc.node];
        let hit_scale = if root_inh.hit_opacity == root_inh.opacity {
            oc.opacity_scale
        } else {
            root_inh.hit_opacity / oc.painted_v
        };
        if !hit_scale.is_finite() {
            return;
        }
        self.keep.cycles.slots.push(Slot {
            node: oc.node,
            curve: oc.curve,
            scale: oc.scale,
            opacity_scale: oc.opacity_scale,
            hit_scale,
            paint_scale: None,
            kind,
            descendants,
        });
    }
}

impl RuntimeCore {
    /// Records an open `KIND_LAYER` for an isolated `OpacityCycle` node so `end_paint_layer` can
    /// turn it into a cycle slot (either open layer or folded single primitive) once its subtree
    /// completes.
    pub(in crate::runtime::paint) fn maybe_open_cycle_layer(&mut self, info: CycleLayerOpen) {
        let n = &self.tree.nodes[info.node];
        let Some(rune_motion::LoopKind::OpacityCycle(curve)) = n.looping.as_ref().map(|l| l.kind) else {
            self.maybe_open_track_layer(&info);
            return;
        };
        if let Some(ot) = self.paint.keep.cycles.open_track.as_mut() { ot.disqualified = true; }
        if let Some(oc) = &self.paint.keep.cycles.open_cycle {
            if oc.node != info.node {
                self.paint.keep.cycles.disqualify_open("a cycle with a nested loop");
            }
            return;
        }
        if self.reduced_motion || !n.a11y.hidden || !info.visible || !info.loop_vis || info.blocked_layer
            || self.paint.keep.cycles.open.is_some() || !self.motion.flying.is_empty()
            || n.vis.layer_opacity != 1.0 || n.vis.paint_alpha != 1.0
            || node_takes_input(n) || node_blocks_cycle(n)
        {
            return;
        }
        let Some(v) = info.loop_value.filter(|&v| v > 0.0 && v.is_finite()) else { return };
        let Some((min_stop, max_stop)) = valid_stops(curve) else { return };
        let scale = info.base_own * info.pinh_paint_opacity;
        if !(info.base_opacity > 0.0
            && info.base_opacity * min_stop > 0.001
            && scale > 0.0
            && scale * min_stop > 0.001)
        {
            return;
        }
        let end = super::slide::subtree_end(&self.tree.nodes, info.node);
        self.paint.keep.cycles.open_cycle = Some(OpenCycle {
            node: info.node,
            end,
            layer_start: info.layer_start,
            curve,
            scale,
            opacity_scale: info.base_opacity,
            painted_v: v,
            min_stop,
            max_stop,
            icon_start: self.paint.keep.cycles.icons.len(),
            surface_start: self.surfaces.len(),
            material_start: self.paint.materials.len(),
            shader_start: self.paint.element_shaders.len(), mask_start: self.paint.layer_masks.len(), motion_blur_start: self.paint.layer_motion_blurs.len(), scroll_fade_blur_start: self.paint.layer_scroll_fade_blurs.len(),
            rect: info.rect,
            disqualified: None,
        });
    }

    /// Records an un-isolated `OpacityCycle` leaf node's emitted instances (text, fill + text,
    /// static icon, border, dashed border, pixels, or empty leaf) for `loop_step`.
    pub(in crate::runtime::paint) fn maybe_record_leaf_cycle(&mut self, info: LeafCycleInfo) {
        let n = &self.tree.nodes[info.node];
        let Some(rune_motion::LoopKind::OpacityCycle(curve)) = n.looping.as_ref().map(|l| l.kind) else {
            self.maybe_record_leaf_track(&info);
            return;
        };
        if let Some(ot) = self.paint.keep.cycles.open_track.as_mut() { ot.disqualified = true; }
        if let Some(oc) = &self.paint.keep.cycles.open_cycle {
            if oc.node != info.node {
                self.paint.keep.cycles.disqualify_open("a cycle with a nested loop");
            }
            return;
        }
        if !info.eligible || self.reduced_motion || !n.a11y.hidden
            || self.paint.keep.cycles.open.is_some()
            || self.paint.node_animated_icon || self.paint.keep.cycles.icons.len() != info.icon_start
            || n.vis.layer_opacity != 1.0 || n.vis.paint_alpha != 1.0
            || !n.vis.shadows.is_empty() || n.vis.outline.is_some()
            || n.vis.has_shape() || n.vis.grid.is_some()
            || node_takes_input(n) || node_blocks_cycle(n)
            || n.text_spec().is_some_and(|t| t.positioned().is_some())
        {
            return;
        }
        let Some(v) = info.loop_value.filter(|&v| v > 0.0 && v.is_finite()) else { return };
        let Some((min_stop, max_stop)) = valid_stops(curve) else { return };
        let paint_scale = info.base_own * info.pinh_paint_opacity;
        let scale = paint_scale * info.hairline_alpha;
        if !(info.o > 0.0
            && info.base_opacity > 0.0
            && info.base_opacity * min_stop > 0.001
            && paint_scale * min_stop > 0.001
            && scale * min_stop > 0.001
            && (info.o - v * scale).abs() <= 1e-4)
        {
            return;
        }
        if info.has_area
            && (!alpha_stable(info.fill_base[3], scale, min_stop, max_stop)
                || !alpha_stable(info.border_base_a, scale, min_stop, max_stop))
        {
            return;
        }
        let end = self.instances.len();
        let mut items = Vec::with_capacity(end.saturating_sub(info.primitive_start));
        for idx in info.primitive_start..end {
            let inst = &self.instances[idx];
            let is_box_ring = idx < info.content_start;
            let scale_params_w = is_box_ring || inst.params[0] > 0.0;
            let Some(saved) = SavedInst::from_scaled(idx, inst, info.o, scale_params_w, is_box_ring) else {
                return;
            };
            items.push(saved);
        }
        self.paint.keep.cycles.slots.push(Slot {
            node: info.node,
            curve,
            scale,
            opacity_scale: info.base_opacity,
            hit_scale: info.base_opacity,
            paint_scale: Some(paint_scale),
            kind: SlotKind::Instances(items),
            descendants: Vec::new(),
        });
    }

}

#[path = "cycle/dot_cycle.rs"]
pub(in crate::runtime::paint) mod dot_cycle;
#[path = "cycle/fast.rs"]
mod fast;
#[path = "cycle/scroll.rs"]
mod scroll;
#[path = "cycle/step.rs"]
mod step;

#[cfg(test)]
#[path = "cycle_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "cycle_fast_tests.rs"]
mod fast_tests;
#[cfg(test)]
#[path = "cycle/dot_cycle_tests.rs"]
mod dot_cycle_tests;
