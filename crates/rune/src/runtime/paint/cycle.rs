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
    slots_dirty: u64,
    slots_dirty_overflow: bool,
    pub(in crate::runtime::paint) dot_cycles: Vec<dot_cycle::DotCycleSlot>,
    pub(in crate::runtime::paint) dot_cycle_count: usize,
    dot_cycles_dirty: u64,
    dot_cycles_dirty_overflow: bool,
    rotations: Vec<RotationSlot>,
    pub(super) slides: Vec<super::slide::Slide>,
    pub(super) slide_shown: Vec<([f32; 4], bool)>,
    pub(super) slide_glyphs: Vec<([f32; 4], bool)>,
    pub(super) slide_glyph_outer: Vec<bool>,
    pub(super) slide_poses: Vec<super::slide::SlidePose>,
    /// Composited instance ranges spliced in place by `apply_loop_shape_splices` since the last
    /// full paint (`begin`) or `bump_paint`. Re-appended to `patched` on every subsequent
    /// `loop_step` so a missed drawable never desyncs `held` vs `instances` while preserving
    /// `held_paint` for `arm_loop_inline`.
    pub(super) spliced_shape_ranges: Vec<std::ops::Range<u32>>,
    pub(in crate::runtime::paint) icons: Vec<IconSlot>,
    track_slots: Vec<fast::OpacityTrackSlot>,
    scrolls: Vec<scroll::ScrollSlot>,
    /// Recycled `ScrollSlot` allocations kept across `begin()` frames so non-power-of-two DPI
    /// builds reuse inner `Vec` capacities without per-frame heap churn; released on `rest()`.
    scroll_pool: Vec<scroll::ScrollSlot>,
    scroll_base_inh_clips_len: usize,
    scroll_base_inh_cold_len: usize,
    scroll_base_sticky_frames_len: usize,
    pub(in crate::runtime::paint) caret_pulse: Option<CaretPulseSlot>,
    /// Precomputed at slot record time: true if any recorded `El::cycle` slot (or its descendants)
    /// carries a `key` or `trace_name`, so `loop_step` avoids per-step tree scans with `Rewind`.
    #[cfg_attr(not(any(feature = "devtools", debug_assertions, test)), allow(dead_code))]
    pub(super) has_keyed_cycle: bool,
    /// True if any keyed `El::cycle` slot (or keyed descendant) has a non-unit opacity factor
    /// (`opacity_scale != 1.0`), so active `Rewind` falls back to avoid 1-ULP quantization drift.
    #[cfg_attr(not(any(feature = "devtools", debug_assertions, test)), allow(dead_code))]
    pub(super) has_inexact_rewind_cycle: bool,
    /// True if a step spliced a passive `El::shape_with_rev` revision in place: the instances keep
    /// the last paint's indices, but a retained texture still holds the old revision's pixels.
    pub(super) shape_spliced: bool,
    pub(super) quiet_patched: Vec<u32>,
    pub(in crate::runtime) ambient_period: Option<f64>,
    #[cfg(any(feature = "devtools", debug_assertions, test))]
    pub(super) rewind_changed: Vec<usize>,
    #[cfg(any(feature = "devtools", debug_assertions, test))]
    pub(super) rewind_deltas: Vec<(u64, crate::rewind::Q, bool)>,
    mixed: bool,
    pub(super) retained_conflict: bool,
    pub(super) retained_capture_counts: [usize; 6],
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
/// `held` is its track's `LoopTrack::held`: reduced motion holds the cycle at its still pose.
#[inline]
pub(in crate::runtime::paint) fn cycle_isolates(
    n: &Node,
    held: bool,
    loop_value: Option<f32>,
) -> bool {
    !held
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
    shader_start: usize, mask_start: usize, motion_blur_start: usize, scroll_fade_blur_start: usize, drop_shadow_start: usize, backdrop_filter_start: usize,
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
    has_rewind_target: bool,
    rewind_exact: bool,
}

enum SlotKind {
    /// Classic single plain-fill `KIND_RECT`: stores translucent (`ink`) and opaque (`ink_opaque`)
    /// `blend::flat_base` colors so `base * (v * scale)` stays bit-identical to an ordinary paint
    /// across the `c.a * o < 1.0` threshold.
    Rect { at: usize, ink: [f32; 4], ink_opaque: [f32; 4], rect: [f32; 4] },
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
        || m.material.is_some() || m.native_view.is_some() || m.vis.has_surface() || m.vis.web_image.is_some()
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
    fn apply_changed(&self, q: &mut Instance, a: f32) -> bool {
        let Some(kind) = crate::render::Kind::from_f32(self.kind) else { return false };
        let f = kind.opacity_fields();
        let mut changed = false;
        if f.fill {
            let next = self.fill.map(|c| c * a);
            if q.fill.map(f32::to_bits) != next.map(f32::to_bits) { q.fill = next; changed = true; }
        }
        if f.border {
            let next = self.border.map(|c| c * a);
            if q.border.map(f32::to_bits) != next.map(f32::to_bits) { q.border = next; changed = true; }
        }
        if f.uv {
            let next = self.uv.map(|c| c * a);
            if q.uv.map(f32::to_bits) != next.map(f32::to_bits) { q.uv = next; changed = true; }
        }
        if f.params_w {
            let next = if self.scale_params_w { self.params_w * a } else { self.params_w };
            if q.params[3].to_bits() != next.to_bits() { q.params[3] = next; changed = true; }
        }
        changed
    }
}

impl Slot {
    #[inline]
    fn apply(&self, v: f32, instances: &mut [Instance]) {
        let _ = self.apply_changed(v, instances);
    }

    #[inline]
    fn apply_changed(&self, v: f32, instances: &mut [Instance]) -> bool {
        let a = v * self.scale;
        match &self.kind {
            SlotKind::Rect { at, ink, ink_opaque, .. } => {
                let q = &mut instances[*at];
                let base = if ink[3] * a < 1.0 { ink } else { ink_opaque };
                let fill = base.map(|c| c * a);
                let changed = q.fill.map(f32::to_bits) != fill.map(f32::to_bits)
                    || q.params[3].to_bits() != a.to_bits();
                if changed { q.fill = fill; q.params[3] = a; }
                changed
            }
            SlotKind::Layer { at, .. } => {
                let next = a.clamp(0.0, 1.0);
                let dst = &mut instances[*at].fill[3];
                let changed = dst.to_bits() != next.to_bits();
                if changed { *dst = next; }
                changed
            }
            SlotKind::Instances(items) => {
                let mut changed = false;
                for item in items {
                    changed |= item.apply_changed(&mut instances[item.at], a);
                }
                changed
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

    #[cfg_attr(not(any(feature = "devtools", debug_assertions, test)), allow(dead_code))]
    fn push_rewind_nodes(&self, nodes: &[Node], out: &mut Vec<usize>) {
        if !self.has_rewind_target {
            return;
        }
        let n = &nodes[self.node];
        if n.key.is_some() || n.trace_name.is_some() {
            out.push(self.node);
        }
        for &(child, _, _) in &self.descendants {
            let m = &nodes[child];
            if m.key.is_some() || m.trace_name.is_some() {
                out.push(child);
            }
        }
    }
}

/// Blink mode tracked by [`CaretPulseSlot`]: continuous cosine pulse (`CaretStyle::pulse`) or
/// discrete on/off hard blink (`BlinkMode::Hard`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime::paint) enum CaretSlotMode {
    Pulse { started: f64, period: f64 },
    Hard { started: f64, timing: crate::platform::caret_blink::CaretBlinkTiming },
}

/// Recorded animated or hard-blinking caret slot so `loop_step` and `try_patch_quiet_loops`
/// patch only the emitted caret `KIND_RECT` instance(s) in place with constant `instances.len()`.
pub(in crate::runtime::paint) struct CaretPulseSlot {
    pub(in crate::runtime::paint) node: usize,
    pub(in crate::runtime::paint) node_id: NodeId,
    pub(in crate::runtime::paint) target: crate::runtime::selection::blink::CaretFingerprint,
    pub(in crate::runtime::paint) mode: CaretSlotMode,
    pub(in crate::runtime::paint) ink: Color,
    pub(in crate::runtime::paint) opacity: f32,
    pub(in crate::runtime::paint) srgb: bool,
    pub(in crate::runtime::paint) fold_scale: f32,
    pub(in crate::runtime::paint) rects: Vec<(usize, [f32; 4])>,
    pub(in crate::runtime::paint) invalidated_keep: bool,
}

struct RotationSlot {
    node: usize,
    node_id: NodeId,
    at: usize,
    /// Resting `El::icon_rotation` (radians) added to the rotation loop's sampled angle.
    base_turn: f32,
    rect: [f32; 4],
    uv: [f32; 4],
    dirty_since_build: bool,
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
    pub(in crate::runtime) fn bump_paint(&mut self) {
        self.paint = self.paint.wrapping_add(1);
        self.spliced_shape_ranges.clear();
    }

    /// Records a composited instance range spliced in place by `apply_loop_shape_splices` so
    /// subsequent `loop_step` frames keep including it in `patched` (missed-drawable safe without
    /// invalidating `held_paint`).
    #[inline]
    pub(in crate::runtime::paint) fn record_spliced_shape_range(&mut self, range: std::ops::Range<u32>) {
        if !range.is_empty() && !self.spliced_shape_ranges.contains(&range) {
            self.spliced_shape_ranges.push(range);
        }
    }

    #[inline]
    pub(in crate::runtime::paint) fn retained_bytes(&self) -> usize {
        self.scrolls.capacity().saturating_mul(std::mem::size_of::<scroll::ScrollSlot>())
            + self.scrolls.iter().map(scroll::ScrollSlot::retained_bytes).sum::<usize>()
            + self.scroll_pool.capacity().saturating_mul(std::mem::size_of::<scroll::ScrollSlot>())
            + self.scroll_pool.iter().map(scroll::ScrollSlot::retained_bytes).sum::<usize>()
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
        shrink_vec(&mut self.slide_glyph_outer, 256);
        shrink_vec(&mut self.slide_poses, 16);
        shrink_vec(&mut self.spliced_shape_ranges, 8);
        shrink_vec(&mut self.icons, 16);
        shrink_vec(&mut self.track_slots, 16);
        self.scroll_pool.clear();
        self.scroll_pool.shrink_to_fit();
        shrink_vec(&mut self.scrolls, 8);
        if let Some(cp) = self.caret_pulse.as_mut() { shrink_vec(&mut cp.rects, 2); }
        shrink_vec(&mut self.quiet_patched, 16);
        #[cfg(any(feature = "devtools", debug_assertions, test))]
        { shrink_vec(&mut self.rewind_changed, 16); shrink_vec(&mut self.rewind_deltas, 16); }
        shrink_vec(&mut self.anchors, 16);
        shrink_vec(&mut self.next_anchors, 16);
        if let Some(check) = self.check.as_mut() { shrink_vec(check, 64); }
    }

    pub(in crate::runtime) fn begin(&mut self, generation: u64) {
        self.paint += 1;
        self.generation = generation;
        self.drawn_loops.clear();
        self.slots.clear();
        self.slots_dirty = 0;
        self.slots_dirty_overflow = false;
        self.dot_cycles.clear();
        self.dot_cycle_count = 0;
        self.dot_cycles_dirty = 0;
        self.dot_cycles_dirty_overflow = false;
        self.rotations.clear();
        self.slides.clear();
        self.slide_shown.clear();
        self.slide_glyphs.clear();
        self.slide_glyph_outer.clear();
        self.slide_poses.clear();
        self.spliced_shape_ranges.clear();
        self.icons.clear();
        self.track_slots.clear();
        for mut sl in self.scrolls.drain(..) {
            sl.clear_for_reuse();
            self.scroll_pool.push(sl);
        }
        self.scroll_base_inh_clips_len = 0;
        self.scroll_base_inh_cold_len = 0;
        self.scroll_base_sticky_frames_len = 0;
        self.caret_pulse = None;
        self.open = None;
        self.open_cycle = None;
        self.open_track = None;
        self.missed = None;
        self.opened = (usize::MAX, 0);
        self.has_keyed_cycle = false;
        self.has_inexact_rewind_cycle = false;
        self.shape_spliced = false;
        self.quiet_patched.clear();
        #[cfg(any(feature = "devtools", debug_assertions, test))]
        { self.rewind_changed.clear(); self.rewind_deltas.clear(); }
        self.mixed = false;
        self.retained_conflict = false;
        self.retained_capture_counts = [0; 6];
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
        (ink, ink_opaque, scale, opacity_scale, paint_scale): ([f32; 4], [f32; 4], f32, f32, f32),
        rect: [f32; 4],
        has_rewind_target: bool,
    ) {
        let rewind_exact = !has_rewind_target || opacity_scale == 1.0;
        self.has_keyed_cycle |= has_rewind_target;
        self.has_inexact_rewind_cycle |= !rewind_exact;
        self.slots.push(Slot {
            node,
            curve,
            scale,
            opacity_scale,
            hit_scale: opacity_scale,
            paint_scale: Some(paint_scale),
            kind: SlotKind::Rect { at, ink, ink_opaque, rect },
            descendants: Vec::new(),
            has_rewind_target,
            rewind_exact,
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
        if self.slots.last().is_some_and(|s| s.node == node)
            && self.slots.pop().is_some_and(|s| s.has_rewind_target)
        {
            self.has_keyed_cycle = self.slots.iter().any(|s| s.has_rewind_target);
            self.has_inexact_rewind_cycle = self.slots.iter().any(|s| !s.rewind_exact);
        }
        if self.dot_cycles.last().is_some_and(|s| s.node == node) { self.dot_cycles.pop(); }
        if self.track_slots.last().is_some_and(|s| s.node == node) { self.track_slots.pop(); }
        if self.caret_pulse.as_ref().is_some_and(|cp| cp.node == node) { self.caret_pulse = None; }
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
        self.rotations.push(RotationSlot { node, node_id, at, base_turn, rect, uv, dirty_since_build: false });
    }

    /// Excludes geometry-changing loop/scroll slots (`rotations`, `icons`, `slides`, `scrolls`)
    /// inside a folded multi-leaf (`2..=8`) scope so subsequent animated frames run a full build
    /// and re-check `end_layer`'s disjointness and rotation guards instead of mutating geometry in
    /// place.
    pub(in crate::runtime) fn exclude_multi_fold_geometry_slots(&mut self, start: usize) {
        let hit_rot = self.rotations.iter().any(|s| s.at > start);
        let hit_icon = self.icons.iter().any(|s| s.at > start);
        let hit_slide = self.slides.iter().enumerate().any(|(k, sl)| {
            sl.instances.start > start || (self.open != Some(k) && sl.instances.end > start)
        });
        let hit_scroll = self.scrolls.iter().any(|sl| sl.inst.end > start);
        if hit_rot { self.rotations.retain(|s| s.at <= start); }
        if hit_icon { self.icons.retain(|s| s.at <= start); }
        if hit_scroll { self.scrolls.retain(|sl| sl.inst.end <= start); }
        if hit_rot || hit_icon || hit_slide || hit_scroll {
            self.mixed = true;
        }
    }

    /// A scope opened at instance `start` with layer opacity `opacity` folded into
    /// `folded_primitives` leaf primitive(s) (`render::end_layer`), removing the marker, shifting
    /// recorded slots after `start` down by one (scaling opacity by `opacity`), and declining
    /// geometry-changing loop/scroll slots whenever `folded_primitives > 1`.
    pub(in crate::runtime) fn layer_folded(&mut self, start: usize, folded_primitives: usize, opacity: f32) {
        let multi = folded_primitives > 1;
        for slot in self.slots.iter_mut().rev() {
            match &mut slot.kind {
                SlotKind::Rect { at, .. } if *at > start => {
                    *at -= 1;
                    slot.scale *= opacity;
                }
                SlotKind::Instances(items) if !items.is_empty() && items.iter().all(|it| it.at > start) => {
                    for it in items.iter_mut() {
                        it.at -= 1;
                        if !it.scale_params_w
                            && crate::render::Kind::from_f32(it.kind).is_some_and(|k| k.opacity_fields().params_w)
                        {
                            it.params_w *= opacity;
                        }
                    }
                    slot.scale *= opacity;
                }
                _ => {}
            }
        }
        for slot in self.dot_cycles.iter_mut().rev() {
            if slot.first_inst <= start { break; }
            slot.first_inst -= 1;
            slot.scale *= opacity;
        }
        for slot in self.track_slots.iter_mut().rev() {
            slot.layer_folded(start, opacity);
        }
        if multi {
            self.exclude_multi_fold_geometry_slots(start);
        } else {
            for slot in self.rotations.iter_mut().rev() {
                if slot.at <= start { break; }
                slot.at -= 1;
            }
            for slot in self.icons.iter_mut().rev() {
                if slot.at <= start { break; }
                slot.at -= 1;
            }
            for sl in &mut self.scrolls {
                if sl.inst.start > start { sl.inst.start -= 1; }
                if sl.inst.end > start { sl.inst.end -= 1; }
            }
        }
        if let Some(cp) = self.caret_pulse.as_mut() {
            if !cp.rects.is_empty() && cp.rects.iter().all(|&(at, _)| at > start) {
                if cp.fold_scale == 1.0 || opacity == 1.0 {
                    for r in &mut cp.rects {
                        r.0 -= 1;
                    }
                    cp.fold_scale *= opacity;
                } else {
                    // Decline a second non-trivial opacity fold so `(fill * o1) * o2` never
                    // drifts by 1 ULP from `render::end_layer`.
                    self.caret_pulse = None;
                }
            } else if cp.rects.iter().any(|&(at, _)| at > start) {
                self.caret_pulse = None;
            }
        }
        for (k, sl) in self.slides.iter_mut().enumerate() {
            if sl.instances.start > start {
                sl.instances.start -= 1;
            }
            if self.open != Some(k) && sl.instances.end > start {
                sl.instances.end -= 1;
            }
        }
    }

    /// Whether node `i` or its composited instance span `abs_start..abs_end` overlaps any recorded
    /// `loop_step` slot so an in-place versioned shape splice stays strictly disjoint.
    #[inline]
    pub(in crate::runtime::paint) fn shape_conflicts_with_step_slots(
        &self,
        i: usize,
        abs_start: usize,
        abs_end: usize,
    ) -> bool {
        self.slots.iter().any(|s| s.node == i)
            || self.dot_cycles.iter().any(|s| s.node == i)
            || self.rotations.iter().any(|r| r.node == i || (r.at >= abs_start && r.at < abs_end))
            || self.icons.iter().any(|ic| ic.at >= abs_start && ic.at < abs_end)
            || self.caret_pulse.as_ref().is_some_and(|cp| cp.node == i)
            || self.slides.iter().any(|sl| (i >= sl.window && i < sl.end) || (sl.instances.start < abs_end && abs_start < sl.instances.end))
            || self.track_slots.iter().any(|ts| i >= ts.node && i < ts.end)
            || self.scrolls.iter().any(|sl| sl.inst.start < abs_end && abs_start < sl.inst.end)
    }

    pub(in crate::runtime) fn note_missed(&mut self, why: &'static str) {
        self.missed.get_or_insert(why);
    }

    pub(in crate::runtime) fn record_icon(&mut self, slot: IconSlot) {
        self.icons.push(slot);
    }

    /// Stationary outer clip `[x0, y0, x1, y1]` when painting inside an open `SlideKind::Counter`
    /// whose total recorded glyphs (including `piece_glyphs`) stays within
    /// `COUNTER_SLIDE_MAX_GLYPHS`.
    #[inline]
    pub(in crate::runtime::paint) fn open_counter_outer_clip(&self, piece_glyphs: usize) -> Option<[f32; 4]> {
        let k = self.open?;
        let sl = &self.slides[k];
        let recorded = sl.glyphs.end.saturating_sub(sl.glyphs.start);
        if recorded.saturating_add(piece_glyphs) > super::slide::COUNTER_SLIDE_MAX_GLYPHS {
            return None;
        }
        sl.counter_outer_clip()
    }

    /// A glyph at `quad` (x0, y0, x1, y1), drawn or left out: a sliding window over it notes it.
    pub(in crate::runtime) fn glyph(&mut self, quad: [f32; 4], drawn: bool) {
        self.glyph_with(quad, drawn, false);
    }

    /// Like [`Self::glyph`], noting whether `drawn` was culled against a `SlideKind::Counter`'s
    /// stationary outer clip rather than its moving sheen window.
    pub(in crate::runtime) fn glyph_with(&mut self, quad: [f32; 4], drawn: bool, outer_culled: bool) {
        if let Some(k) = self.open {
            self.slide_glyphs.push((quad, drawn));
            self.slide_glyph_outer.push(outer_culled);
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

#[path = "cycle/dot_cycle.rs"]
pub(in crate::runtime::paint) mod dot_cycle;
#[path = "cycle/fast.rs"]
mod fast;
#[path = "cycle/layers.rs"]
mod layers;
#[path = "cycle/quiet.rs"]
mod quiet;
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
#[cfg(test)]
#[path = "cycle/caret_shape_tests.rs"]
mod caret_shape_tests;
