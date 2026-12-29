//! Isolated element-subtree paint pass: extracts only a keyed element and its descendants into
//! a translated, standalone `Instance` stream at `(0, 0)` without disturbing the live frame.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::scaled::{IsolatedScaleMode, WalkScope};
use super::*;
use crate::render::SubtreeCapture;

/// Maximum width or height (device pixels) of a single isolated subtree capture.
#[doc(hidden)] pub const MAX_CAPTURE_DIM: u32 = 16_384;
/// Maximum width or height (device pixels) of a band-tiled isolated subtree capture.
#[doc(hidden)] pub const MAX_TILED_CAPTURE_DIM: u32 = rune_paint::MAX_TILED_CACHE_DIM;
/// Maximum raw RGBA byte budget (256 MiB, e.g. 8K) of a single isolated subtree capture.
#[doc(hidden)] pub const MAX_CAPTURE_BYTES: u64 = 256 * 1024 * 1024;

const _: () = assert!(MAX_CAPTURE_BYTES == rune_paint::MAX_SUBTREE_CAPTURE_BYTES);

/// Optional element-local crop rectangle and dimension/byte bounds for
/// `RuntimeCore::prepare_subtree_capture_with`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct SubtreeCrop {
    pub rect: Option<[f32; 4]>,
    pub max_dim: u32,
    pub max_bytes: u64,
}

/// Validates target pixel extents against non-zero minimums, `max_dim` per axis, `u64`/`usize`
/// overflow, and `max_bytes.min(MAX_CAPTURE_BYTES)`.
#[doc(hidden)] pub fn validate_bounded_subtree_dims(
    w_f: f32,
    h_f: f32,
    max_dim: u32,
    max_bytes: u64,
    key: &str,
) -> Result<(u32, u32), String> {
    if !w_f.is_finite() || !h_f.is_finite() {
        return Err(format!("element {key:?} exceeds finite pixel bounds"));
    }
    if w_f < 1.0 || h_f < 1.0 {
        return Err(format!("element {key:?} has zero size"));
    }
    if f64::from(w_f) > f64::from(max_dim) || f64::from(h_f) > f64::from(max_dim) {
        return Err(format!("element {key:?} ({w_f:.0}x{h_f:.0}) exceeds max capture dimension {max_dim}"));
    }
    let (w_px, h_px) = (w_f as u32, h_f as u32);
    let cap = max_bytes.min(MAX_CAPTURE_BYTES);
    let Some(bytes) = u64::from(w_px)
        .checked_mul(u64::from(h_px))
        .and_then(|px| px.checked_mul(4))
        .filter(|&b| usize::try_from(b).is_ok())
    else {
        return Err(format!("element {key:?} ({w_px}x{h_px}) overflows capture byte count"));
    };
    if bytes > cap {
        return Err(format!("element {key:?} ({w_px}x{h_px}) requires {bytes} bytes, exceeding capture limit {cap}"));
    }
    Ok((w_px, h_px))
}

/// Formats the missing-key error out of line: only a bad capture key pays for it.
#[cold]
#[inline(never)]
fn no_mounted_element(key: &str) -> String {
    format!("no mounted element with key {key:?}")
}

/// Marks every node in `nodes` belonging to the subtree rooted at `root_idx` (including `root_idx`
/// itself) in O(N) time, regardless of whether exiting children sit after their parent.
fn mark_subtree(tree: &crate::runtime::types::TreeState, root_idx: usize) -> (Vec<u8>, usize) {
    let n = tree.slot_cap();
    // 0 = unknown, 1 = outside, 2 = inside
    let mut state = vec![0u8; n];
    state[root_idx] = 2;
    let mut inside_count = 1usize;
    let mut stack = Vec::new();
    for i in 0..n {
        if state[i] != 0 || !tree.is_alive(i) {
            continue;
        }
        stack.clear();
        let mut cur = i;
        let result = loop {
            if state[cur] != 0 {
                break state[cur];
            }
            stack.push(cur);
            match tree.node(cur).parent() {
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
#[doc(hidden)] pub fn collect_subtree_order(
    tree: &crate::runtime::types::TreeState,
    layer_paint_order: &[u32],
    root_idx: usize,
) -> Vec<usize> {
    let (in_subtree, inside_count) = mark_subtree(tree, root_idx);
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

/// [`TreeState`]-backed variant of [`collect_subtree_order`] using `SlotTopo` when synchronized
/// (preserving present pre-order followed by retained exiting tail slots when `layer_paint_order`
/// is empty, and falling back to [`collect_subtree_order`] when `topo` is stale).
pub(super) fn collect_subtree_order_tree(
    tree: &crate::runtime::types::TreeState,
    layer_paint_order: &[u32],
    root_idx: usize,
) -> Vec<usize> {
    if !tree.topo_is_synced() || !tree.is_alive(root_idx) {
        return collect_subtree_order(tree, layer_paint_order, root_idx);
    }
    let mut order = if layer_paint_order.is_empty() {
        if tree.is_present(root_idx) {
            let mut out = Vec::new();
            let mut cur = tree.walk_preorder_skip(root_idx);
            while let Some(i) = cur.next() {
                if tree.is_exiting(i) {
                    cur.skip_subtree(i);
                    continue;
                }
                out.push(i);
            }
            for i in tree.exiting_slots() {
                if tree.contains_descendant(root_idx, i) {
                    out.push(i);
                }
            }
            out
        } else {
            tree.walk_preorder(root_idx).collect()
        }
    } else {
        let mut in_subtree = vec![false; tree.slot_cap()];
        let mut inside_count = 0usize;
        for i in tree.walk_preorder(root_idx) {
            in_subtree[i] = true;
            inside_count += 1;
        }
        let mut out = Vec::with_capacity(inside_count);
        for &i_u32 in layer_paint_order {
            let i = i_u32 as usize;
            if in_subtree.get(i).copied() == Some(true) {
                out.push(i);
            }
        }
        out
    };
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
    let mut pinh = core.tree.node(root_idx)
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
#[doc(hidden)] pub enum WalkOrder<'a> {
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
    #[doc(hidden)] pub fn len(self) -> usize {
        match self {
            Self::Sequential(n) | Self::Indexed(n) => n,
            Self::Subtree(s) => s.len(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[inline]
    #[doc(hidden)] pub fn at(self, pos: usize, layer_order: &[u32]) -> usize {
        match self {
            Self::Sequential(_) => pos,
            Self::Indexed(_) => layer_order[pos] as usize,
            Self::Subtree(s) => s[pos],
        }
    }

    #[inline]
    #[doc(hidden)] pub fn get(self, pos: usize, layer_order: &[u32]) -> Option<usize> {
        (pos < self.len()).then(|| self.at(pos, layer_order))
    }
}

/// RAII guard restoring live frame outputs, per-node scratch, and inheritance side tables on
/// normal return, error, or panic unwind during `RuntimeCore::prepare_subtree_capture`.
struct SubtreeCaptureGuard<'a> {
    #[doc(hidden)] pub core: &'a mut RuntimeCore,
    side_lens: (usize, usize, usize, usize),
    #[doc(hidden)] pub instances: Vec<Instance>,
    selection_rect_indices: Vec<usize>,
    surfaces: Vec<crate::render::PaintSurfaceDraw>,
    marks: Vec<u32>,
    track_marks: bool,
    nodes: Option<SavedNodeScratch>,
}

impl<'a> SubtreeCaptureGuard<'a> {
    fn enter(core: &'a mut RuntimeCore, order: WalkOrder<'_>) -> Self {
        let side_lens = (
            core.paint.inh_clips.len(),
            core.paint.inh_cold.len(),
            core.paint.inh_mods.len(),
            core.paint.turn_scratch.len(),
        );
        let instances = std::mem::take(&mut core.instances);
        let selection_rect_indices = std::mem::take(&mut core.paint.selection_rect_indices);
        let surfaces = std::mem::take(&mut core.surfaces);
        let marks = std::mem::take(&mut core.marks);
        let track_marks = std::mem::replace(&mut core.track_marks, false);
        let mut guard = Self {
            core,
            side_lens,
            instances,
            selection_rect_indices,
            surfaces,
            marks,
            track_marks,
            nodes: None,
        };
        guard.nodes = Some(save_node_scratch(&mut guard.core.paint, order, false, true));
        guard
    }
}

impl Drop for SubtreeCaptureGuard<'_> {
    fn drop(&mut self) {
        self.core.instances = std::mem::take(&mut self.instances);
        self.core.paint.selection_rect_indices = std::mem::take(&mut self.selection_rect_indices);
        self.core.surfaces = std::mem::take(&mut self.surfaces);
        self.core.marks = std::mem::take(&mut self.marks);
        self.core.track_marks = self.track_marks;
        if let Some(nodes) = self.nodes.as_mut() {
            restore_node_scratch(&mut self.core.paint, nodes);
        }
        self.core.paint.inh_clips.truncate(self.side_lens.0);
        self.core.paint.inh_cold.truncate(self.side_lens.1);
        self.core.paint.inh_mods.truncate(self.side_lens.2);
        self.core.paint.turn_scratch.truncate(self.side_lens.3);
    }
}

#[doc(hidden)] pub struct SavedNodeScratch {
    nodes: Vec<(usize, Inh, [f32; 4])>,
    restore_inh: bool,
}

#[doc(hidden)] pub fn save_node_scratch(
    paint: &mut paint_state::PaintState,
    order: WalkOrder<'_>,
    clear_drawn: bool,
    save_inh: bool,
) -> SavedNodeScratch {
    let mut nodes = std::mem::take(&mut paint.isolated_node_scratch);
    nodes.clear();
    let len = order.len();
    nodes.reserve(len);
    for pos in 0..len {
        let idx = order.at(pos, &paint.layer_paint_order);
        let inh = if save_inh { paint.inh_scratch[idx] } else { Inh::default() };
        nodes.push((idx, inh, paint.drawn[idx]));
        if clear_drawn {
            paint.drawn[idx] = [0.0; 4];
        }
    }
    SavedNodeScratch { nodes, restore_inh: save_inh }
}

#[doc(hidden)] pub fn restore_node_scratch(paint: &mut paint_state::PaintState, saved: &mut SavedNodeScratch) {
    if saved.restore_inh {
        for &(idx, inh, drawn) in &saved.nodes {
            paint.inh_scratch[idx] = inh;
            paint.drawn[idx] = drawn;
        }
    } else {
        for &(idx, _, drawn) in &saved.nodes {
            paint.drawn[idx] = drawn;
        }
    }
    let mut buf = std::mem::take(&mut saved.nodes);
    buf.clear();
    if paint.isolated_node_scratch.capacity() < buf.capacity() {
        paint.isolated_node_scratch = buf;
    }
}

#[doc(hidden)] pub struct IsolatedWalkOutput {
    #[doc(hidden)] pub origin_px: [f32; 2],
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub element_shaders: Vec<crate::render::ElementShaderDraw>,
    #[doc(hidden)] pub layer_masks: Vec<crate::render::LayerMaskDraw>,
    #[doc(hidden)] pub layer_motion_blurs: Vec<crate::render::LayerMotionBlurDraw>,
    #[doc(hidden)] pub layer_scroll_fade_blurs: Vec<crate::render::LayerScrollFadeBlurDraw>,
    #[doc(hidden)] pub layer_drop_shadows: Vec<crate::render::LayerDropShadowDraw>,
    #[doc(hidden)] pub layer_render_effects: Vec<crate::render::LayerRenderEffectDraw>,
    #[doc(hidden)] pub backdrop_filters: Vec<crate::render::BackdropFilterDraw>,
    #[doc(hidden)] pub effect_backdrops: Vec<crate::render::EffectBackdropDraw>,
}

impl IsolatedWalkOutput {
    /// Translates isolated instances, optional external surfaces, and offscreen layer-effect draws
    /// by `-self.origin_px` and refreshes each opening `Kind::Layer` marker's packed `state_hash`.
    #[doc(hidden)] pub fn translate_to_origin(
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
        shift_draws!(self.layer_render_effects);
        for d in &mut self.effect_backdrops {
            d.translate(dx, dy);
        }
    }
}

impl PaintBuildSubtreeCoreExt for RuntimeCore {
    fn resolve_isolated_subtree(
        &self,
        key: &str,
    ) -> Result<(usize, Vec<usize>, Inh, inh::InhMod, InhCold), String> {
        let Some(root_idx) = self.live_named(None, key) else {
            return Err(no_mounted_element(key));
        };
        let order = collect_subtree_order_tree(&self.tree, &self.paint.layer_paint_order, root_idx);
        if order.is_empty() {
            return Err(no_mounted_element(key));
        }
        let (root_pinh, root_pmod, root_pcold) = isolated_root_inh(self, root_idx);
        Ok((root_idx, order, root_pinh, root_pmod, root_pcold))
    }

    fn run_isolated_paint_walk(
        &mut self,
        order: WalkOrder<'_>,
        mode: IsolatedScaleMode,
        scope: WalkScope<'_>,
        write_drawn: bool,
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
                rt.paint.layer_render_effects.len(),
            );
            let mut carry = rt.carry_paint(false);
            let (origin_px, size) = carry.paint_isolated_nodes(order, mode, scope, write_drawn)?;
            Ok(IsolatedWalkOutput {
                origin_px,
                size,
                element_shaders: carry.paint.element_shaders.split_off(bases.0),
                layer_masks: carry.paint.layer_masks.split_off(bases.1),
                layer_motion_blurs: carry.paint.layer_motion_blurs.split_off(bases.2),
                layer_scroll_fade_blurs: carry.paint.layer_scroll_fade_blurs.split_off(bases.3),
                layer_drop_shadows: carry.paint.layer_drop_shadows.split_off(bases.4),
                layer_render_effects: carry.paint.layer_render_effects.split_off(bases.6),
                backdrop_filters: carry.paint.backdrop_filters.split_off(bases.5),
                effect_backdrops: std::mem::take(&mut carry.paint.effect_backdrops),
            })
        })
    }

    /// Extracts an isolated, origin-translated `SubtreeCapture` for the live mounted element
    /// matching `key` without disturbing the live frame's instances, hit regions, caches, or
    /// paint-reuse state.
    fn prepare_subtree_capture(&mut self, key: &str) -> Result<SubtreeCapture, String> {
        if !self.tree.built {
            return Err("frame has not been built yet; call Runtime::frame before capturing".into());
        }
        let (root_idx, order, root_pinh, root_pmod, root_pcold) = self.resolve_isolated_subtree(key)?;

        let walk_order = WalkOrder::Subtree(&order);
        let scope = WalkScope::Subtree { key, root_idx, root_pinh, root_pmod, root_pcold, crop: None };
        let guard = SubtreeCaptureGuard::enter(self, walk_order);
        let walk_res = {
            let masked = MaskedSubtreeTextGuard::enter(guard.core, &order);
            masked.core.run_isolated_paint_walk(walk_order, IsolatedScaleMode::LiveNative, scope, true)
        };
        let mut instances = std::mem::take(&mut guard.core.instances);
        let mut surfaces = std::mem::take(&mut guard.core.surfaces);
        let has_surfaces = !surfaces.is_empty();
        drop(guard);

        let mut out = walk_res?;
        out.translate_to_origin(&mut instances, &mut surfaces);

        Ok(SubtreeCapture {
            paint: rune_paint::SubtreeCapture {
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
                layer_render_effects: out.layer_render_effects,
                backdrop_filters: out.backdrop_filters,
                effect_backdrops: out.effect_backdrops,
            },
            surfaces,
        })
    }

    /// Extracts an isolated, origin-translated `SubtreeCapture` for the live mounted element
    /// matching `key` using `options` (optional caller-chosen scale with grayscale font smoothing,
    /// optional element-local crop `rect`, and checked `max_bytes` cap up to `MAX_CAPTURE_BYTES`).
    fn prepare_subtree_capture_with(
        &mut self,
        key: &str,
        options: crate::el::SubtreeCaptureOptions,
    ) -> Result<SubtreeCapture, String> {
        if !self.tree.built {
            return Err("frame has not been built yet; call Runtime::frame before capturing".into());
        }
        if let Some(rect @ [x, y, w, h]) = options.rect {
            if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
                return Err(format!("capture rect must have finite coordinates, got {rect:?}"));
            }
            if w <= 0.0 || h <= 0.0 {
                return Err(format!("capture rect must have positive width and height, got {rect:?}"));
            }
        }
        let scale_override = match options.scale {
            Some(scale) => Some((scale, super::scaled::validate_scale(scale, self.env.scale)?)),
            None => None,
        };
        let (root_idx, order, mut root_pinh, mut root_pmod, mut root_pcold) = self.resolve_isolated_subtree(key)?;
        let crop = Some(SubtreeCrop {
            rect: options.rect,
            max_dim: MAX_TILED_CAPTURE_DIM,
            max_bytes: options.max_bytes.min(MAX_CAPTURE_BYTES),
        });
        let walk_order = WalkOrder::Subtree(&order);
        let (walk_res, mut instances, mut surfaces, font_smoothing) = match scale_override {
            None => {
                let scope = WalkScope::Subtree { key, root_idx, root_pinh, root_pmod, root_pcold, crop };
                let guard = SubtreeCaptureGuard::enter(self, walk_order);
                let walk_res = {
                    let masked = MaskedSubtreeTextGuard::enter(guard.core, &order);
                    masked.core.run_isolated_paint_walk(walk_order, IsolatedScaleMode::LiveNative, scope, true)
                };
                let instances = std::mem::take(&mut guard.core.instances);
                let surfaces = std::mem::take(&mut guard.core.surfaces);
                let font_smoothing = guard.core.text.font_smoothing();
                drop(guard);
                (walk_res, instances, surfaces, font_smoothing)
            }
            Some((target_scale, ratio)) => {
                root_pmod.scale *= ratio;
                root_pinh.scale_motion = ScaleMotion::Still;
                (root_pcold.anchor, root_pcold.anchor_to) = ([0.0; 2], [0.0; 2]);
                let scope = WalkScope::Subtree { key, root_idx, root_pinh, root_pmod, root_pcold, crop };
                let reserve_cap = if self.paint.isolated_instance_cap > 0 {
                    self.paint.isolated_instance_cap
                } else {
                    order.len().saturating_mul(2).min(self.instances.len()).max(16)
                };
                let mode = IsolatedScaleMode::Scaled { target_scale, ratio };
                let guard = super::scaled::ScaledGuard::enter(self, walk_order, false, ratio, reserve_cap, None);
                let write_drawn = guard.write_drawn;
                let font_smoothing = guard.core.text.font_smoothing();
                let walk_res = {
                    let masked = MaskedSubtreeTextGuard::enter(guard.core, &order);
                    masked.core.run_isolated_paint_walk(walk_order, mode, scope, write_drawn)
                };
                let instances = std::mem::take(&mut guard.core.instances);
                let surfaces = std::mem::take(&mut guard.core.surfaces);
                drop(guard);
                if !instances.is_empty() {
                    self.paint.isolated_instance_cap = instances.len();
                }
                (walk_res, instances, surfaces, font_smoothing)
            }
        };
        let has_surfaces = !surfaces.is_empty();
        let mut out = walk_res?;
        out.translate_to_origin(&mut instances, &mut surfaces);
        Ok(SubtreeCapture {
            paint: rune_paint::SubtreeCapture {
                instances,
                size: out.size,
                srgb_blend: self.paint.srgb_blend(),
                fade_stops: self.fade_stops(),
                font_smoothing,
                has_surfaces,
                element_shaders: out.element_shaders,
                layer_masks: out.layer_masks,
                layer_motion_blurs: out.layer_motion_blurs,
                layer_scroll_fade_blurs: out.layer_scroll_fade_blurs,
                layer_drop_shadows: out.layer_drop_shadows,
                layer_render_effects: out.layer_render_effects,
                backdrop_filters: out.backdrop_filters,
                effect_backdrops: out.effect_backdrops,
            },
            surfaces,
        })
    }
}

/// Temporarily replaces non-empty unmasked `.secure()` text layouts (including text inside a
/// `.secure()` ancestor container) with the constant-length uncached bullet mask for the duration
/// of an isolated subtree capture, restoring the live layouts on drop.
struct MaskedSubtreeTextGuard<'a> {
    core: &'a mut RuntimeCore,
    saved: Vec<(usize, Option<crate::text::TextLayout>)>,
}

impl<'a> MaskedSubtreeTextGuard<'a> {
    #[inline]
    fn enter(core: &'a mut RuntimeCore, order: &[usize]) -> Self {
        if !core.tree.has_secure_nodes {
            return Self { core, saved: Vec::new() };
        }
        Self::enter_cold(core, order)
    }

    #[cold]
    #[inline(never)]
    fn enter_cold(core: &'a mut RuntimeCore, order: &[usize]) -> Self {
        let scale = core.env.scale;
        let mut saved = Vec::new();
        for &i in order {
            if !core.tree.node_is_secure(i) {
                continue;
            }
            let masked = {
                let n = core.tree.node(i);
                if !n.has_unmasked_text_if_secure() {
                    continue;
                }
                let Some(spec) = n.text_spec() else { continue };
                if spec.display_str(n.input.as_deref()).is_empty() {
                    continue;
                }
                crate::runtime::commit::text_layout::layout_masked_secure_snapshot(
                    &mut core.text,
                    spec,
                    scale,
                )
            };
            let prev = core.tree.node_mut(i).take_text_layout();
            core.tree.node_mut(i).set_text_layout(Some(crate::text::TextLayout::Single(masked)));
            saved.push((i, prev));
        }
        Self { core, saved }
    }
}

impl Drop for MaskedSubtreeTextGuard<'_> {
    fn drop(&mut self) {
        for (i, prev) in self.saved.drain(..).rev() {
            self.core.tree.node_mut(i).set_text_layout(prev);
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSubtreeCoreExt {
    fn resolve_isolated_subtree(&self, key: &str) -> Result<(usize, Vec<usize>, Inh, inh::InhMod, InhCold), String>;
    fn run_isolated_paint_walk(&mut self, order: WalkOrder<'_>, mode: IsolatedScaleMode, scope: WalkScope<'_>, write_drawn: bool) -> Result<IsolatedWalkOutput, String>;
    fn prepare_subtree_capture(&mut self, key: &str) -> Result<SubtreeCapture, String>;
    fn prepare_subtree_capture_with(&mut self, key: &str, options: crate::el::SubtreeCaptureOptions) -> Result<SubtreeCapture, String>;
}
