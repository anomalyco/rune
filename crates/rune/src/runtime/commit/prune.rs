//! Dropping detached nodes and pruning per-node tables across commits and finished exits.

use super::*;

/// Reveal states kept for texts that left the tree, newest first: a keyed child that comes back
/// under its old path still shows its words (r349). One that never comes back would otherwise
/// keep its entry, and its path, for the window's life, so only this many stay and the oldest
/// leave.
pub(in crate::runtime) const REVEALS_KEPT: usize = 64;

const F_DISSOLVE: u32 = 1 << 0;
const F_CACHE: u32 = 1 << 1;
const F_PIXEL_ASPECT: u32 = 1 << 2;
const F_DRAWN_LAYOUT: u32 = 1 << 3;
const F_MOUNT: u32 = 1 << 4;
const F_KEY_UP: u32 = 1 << 5;
const F_LINK_HOVER: u32 = 1 << 6;
const F_POINTER_LOCK: u32 = 1 << 7;
const F_STICKY: u32 = 1 << 8;
const F_RAISE: u32 = 1 << 9;
const F_LOOP: u32 = 1 << 10;
const F_PAINT_ORDER: u32 = 1 << 11;
const F_ABOVE: u32 = 1 << 12;
const F_LINK_HELP: u32 = 1 << 13;
const F_ICON_HELP: u32 = 1 << 14;
const F_TEXT_HELP: u32 = 1 << 15;
const F_HOVER_ALONE: u32 = 1 << 16;
const F_HOVER_SHARE: u32 = 1 << 17;
const F_HOVER_CHANGE: u32 = 1 << 18;
const F_GROUP_MOTION: u32 = 1 << 19;
const F_HOVER_OR_PRESS: u32 = 1 << 20;
const F_LIVE_PIXELS: u32 = 1 << 21;
const F_DISABLED: u32 = 1 << 22;
const F_EXPLICIT_CURSOR: u32 = 1 << 23;
const F_HOVER_SCALE: u32 = 1 << 24;
const F_GROUP_SCALE: u32 = 1 << 25;
const F_POINTER_MOVE: u32 = 1 << 26;
const F_NON_PREORDER: u32 = 1 << 27;
const F_RETAINED_LAYER: u32 = 1 << 28;
const F_BACKDROP_BOUNDARY: u32 = 1 << 29;
const F_HOVER_GROUP: u32 = 1 << 30;

/// Sparse node-flag and input-routing summary for `0..present_len`, carried across `memo_reused`
/// spans so `apply` populates `TreeState` flags and `InputIndices` without a full-tree scan.
#[derive(Default)]
pub(in crate::runtime) struct FlagSummary {
    /// Sorted `(node_idx, bits)` entries for nodes in `0..present_len` with any non-zero flag bit.
    pub(super) flag_nodes: Vec<(usize, u32)>,
    /// Bitwise OR of every `bits` entry in `flag_nodes`.
    pub(super) flag_bits: u32,
    /// Sorted `(node_idx, packed_stops)` for nodes specifying explicit `ScrollFade::stops`.
    pub(super) fade_stops: Vec<(usize, [f32; 2])>,
    pub(super) versioned_shape_nodes: Vec<usize>,
    /// Sorted indices in `0..present_len` with `focus.return_to.is_some()`.
    pub(in crate::runtime) return_to: Vec<usize>,
    pub(super) key_layers: Vec<usize>,
    pub(super) above_overlays: Vec<usize>,
    pub(super) span_y_nodes: Vec<usize>,
    pub(in crate::runtime) inputs: Vec<usize>,
    pub(super) default_buttons: Vec<usize>,
    pub(super) escape_nodes: Vec<usize>,
    pub(super) key_up_nodes: Vec<usize>,
    pub(super) any_press_nodes: Vec<usize>,
    pub(super) modal_nodes: Vec<usize>,
    pub(super) portal_roots: Vec<usize>,
}

impl FlagSummary {
    #[inline]
    pub(super) fn has_sticky(&self) -> bool {
        (self.flag_bits & F_STICKY) != 0
    }

    pub(super) fn clear(&mut self) {
        self.flag_nodes.clear();
        self.flag_bits = 0;
        self.fade_stops.clear();
        self.versioned_shape_nodes.clear();
        self.return_to.clear();
        self.key_layers.clear();
        self.above_overlays.clear();
        self.span_y_nodes.clear();
        self.inputs.clear();
        self.default_buttons.clear();
        self.escape_nodes.clear();
        self.key_up_nodes.clear();
        self.any_press_nodes.clear();
        self.modal_nodes.clear();
        self.portal_roots.clear();
    }

    #[inline]
    pub(super) fn record_node(&mut self, node_idx: usize, n: &Node) {
        let bits = classify_node_flags(
            node_idx,
            n,
            &mut self.key_layers,
            &mut self.above_overlays,
            &mut self.span_y_nodes,
            &mut self.inputs,
            &mut self.default_buttons,
            &mut self.escape_nodes,
            &mut self.key_up_nodes,
            &mut self.any_press_nodes,
            &mut self.modal_nodes,
            &mut self.portal_roots,
            &mut self.versioned_shape_nodes,
            |i| self.return_to.push(i),
            |packed| self.fade_stops.push((node_idx, packed)),
        );
        if bits != 0 {
            self.flag_nodes.push((node_idx, bits));
            self.flag_bits |= bits;
        }
    }

    /// Carries every sparse flag and input-routing entry in `old_start..old_end` from `prev` into
    /// `self`, shifted to `new_start`, re-evaluating `F_NON_PREORDER` at the span root `new_start`.
    #[inline]
    pub(super) fn carry_range(
        &mut self,
        prev: &Self,
        old_start: usize,
        old_end: usize,
        new_start: usize,
        root_non_preorder: bool,
    ) {
        let lo = prev.flag_nodes.partition_point(|&(i, _)| i < old_start);
        let mut rest = &prev.flag_nodes[lo..];
        if let Some(&(oi, old_bits)) = rest.first()
            && oi == old_start
        {
            let mut b = old_bits & !F_NON_PREORDER;
            if root_non_preorder {
                b |= F_NON_PREORDER;
            }
            if b != 0 {
                self.flag_nodes.push((new_start, b));
                self.flag_bits |= b;
            }
            rest = &rest[1..];
        } else if root_non_preorder {
            self.flag_nodes.push((new_start, F_NON_PREORDER));
            self.flag_bits |= F_NON_PREORDER;
        }
        for &(oi, b) in rest {
            if oi >= old_end {
                break;
            }
            self.flag_nodes.push((new_start + (oi - old_start), b));
            self.flag_bits |= b;
        }
        if !prev.fade_stops.is_empty() {
            let lo = prev.fade_stops.partition_point(|&(i, _)| i < old_start);
            for &(oi, stops) in &prev.fade_stops[lo..] {
                if oi >= old_end {
                    break;
                }
                self.fade_stops.push((new_start + (oi - old_start), stops));
            }
        }
        for (src, dst) in [
            (&prev.versioned_shape_nodes, &mut self.versioned_shape_nodes),
            (&prev.return_to, &mut self.return_to),
            (&prev.key_layers, &mut self.key_layers),
            (&prev.above_overlays, &mut self.above_overlays),
            (&prev.span_y_nodes, &mut self.span_y_nodes),
            (&prev.inputs, &mut self.inputs),
            (&prev.default_buttons, &mut self.default_buttons),
            (&prev.escape_nodes, &mut self.escape_nodes),
            (&prev.key_up_nodes, &mut self.key_up_nodes),
            (&prev.any_press_nodes, &mut self.any_press_nodes),
            (&prev.modal_nodes, &mut self.modal_nodes),
            (&prev.portal_roots, &mut self.portal_roots),
        ] {
            if src.is_empty() {
                continue;
            }
            let lo = src.partition_point(|&i| i < old_start);
            for &oi in &src[lo..] {
                if oi >= old_end {
                    break;
                }
                dst.push(new_start + (oi - old_start));
            }
        }
    }

    pub(super) fn rest(&mut self) {
        use crate::runtime::rest::shrink_vec;
        shrink_vec(&mut self.flag_nodes, 16);
        shrink_vec(&mut self.fade_stops, 16);
        for v in [
            &mut self.versioned_shape_nodes,
            &mut self.return_to,
            &mut self.key_layers,
            &mut self.above_overlays,
            &mut self.span_y_nodes,
            &mut self.inputs,
            &mut self.default_buttons,
            &mut self.escape_nodes,
            &mut self.key_up_nodes,
            &mut self.any_press_nodes,
            &mut self.modal_nodes,
            &mut self.portal_roots,
        ] {
            shrink_vec(v, 16);
        }
    }

    pub(super) fn rest_clear(&mut self) {
        use crate::runtime::rest::shrink_clear;
        self.flag_bits = 0;
        shrink_clear(&mut self.flag_nodes, 16);
        shrink_clear(&mut self.fade_stops, 16);
        for v in [
            &mut self.versioned_shape_nodes,
            &mut self.return_to,
            &mut self.key_layers,
            &mut self.above_overlays,
            &mut self.span_y_nodes,
            &mut self.inputs,
            &mut self.default_buttons,
            &mut self.escape_nodes,
            &mut self.key_up_nodes,
            &mut self.any_press_nodes,
            &mut self.modal_nodes,
            &mut self.portal_roots,
        ] {
            shrink_clear(v, 16);
        }
    }

    pub(in crate::runtime) fn estimated_bytes(&self) -> usize {
        self.flag_nodes.capacity() * size_of::<(usize, u32)>()
            + self.fade_stops.capacity() * size_of::<(usize, [f32; 2])>()
            + [
                &self.versioned_shape_nodes,
                &self.return_to,
                &self.key_layers,
                &self.above_overlays,
                &self.span_y_nodes,
                &self.inputs,
                &self.default_buttons,
                &self.escape_nodes,
                &self.key_up_nodes,
                &self.any_press_nodes,
                &self.modal_nodes,
                &self.portal_roots,
            ]
            .into_iter()
            .map(|v| v.capacity() * size_of::<usize>())
            .sum::<usize>()
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn classify_node_flags(
    node_idx: usize,
    n: &Node,
    key_layers: &mut Vec<usize>,
    above_overlays: &mut Vec<usize>,
    span_y_nodes: &mut Vec<usize>,
    inputs: &mut Vec<usize>,
    default_buttons: &mut Vec<usize>,
    escape_nodes: &mut Vec<usize>,
    key_up_nodes: &mut Vec<usize>,
    any_press_nodes: &mut Vec<usize>,
    modal_nodes: &mut Vec<usize>,
    portal_roots: &mut Vec<usize>,
    versioned_shape_nodes: &mut Vec<usize>,
    mut on_return_to: impl FnMut(usize),
    mut on_fade_stops: impl FnMut([f32; 2]),
) -> u32 {
    let mut bits = 0u32;
    if n.parent().is_some_and(|p| p >= node_idx) { bits |= F_NON_PREORDER; }
    if n.vis_flags.blend() == crate::render::Blend::PlusLighter { bits |= F_DISSOLVE; }
    if n.vis_flags.cache() { bits |= F_CACHE; }
    let mut press_hand = false;
    let mut has_on_press = false;
    if let Some(h) = n.handlers.get() {
        if h.on_drawn_layout.is_some() || h.on_visible.is_some() || h.on_intersection.is_some() || h.drawn_rect.is_some() || h.reveal_caret.is_some() {
            bits |= F_DRAWN_LAYOUT;
        }
        if h.on_mount.is_some() { bits |= F_MOUNT; }
        if h.key_layer_up.is_some() { bits |= F_KEY_UP; }
        if h.key_layer.is_some() || h.key_layer_up.is_some() { key_layers.push(node_idx); }
        if h.on_escape.is_some() { escape_nodes.push(node_idx); }
        if h.on_any_press.is_some() { any_press_nodes.push(node_idx); }
        if h.modal.is_some() { modal_nodes.push(node_idx); }
        if h.on_pointer_move.is_some() { bits |= F_POINTER_MOVE; }
        has_on_press = h.on_press.is_some();
        if h.pointer_lock.is_some() { bits |= F_POINTER_LOCK; }
        if h.on_hover_change.is_some() { bits |= F_HOVER_CHANGE; }
        press_hand = h.press_scale.is_some() || h.press_offset.is_some();
        if h.cursor.is_some() && RuntimeCore::is_handlerless_explicit_cursor(n) {
            bits |= F_EXPLICIT_CURSOR;
        }
    }
    if let Some(c) = n.cold.get() {
        if c.a11y.disabled { bits |= F_DISABLED; }
        if let Some(f) = c.focus.get() {
            if f.key_up.is_some() {
                bits |= F_KEY_UP;
                key_up_nodes.push(node_idx);
            }
            if f.default && has_on_press {
                default_buttons.push(node_idx);
            }
            if f.return_to.is_some() {
                on_return_to(node_idx);
            }
        }
        if let Some(r) = c.rare.get() {
            if r.input.is_some() { inputs.push(node_idx); }
            if r.pixel_aspect.is_some() { bits |= F_PIXEL_ASPECT; }
            if r.sticky.as_deref().is_some_and(crate::el::Sticky::has_edge) { bits |= F_STICKY; }
            if let Some(a) = r.above.as_ref() {
                bits |= F_ABOVE;
                if !a.backdrop {
                    above_overlays.push(node_idx);
                } else if r.above_boundary.is_some() || a.fit {
                    bits |= F_BACKDROP_BOUNDARY;
                }
            }
            if r.span_y_of.is_some() {
                span_y_nodes.push(node_idx);
            }
            if r.portal.as_deref().is_some_and(|p| p.meta.is_some()) {
                portal_roots.push(node_idx);
            }
            if r.looping.is_some() { bits |= F_LOOP; }
            if r.retained_layer.is_some() { bits |= F_RETAINED_LAYER; }
            if let Some(packed) = r.scroll_edges.fade_style.packed_stops() {
                on_fade_stops(packed);
            }
        }
    }
    let (mut vc_group_motion, mut vc_hover_paint, mut vc_press_paint, mut vc_scale) = (false, false, false, false);
    if let Some(vc) = n.vis.cold.get() {
        if vc.hover_alone { bits |= F_HOVER_ALONE; }
        if vc.hover_share.is_some() { bits |= F_HOVER_SHARE; }
        vc_group_motion = vc.group_motion.is_some();
        if vc_group_motion { bits |= F_GROUP_MOTION; }
        let (hs, gs) = (vc.hover_scale.is_some(), vc.group_scale.is_some());
        if hs { bits |= F_HOVER_SCALE; }
        if gs { bits |= F_GROUP_SCALE; }
        vc_scale = hs || gs;
        vc_hover_paint = vc.hover_fill.is_some() || vc.hover_border.is_some() || vc.hover_radius.is_some() || vc.hover_brightness.is_some();
        vc_press_paint = vc.press_color.is_some() || vc.press_fill.is_some() || vc.press_border.is_some() || vc.press_brightness.is_some();
        if vc.pixels.is_some() || vc.shader.as_ref().is_some_and(|s| s.has_textures()) { bits |= F_LIVE_PIXELS; }
        if vc.shape_builder.as_ref().is_some_and(|sb| sb.is_versioned()) {
            versioned_shape_nodes.push(node_idx);
        }
    }
    let hover_group = n.vis_flags.hover_group();
    if hover_group { bits |= F_HOVER_GROUP; }
    if n.vis.hover().a > 0.0 || vc_hover_paint || hover_group || n.vis.press().a > 0.0 || vc_press_paint || press_hand || vc_group_motion || vc_scale {
        bits |= F_HOVER_OR_PRESS;
    }
    if let Some(tc) = n.text_spec().and_then(|t| t.cold.get()) {
        if tc.on_link_hover.is_some() { bits |= F_LINK_HOVER; }
        if tc.links.iter().any(|l| l.help.is_some()) { bits |= F_LINK_HELP; }
        if tc.pills.iter().any(|p| p.bare.as_deref().is_some_and(|b| b.help.is_some())) { bits |= F_ICON_HELP; }
        if !tc.helps.is_empty() { bits |= F_TEXT_HELP; }
        if tc.pills.iter().any(crate::text::PillChip::has_image) { bits |= F_LIVE_PIXELS; }
    }
    if n.vis_flags.raise() { bits |= F_RAISE; }
    if n.vis.paint_order != 0 { bits |= F_PAINT_ORDER; }
    bits
}

impl RuntimeCore {
    /// Forgets the ids of paths that left with nothing kept under their id, so a session that
    /// mounts many distinct keys (a long virtual list scrolled end to end) doesn't keep them all.
    /// A path whose id still holds scroll, growth or reveal state keeps it, so it comes back
    /// with that state as before.
    pub(in crate::runtime) fn prune_path_ids(&mut self) {
        if self.tree.path_ids.len() <= self.tree.node_index.len() { return; }
        let Self { tree, scroll, motion, .. } = self;
        tree.path_ids.retain(|_, id| {
            tree.node_index.contains_key(id) || scroll.scrolls.contains_key(id) || motion.stacks.contains_key(id) || motion.grows.contains_key(id) || motion.has_reveal(*id)
        });
    }

    /// Recomputes node-derived presence flags in a single pass over `self.nodes`.
    /// Returns whether any node has a loop spec.
    pub(in crate::runtime) fn refresh_node_flags(&mut self) -> bool {
        let mut versioned_shape_nodes = std::mem::take(&mut self.tree.versioned_shape_nodes);
        versioned_shape_nodes.clear();
        let mut input_indices = std::mem::take(&mut self.tree.input_indices);
        input_indices.clear();
        let mut bits = 0u32;
        let mut fade_stops: Option<[f32; 2]> = None;
        for (node_idx, n) in self.tree.nodes.iter().enumerate() {
            bits |= classify_node_flags(
                node_idx,
                n,
                &mut input_indices.key_layers,
                &mut input_indices.above_overlays,
                &mut input_indices.span_y_nodes,
                &mut input_indices.inputs,
                &mut input_indices.default_buttons,
                &mut input_indices.escape_nodes,
                &mut input_indices.key_up_nodes,
                &mut input_indices.any_press_nodes,
                &mut input_indices.modal_nodes,
                &mut input_indices.portal_roots,
                &mut versioned_shape_nodes,
                |_| {},
                |packed| {
                    debug_assert!(
                        fade_stops.is_none_or(|prev| prev == packed),
                        "ScrollFade::stops supports one explicit stop curve per window; got conflicting curves {fade_stops:?} vs {packed:?}"
                    );
                    fade_stops = Some(packed);
                },
            );
        }
        self.tree.input_indices = input_indices;
        self.tree.versioned_shape_nodes = versioned_shape_nodes;
        self.apply_node_flags(bits, fade_stops)
    }

    /// Populates node flags, `InputIndices`, `versioned_shape_nodes`, and cached `NodeLists` from
    /// the incremental `prev_summary` covering `0..present_len` plus a scan of only the exiting
    /// tail `present_len..self.tree.nodes.len()`. Falls back to [`Self::refresh_node_flags`] when
    /// the summary does not match the current `self.tree.nodes`.
    pub(in crate::runtime) fn refresh_node_flags_from_summary(&mut self, present_len: usize) -> bool {
        let nodes_gen = self.tree.nodes_gen();
        let total_len = self.tree.nodes.len();
        let nodes_ptr = self.tree.nodes.as_ptr() as usize;
        if !self.commit.apply_scratch.prev_summary.matches(nodes_gen, present_len, total_len, nodes_ptr) {
            return self.refresh_node_flags();
        }
        let mut versioned_shape_nodes = std::mem::take(&mut self.tree.versioned_shape_nodes);
        let mut input_indices = std::mem::take(&mut self.tree.input_indices);
        input_indices.clear();
        let (mut bits, mut fade_stops) = {
            let summary = &self.commit.apply_scratch.prev_summary;
            let f = &summary.flags;
            versioned_shape_nodes.clear();
            versioned_shape_nodes.extend_from_slice(&f.versioned_shape_nodes);
            input_indices.key_layers.extend_from_slice(&f.key_layers);
            input_indices.above_overlays.extend_from_slice(&f.above_overlays);
            input_indices.span_y_nodes.extend_from_slice(&f.span_y_nodes);
            input_indices.inputs.extend_from_slice(&f.inputs);
            input_indices.default_buttons.extend_from_slice(&f.default_buttons);
            input_indices.escape_nodes.extend_from_slice(&f.escape_nodes);
            input_indices.key_up_nodes.extend_from_slice(&f.key_up_nodes);
            input_indices.any_press_nodes.extend_from_slice(&f.any_press_nodes);
            input_indices.modal_nodes.extend_from_slice(&f.modal_nodes);
            input_indices.portal_roots.extend_from_slice(&f.portal_roots);
            let mut stops: Option<[f32; 2]> = None;
            for &(_, packed) in &f.fade_stops {
                debug_assert!(
                    stops.is_none_or(|prev| prev == packed),
                    "ScrollFade::stops supports one explicit stop curve per window; got conflicting curves {stops:?} vs {packed:?}"
                );
                stops = Some(packed);
            }
            self.tree.install_node_lists(self.commit.commit_gen, &summary.node_lists, present_len);
            (f.flag_bits, stops)
        };
        for (offset, n) in self.tree.nodes[present_len..].iter().enumerate() {
            let node_idx = present_len + offset;
            bits |= classify_node_flags(
                node_idx,
                n,
                &mut input_indices.key_layers,
                &mut input_indices.above_overlays,
                &mut input_indices.span_y_nodes,
                &mut input_indices.inputs,
                &mut input_indices.default_buttons,
                &mut input_indices.escape_nodes,
                &mut input_indices.key_up_nodes,
                &mut input_indices.any_press_nodes,
                &mut input_indices.modal_nodes,
                &mut input_indices.portal_roots,
                &mut versioned_shape_nodes,
                |_| {},
                |packed| {
                    debug_assert!(
                        fade_stops.is_none_or(|prev| prev == packed),
                        "ScrollFade::stops supports one explicit stop curve per window; got conflicting curves {fade_stops:?} vs {packed:?}"
                    );
                    fade_stops = Some(packed);
                },
            );
        }
        self.tree.input_indices = input_indices;
        self.tree.versioned_shape_nodes = versioned_shape_nodes;
        #[cfg(test)]
        self.assert_incremental_flags_parity(bits, fade_stops);
        self.apply_node_flags(bits, fade_stops)
    }

    fn apply_node_flags(&mut self, bits: u32, fade_stops: Option<[f32; 2]>) -> bool {
        self.tree.has_dissolve = (bits & F_DISSOLVE) != 0;
        self.tree.has_cache = (bits & F_CACHE) != 0;
        self.tree.has_retained_layer = (bits & F_RETAINED_LAYER) != 0;
        self.tree.has_pixel_aspect = (bits & F_PIXEL_ASPECT) != 0;
        self.tree.has_drawn_layout = (bits & F_DRAWN_LAYOUT) != 0;
        self.tree.has_mount = (bits & F_MOUNT) != 0;
        self.tree.has_key_up = (bits & F_KEY_UP) != 0;
        self.tree.has_any_press = !self.tree.input_indices.any_press_nodes.is_empty();
        self.tree.has_link_hover = (bits & F_LINK_HOVER) != 0;
        self.tree.has_link_help = (bits & F_LINK_HELP) != 0;
        self.tree.has_icon_help = (bits & F_ICON_HELP) != 0;
        self.tree.has_text_help = (bits & F_TEXT_HELP) != 0;
        self.tree.has_pointer_lock = (bits & F_POINTER_LOCK) != 0;
        self.tree.has_hover_alone = (bits & F_HOVER_ALONE) != 0;
        self.tree.has_hover_share = (bits & F_HOVER_SHARE) != 0;
        self.tree.has_hover_change = (bits & F_HOVER_CHANGE) != 0;
        self.tree.has_hover_group = (bits & F_HOVER_GROUP) != 0;
        self.tree.has_group_motion = (bits & F_GROUP_MOTION) != 0;
        self.tree.has_hover_scale = (bits & F_HOVER_SCALE) != 0;
        self.tree.has_group_scale = (bits & F_GROUP_SCALE) != 0;
        self.tree.has_hover_or_press_visuals = (bits & F_HOVER_OR_PRESS) != 0;
        self.tree.has_live_pixels = (bits & F_LIVE_PIXELS) != 0;
        self.tree.input_indices.has_pointer_move = (bits & F_POINTER_MOVE) != 0;
        self.tree.input_indices.has_backdrop_boundary = (bits & F_BACKDROP_BOUNDARY) != 0;
        self.tree.input_indices.preorder = (bits & F_NON_PREORDER) == 0;
        let nodes_gen = self.tree.nodes_gen();
        self.tree.input_indices.mark_fresh(nodes_gen, &self.tree.nodes);
        self.tree.has_disabled = (bits & F_DISABLED) != 0;
        self.tree.has_explicit_cursor = (bits & F_EXPLICIT_CURSOR) != 0;
        self.tree.has_sticky = self.holding() || (bits & F_STICKY) != 0;
        self.tree.has_raise = (bits & F_RAISE) != 0;
        self.tree.has_paint_order = (bits & F_PAINT_ORDER) != 0;
        self.tree.has_above = (bits & F_ABOVE) != 0;
        self.tree.has_portal = !self.tree.input_indices.portal_roots.is_empty();
        self.tree.has_fade_stops = fade_stops.is_some();
        self.tree.fade_stops = fade_stops.unwrap_or([0.0; 2]);
        (bits & F_LOOP) != 0
    }

    pub(in crate::runtime) fn prune_detached_tables(&mut self, prune_paths: bool) -> bool {
        self.prune_detached_tables_inner(prune_paths, None)
    }

    pub(in crate::runtime) fn prune_detached_tables_from_summary(&mut self, prune_paths: bool, present_len: usize) -> bool {
        self.prune_detached_tables_inner(prune_paths, Some(present_len))
    }

    fn prune_detached_tables_inner(&mut self, prune_paths: bool, summary_present_len: Option<usize>) -> bool {
        let any_loop = match summary_present_len {
            Some(present_len) => self.refresh_node_flags_from_summary(present_len),
            None => self.refresh_node_flags(),
        };
        self.paint.prune_caches(self.tree.has_cache, &self.scene, &mut self.text.atlas.resident_caches);
        self.paint.prune_static_scales(&self.scene);
        let tracing = self.tracing();
        self.motion.prune_detached(&self.scene, &self.tree.node_index, REVEALS_KEPT, tracing);
        if !self.scroll.scrolls.is_empty() {
            self.scroll.scrolls.retain(|id, _| self.scene.contains(*id));
            let scrolls = &self.scroll.scrolls;
            self.scroll.requests.prune_missing_viewport(|id| scrolls.contains_key(&id));
        }
        if !self.commit.virtuals.is_empty() {
            let mut detached = Vec::new();
            for path in self.commit.virtuals.keys() {
                let node = self.tree.path_ids.get(path.as_str())
                    .and_then(|id| self.tree.node_index.get(id))
                    .and_then(|&i| self.tree.nodes.get(i));
                if !node.is_some_and(|n| n.virtual_list()) {
                    detached.push((path.clone(), node.is_some()));
                }
            }
            for (path, reused_non_virtual) in detached {
                if let Some(list) = self.commit.virtuals.remove(&path)
                    && !reused_non_virtual
                {
                    self.commit.recent_virtuals.park(path, list);
                }
            }
        }
        {
            let Self { commit, tree, .. } = self;
            commit.recent_virtuals.drop_matching(|path| {
                tree.path_ids.get(path)
                    .and_then(|id| tree.node_index.get(id))
                    .and_then(|&i| tree.nodes.get(i))
                    .is_some_and(|n| !n.virtual_list())
            });
        }
        if !self.commit.virtual_items.is_empty() {
            let Self { commit, tree, .. } = self;
            commit.virtual_items.retain_matching(|path| {
                tree.path_ids.get(path)
                    .and_then(|id| tree.node_index.get(id))
                    .and_then(|&i| tree.nodes.get(i))
                    .is_some_and(|n| n.virtual_items())
            });
        }
        if !self.edit.input_scroll.is_empty() {
            let Self { edit, tree, .. } = self;
            edit.input_scroll.retain(|path, _| {
                tree.index_of_path(path)
                    .is_some_and(|i| tree.nodes[i].input.as_ref().is_some_and(|inp| inp.single_line))
            });
        }
        if prune_paths {
            self.prune_path_ids();
        }
        any_loop
    }

    pub(in crate::runtime) fn prune_exited(&mut self) {
        let old_present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let mut present_unchanged = self.commit.apply_scratch.prev_summary.matches(
            self.tree.nodes_gen(),
            old_present_len,
            self.tree.nodes.len(),
            self.tree.nodes.as_ptr() as usize,
        );
        // Fills last commit's spare buffer and keeps this one as the next spare: a few thousand
        // nodes would otherwise grow a fresh Vec, megabytes, on every frame a node exits.
        self.nodes_replaced();
        let mut old = std::mem::replace(&mut self.tree.nodes, std::mem::take(&mut self.tree.spare_nodes));
        if self.tracing() { self.note_pruned_declared_cuts(&old); }
        self.tree.nodes.clear();
        self.tree.nodes.reserve(old.len());
        let mut remap = std::mem::take(&mut self.commit.apply_scratch.remap);
        remap.clear();
        remap.resize(old.len(), None);
        self.tree.node_index.rebuild(old.len());
        for (old_idx, mut n) in old.drain(..).enumerate() {
            if !self.scene.contains(n.id) {
                if old_idx < old_present_len {
                    present_unchanged = false;
                }
                self.hover_pruned(&n);
                self.motion.remove_reveal(n.id);
                self.motion.retreating_shadows.remove(&n.id);
                continue;
            }
            let old_parent = n.parent();
            let new_parent = old_parent.and_then(|p| remap[p]);
            n.set_parent(new_parent);
            let idx = self.tree.nodes.len();
            if old_idx < old_present_len && (idx != old_idx || new_parent != old_parent) {
                present_unchanged = false;
            }
            remap[old_idx] = Some(idx);
            self.tree.node_index.insert(n.id, idx);
            self.tree.nodes.push(n);
        }
        self.tree.spare_nodes = old;
        self.commit.memo.on_prune(&remap);
        remap.clear();
        self.commit.apply_scratch.remap = remap;
        self.tree.prune_exit_slots();
        if present_unchanged && self.commit.memo.present_len == old_present_len {
            self.commit.apply_scratch.prev_summary.mark_valid(
                self.tree.nodes_gen(),
                old_present_len,
                self.tree.nodes.len(),
                self.tree.nodes.as_ptr() as usize,
            );
            self.prune_detached_tables_from_summary(false, old_present_len);
        } else {
            self.commit.apply_scratch.prev_summary.invalidate();
            self.prune_detached_tables(false);
        }
        if !self.paint.layer_paint_order().is_empty() || !self.tree.exit_slots.is_empty() || !self.motion.flying.is_empty() || self.tree.has_sticky || self.tree.has_raise || self.tree.has_paint_order || self.tree.has_above || self.tree.has_portal { self.update_layer_paint_order(); }
        self.refresh_modal_index();
        // A removed element's live sources (a `Pixels` stream) stop waking this window.
        if self.frame.has_live_subscriptions() {
            let keep = self.frame.live.dirty();
            self.subscribe_live();
            self.frame.live.pruned(keep);
        }
    }
}

#[cfg(test)]
impl RuntimeCore {
    fn assert_incremental_flags_parity(&self, bits: u32, fade_stops: Option<[f32; 2]>) {
        let (mut key_layers, mut above_overlays, mut span_y_nodes, mut inputs, mut default_buttons) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (mut escape_nodes, mut key_up_nodes, mut any_press_nodes, mut modal_nodes, mut portal_roots, mut shapes) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut fresh_bits = 0u32;
        let mut fresh_stops: Option<[f32; 2]> = None;
        for (idx, n) in self.tree.nodes.iter().enumerate() {
            fresh_bits |= classify_node_flags(
                idx, n,
                &mut key_layers, &mut above_overlays, &mut span_y_nodes, &mut inputs, &mut default_buttons,
                &mut escape_nodes, &mut key_up_nodes, &mut any_press_nodes, &mut modal_nodes,
                &mut portal_roots, &mut shapes,
                |_| {},
                |packed| { fresh_stops = Some(packed); },
            );
        }
        let idx = &self.tree.input_indices;
        assert_eq!(bits, fresh_bits, "incremental FlagSummary bits diverged from full scan");
        assert_eq!(fade_stops, fresh_stops, "incremental fade_stops diverged from full scan");
        assert_eq!(self.tree.versioned_shape_nodes, shapes, "incremental versioned_shape_nodes diverged");
        assert_eq!(idx.key_layers, key_layers, "incremental key_layers diverged");
        assert_eq!(idx.above_overlays, above_overlays, "incremental above_overlays diverged");
        assert_eq!(idx.span_y_nodes, span_y_nodes, "incremental span_y_nodes diverged");
        assert_eq!(idx.inputs, inputs, "incremental inputs diverged");
        assert_eq!(idx.default_buttons, default_buttons, "incremental default_buttons diverged");
        assert_eq!(idx.escape_nodes, escape_nodes, "incremental escape_nodes diverged");
        assert_eq!(idx.key_up_nodes, key_up_nodes, "incremental key_up_nodes diverged");
        assert_eq!(idx.any_press_nodes, any_press_nodes, "incremental any_press_nodes diverged");
        assert_eq!(idx.modal_nodes, modal_nodes, "incremental modal_nodes diverged");
        assert_eq!(idx.portal_roots, portal_roots, "incremental portal_roots diverged");
    }
}

#[cfg(test)]
#[path = "incremental_lists_tests.rs"]
mod incremental_lists_tests;
