//! Stub `PaintState` and `RuntimeCore` methods when compiled without `retained-paint`.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use crate::runtime::key_index::KeyIndex;

use super::*;

#[inline]
fn subtree_end(nodes: &[Node], i: usize) -> usize {
    (i + 1..nodes.len())
        .find(|&j| nodes[j].parent().is_none_or(|p| p < i))
        .unwrap_or(nodes.len())
}

fn sideways_slide(spec: Option<&rune_motion::LoopSpec>) -> bool {
    matches!(
        spec.map(|l| l.kind),
        Some(
            rune_motion::LoopKind::Slide { from, to }
                | rune_motion::LoopKind::SlideEased { from, to, .. }
                | rune_motion::LoopKind::SlidePaced { from, to, .. }
        ) if from[1] == 0.0 && to[1] == 0.0
    )
}

fn is_slide_pair(nodes: &[Node], motion: &crate::runtime::tracks::MotionState, i: usize) -> bool {
    if motion.loops_is_empty() {
        return false;
    }
    let n = &nodes[i];
    let counter = i + 1;
    if n.vis.clip.is_none()
        || !sideways_slide(n.looping.as_deref())
        || counter >= nodes.len()
        || !nodes[counter].parent().is_some_and(|p| p >= i)
        || !sideways_slide(nodes[counter].looping.as_deref())
        || !motion.has_loop(n.id)
        || !motion.has_loop(nodes[counter].id)
    {
        return false;
    }
    subtree_end(nodes, counter) == subtree_end(nodes, i)
}

fn has_stationary_clip_ancestor(nodes: &[Node], mut cur: Option<usize>) -> bool {
    while let Some(p) = cur {
        let pn = &nodes[p];
        if pn.looping.is_some() {
            return false;
        }
        if pn.vis.clip.is_some() && pn.vis.clip_axes.x() {
            return true;
        }
        cur = pn.parent();
    }
    false
}

impl PaintStateKeepStubRuntimeExt for state::PaintState {
    #[inline]
    fn idle_paint_state_ready(&self) -> bool {
        self.keep.get().is_none_or(|keep| keep.moved.is_empty())
            && self.idle_paint_state_ready_ignoring_moved()
    }

    #[inline]
    fn idle_paint_state_ready_ignoring_moved(&self) -> bool {
        (self.keep.get().is_none_or(|keep| !keep.off_once)
            || self.fast.get().is_some_and(|fast| fast.headless_step && fast.headless_geom_only))
            && self.paint_rank.is_none()
            && self.layer_motion_blurs.is_empty()
            && self
                .element_shaders
                .iter()
                .all(|d| d.textures.iter().all(|t| t.page.is_none()))
            && self.scale_frame.is_none()
            && self.pixel_snap.get().is_none_or(|snap| !snap.easing())
    }

    #[inline]
    fn material_flags_bits(&self) -> u8 {
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        let acrylic = (self.windows_acrylic_materials as u8) << 2;
        #[cfg(not(all(target_os = "windows", feature = "windows-system-material")))]
        let acrylic = 0;
        (self.native_materials as u8)
            | ((self.wayland_blur_materials as u8) << 1)
            | acrylic
            | ((self.native_dot_cycles as u8) << 3)
            | ((self.suppress_under_punch as u8) << 4) | ((self.native_carets as u8) << 5)
    }

    #[inline(always)]
    fn keep_off_once(&self) -> bool {
        self.keep.get().is_some_and(|keep| keep.off_once)
    }
    #[inline(always)]
    fn advance_keep_frame(&mut self) {
        self.keep.or_insert().frame += 1;
    }
    #[inline]
    fn record_idle_skip_hits(&mut self, node_count: usize) {
        let keep = self.keep.or_insert();
        keep.frame_hits = node_count.min(u32::MAX as usize) as u32;
        keep.frame_misses = 0;
    }

    #[inline]
    fn clear_web_images(&mut self) {
        self.web_images.clear();
    }
    #[inline]
    fn push_web_image(&mut self, draw: crate::web_image::WebImageDraw) {
        self.web_images.push(draw);
    }
    #[inline]
    fn web_images(&self) -> &[crate::web_image::WebImageDraw] {
        &self.web_images
    }
    #[inline]
    fn clear_native_views(&mut self) {
        self.native_views.clear();
    }
    #[inline]
    fn push_native_view(&mut self, draw: crate::native_view::NativeViewDraw) {
        self.native_views.push(draw);
    }
    #[inline]
    fn native_views(&self) -> &[crate::native_view::NativeViewDraw] {
        &self.native_views
    }
    #[inline]
    fn native_views_mut(
        &mut self,
    ) -> &mut [crate::native_view::NativeViewDraw] {
        &mut self.native_views
    }

    fn note_unresolved_anchor(&mut self, path: &str, key: &str) -> bool {
        if self
            .unresolved_anchor_warnings
            .iter()
            .any(|(p, k)| p == path && k == key)
        {
            return false;
        }
        if self.unresolved_anchor_warnings.len() >= state::MAX_UNRESOLVED_ANCHOR_WARNINGS {
            return false;
        }
        self.unresolved_anchor_warnings
            .insert((path.to_owned(), key.to_owned()))
    }

    /// Closes an ordinary layer at `start` without cycle/track slot capture. Returns `true` when
    /// `end_layer` removed the layer marker (`instances.len() < before`).
    fn end_paint_layer(
        &mut self,
        _nodes: &[Node],
        instances: &mut Vec<Instance>,
        surfaces: &mut [crate::render::PaintSurfaceDraw],
        marks: &mut Vec<u32>,
        start: usize,
        surface_start: usize,
    ) -> bool {
        let before = instances.len();
        let primitives = before - start - 1;
        if primitives == 0 && surfaces.len() == surface_start {
            let p3 = instances[start].params[3];
            let matched = if p3 == crate::render::LAYER_MASK_PARAM {
                if self
                    .layer_masks
                    .last()
                    .is_some_and(|m| m.layer_instance as usize == start)
                {
                    self.layer_masks.pop();
                }
                true
            } else if p3 == crate::render::LAYER_MOTION_BLUR_PARAM {
                if self
                    .layer_motion_blurs
                    .last()
                    .is_some_and(|m| m.layer_instance as usize == start)
                {
                    self.layer_motion_blurs.pop();
                }
                true
            } else if p3 == crate::render::LAYER_SCROLL_FADE_BLUR_PARAM {
                if self
                    .layer_scroll_fade_blurs
                    .last()
                    .is_some_and(|m| m.layer_instance as usize == start)
                {
                    self.layer_scroll_fade_blurs.pop();
                }
                true
            } else if p3 == crate::render::LAYER_DROP_SHADOW_PARAM {
                if self
                    .layer_drop_shadows
                    .last()
                    .is_some_and(|m| m.layer_instance as usize == start)
                {
                    self.layer_drop_shadows.pop();
                }
                true
            } else {
                false
            };
            if matched {
                instances.pop();
                if marks.len() > start {
                    marks.pop();
                }
                return true;
            }
        }
        if instances[start].params[3] == crate::render::LAYER_SCROLL_FADE_BLUR_PARAM
            && let Some(draw) = self
                .layer_scroll_fade_blurs
                .iter_mut()
                .rev()
                .find(|d| d.layer_instance as usize == start)
            && !draw.exempt_ranges.is_empty()
        {
            draw.refresh_hash();
            instances[start].uv = crate::render::pack_u64_f32(draw.state_hash);
        }
        crate::render::end_layer(instances, surfaces, marks, start, surface_start);
        let folded = instances.len() < before;
        if folded {
            self.shift_selection_rect_indices_signed(start + 1, -1);
            crate::runtime::paint::slots::shift_effect_backdrops_folded(
                &mut self.effect_backdrops,
                start,
            );
        }
        folded
    }

    #[inline(always)]
    fn slide_glides(
        _nodes: &[Node],
        _motion: &crate::runtime::tracks::MotionState,
        _reduced_motion: bool,
        _i: usize,
    ) -> bool {
        false
    }
    #[inline(always)]
    fn slide_pair(
        _nodes: &[Node],
        _motion: &crate::runtime::tracks::MotionState,
        _i: usize,
    ) -> bool {
        false
    }
    #[inline(always)]
    fn slide_counter_parent(
        _nodes: &[Node],
        _motion: &crate::runtime::tracks::MotionState,
        _i: usize,
    ) -> Option<usize> {
        None
    }
    #[inline(always)]
    fn slide_anchor(
        &mut self,
        _nodes: &[Node],
        _geom: crate::runtime::types::NodeGeom<'_>,
        _motion: &crate::runtime::tracks::MotionState,
        _scene: &Scene,
        _s: f32,
        _reduced_motion: bool,
        _i: usize,
        _rect: [f32; 4],
        _exact: [f32; 4],
        r: [f32; 4],
        _k: f32,
    ) -> [f32; 4] {
        r
    }
    #[inline(always)]
    fn note_slide(
        &mut self,
        _nodes: &[Node],
        _geom: crate::runtime::types::NodeGeom<'_>,
        _motion: &crate::runtime::tracks::MotionState,
        _scene: &Scene,
        _instances_len: usize,
        _s: f32,
        _viewport: (f32, f32),
        _reduced_motion: bool,
        _root_inh: Inh,
        _i: usize,
        _outer: [[f32; 4]; 3],
        _rect: [f32; 4],
        _r: [f32; 4],
        _scales: (f32, f32),
    ) {
    }
    #[inline]
    fn marquee_snaps(
        nodes: &[Node],
        motion: &crate::runtime::tracks::MotionState,
        reduced_motion: bool,
        i: usize,
    ) -> bool {
        if cfg!(target_arch = "wasm32") {
            return false;
        }
        let n = &nodes[i];
        if !sideways_slide(n.looping.as_deref())
            || !motion.has_loop(n.id)
            || motion.loop_held(n.id, reduced_motion)
        {
            return false;
        }
        if is_slide_pair(nodes, motion, i)
            || n.parent()
                .is_some_and(|p| p + 1 == i && is_slide_pair(nodes, motion, p))
        {
            return false;
        }
        has_stationary_clip_ancestor(nodes, n.parent())
    }
    #[inline(always)]
    fn note_marquee(
        &mut self,
        _nodes: &[Node],
        _anchors: (bool, Option<&KeyIndex>),
        _motion: &crate::runtime::tracks::MotionState,
        _scene: &Scene,
        _instances_len: usize,
        _s: f32,
        _viewport: (f32, f32),
        _pinh: &Inh,
        _pcold: &InhCold,
        _i: usize,
        _pose_ok: bool,
        _outer: [[f32; 4]; 3],
    ) {
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateKeepStubRuntimeExt {
    fn idle_paint_state_ready(&self) -> bool;
    fn idle_paint_state_ready_ignoring_moved(&self) -> bool;
    fn material_flags_bits(&self) -> u8;
    fn keep_off_once(&self) -> bool;
    fn advance_keep_frame(&mut self);
    fn record_idle_skip_hits(&mut self, node_count: usize);
    fn clear_web_images(&mut self);
    fn push_web_image(&mut self, draw: crate::web_image::WebImageDraw);
    fn web_images(&self) -> &[crate::web_image::WebImageDraw];
    fn clear_native_views(&mut self);
    fn push_native_view(&mut self, draw: crate::native_view::NativeViewDraw);
    fn native_views(&self) -> &[crate::native_view::NativeViewDraw];
    fn native_views_mut(&mut self) -> &mut [crate::native_view::NativeViewDraw];
    fn note_unresolved_anchor(&mut self, path: &str, key: &str) -> bool;
    fn end_paint_layer(&mut self, _nodes: &[Node], instances: &mut Vec<Instance>, surfaces: &mut [crate::render::PaintSurfaceDraw], marks: &mut Vec<u32>, start: usize, surface_start: usize) -> bool;
    fn slide_glides(_nodes: &[Node], _motion: &crate::runtime::tracks::MotionState, _reduced_motion: bool, _i: usize) -> bool;
    fn slide_pair(_nodes: &[Node], _motion: &crate::runtime::tracks::MotionState, _i: usize) -> bool;
    fn slide_counter_parent(_nodes: &[Node], _motion: &crate::runtime::tracks::MotionState, _i: usize) -> Option<usize>;
    fn slide_anchor(&mut self, _nodes: &[Node], _geom: crate::runtime::types::NodeGeom<'_>, _motion: &crate::runtime::tracks::MotionState, _scene: &Scene, _s: f32, _reduced_motion: bool, _i: usize, _rect: [f32; 4], _exact: [f32; 4], r: [f32; 4], _k: f32) -> [f32; 4];
    fn note_slide(&mut self, _nodes: &[Node], _geom: crate::runtime::types::NodeGeom<'_>, _motion: &crate::runtime::tracks::MotionState, _scene: &Scene, _instances_len: usize, _s: f32, _viewport: (f32, f32), _reduced_motion: bool, _root_inh: Inh, _i: usize, _outer: [[f32; 4]; 3], _rect: [f32; 4], _r: [f32; 4], _scales: (f32, f32));
    fn marquee_snaps(nodes: &[Node], motion: &crate::runtime::tracks::MotionState, reduced_motion: bool, i: usize) -> bool;
    fn note_marquee(&mut self, _nodes: &[Node], _anchors: (bool, Option<&KeyIndex>), _motion: &crate::runtime::tracks::MotionState, _scene: &Scene, _instances_len: usize, _s: f32, _viewport: (f32, f32), _pinh: &Inh, _pcold: &InhCold, _i: usize, _pose_ok: bool, _outer: [[f32; 4]; 3]);
}

impl PaintKeepStubRuntimeCoreExt for RuntimeCore {
    #[inline]
    fn keep_begin(
        &mut self,
        _tree_order: bool,
        _vp: [f32; 4],
        _default_ring: Option<usize>,
        _sel: &[(usize, usize, usize)],
        _marks: &[(usize, usize, usize)],
    ) {
        let k = self.paint.keep.or_insert();
        k.frame_paint_passes = k.frame_paint_passes.saturating_add(1);
        k.off_once = false;
    }

    #[inline(always)]
    fn keep_open(&mut self, _i: usize, _glyphs: usize) {
        self.paint.keep.or_insert().node_unquantized_tri = false;
    }

    #[inline]
    fn keep_swap(&mut self) {
        self.paint.keep.or_insert().cycles.begin(self.commit.commits);
        self.instances.clear();
        if self.track_marks {
            self.marks.clear();
        } else if self.marks.capacity() > 0 {
            self.marks = Vec::new();
        }
        self.paint.keep.or_insert().retained.swap();
    }

    #[cold]
    #[inline(never)]
    fn keep_reset_retry(&mut self) {
        let k = self.paint.keep.or_insert();
        k.cycles.begin(self.commit.commits);
        k.retained.clear_cur();
        k.node_unquantized_tri = false;
        k.record_retained_retry();
        k.off_once = true;
    }

    #[inline(always)]
    fn keep_painted(
        &mut self,
        _i: usize,
        _painted_ok: bool,
        _shift_node: Option<ShiftNode>,
    ) {
        self.paint.node_image = NodeImage::None;
        self.paint.keep.or_insert().node_unquantized_tri = false;
        if let Some(fast) = self.paint.fast.get_mut() { fast.node_unshiftable_shape = false; fast.node_clip_culled_shape = false; }
    }

    #[inline(always)]
    fn keep_close(
        &mut self,
        _parent: Option<Option<usize>>,
        _layers: &mut Vec<(usize, usize, usize)>,
        _active_cache: &mut Option<ActiveCache>,
        _glyph_count: &mut usize,
    ) {
    }

    #[inline]
    fn keep_end(&mut self) {
        let n = self.tree.nodes.len();
        let k = self.paint.keep.or_insert();
        k.moved.clear();
        k.frame_misses = k
            .frame_misses
            .saturating_add(n.min(u32::MAX as usize) as u32);
    }

    #[inline(always)]
    fn keep_or_paint(
        &mut self,
        _i: usize,
        _pinh: &Inh,
        _pinh_clips: ([f32; 4], [f32; 4]),
        _pcold_buf: Option<&InhCold>,
        _glyph_count: &mut usize,
        _tree_order: bool,
    ) -> Option<usize> {
        None
    }

    #[inline(always)]
    fn try_skip_offscreen_subtree(
        &mut self, _i: usize, _p0: &rune_motion::Presented, _raw_blur: f32,
        _origins: &mut crate::runtime::paint::build::pose::PresentedOriginStack,
        _pinh: &Inh, _pinh_clips: ([f32; 4], [f32; 4]), _pcold_buf: Option<&InhCold>,
        _parent_cold: u32, _parent_clip_id: u16, _vp: [f32; 4], _s: f32,
        _snap_scale: rune_motion::snap::SnapScale, _tree_order: bool,
    ) -> Option<usize> {
        None
    }

    #[inline(always)]
    fn try_skip_deferred_cull_run(
        &mut self,
        _i: usize,
        _node_parent: Option<usize>,
        _vp: [f32; 4],
        _tree_order: bool,
    ) -> Option<usize> {
        None
    }

    #[inline(always)]
    fn apply_keep_leaf_splice(
        &mut self,
        _i: usize,
        _delta: isize,
        _new_insts: &[Instance],
        _spliced_rev: u64,
        _shape_flags: crate::runtime::paint::shape::ShapeEmitFlags,
    ) {
    }

    fn needs_gpu_element_label(
        &self,
        why: crate::render::cpu_boot::NeedsGpu,
        instance_index: Option<usize>,
    ) -> Option<String> {
        if instance_index.is_some()
            || why != crate::render::cpu_boot::NeedsGpu::NativeSurface
            || self.surfaces.is_empty()
        {
            return None;
        }
        let node_idx = crate::runtime::paint::helpers::iter_all_slots(&self.tree)
            .find(|&i| self.tree.node(i).vis.has_surface() && self.paint.seen.get(i).copied().unwrap_or(false))?;
        let label = crate::runtime::commit::path::keyed_scope(&self.tree.node(node_idx).path);
        (!label.is_empty()).then_some(label)
    }

    fn arm_dot_cycle_wake(
        &mut self,
        spec: &crate::DotCycle,
        wakes: bool,
        node_time_scale: f32,
        ambient_slot: Option<&mut Option<f64>>,
    ) {
        if !wakes
            || spec.held(self.reduced_motion)
            || !self.frame.live.visible()
            || !spec.has_animated_dots()
        {
            return;
        }
        self.paint.fast.or_insert().had_painted_loop = true;
        if let Some((hz, dt)) = crate::runtime::paint::helpers::dot_cycle_wake_rate(spec, self.host.renderer_kind.is_cpu()) {
            if node_time_scale > 0.0 {
                match ambient_slot {
                    Some(amb) => *amb = Some(amb.map_or(dt, |a| a.min(dt))),
                    None => {
                        self.paint.dot_cycle_ambient =
                            Some(self.paint.dot_cycle_ambient.map_or(dt, |a| a.min(dt)));
                    }
                }
                let next_clock = if self.clock >= 0.0 {
                    (((self.clock * hz) + 1e-9).floor() + 1.0) / hz
                } else {
                    self.clock + dt
                };
                let wait = (next_clock - self.clock).max(1e-9);
                self.motion
                    .arm_loop_wake(next_clock, self.t + wait * f64::from(self.time_scale));
            }
        } else if self.time_scale > 0.0 && node_time_scale > 0.0 {
            self.motion.mark_loops_active(true);
        }
    }

    #[cold]
    #[inline(never)]
    fn paint_dot_cycle(
        &mut self,
        p: cycle::dot_cycle::DotCyclePaint<'_>,
    ) {
        let Some(spec) = self.tree.node(p.i)
            .vis
            .cold
            .get()
            .and_then(|c| c.dot_cycle.as_deref())
            .copied()
        else {
            return;
        };
        if !(spec.view.is_finite()
            && spec.view > 0.0
            && p.w > 0.0
            && p.h > 0.0
            && spec.color.a > 0.0)
        {
            return;
        }
        let n = self.tree.node(p.i);
        let (node_id, continuous, mirror_x) = (
            n.id,
            n.vis_flags.continuous_corners(),
            n.flow() == crate::el::Flow::Rtl,
        );
        let node_time_scale = self.scene.store().node_time_scale(node_id);
        let wakes = !spec.held(self.reduced_motion)
            && p.loop_vis
            && p.base_opacity >= 1.0 / 255.0
            && spec.has_animated_dots();
        let packed_fade = crate::render::pack_fade(p.fade, p.content_clip, p.content_clip);
        cycle::dot_cycle::emit_gpu_dots(
            &mut self.instances,
            &spec,
            [p.r[0], p.r[1], p.w, p.h],
            mirror_x,
            continuous,
            spec.color,
            p.o,
            self.paint.srgb_blend,
            p.content_clip,
            packed_fade,
            self.clock,
            self.reduced_motion,
        );
        self.arm_dot_cycle_wake(&spec, wakes, node_time_scale, None);
        if wakes {
            self.paint.keep.or_insert().cycles.dot_cycle_count += 1;
        }
    }

    #[inline(always)]
    fn rebase_retained_dot_cycles(
        _k: &mut PaintKeep,
        _start_node: usize,
        _end_node: usize,
        _inst_start: usize,
        _slot: u8,
    ) {
    }

    #[inline]
    fn resolve_ca_dot_cycles(&mut self, ambient: &mut Option<f64>) {
        if let Some(dt) = self.paint.dot_cycle_ambient.take() {
            *ambient = Some(ambient.map_or(dt, |a| a.min(dt)));
        }
    }

    #[inline]
    fn resolve_ca_carets(&mut self) {
        self.paint.in_paint_build.set(false);
        if let Some(due) = self.paint.caret_blink_wake_due.take() {
            self.wake_for_caret_blink(due);
        }
    }

    #[inline(always)]
    fn wants_leaf_opacity_slot(&self, _i: usize) -> bool {
        false
    }
    #[inline(always)]
    fn maybe_open_cycle_layer(
        &mut self,
        _info: cycle::CycleLayerOpen,
    ) {
    }
    #[inline(always)]
    fn maybe_record_leaf_cycle(
        &mut self,
        _info: cycle::LeafCycleInfo,
    ) {
    }

    #[inline]
    fn quiet_scene_and_moved_clean(&self) -> bool {
        self.scene.changed().is_empty() && self.paint.keep.get().is_none_or(|keep| keep.moved.is_empty())
    }
    #[inline(always)]
    fn has_hard_caret_slot(&self) -> bool {
        false
    }
    #[inline(always)]
    fn has_running_painted_loop(&self) -> bool {
        self.paint.fast.get().is_some_and(|fast| fast.had_painted_loop)
    }
    #[inline]
    fn quiet_moved_clean(&self) -> bool {
        self.paint.keep.get().is_none_or(|keep| keep.moved.is_empty())
    }
    #[inline]
    fn has_dynamic_or_unowned_element_shader(&self) -> bool {
        !self.paint.element_shaders().is_empty()
    }
    #[inline(always)]
    fn quiet_loop_slots_eligible(&self) -> bool {
        false
    }
    #[inline(always)]
    fn try_patch_quiet_loops(
        &mut self,
        _has_dirty_shapes: bool,
    ) -> Option<bool> {
        None
    }
    #[inline(always)]
    fn record_scroll_slots(&mut self, _vp: [f32; 4]) {}

    #[inline]
    fn cycle_paint(&self) -> (u64, Vec<u32>) {
        (self.paint.keep.get().map_or(0, |keep| keep.cycles.paint), Vec::new())
    }
    #[inline(always)]
    fn cycle_shape_spliced(&self) -> bool {
        false
    }
    #[inline(always)]
    fn paint_count(&self) -> u64 {
        self.paint.keep.get().map_or(0, |keep| keep.cycles.paint)
    }
    #[inline]
    fn instances_digest_key(&self) -> (u64, u64, u64, usize) {
        (
            self.tree.build_gen,
            self.paint_count(),
            self.paint.fast.get().map_or(0, |fast| fast.loop_steps),
            self.instances.len(),
        )
    }
    #[inline(always)]
    fn loop_step(&mut self, _dt: f64) -> Result<Vec<u32>, &'static str> {
        Err("retained-paint disabled")
    }
    #[inline(always)]
    fn loop_step_into(
        &mut self,
        _dt: f64,
        _out: &mut Vec<u32>,
    ) -> Result<(), &'static str> {
        Err("retained-paint disabled")
    }
    #[inline(always)]
    fn loop_step_checked(&mut self, _dt: f64) -> Result<Vec<u32>, &'static str> {
        Err("retained-paint disabled")
    }
    #[inline]
    fn set_paint_keep_copies(&mut self, copies: bool) {
        self.paint.set_paint_keep_copies(copies);
    }
    #[inline(always)]
    fn loop_check_on(&self) -> bool {
        false
    }
    #[inline(always)]
    fn loop_checked(&mut self) -> Option<(usize, f32)> {
        None
    }
    #[inline(always)]
    fn icon_slots_ready_impl(&self) -> bool {
        true
    }
    #[inline(always)]
    fn predict_icon_slots_impl(
        &mut self,
        _t: f64,
        _predicted: &mut [Instance],
    ) {
    }
    #[inline(always)]
    fn sample_icon_slots_impl(
        &mut self,
        _patched: &mut Vec<u32>,
    ) -> Option<f64> {
        None
    }
    #[inline(always)]
    fn close_retained_capture_slide(
        &mut self,
        _cap: &crate::present::OpenRetainedCapture,
    ) {
    }
    #[inline(always)]
    fn apply_retained_cycle_shifts(
        &mut self,
        _bridge: &crate::present::PresentBridge,
        _frame: &crate::present::PresentedFrame,
    ) {
    }
    #[inline(always)]
    fn paint_cycle_tick(&mut self) -> bool {
        false
    }

    #[inline(always)]
    fn begin_upload_prefix_frame(&mut self) {}
    #[inline(always)]
    fn finish_upload_prefix_frame(&mut self) {}
    #[inline(always)]
    fn finish_upload_prefix_splice(
        &mut self,
        _pre: (u64, usize),
        _dirty: (usize, usize),
        _any_delta: bool,
        _check_enclosing_layers: bool,
        _allow_promote_hold: bool,
    ) {
    }
    #[inline(always)]
    fn sync_quiet_idle_upload_prefix(
        &mut self,
        _patched: &[u32],
        _pre: (u64, usize),
    ) {
    }
    #[inline(always)]
    fn outer_layer_bounds_for_node(
        &self,
        _node_idx: usize,
        abs_start: usize,
        abs_end: usize,
    ) -> (usize, usize) {
        (abs_start, abs_end)
    }
    #[inline(always)]
    fn upload_baseline_paint(&self, _looped: bool) -> u64 {
        self.paint_count()
    }
    #[inline(always)]
    fn note_upload_prefix_submitted(
        &mut self,
        _paint: u64,
        _proof: Option<crate::render::UploadPrefixProof>,
        _len: usize,
    ) {
    }
    #[inline(always)]
    fn restore_unchanged_upload_prefix(&mut self) {}
    #[inline(always)]
    fn upload_prefix_proof(
        &self,
        _looped: bool,
    ) -> Option<crate::render::UploadPrefixProof> {
        None
    }
    #[inline(always)]
    fn record_active_retained_upload_sig(
        &mut self,
        _bridge: &crate::present::PresentBridge,
        _frame: &crate::present::PresentedFrame,
    ) {
    }
    #[inline(always)]
    fn clear_active_retained_upload_sig(&mut self) {}
    #[inline(always)]
    fn record_retained_upload_prefix_baseline(&mut self) {}
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintKeepStubRuntimeCoreExt {
    fn keep_begin(&mut self, _tree_order: bool, _vp: [f32; 4], _default_ring: Option<usize>, _sel: &[(usize, usize, usize)], _marks: &[(usize, usize, usize)]);
    fn keep_open(&mut self, _i: usize, _glyphs: usize);
    fn keep_swap(&mut self);
    fn keep_reset_retry(&mut self);
    fn keep_painted(&mut self, _i: usize, _painted_ok: bool, _shift_node: Option<ShiftNode>);
    fn keep_close(&mut self, _parent: Option<Option<usize>>, _layers: &mut Vec<(usize, usize, usize)>, _active_cache: &mut Option<ActiveCache>, _glyph_count: &mut usize);
    fn keep_end(&mut self);
    fn keep_or_paint(&mut self, _i: usize, _pinh: &Inh, _pinh_clips: ([f32; 4], [f32; 4]), _pcold_buf: Option<&InhCold>, _glyph_count: &mut usize, _tree_order: bool) -> Option<usize>;
    fn try_skip_offscreen_subtree(&mut self, _i: usize, _p0: &rune_motion::Presented, _raw_blur: f32, _origins: &mut crate::runtime::paint::build::pose::PresentedOriginStack, _pinh: &Inh, _pinh_clips: ([f32; 4], [f32; 4]), _pcold_buf: Option<&InhCold>, _parent_cold: u32, _parent_clip_id: u16, _vp: [f32; 4], _s: f32, _snap_scale: rune_motion::snap::SnapScale, _tree_order: bool) -> Option<usize>;
    fn try_skip_deferred_cull_run(&mut self, _i: usize, _node_parent: Option<usize>, _vp: [f32; 4], _tree_order: bool) -> Option<usize>;
    fn apply_keep_leaf_splice(&mut self, _i: usize, _delta: isize, _new_insts: &[Instance], _spliced_rev: u64, _shape_flags: crate::runtime::paint::shape::ShapeEmitFlags);
    fn needs_gpu_element_label(&self, why: crate::render::cpu_boot::NeedsGpu, instance_index: Option<usize>) -> Option<String>;
    fn arm_dot_cycle_wake(&mut self, spec: &crate::DotCycle, wakes: bool, node_time_scale: f32, ambient_slot: Option<&mut Option<f64>>);
    fn paint_dot_cycle(&mut self, p: cycle::dot_cycle::DotCyclePaint<'_>);
    fn rebase_retained_dot_cycles(_k: &mut PaintKeep, _start_node: usize, _end_node: usize, _inst_start: usize, _slot: u8);
    fn resolve_ca_dot_cycles(&mut self, ambient: &mut Option<f64>);
    fn resolve_ca_carets(&mut self);
    fn wants_leaf_opacity_slot(&self, _i: usize) -> bool;
    fn maybe_open_cycle_layer(&mut self, _info: cycle::CycleLayerOpen);
    fn maybe_record_leaf_cycle(&mut self, _info: cycle::LeafCycleInfo);
    fn quiet_scene_and_moved_clean(&self) -> bool;
    fn has_hard_caret_slot(&self) -> bool;
    fn has_running_painted_loop(&self) -> bool;
    fn quiet_moved_clean(&self) -> bool;
    fn has_dynamic_or_unowned_element_shader(&self) -> bool;
    fn quiet_loop_slots_eligible(&self) -> bool;
    fn try_patch_quiet_loops(&mut self, _has_dirty_shapes: bool) -> Option<bool>;
    fn record_scroll_slots(&mut self, _vp: [f32; 4]);
    fn cycle_paint(&self) -> (u64, Vec<u32>);
    fn cycle_shape_spliced(&self) -> bool;
    fn paint_count(&self) -> u64;
    fn instances_digest_key(&self) -> (u64, u64, u64, usize);
    fn loop_step(&mut self, _dt: f64) -> Result<Vec<u32>, &'static str>;
    fn loop_step_into(&mut self, _dt: f64, _out: &mut Vec<u32>) -> Result<(), &'static str>;
    fn loop_step_checked(&mut self, _dt: f64) -> Result<Vec<u32>, &'static str>;
    fn set_paint_keep_copies(&mut self, copies: bool);
    fn loop_check_on(&self) -> bool;
    fn loop_checked(&mut self) -> Option<(usize, f32)>;
    fn icon_slots_ready_impl(&self) -> bool;
    fn predict_icon_slots_impl(&mut self, _t: f64, _predicted: &mut [Instance]);
    fn sample_icon_slots_impl(&mut self, _patched: &mut Vec<u32>) -> Option<f64>;
    fn close_retained_capture_slide(&mut self, _cap: &crate::present::OpenRetainedCapture);
    fn apply_retained_cycle_shifts(&mut self, _bridge: &crate::present::PresentBridge, _frame: &crate::present::PresentedFrame);
    fn paint_cycle_tick(&mut self) -> bool;
    fn begin_upload_prefix_frame(&mut self);
    fn finish_upload_prefix_frame(&mut self);
    fn finish_upload_prefix_splice(&mut self, _pre: (u64, usize), _dirty: (usize, usize), _any_delta: bool, _check_enclosing_layers: bool, _allow_promote_hold: bool);
    fn sync_quiet_idle_upload_prefix(&mut self, _patched: &[u32], _pre: (u64, usize));
    fn outer_layer_bounds_for_node(&self, _node_idx: usize, abs_start: usize, abs_end: usize) -> (usize, usize);
    fn upload_baseline_paint(&self, _looped: bool) -> u64;
    fn note_upload_prefix_submitted(&mut self, _paint: u64, _proof: Option<crate::render::UploadPrefixProof>, _len: usize);
    fn restore_unchanged_upload_prefix(&mut self);
    fn upload_prefix_proof(&self, _looped: bool) -> Option<crate::render::UploadPrefixProof>;
    fn record_active_retained_upload_sig(&mut self, _bridge: &crate::present::PresentBridge, _frame: &crate::present::PresentedFrame);
    fn clear_active_retained_upload_sig(&mut self);
    fn record_retained_upload_prefix_baseline(&mut self);
}
