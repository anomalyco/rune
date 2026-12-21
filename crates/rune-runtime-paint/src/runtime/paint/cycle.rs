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
#[doc(hidden)] pub struct CyclePaint {
    /// Counts paints: a renderer told the instances are the same paint's as last frame's knows
    /// only the slots can differ.
    #[doc(hidden)] pub paint: u64,
    generation: u64,
    /// Loops in `MotionState::loops` that paint reached in view (or painted into a layer/cache),
    /// which `loop_step` must account for; loops culled out of view are omitted.
    #[doc(hidden)] pub drawn_loops: Vec<usize>,
    #[doc(hidden)] pub slots: Vec<Slot>,
    slots_dirty: u64,
    slots_dirty_overflow: bool,
    #[doc(hidden)] pub sequences: Vec<sequence::SequenceSlot>,
    sequences_dirty: u64,
    sequences_dirty_overflow: bool,
    #[doc(hidden)] pub dot_cycles: Vec<dot_cycle::DotCycleSlot>,
    #[doc(hidden)] pub dot_cycle_count: usize,
    dot_cycles_dirty: u64,
    dot_cycles_dirty_overflow: bool,
    #[doc(hidden)] pub rotations: Vec<RotationSlot>,
    #[doc(hidden)] pub slides: Vec<super::slide::Slide>,
    #[doc(hidden)] pub slide_shown: Vec<([f32; 4], bool)>,
    #[doc(hidden)] pub slide_glyphs: Vec<([f32; 4], bool)>,
    #[doc(hidden)] pub slide_glyph_outer: Vec<bool>,
    #[doc(hidden)] pub slide_poses: Vec<super::slide::SlidePose>,
    /// Composited instance ranges spliced in place by `apply_loop_shape_splices` since the last
    /// full paint (`begin`) or `bump_paint`. Re-appended to `patched` on every subsequent
    /// `loop_step` so a missed drawable never desyncs `held` vs `instances` while preserving
    /// `held_paint` for `arm_loop_inline`.
    #[doc(hidden)] pub spliced_shape_ranges: Vec<std::ops::Range<u32>>,
    #[doc(hidden)] pub icons: Vec<IconSlot>,
    #[doc(hidden)] pub track_slots: Vec<fast::OpacityTrackSlot>,
    #[doc(hidden)] pub fill_slots: Vec<fill::FillTrackSlot>,
    #[doc(hidden)] pub offsets: Vec<offset::OffsetTrackSlot>,
    #[doc(hidden)] pub scrolls: Vec<scroll::ScrollSlot>,
    /// Recycled `ScrollSlot` allocations kept across `begin()` frames so non-power-of-two DPI
    /// builds reuse inner `Vec` capacities without per-frame heap churn; released on `rest()`.
    #[doc(hidden)] pub scroll_pool: Vec<scroll::ScrollSlot>,
    scroll_base_inh_clips_len: usize,
    scroll_base_inh_cold_len: usize,
    scroll_base_sticky_frames_len: usize,
    #[doc(hidden)] pub caret_pulse: Option<CaretPulseSlot>,
    /// Precomputed at slot record time: true if any recorded `El::cycle` slot (or its descendants)
    /// carries a `key` or `trace_name`, so `loop_step` avoids per-step tree scans with `Rewind`.
    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub has_keyed_cycle: bool,
    /// True if any keyed `El::cycle` slot (or keyed descendant) has a non-unit opacity factor
    /// (`opacity_scale != 1.0`), so active `Rewind` falls back to avoid 1-ULP quantization drift.
    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub has_inexact_rewind_cycle: bool,
    /// True if a step spliced a passive `El::shape_with_rev` revision in place: the instances keep
    /// the last paint's indices, but a retained texture still holds the old revision's pixels.
    #[doc(hidden)] pub shape_spliced: bool,
    #[doc(hidden)] pub quiet_patched: Vec<u32>,
    pub(super) seq_vals_scratch: Vec<f32>,
    pub(super) turns_scratch: Vec<f32>,
    pub(super) slot_lookup: SlotLookup,
    pub(super) opacity_plan_scratch: fast::OpacityPlan,
    pub(super) offset_plan_scratch: offset::OffsetPlan,
    #[doc(hidden)] pub ambient_period: Option<f64>,
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub rewind_changed: Vec<usize>,
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub rewind_deltas: Vec<(u64, crate::rewind::Q, bool)>,
    mixed: bool,
    #[doc(hidden)] pub retained_conflict: bool,
    #[doc(hidden)] pub retained_capture_counts: [usize; 7],
    /// The node paint last reached, and how many instances it had drawn by then.
    #[doc(hidden)] pub opened: (usize, usize),
    /// The sliding window whose subtree paints now.
    #[doc(hidden)] pub open: Option<usize>,
    /// The isolated opacity-cycle subtree whose `KIND_LAYER` is currently open.
    #[doc(hidden)] pub open_cycle: Option<OpenCycle>,
    /// The isolated `prop::OPACITY` track / direct-live subtree whose `KIND_LAYER` is open.
    open_track: Option<fast::OpenTrackLayer>,
    /// The isolated repeating opacity-only `LoopKind::Sequence` subtree whose `KIND_LAYER` is open.
    open_sequence: Option<sequence::OpenSequence>,
    /// Why this paint recorded no window, rotation, or cycle slot for a loop it drew, if it didn't.
    #[doc(hidden)] pub missed: Option<&'static str>,
    /// What the last step would have drawn, while `RUNE_LOOP_CHECK=1` runs ordinary frames instead.
    check: Option<Vec<Instance>>,
    /// The clock and animation time the checked step sampled at: the ordinary frame that runs
    /// instead samples there too (`Runtime::frame`), so the two compare one instant.
    #[doc(hidden)] pub check_clock: Option<f64>,
    #[doc(hidden)] pub check_t: Option<f64>,
    /// Sliding windows' anchors from the last paint, those this paint posed from, and the one it
    /// posed last (`slide_anchor`).
    #[doc(hidden)] pub anchors: Vec<super::slide::Anchor>,
    #[doc(hidden)] pub next_anchors: Vec<super::slide::Anchor>,
    #[doc(hidden)] pub anchor: Option<(usize, super::slide::Anchor)>,
}

/// Whether `sorted` (ascending; duplicates permitted) contains any index in `[start, end)`.
#[inline]
pub(super) fn sorted_has_in_range(sorted: &[usize], start: usize, end: usize) -> bool {
    sorted.get(sorted.partition_point(|&i| i < start)).is_some_and(|&i| i < end)
}

const SLOT_LOOKUP_THRESHOLD: usize = 16;

/// Reusable per-plan scratch index preserving first-match order via `entry().or_insert(idx)`.
#[derive(Default)]
pub(super) struct SlotLookup {
    map: rune_core::fx::FxHashMap<(u8, usize, u64), usize>,
    built: u8,
}

impl SlotLookup {
    #[inline] pub(super) fn take(keep: &mut crate::runtime::paint::state::PaintKeepSlot) -> Self {
        let mut s = crate::runtime::paint::caches::PaintSlotExt::get_mut(keep)
            .map_or_else(Self::default, |k| std::mem::take(&mut k.cycles.slot_lookup));
        s.clear(); s
    }
    #[inline] pub(super) fn clear(&mut self) { if self.built != 0 { self.map.clear(); self.built = 0; } }
    #[inline] pub(super) fn find<T>(&mut self, tag: u8, slots: &[T], multi: bool, want: (usize, u64), key: impl Fn(&T) -> Option<(usize, u64)>) -> Option<usize> {
        debug_assert!(tag < 8);
        if !multi || slots.len() <= SLOT_LOOKUP_THRESHOLD { return slots.iter().position(|s| key(s) == Some(want)); }
        let bit = 1u8 << tag;
        if (self.built & bit) == 0 {
            self.built |= bit;
            for (idx, s) in slots.iter().enumerate() { if let Some((a, b)) = key(s) { self.map.entry((tag, a, b)).or_insert(idx); } }
        }
        self.map.get(&(tag, want.0, want.1)).copied()
    }
    #[inline] pub(super) fn restore(mut self, keep: &mut crate::runtime::paint::state::PaintKeepSlot) {
        if self.map.capacity() > 0 { self.clear(); crate::runtime::paint::caches::PaintSlotExt::or_insert(keep).cycles.slot_lookup = self; }
    }
}

/// Minimum and maximum opacity stops of `curve` when its period and phase are finite, period is
/// positive, stop positions are finite and non-decreasing, and every stop opacity lies in
/// `(0.001, 1.0]`.
#[inline]
#[doc(hidden)] pub fn valid_stops(curve: crate::Cycle) -> Option<(f32, f32)> {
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
#[doc(hidden)] pub fn cycle_isolates(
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

#[doc(hidden)] pub struct OpenCycle {
    #[doc(hidden)] pub node: usize,
    /// One past `node`'s subtree in storage order (`slide::subtree_end`).
    end: usize,
    layer_start: usize,
    #[doc(hidden)] pub curve: crate::Cycle,
    #[doc(hidden)] pub scale: f32,
    opacity_scale: f32,
    painted_v: f32,
    min_stop: f32,
    max_stop: f32,
    icon_start: usize,
    surface_start: usize,
    material_start: usize,
    shader_start: usize, mask_start: usize, motion_blur_start: usize, scroll_fade_blur_start: usize, drop_shadow_start: usize, backdrop_filter_start: usize, effect_backdrop_start: usize,
    #[doc(hidden)] pub rect: [f32; 4],
    disqualified: Option<&'static str>,
}

/// Parameters for [`RuntimeCore::maybe_open_cycle_layer`] when an isolated opacity-cycle node
/// opens its `KIND_LAYER`.
#[doc(hidden)] pub struct CycleLayerOpen {
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub layer_start: usize,
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub base_own: f32,
    #[doc(hidden)] pub base_opacity: f32,
    #[doc(hidden)] pub pinh_opacity: f32,
    #[doc(hidden)] pub pinh_paint_opacity: f32,
    #[doc(hidden)] pub loop_value: Option<f32>,
    #[doc(hidden)] pub visible: bool,
    #[doc(hidden)] pub loop_vis: bool,
    #[doc(hidden)] pub blocked_layer: bool,
}

/// Parameters for [`RuntimeCore::maybe_record_leaf_cycle`] for an un-isolated leaf node.
#[doc(hidden)] pub struct LeafCycleInfo {
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub primitive_start: usize,
    #[doc(hidden)] pub content_start: usize,
    #[doc(hidden)] pub icon_start: usize,
    #[doc(hidden)] pub o: f32,
    #[doc(hidden)] pub base_own: f32,
    #[doc(hidden)] pub base_opacity: f32,
    #[doc(hidden)] pub pinh_paint_opacity: f32,
    #[doc(hidden)] pub hairline_alpha: f32,
    #[doc(hidden)] pub loop_value: Option<f32>,
    #[doc(hidden)] pub has_area: bool,
    #[doc(hidden)] pub fill_base: [f32; 4],
    #[doc(hidden)] pub border_base_a: f32,
    #[doc(hidden)] pub eligible: bool,
}

#[doc(hidden)] pub struct Slot {
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub curve: crate::Cycle,
    /// What else fades the drawn instance(s): its own and its ancestors' opacity besides the
    /// cycle, including any ancestor layer folded by `render::end_layer`.
    #[doc(hidden)] pub scale: f32,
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
    #[doc(hidden)] pub at: usize,
    kind: f32,
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub fill: [f32; 4],
    #[doc(hidden)] pub border: [f32; 4],
    #[doc(hidden)] pub uv: [f32; 4],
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
        || m.text_spec().is_some_and(|t| t.selectable || !t.cold.links.is_empty() || !t.cold.helps.is_empty() || t.cold.on_hover_offset.is_some())
}

#[inline]
fn node_blocks_cycle(m: &Node) -> bool {
    m.vis_flags.cache() || m.vis.effect.is_some() || m.vis.backdrop_blur > 0.0
        || m.material.is_some() || m.native_view.is_some() || m.vis.has_surface() || m.vis.web_image.is_some()
        || m.vis.cold.get().is_some_and(|c| c.shader.is_some() || c.mask.is_some() || !c.blend_mode.is_normal() || !c.layer_filter.is_linear() || c.layer_mips)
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
    fn apply(&self, q: &mut Instance, a: f32) { let _ = self.apply_changed(q, a); }

    #[inline]
    fn apply_changed(&self, q: &mut Instance, a: f32) -> bool {
        let Some(kind) = crate::render::Kind::from_f32(self.kind) else { return false };
        let f = kind.opacity_fields();
        let mut changed = false;
        let mut set4 = |dst: &mut [f32; 4], src: [f32; 4]| {
            let next = src.map(|c| c * a);
            if dst.map(f32::to_bits) != next.map(f32::to_bits) { *dst = next; changed = true; }
        };
        if f.fill { set4(&mut q.fill, self.fill); }
        if f.border { set4(&mut q.border, self.border); }
        if f.uv { set4(&mut q.uv, self.uv); }
        if f.params_w {
            let next = if self.scale_params_w { self.params_w * a } else { self.params_w };
            if q.params[3].to_bits() != next.to_bits() { q.params[3] = next; changed = true; }
        }
        changed
    }
}

impl Slot {
    #[inline]
    fn apply(&self, v: f32, instances: &mut [Instance]) { let _ = self.apply_changed(v, instances); }

    #[inline]
    fn apply_changed(&self, v: f32, instances: &mut [Instance]) -> bool {
        let a = v * self.scale;
        match &self.kind {
            SlotKind::Rect { at, ink, ink_opaque, .. } => {
                let q = &mut instances[*at];
                let fill = (if ink[3] * a < 1.0 { ink } else { ink_opaque }).map(|c| c * a);
                let changed = q.fill.map(f32::to_bits) != fill.map(f32::to_bits) || q.params[3].to_bits() != a.to_bits();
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
            SlotKind::Instances(items) => items.iter().fold(false, |c, it| c | it.apply_changed(&mut instances[it.at], a)),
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
                instances.get(*at).is_some_and(|q| q.rect == *rect && q.kind() == Some(crate::render::Kind::Rect))
            }
            SlotKind::Layer { at, end, rect } => {
                instances.get(*at).is_some_and(|q| q.rect == *rect && q.kind() == Some(crate::render::Kind::Layer))
                    && instances.get(*end).is_some_and(|q| q.kind() == Some(crate::render::Kind::LayerEnd))
            }
            SlotKind::Instances(items) => items.iter().all(|it| {
                instances.get(it.at).is_some_and(|q| q.rect == it.rect && q.kind() == crate::render::Kind::from_f32(it.kind))
            }),
        }
    }

    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    fn push_rewind_nodes(&self, nodes: &[Node], out: &mut Vec<usize>) {
        if !self.has_rewind_target { return; }
        let n = &nodes[self.node];
        if n.key.is_some() || n.trace_name.is_some() { out.push(self.node); }
        for &(child, _, _) in &self.descendants {
            let m = &nodes[child];
            if m.key.is_some() || m.trace_name.is_some() { out.push(child); }
        }
    }
}

/// Blink mode tracked by [`CaretPulseSlot`]: continuous cosine pulse (`CaretStyle::pulse`) or
/// discrete on/off hard blink (`BlinkMode::Hard`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum CaretSlotMode {
    Pulse { started: f64, period: f64 },
    Hard { started: f64, timing: crate::platform::caret_blink::CaretBlinkTiming },
}

/// Recorded animated or hard-blinking caret slot so `loop_step` and `try_patch_quiet_loops`
/// patch only the emitted caret `KIND_RECT` instance(s) in place with constant `instances.len()`.
#[doc(hidden)] pub struct CaretPulseSlot {
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub target: crate::runtime::selection::blink::CaretFingerprint,
    #[doc(hidden)] pub mode: CaretSlotMode,
    #[doc(hidden)] pub ink: Color,
    #[doc(hidden)] pub opacity: f32,
    #[doc(hidden)] pub srgb: bool,
    #[doc(hidden)] pub fold_scale: f32,
    #[doc(hidden)] pub rects: Vec<(usize, [f32; 4])>,
    #[doc(hidden)] pub invalidated_keep: bool,
}

#[doc(hidden)] pub struct RotationSlot {
    #[doc(hidden)] pub node: usize,
    node_id: NodeId,
    #[doc(hidden)] pub at: usize,
    /// Resting `El::icon_rotation` (radians) added to the rotation loop's sampled angle.
    base_turn: f32,
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub uv: [f32; 4],
    dirty_since_build: bool,
}

#[derive(Clone)]
#[doc(hidden)] pub struct IconSlot {
    #[doc(hidden)] pub at: usize,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub scope_id: u64,
    #[doc(hidden)] pub ic: crate::text::IconSource,
    #[doc(hidden)] pub sized: (u32, f32),
    #[doc(hidden)] pub origin: [f32; 2],
    #[doc(hidden)] pub draw_side: f32,
    #[doc(hidden)] pub turn: f32,
    #[doc(hidden)] pub facing: crate::text::Facing,
    #[doc(hidden)] pub stroke_scale: f32,
    #[doc(hidden)] pub rate: crate::AnimRate,
    #[doc(hidden)] pub playback: crate::AnimPlayback,
    #[doc(hidden)] pub rect: [f32; 4],
}

impl CyclePaint {
    #[inline]
    #[doc(hidden)] pub fn bump_paint(&mut self) {
        self.paint = self.paint.wrapping_add(1);
        self.spliced_shape_ranges.clear();
    }

    /// Records a composited instance range spliced in place by `apply_loop_shape_splices` so
    /// subsequent `loop_step` frames keep including it in `patched` (missed-drawable safe without
    /// invalidating `held_paint`).
    #[inline]
    #[doc(hidden)] pub fn record_spliced_shape_range(&mut self, range: std::ops::Range<u32>) {
        if !range.is_empty() && !self.spliced_shape_ranges.contains(&range) {
            self.spliced_shape_ranges.push(range);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let (op, off) = (&self.opacity_plan_scratch, &self.offset_plan_scratch);
        self.scrolls.capacity().saturating_mul(std::mem::size_of::<scroll::ScrollSlot>())
            + self.scrolls.iter().map(scroll::ScrollSlot::retained_bytes).sum::<usize>()
            + self.scroll_pool.capacity().saturating_mul(std::mem::size_of::<scroll::ScrollSlot>())
            + self.scroll_pool.iter().map(scroll::ScrollSlot::retained_bytes).sum::<usize>()
            + self.slot_lookup.map.capacity().saturating_mul(std::mem::size_of::<((u8, usize, u64), usize)>() + 1)
            + self.turns_scratch.capacity().saturating_mul(std::mem::size_of::<f32>())
            + op.track_updates.capacity().saturating_add(op.live_updates.capacity()).saturating_mul(std::mem::size_of::<(usize, f32)>())
            + op.fill_updates.capacity().saturating_mul(std::mem::size_of::<(usize, [f32; 4])>())
            + off.track_updates.capacity().saturating_add(off.live_updates.capacity()).saturating_mul(std::mem::size_of::<offset::OffsetStep>())
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        use crate::runtime::rest::{shrink_clear, shrink_map, shrink_vec};
        shrink_vec(&mut self.drawn_loops, 32); shrink_vec(&mut self.slots, 16); shrink_vec(&mut self.sequences, 16); shrink_vec(&mut self.dot_cycles, 16);
        shrink_vec(&mut self.rotations, 16); shrink_vec(&mut self.slides, 16); shrink_vec(&mut self.slide_poses, 16);
        shrink_vec(&mut self.slide_shown, 64); shrink_vec(&mut self.slide_glyphs, 256); shrink_vec(&mut self.slide_glyph_outer, 256);
        shrink_vec(&mut self.spliced_shape_ranges, 8); shrink_vec(&mut self.icons, 16);
        shrink_vec(&mut self.track_slots, 16); shrink_vec(&mut self.fill_slots, 8); shrink_vec(&mut self.offsets, 8);
        self.scroll_pool.clear(); self.scroll_pool.shrink_to_fit(); shrink_vec(&mut self.scrolls, 8);
        if let Some(cp) = self.caret_pulse.as_mut() { shrink_vec(&mut cp.rects, 2); }
        shrink_vec(&mut self.quiet_patched, 16); shrink_vec(&mut self.seq_vals_scratch, 16); shrink_clear(&mut self.turns_scratch, 0);
        self.slot_lookup.map.clear(); self.slot_lookup.built = 0; shrink_map(&mut self.slot_lookup.map, 0);
        self.opacity_plan_scratch.clear();
        shrink_clear(&mut self.opacity_plan_scratch.track_updates, 0); shrink_clear(&mut self.opacity_plan_scratch.live_updates, 0); shrink_clear(&mut self.opacity_plan_scratch.fill_updates, 0);
        shrink_clear(&mut self.offset_plan_scratch.track_updates, 0); shrink_clear(&mut self.offset_plan_scratch.live_updates, 0);
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        { shrink_vec(&mut self.rewind_changed, 16); shrink_vec(&mut self.rewind_deltas, 16); }
        shrink_vec(&mut self.anchors, 16); shrink_vec(&mut self.next_anchors, 16);
        if let Some(check) = self.check.as_mut() { shrink_vec(check, 64); }
    }

    #[doc(hidden)] pub fn begin(&mut self, generation: u64) {
        self.paint += 1; self.generation = generation; self.drawn_loops.clear();
        self.slots.clear(); self.slots_dirty = 0; self.slots_dirty_overflow = false;
        self.sequences.clear(); self.sequences_dirty = 0; self.sequences_dirty_overflow = false;
        self.dot_cycles.clear(); self.dot_cycle_count = 0; self.dot_cycles_dirty = 0; self.dot_cycles_dirty_overflow = false;
        self.rotations.clear(); self.slides.clear(); self.slide_poses.clear();
        self.slide_shown.clear(); self.slide_glyphs.clear(); self.slide_glyph_outer.clear();
        self.spliced_shape_ranges.clear(); self.icons.clear();
        self.track_slots.clear(); self.fill_slots.clear(); self.offsets.clear();
        for mut sl in self.scrolls.drain(..) { sl.clear_for_reuse(); self.scroll_pool.push(sl); }
        self.scroll_base_inh_clips_len = 0; self.scroll_base_inh_cold_len = 0; self.scroll_base_sticky_frames_len = 0;
        self.caret_pulse = None; self.open = None; self.open_cycle = None; self.open_track = None; self.open_sequence = None;
        self.missed = None; self.opened = (usize::MAX, 0);
        self.has_keyed_cycle = false; self.has_inexact_rewind_cycle = false; self.shape_spliced = false;
        self.quiet_patched.clear(); self.seq_vals_scratch.clear(); self.turns_scratch.clear();
        self.slot_lookup.clear(); self.opacity_plan_scratch.clear();
        self.offset_plan_scratch.track_updates.clear(); self.offset_plan_scratch.live_updates.clear();
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        { self.rewind_changed.clear(); self.rewind_deltas.clear(); }
        self.mixed = false; self.retained_conflict = false; self.retained_capture_counts = [0; 7];
        std::mem::swap(&mut self.anchors, &mut self.next_anchors);
        self.next_anchors.clear(); self.anchor = None;
    }

    #[doc(hidden)] pub fn other_deadline(&mut self) { self.mixed = true; }

    #[doc(hidden)] pub fn record(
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
            node, curve, scale, opacity_scale, hit_scale: opacity_scale, paint_scale: Some(paint_scale),
            kind: SlotKind::Rect { at, ink, ink_opaque, rect }, descendants: Vec::new(), has_rewind_target, rewind_exact,
        });
    }

    #[inline]
    #[doc(hidden)] pub fn has_open_cycle(&self) -> bool {
        self.open_cycle.is_some() || self.open_track.is_some() || self.open_sequence.is_some()
    }

    #[doc(hidden)] pub fn disqualify_open(&mut self, why: &'static str) {
        if let Some(oc) = self.open_cycle.as_mut() { oc.disqualified.get_or_insert(why); }
        if let Some(ot) = self.open_track.as_mut() { ot.disqualified = true; }
        if let Some(os) = self.open_sequence.as_mut() { os.disqualified = true; }
    }

    /// Notes a node that finished painting while an isolated opacity-cycle or track layer is open.
    #[doc(hidden)] pub fn observe_node(&mut self, node: usize, animated_icon: bool) {
        if let Some(oc) = self.open_cycle.as_mut() {
            if node >= oc.end { oc.disqualified.get_or_insert("a cycle with an exiting child"); }
            else if animated_icon { oc.disqualified.get_or_insert("a cycle with a nested loop"); }
        }
        if let Some(ot) = self.open_track.as_mut() && (node >= ot.end || animated_icon) {
            ot.disqualified = true;
        }
        if let Some(os) = self.open_sequence.as_mut() && (node >= os.end || animated_icon) {
            os.disqualified = true;
        }
    }

    #[inline]
    fn recompute_rewind_flags(&mut self) {
        self.has_keyed_cycle = self.slots.iter().any(|s| s.has_rewind_target)
            || self.sequences.iter().any(|s| s.has_rewind_target);
        self.has_inexact_rewind_cycle = self.slots.iter().any(|s| !s.rewind_exact)
            || self.sequences.iter().any(|s| !s.rewind_exact);
    }

    /// Drops a leaf slot recorded for `node` when post-primitive effects (such as non-unit
    /// brightness) altered its emitted colours after recording.
    #[doc(hidden)] pub fn drop_slot_for(&mut self, node: usize) {
        let mut dropped_rewind = self.slots.last().is_some_and(|s| s.node == node)
            && self.slots.pop().is_some_and(|s| s.has_rewind_target);
        dropped_rewind |= self.sequences.last().is_some_and(|s| s.node == node)
            && self.sequences.pop().is_some_and(|s| s.has_rewind_target);
        if dropped_rewind { self.recompute_rewind_flags(); }
        if self.dot_cycles.last().is_some_and(|s| s.node == node) { self.dot_cycles.pop(); }
        if self.track_slots.last().is_some_and(|s| s.node == node) { self.track_slots.pop(); }
        if self.caret_pulse.as_ref().is_some_and(|cp| cp.node == node) { self.caret_pulse = None; }
    }

    /// Updates the just-recorded leaf slot's `hit_scale` when `hit_opacity` differs from
    /// `effective_opacity` (for example under `El::group_opacity`).
    #[doc(hidden)] pub fn sync_leaf_hit_scale(&mut self, node: usize, effective_opacity: f32, hit_opacity: f32) {
        if hit_opacity == effective_opacity { return; }
        if let Some(s) = self.slots.last_mut().filter(|s| s.node == node) {
            let ratio = if effective_opacity > 0.0 { hit_opacity / effective_opacity } else { 1.0 };
            let next = s.opacity_scale * ratio;
            if next.is_finite() { s.hit_scale = next; }
        }
        if let Some(s) = self.sequences.last_mut().filter(|s| s.node == node) { s.sync_hit_scale(effective_opacity, hit_opacity); }
        if let Some(s) = self.track_slots.last_mut().filter(|s| s.node == node) { s.sync_hit_scale(effective_opacity, hit_opacity); }
    }

    #[doc(hidden)] pub fn record_rotation(&mut self, node: usize, node_id: NodeId, at: usize, base_turn: f32, rect: [f32; 4], uv: [f32; 4]) {
        self.rotations.push(RotationSlot { node, node_id, at, base_turn, rect, uv, dirty_since_build: false });
    }

    /// Excludes geometry-changing loop/scroll slots (`rotations`, `icons`, `slides`, `scrolls`)
    /// inside a folded multi-leaf (`2..=8`) scope so subsequent animated frames run a full build
    /// and re-check `end_layer`'s disjointness and rotation guards instead of mutating geometry in
    /// place.
    #[doc(hidden)] pub fn exclude_multi_fold_geometry_slots(&mut self, start: usize) {
        let hit_rot = self.rotations.iter().any(|s| s.at > start);
        let hit_icon = self.icons.iter().any(|s| s.at > start);
        let hit_slide = self.slides.iter().enumerate().any(|(k, sl)| {
            sl.instances.start > start || (self.open != Some(k) && sl.instances.end > start)
        });
        let hit_scroll = self.scrolls.iter().any(|sl| sl.inst.end > start);
        let hit_offset = self.offsets.iter().any(|sl| sl.inst.end > start);
        if hit_rot { self.rotations.retain(|s| s.at <= start); }
        if hit_icon { self.icons.retain(|s| s.at <= start); }
        if hit_scroll { self.scrolls.retain(|sl| sl.inst.end <= start); }
        if hit_offset { self.offsets.retain(|sl| sl.inst.end <= start); }
        if hit_rot || hit_icon || hit_slide || hit_scroll || hit_offset {
            self.mixed = true;
        }
    }

    /// A scope opened at instance `start` with layer opacity `opacity` folded into
    /// `folded_primitives` leaf primitive(s) (`render::end_layer`), removing the marker, shifting
    /// recorded slots after `start` down by one (scaling opacity by `opacity`), and declining
    /// geometry-changing loop/scroll slots whenever `folded_primitives > 1`.
    #[doc(hidden)] pub fn layer_folded(&mut self, start: usize, folded_primitives: usize, opacity: f32) {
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
        for slot in self.sequences.iter_mut().rev() {
            slot.layer_folded(start, opacity);
        }
        for slot in self.track_slots.iter_mut().rev() {
            slot.layer_folded(start, opacity);
        }
        self.fill_slots.retain_mut(|fs| {
            if fs.at <= start { return true; }
            fs.at -= 1;
            opacity == 1.0
        });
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
            for sl in &mut self.offsets {
                if sl.inst.start > start { sl.inst.start -= 1; }
                if sl.inst.end > start { sl.inst.end -= 1; }
                sl.shift_check_after(start);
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
    #[doc(hidden)] pub fn shape_conflicts_with_step_slots(
        &self,
        i: usize,
        abs_start: usize,
        abs_end: usize,
    ) -> bool {
        self.slots.iter().any(|s| s.node == i)
            || self.sequences.iter().any(|s| i >= s.node && i < s.end)
            || self.dot_cycles.iter().any(|s| s.node == i)
            || self.rotations.iter().any(|r| r.node == i || (r.at >= abs_start && r.at < abs_end))
            || self.icons.iter().any(|ic| ic.at >= abs_start && ic.at < abs_end)
            || self.caret_pulse.as_ref().is_some_and(|cp| cp.node == i)
            || self.slides.iter().any(|sl| (i >= sl.window && i < sl.end) || (sl.instances.start < abs_end && abs_start < sl.instances.end))
            || self.track_slots.iter().any(|ts| i >= ts.node && i < ts.end)
            || self.fill_slots.iter().any(|fs| fs.node == i || (fs.at >= abs_start && fs.at < abs_end))
            || self.scrolls.iter().any(|sl| sl.inst.start < abs_end && abs_start < sl.inst.end)
            || self.offsets.iter().any(|sl| (i >= sl.node && i < sl.end) || (sl.inst.start < abs_end && abs_start < sl.inst.end))
    }

    #[doc(hidden)] pub fn note_missed(&mut self, why: &'static str) { self.missed.get_or_insert(why); }

    #[doc(hidden)] pub fn record_icon(&mut self, slot: IconSlot) {
        self.icons.push(slot);
    }

    /// Stationary outer clip `[x0, y0, x1, y1]` when painting inside an open `SlideKind::Counter`
    /// whose total recorded glyphs (including `piece_glyphs`) stays within
    /// `COUNTER_SLIDE_MAX_GLYPHS`.
    #[inline]
    #[doc(hidden)] pub fn open_counter_outer_clip(&self, piece_glyphs: usize) -> Option<[f32; 4]> {
        let k = self.open?;
        let sl = &self.slides[k];
        let recorded = sl.glyphs.end.saturating_sub(sl.glyphs.start);
        if recorded.saturating_add(piece_glyphs) > super::slide::COUNTER_SLIDE_MAX_GLYPHS {
            return None;
        }
        sl.counter_outer_clip()
    }

    /// A glyph at `quad` (x0, y0, x1, y1), drawn or left out: a sliding window over it notes it.
    #[doc(hidden)] pub fn glyph(&mut self, quad: [f32; 4], drawn: bool) {
        self.glyph_with(quad, drawn, false);
    }

    /// Like [`Self::glyph`], noting whether `drawn` was culled against a `SlideKind::Counter`'s
    /// stationary outer clip rather than its moving sheen window.
    #[doc(hidden)] pub fn glyph_with(&mut self, quad: [f32; 4], drawn: bool, outer_culled: bool) {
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

#[cfg_attr(
    all(target_arch = "wasm32", target_os = "unknown", not(debug_assertions), not(test), not(feature = "test-helpers")),
    inline(always)
)]
#[doc(hidden)] pub fn checking() -> bool {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(debug_assertions), not(test), not(feature = "test-helpers")))]
    { false }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(debug_assertions), not(test), not(feature = "test-helpers"))))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("RUNE_LOOP_CHECK").is_some_and(|v| v == "1"))
    }
}

#[path = "cycle/dot_cycle.rs"]
#[doc(hidden)] pub mod dot_cycle;
#[path = "cycle/fast.rs"]
#[doc(hidden)] pub mod fast;
#[path = "cycle/fill.rs"]
#[doc(hidden)] pub mod fill;
#[path = "cycle/layers.rs"]
#[doc(hidden)] pub mod layers;
#[path = "cycle/offset.rs"]
#[doc(hidden)] pub mod offset;
#[path = "cycle/quiet.rs"]
#[doc(hidden)] pub mod quiet;
#[path = "cycle/scroll.rs"]
#[doc(hidden)] pub mod scroll;
#[path = "cycle/sequence.rs"]
#[doc(hidden)] pub mod sequence;
#[path = "cycle/step.rs"]
#[doc(hidden)] pub mod step;
