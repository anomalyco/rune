//! Isolated element-subtree paint pass: extracts only a keyed element and its descendants into
//! a translated, standalone `Instance` stream at `(0, 0)` without disturbing the live frame.

use super::scaled::{IsolatedScaleMode, WalkScope};
use super::*;
use crate::render::SubtreeCapture;

/// Maximum width or height (device pixels) of a single isolated subtree capture.
pub(crate) const MAX_CAPTURE_DIM: u32 = 16_384;
/// Maximum raw RGBA byte budget (256 MiB, e.g. 8K) of a single isolated subtree capture.
pub(crate) const MAX_CAPTURE_BYTES: u64 = 256 * 1024 * 1024;

/// Formats the missing-key error out of line: only a bad capture key pays for it.
#[cold]
#[inline(never)]
fn no_mounted_element(key: &str) -> String {
    format!("no mounted element with key {key:?}")
}

/// Marks every node in `nodes` belonging to the subtree rooted at `root_idx` (including `root_idx`
/// itself) in O(N) time, regardless of whether exiting children sit after their parent.
fn mark_subtree(nodes: &[Node], root_idx: usize) -> (Vec<u8>, usize) {
    let n = nodes.len();
    // 0 = unknown, 1 = outside, 2 = inside
    let mut state = vec![0u8; n];
    state[root_idx] = 2;
    let mut inside_count = 1usize;
    let mut stack = Vec::new();
    for i in 0..n {
        if state[i] != 0 {
            continue;
        }
        stack.clear();
        let mut cur = i;
        let result = loop {
            if state[cur] != 0 {
                break state[cur];
            }
            stack.push(cur);
            match nodes[cur].parent() {
                Some(p) => cur = p,
                None => break 1,
            }
        };
        if result == 2 {
            inside_count += stack.len();
        }
        for &idx in &stack {
            state[idx] = result;
        }
    }
    (state, inside_count)
}

/// Collects indices of nodes inside `root_idx`'s subtree in paint order, guaranteeing `root_idx`
/// appears first when present.
pub(super) fn collect_subtree_order(
    nodes: &[Node],
    layer_paint_order: &[u32],
    root_idx: usize,
) -> Vec<usize> {
    let (in_subtree, inside_count) = mark_subtree(nodes, root_idx);
    let mut order = Vec::with_capacity(inside_count);
    if !layer_paint_order.is_empty() {
        for &i_u32 in layer_paint_order {
            let i = i_u32 as usize;
            if in_subtree.get(i).copied() == Some(2) {
                order.push(i);
            }
        }
    } else {
        for (i, &inside) in in_subtree.iter().enumerate() {
            if inside == 2 {
                order.push(i);
            }
        }
    }
    // Defensive: ensure root_idx is first even under unusual orderings.
    if let Some(pos) = order.iter().position(|&i| i == root_idx)
        && pos != 0
    {
        order[..=pos].rotate_right(1);
    }
    order
}

/// Computes the isolated parent inheritance for `root_idx`: preserves ancestor scale, screen-unit
/// scaling flags, hover-group and press state, and layout offsets, while clearing ancestor clips,
/// fades, blur, brightness, colour-matrix filters, opacity isolation, cache flags, and turns so
/// the subtree renders cleanly on its own.
fn isolated_root_inh(core: &RuntimeCore, root_idx: usize) -> (Inh, inh::InhMod, InhCold) {
    let mut pinh = core.tree.nodes[root_idx]
        .parent()
        .and_then(|pr| core.paint.inh_scratch.get(pr).copied())
        .unwrap_or_else(|| core.root_inh());
    let mut pmod = *core.paint.inh_mod_of(&pinh);
    let mut pcold = *core.paint.inh_cold_of(&pinh);
    (pinh.opacity, pinh.clip_id, pinh.mod_id) = (1.0, inh::CLIP_DEFAULT, 0);
    (pmod.paint_opacity, pmod.hit_opacity, pmod.turn) = (1.0, 1.0, 0);
    pinh.set_in_cache(false); pinh.set_skip_paint(false); pinh.set_anchor_hidden(false);
    (pcold.first_fade, pcold.fade, pcold.fade_origin, pcold.paint_fade, pcold.paint_fade_origin) = (1.0, [0.0; 4], NO_CLIP, [0.0; 4], NO_CLIP);
    (pcold.rounded, pcold.outer, pcold.blur, pcold.brightness, pcold.color_matrix, pcold.smart_invert_exempt, pcold.snap_parent, pcold.clip_spill) = (None, None, 0.0, 1.0, None, false, None, None);
    (pinh, pmod, pcold)
}

/// Zero-allocation node traversal order for isolated scaled and subtree paint walks.
#[derive(Clone, Copy)]
pub(super) enum WalkOrder<'a> {
    /// Storage order `0..len` without heap allocation.
    Sequential(usize),
    /// `PaintState::layer_paint_order[0..len]` indexed directly so `layer_paint_order` stays in
    /// place for `close_layers_for_node`.
    Indexed(usize),
    /// Explicit subtree paint order slice.
    Subtree(&'a [usize]),
}

impl WalkOrder<'_> {
    #[inline]
    pub(super) fn len(self) -> usize {
        match self {
            Self::Sequential(n) | Self::Indexed(n) => n,
            Self::Subtree(s) => s.len(),
        }
    }

    #[inline]
    pub(super) fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub(super) fn at(self, pos: usize, layer_order: &[u32]) -> usize {
        match self {
            Self::Sequential(_) => pos,
            Self::Indexed(_) => layer_order[pos] as usize,
            Self::Subtree(s) => s[pos],
        }
    }

    #[inline]
    pub(super) fn get(self, pos: usize, layer_order: &[u32]) -> Option<usize> {
        (pos < self.len()).then(|| self.at(pos, layer_order))
    }
}

pub(super) struct SavedNodeScratch {
    nodes: Vec<(usize, Inh, [f32; 4], f32, bool)>,
    drawn_scale_was_empty: bool,
}

pub(super) fn save_node_scratch(
    paint: &mut paint_state::PaintState,
    order: WalkOrder<'_>,
    clear_drawn: bool,
) -> SavedNodeScratch {
    let drawn_scale_was_empty = paint.drawn_scale.is_empty();
    let mut nodes = std::mem::take(&mut paint.isolated_node_scratch);
    nodes.clear();
    let len = order.len();
    nodes.reserve(len);
    for pos in 0..len {
        let idx = order.at(pos, &paint.layer_paint_order);
        nodes.push((idx, paint.inh_scratch[idx], paint.drawn[idx], paint.drawn_scale_at(idx), paint.seen[idx]));
        if clear_drawn {
            paint.drawn[idx] = [0.0; 4];
        }
    }
    SavedNodeScratch { nodes, drawn_scale_was_empty }
}

pub(super) fn restore_node_scratch(paint: &mut paint_state::PaintState, saved: &mut SavedNodeScratch) {
    let n_nodes = paint.drawn.len();
    for &(idx, inh, drawn, drawn_scale, seen) in &saved.nodes {
        paint.inh_scratch[idx] = inh;
        paint.drawn[idx] = drawn;
        if !saved.drawn_scale_was_empty {
            paint.set_drawn_scale(idx, drawn_scale, n_nodes);
        }
        paint.seen.set(idx, seen);
    }
    if saved.drawn_scale_was_empty {
        paint.drawn_scale.clear();
    }
    let mut buf = std::mem::take(&mut saved.nodes);
    buf.clear();
    if paint.isolated_node_scratch.capacity() < buf.capacity() {
        paint.isolated_node_scratch = buf;
    }
}

pub(super) struct IsolatedWalkOutput {
    pub(super) origin_px: [f32; 2],
    pub(super) size: (u32, u32),
    pub(super) element_shaders: Vec<crate::render::ElementShaderDraw>,
    pub(super) layer_masks: Vec<crate::render::LayerMaskDraw>,
    pub(super) layer_motion_blurs: Vec<crate::render::LayerMotionBlurDraw>,
    pub(super) layer_scroll_fade_blurs: Vec<crate::render::LayerScrollFadeBlurDraw>,
    pub(super) layer_drop_shadows: Vec<crate::render::LayerDropShadowDraw>,
    pub(super) backdrop_filters: Vec<crate::render::BackdropFilterDraw>,
    pub(super) effect_backdrops: Vec<crate::render::EffectBackdropDraw>,
}

impl IsolatedWalkOutput {
    /// Translates isolated instances, optional external surfaces, and offscreen layer-effect draws
    /// by `-self.origin_px` and refreshes each opening `Kind::Layer` marker's packed `state_hash`.
    pub(super) fn translate_to_origin(
        &mut self,
        instances: &mut [Instance],
        surfaces: &mut [crate::render::PaintSurfaceDraw],
    ) {
        if self.origin_px == [0.0, 0.0] {
            return;
        }
        let (dx, dy) = (-self.origin_px[0], -self.origin_px[1]);
        for inst in instances.iter_mut() {
            inst.translate(dx, dy);
        }
        #[cfg(feature = "media")]
        for surf in surfaces {
            surf.rect[0] += dx;
            surf.rect[1] += dy;
            for (edge, d) in surf.clip.iter_mut().zip([dx, dy, dx, dy]) {
                if edge.is_finite() {
                    *edge += d;
                }
            }
        }
        #[cfg(not(feature = "media"))]
        let _ = surfaces;
        macro_rules! shift_draws {
            ($draws:expr) => {
                for d in &mut $draws {
                    d.translate(dx, dy);
                    if let Some(inst) = instances.get_mut(d.layer_instance as usize) {
                        inst.uv = crate::render::pack_u64_f32(d.state_hash);
                    }
                }
            };
        }
        shift_draws!(self.element_shaders);
        shift_draws!(self.layer_masks);
        shift_draws!(self.layer_motion_blurs);
        shift_draws!(self.layer_scroll_fade_blurs);
        shift_draws!(self.layer_drop_shadows);
        for d in &mut self.effect_backdrops {
            d.translate(dx, dy);
        }
    }
}

impl RuntimeCore {
    pub(super) fn resolve_isolated_subtree(
        &self,
        key: &str,
    ) -> Result<(usize, Vec<usize>, Inh, inh::InhMod, InhCold), String> {
        let Some(root_idx) = self.live_named(None, key) else {
            return Err(no_mounted_element(key));
        };
        let order = collect_subtree_order(&self.tree.nodes, &self.paint.layer_paint_order, root_idx);
        if order.is_empty() {
            return Err(no_mounted_element(key));
        }
        let (root_pinh, root_pmod, root_pcold) = isolated_root_inh(self, root_idx);
        Ok((root_idx, order, root_pinh, root_pmod, root_pcold))
    }

    pub(super) fn run_isolated_paint_walk(
        &mut self,
        order: WalkOrder<'_>,
        mode: IsolatedScaleMode,
        scope: WalkScope<'_>,
    ) -> Result<IsolatedWalkOutput, String> {
        let off_mode = if self.paint.passive_shape_mode == crate::el::PassiveShapeMode::Hold {
            crate::el::PassiveShapeMode::Hold
        } else {
            crate::el::PassiveShapeMode::Peek
        };
        RuntimeCore::with_passive_shape_mode_in(self, |rt| rt, off_mode, |rt| {
            let bases = (
                rt.paint.element_shaders.len(),
                rt.paint.layer_masks.len(),
                rt.paint.layer_motion_blurs.len(),
                rt.paint.layer_scroll_fade_blurs.len(),
                rt.paint.layer_drop_shadows.len(),
                rt.paint.backdrop_filters.len(),
                rt.paint.effect_backdrops.len(),
            );
            let mut carry = rt.carry_paint(false);
            let (origin_px, size) = carry.paint_isolated_nodes(order, mode, scope)?;
            Ok(IsolatedWalkOutput {
                origin_px,
                size,
                element_shaders: carry.paint.element_shaders.split_off(bases.0),
                layer_masks: carry.paint.layer_masks.split_off(bases.1),
                layer_motion_blurs: carry.paint.layer_motion_blurs.split_off(bases.2),
                layer_scroll_fade_blurs: carry.paint.layer_scroll_fade_blurs.split_off(bases.3),
                layer_drop_shadows: carry.paint.layer_drop_shadows.split_off(bases.4),
                backdrop_filters: carry.paint.backdrop_filters.split_off(bases.5),
                effect_backdrops: carry.paint.effect_backdrops.split_off(bases.6),
            })
        })
    }

    /// Extracts an isolated, origin-translated `SubtreeCapture` for the live mounted element
    /// matching `key` without disturbing the live frame's instances, hit regions, caches, or
    /// paint-reuse state.
    pub(crate) fn prepare_subtree_capture(&mut self, key: &str) -> Result<SubtreeCapture, String> {
        if !self.tree.built {
            return Err("frame has not been built yet; call Runtime::frame before capturing".into());
        }
        let (root_idx, order, root_pinh, root_pmod, root_pcold) = self.resolve_isolated_subtree(key)?;

        // Save all mutable paint outputs touched during the isolated walk so the live frame stays
        // byte-for-byte untouched.
        let saved_instances = std::mem::take(&mut self.instances);
        let saved_selection_rects = std::mem::take(&mut self.paint.selection_rect_indices);
        let saved_surfaces = std::mem::take(&mut self.surfaces);
        let saved_marks = std::mem::take(&mut self.marks);
        let saved_track_marks = std::mem::replace(&mut self.track_marks, false);
        let walk_order = WalkOrder::Subtree(&order);
        let mut saved_nodes = save_node_scratch(&mut self.paint, walk_order, false);

        let scope = WalkScope::Subtree { key, root_idx, root_pinh, root_pmod, root_pcold };
        let walk_res = self.run_isolated_paint_walk(walk_order, IsolatedScaleMode::LiveNative, scope);

        let mut instances = std::mem::replace(&mut self.instances, saved_instances);
        self.paint.selection_rect_indices = saved_selection_rects;
        let has_surfaces = !self.surfaces.is_empty();
        self.surfaces = saved_surfaces;
        self.marks = saved_marks;
        self.track_marks = saved_track_marks;
        restore_node_scratch(&mut self.paint, &mut saved_nodes);

        let mut out = walk_res?;
        out.translate_to_origin(&mut instances, &mut []);

        Ok(SubtreeCapture {
            instances,
            size: out.size,
            srgb_blend: self.paint.srgb_blend(),
            fade_stops: self.fade_stops(),
            font_smoothing: self.text.font_smoothing(),
            has_surfaces,
            element_shaders: out.element_shaders,
            layer_masks: out.layer_masks,
            layer_motion_blurs: out.layer_motion_blurs,
            layer_scroll_fade_blurs: out.layer_scroll_fade_blurs,
            layer_drop_shadows: out.layer_drop_shadows,
            backdrop_filters: out.backdrop_filters,
            effect_backdrops: out.effect_backdrops,
        })
    }
}

#[cfg(test)]
#[path = "subtree_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "subtree_color_filter_tests.rs"]
mod color_filter_tests;
