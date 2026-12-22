//! Sparse per-commit node capability flags ([`FlagSummary`]) and top-down `IN_SECURE` propagation.

use super::*;

#[doc(hidden)] pub const F_DISSOLVE: u64 = 1 << 0;
#[doc(hidden)] pub const F_CACHE: u64 = 1 << 1;
#[doc(hidden)] pub const F_PIXEL_ASPECT: u64 = 1 << 2;
#[doc(hidden)] pub const F_DRAWN_LAYOUT: u64 = 1 << 3;
#[doc(hidden)] pub const F_MOUNT: u64 = 1 << 4;
#[doc(hidden)] pub const F_KEY_UP: u64 = 1 << 5;
#[doc(hidden)] pub const F_LINK_HOVER: u64 = 1 << 6;
#[doc(hidden)] pub const F_POINTER_LOCK: u64 = 1 << 7;
#[doc(hidden)] pub const F_STICKY: u64 = 1 << 8;
#[doc(hidden)] pub const F_RAISE: u64 = 1 << 9;
#[doc(hidden)] pub const F_LOOP: u64 = 1 << 10;
#[doc(hidden)] pub const F_PAINT_ORDER: u64 = 1 << 11;
#[doc(hidden)] pub const F_ABOVE: u64 = 1 << 12;
#[doc(hidden)] pub const F_LINK_HELP: u64 = 1 << 13;
#[doc(hidden)] pub const F_ICON_HELP: u64 = 1 << 14;
#[doc(hidden)] pub const F_TEXT_HELP: u64 = 1 << 15;
#[doc(hidden)] pub const F_HOVER_ALONE: u64 = 1 << 16;
#[doc(hidden)] pub const F_HOVER_SHARE: u64 = 1 << 17;
#[doc(hidden)] pub const F_HOVER_CHANGE: u64 = 1 << 18;
#[doc(hidden)] pub const F_GROUP_MOTION: u64 = 1 << 19;
#[doc(hidden)] pub const F_HOVER_OR_PRESS: u64 = 1 << 20;
#[doc(hidden)] pub const F_LIVE_PIXELS: u64 = 1 << 21;
#[doc(hidden)] pub const F_DISABLED: u64 = 1 << 22;
#[doc(hidden)] pub const F_EXPLICIT_CURSOR: u64 = 1 << 23;
#[doc(hidden)] pub const F_HOVER_SCALE: u64 = 1 << 24;
#[doc(hidden)] pub const F_GROUP_SCALE: u64 = 1 << 25;
#[doc(hidden)] pub const F_POINTER_MOVE: u64 = 1 << 26;
#[doc(hidden)] pub const F_NON_PREORDER: u64 = 1 << 27;
#[doc(hidden)] pub const F_BACKDROP_BOUNDARY: u64 = 1 << 29;
#[doc(hidden)] pub const F_HOVER_GROUP: u64 = 1 << 30;
#[doc(hidden)] pub const F_SECURE: u64 = 1 << 31;
#[doc(hidden)] pub const F_UNMOUNT: u64 = 1 << 32;
#[doc(hidden)] pub const F_TEXT_HOVER_OFFSET: u64 = 1 << 33;
#[doc(hidden)] pub const F_ASPECT_OR_ABOVE_FIT: u64 = 1 << 34;
#[doc(hidden)] pub const F_REDACTED_TEXT: u64 = 1 << 35;
#[doc(hidden)] pub const F_SETTLE_ANNOUNCE: u64 = 1 << 36;
#[doc(hidden)] pub const F_RIDE_BOTTOM: u64 = 1 << 37;

/// Sparse node-flag and input-routing summary for `0..present_len`, carried across `memo_reused`
/// spans so `apply` populates `TreeState` flags and `InputIndices` without a full-tree scan.
#[derive(Default)]
#[doc(hidden)] pub struct FlagSummary {
    /// Sorted `(node_idx, bits)` entries for nodes in `0..present_len` with any non-zero flag bit.
    #[doc(hidden)] pub flag_nodes: Vec<(usize, u64)>,
    /// Bitwise OR of every `bits` entry in `flag_nodes`.
    #[doc(hidden)] pub flag_bits: u64,
    /// Sorted `(node_idx, packed_stops)` for nodes specifying explicit `ScrollFade::stops`.
    #[doc(hidden)] pub fade_stops: Vec<(usize, [f32; 2])>,
    #[doc(hidden)] pub versioned_shape_nodes: Vec<usize>,
    /// Sorted indices in `0..present_len` with `focus.return_to.is_some()`.
    #[doc(hidden)] pub return_to: Vec<usize>,
    #[doc(hidden)] pub key_layers: Vec<usize>,
    #[doc(hidden)] pub above_overlays: Vec<usize>,
    /// Sorted indices in `0..present_len` carrying `El::anchored_backdrop` (`above.backdrop`).
    #[doc(hidden)] pub above_backdrops: Vec<usize>,
    #[doc(hidden)] pub span_y_nodes: Vec<usize>,
    #[doc(hidden)] pub inputs: Vec<usize>,
    #[doc(hidden)] pub default_buttons: Vec<usize>,
    #[doc(hidden)] pub escape_nodes: Vec<usize>,
    #[doc(hidden)] pub key_up_nodes: Vec<usize>,
    #[doc(hidden)] pub any_press_nodes: Vec<usize>,
    #[doc(hidden)] pub modal_nodes: Vec<usize>,
    #[doc(hidden)] pub portal_roots: Vec<usize>,
    /// Sorted indices in `0..present_len` carrying `El::modal_exempt` or a built-in window
    /// caption key (`BUTTONS_KEY`, `EDGES_KEY`, `HEADERBAR_KEY`).
    #[doc(hidden)] pub modal_exempt_nodes: Vec<usize>,
    /// Sorted indices in `0..present_len` carrying one or more `El::data` attachments.
    #[doc(hidden)] pub el_data_nodes: Vec<usize>,
    /// Sorted indices in `0..present_len` carrying an `El::on_mount` handler.
    #[doc(hidden)] pub mount_nodes: Vec<usize>,
    /// Sorted indices in `0..present_len` carrying an `El::on_unmount` handler.
    #[doc(hidden)] pub unmount_nodes: Vec<usize>,
}

impl FlagSummary {
    #[inline]
    #[doc(hidden)] pub fn has_sticky(&self) -> bool {
        (self.flag_bits & F_STICKY) != 0
    }

    #[inline]
    #[doc(hidden)] pub fn has_non_preorder(&self) -> bool {
        (self.flag_bits & F_NON_PREORDER) != 0
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.flag_nodes.clear();
        self.flag_bits = 0;
        self.fade_stops.clear();
        self.versioned_shape_nodes.clear();
        self.return_to.clear();
        self.key_layers.clear();
        self.above_overlays.clear();
        self.above_backdrops.clear();
        self.span_y_nodes.clear();
        self.inputs.clear();
        self.default_buttons.clear();
        self.escape_nodes.clear();
        self.key_up_nodes.clear();
        self.any_press_nodes.clear();
        self.modal_nodes.clear();
        self.portal_roots.clear();
        self.modal_exempt_nodes.clear();
        self.el_data_nodes.clear();
        self.mount_nodes.clear();
        self.unmount_nodes.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn record_node(&mut self, node_idx: usize, n: &Node) {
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
        if n.cold.get().is_some_and(|c| c.modal_exempt)
            || matches!(
                n.key.as_deref(),
                Some(
                    crate::titlebar::BUTTONS_KEY
                        | crate::titlebar::EDGES_KEY
                        | crate::titlebar::HEADERBAR_KEY
                )
            )
        {
            self.modal_exempt_nodes.push(node_idx);
        }
        if n.cold.get().is_some_and(|c| !c.data.is_empty()) {
            self.el_data_nodes.push(node_idx);
        }
        if bits != 0 {
            if (bits & F_ABOVE) != 0 && self.above_overlays.last().copied() != Some(node_idx) {
                self.above_backdrops.push(node_idx);
            }
            if (bits & F_MOUNT) != 0 {
                self.mount_nodes.push(node_idx);
            }
            if (bits & F_UNMOUNT) != 0 {
                self.unmount_nodes.push(node_idx);
            }
            self.flag_nodes.push((node_idx, bits));
            self.flag_bits |= bits;
        }
    }

    /// Carries every sparse flag and input-routing entry in `old_start..old_end` from `prev` into
    /// `self`, shifted to `new_start`, re-evaluating `F_NON_PREORDER` at the span root `new_start`.
    #[inline]
    #[doc(hidden)] pub fn carry_range(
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
            (&prev.above_backdrops, &mut self.above_backdrops),
            (&prev.span_y_nodes, &mut self.span_y_nodes),
            (&prev.inputs, &mut self.inputs),
            (&prev.default_buttons, &mut self.default_buttons),
            (&prev.escape_nodes, &mut self.escape_nodes),
            (&prev.key_up_nodes, &mut self.key_up_nodes),
            (&prev.any_press_nodes, &mut self.any_press_nodes),
            (&prev.modal_nodes, &mut self.modal_nodes),
            (&prev.portal_roots, &mut self.portal_roots),
            (&prev.modal_exempt_nodes, &mut self.modal_exempt_nodes),
            (&prev.el_data_nodes, &mut self.el_data_nodes),
            (&prev.mount_nodes, &mut self.mount_nodes),
            (&prev.unmount_nodes, &mut self.unmount_nodes),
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

    #[doc(hidden)] pub fn rest(&mut self) {
        use crate::runtime::rest::shrink_vec;
        shrink_vec(&mut self.flag_nodes, 16);
        shrink_vec(&mut self.fade_stops, 16);
        for v in [
            &mut self.versioned_shape_nodes,
            &mut self.return_to,
            &mut self.key_layers,
            &mut self.above_overlays,
            &mut self.above_backdrops,
            &mut self.span_y_nodes,
            &mut self.inputs,
            &mut self.default_buttons,
            &mut self.escape_nodes,
            &mut self.key_up_nodes,
            &mut self.any_press_nodes,
            &mut self.modal_nodes,
            &mut self.portal_roots,
            &mut self.modal_exempt_nodes,
            &mut self.el_data_nodes,
            &mut self.mount_nodes,
            &mut self.unmount_nodes,
        ] {
            shrink_vec(v, 16);
        }
    }

    #[doc(hidden)] pub fn rest_clear(&mut self) {
        use crate::runtime::rest::shrink_clear;
        self.flag_bits = 0;
        shrink_clear(&mut self.flag_nodes, 16);
        shrink_clear(&mut self.fade_stops, 16);
        for v in [
            &mut self.versioned_shape_nodes,
            &mut self.return_to,
            &mut self.key_layers,
            &mut self.above_overlays,
            &mut self.above_backdrops,
            &mut self.span_y_nodes,
            &mut self.inputs,
            &mut self.default_buttons,
            &mut self.escape_nodes,
            &mut self.key_up_nodes,
            &mut self.any_press_nodes,
            &mut self.modal_nodes,
            &mut self.portal_roots,
            &mut self.modal_exempt_nodes,
            &mut self.el_data_nodes,
            &mut self.mount_nodes,
            &mut self.unmount_nodes,
        ] {
            shrink_clear(v, 16);
        }
    }

    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        self.flag_nodes.capacity() * size_of::<(usize, u64)>()
            + self.fade_stops.capacity() * size_of::<(usize, [f32; 2])>()
            + [
                &self.versioned_shape_nodes,
                &self.return_to,
                &self.key_layers,
                &self.above_overlays,
                &self.above_backdrops,
                &self.span_y_nodes,
                &self.inputs,
                &self.default_buttons,
                &self.escape_nodes,
                &self.key_up_nodes,
                &self.any_press_nodes,
                &self.modal_nodes,
                &self.portal_roots,
                &self.modal_exempt_nodes,
                &self.el_data_nodes,
                &self.mount_nodes,
                &self.unmount_nodes,
            ]
            .into_iter()
            .map(|v| v.capacity() * size_of::<usize>())
            .sum::<usize>()
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn classify_node_flags(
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
) -> u64 {
    let mut bits = 0u64;
    if n.parent().is_some_and(|p| p >= node_idx) {
        bits |= F_NON_PREORDER;
    }
    if n.in_secure() || n.is_secure() {
        bits |= F_SECURE;
    }
    if n.vis_flags.blend() == crate::render::Blend::PlusLighter {
        bits |= F_DISSOLVE;
    }
    if n.vis_flags.cache() {
        bits |= F_CACHE;
    }
    let mut press_hand = false;
    let mut has_on_press = false;
    if let Some(h) = n.handlers.get() {
        if h.on_drawn_layout.is_some()
            || h.on_visible.is_some()
            || h.on_intersection.is_some()
            || h.drawn_rect.is_some()
            || h.reveal_caret.is_some()
        {
            bits |= F_DRAWN_LAYOUT;
        }
        if h.on_mount.is_some() {
            bits |= F_MOUNT;
        }
        if h.on_unmount.is_some() {
            bits |= F_UNMOUNT;
        }
        if h.key_layer_up.is_some() {
            bits |= F_KEY_UP;
        }
        if h.key_layer.is_some() || h.key_layer_up.is_some() {
            key_layers.push(node_idx);
        }
        if h.on_escape.is_some() {
            escape_nodes.push(node_idx);
        }
        if h.on_any_press.is_some() {
            any_press_nodes.push(node_idx);
        }
        if h.modal.is_some() {
            modal_nodes.push(node_idx);
        }
        if h.on_pointer_move.is_some() {
            bits |= F_POINTER_MOVE;
        }
        has_on_press = h.on_press.is_some();
        if h.pointer_lock.is_some() {
            bits |= F_POINTER_LOCK;
        }
        if h.on_hover_change.is_some() {
            bits |= F_HOVER_CHANGE;
        }
        press_hand = h.has_press_scale() || h.press_offset.is_some();
        if h.cursor.is_some() && RuntimeCore::is_handlerless_explicit_cursor(n) {
            bits |= F_EXPLICIT_CURSOR;
        }
    }
    if let Some(c) = n.cold.get() {
        if c.ride_bottom.is_some() {
            bits |= F_RIDE_BOTTOM;
        }
        if c.a11y.disabled {
            bits |= F_DISABLED;
        }
        if c.a11y
            .more
            .as_deref()
            .is_some_and(|m| m.settle_announce.is_some())
        {
            bits |= F_SETTLE_ANNOUNCE;
        }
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
            if r.input.is_some() {
                inputs.push(node_idx);
            }
            if r.pixel_aspect.is_some() {
                bits |= F_PIXEL_ASPECT;
            }
            if r.aspect_fit.is_some() {
                bits |= F_ASPECT_OR_ABOVE_FIT;
            }
            if r.sticky.as_deref().is_some_and(crate::el::Sticky::has_edge) {
                bits |= F_STICKY;
            }
            if let Some(a) = r.above.as_ref() {
                bits |= F_ABOVE;
                if a.fit {
                    bits |= F_ASPECT_OR_ABOVE_FIT;
                }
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
            if r.looping.is_some() {
                bits |= F_LOOP;
            }
            if let Some(packed) = r.scroll_edges.fade_style.packed_stops() {
                on_fade_stops(packed);
            }
        }
    }
    let (mut vc_group_motion, mut vc_hover_paint, mut vc_press_paint, mut vc_scale) =
        (false, false, false, false);
    if let Some(vc) = n.vis.cold.get() {
        if vc.hover_alone {
            bits |= F_HOVER_ALONE;
        }
        if vc.hover_share.is_some() {
            bits |= F_HOVER_SHARE;
        }
        vc_group_motion = vc.group_motion.is_some();
        if vc_group_motion {
            bits |= F_GROUP_MOTION;
        }
        let (hs, gs) = (vc.hover_scale.is_some(), vc.group_scale.is_some());
        if hs {
            bits |= F_HOVER_SCALE;
        }
        if gs {
            bits |= F_GROUP_SCALE;
        }
        vc_scale = hs || gs;
        vc_hover_paint = vc.hover_fill.is_some()
            || vc.hover_border.is_some()
            || vc.hover_radius.is_some()
            || vc.hover_brightness.is_some();
        vc_press_paint = vc.press_color.is_some()
            || vc.press_fill.is_some()
            || vc.press_border.is_some()
            || vc.press_brightness.is_some();
        if vc.pixels.is_some() || vc.shader.as_ref().is_some_and(|s| s.has_textures()) {
            bits |= F_LIVE_PIXELS;
        }
        if vc
            .shape_builder
            .as_ref()
            .is_some_and(|sb| sb.is_versioned())
        {
            versioned_shape_nodes.push(node_idx);
        }
    }
    if n.press_visual_extra()
        .is_some_and(|p| p.press_group || p.group_press || p.press_inset_bits.is_some())
    {
        vc_press_paint = true;
    }
    let hover_group = n.vis_flags.hover_group();
    if hover_group {
        bits |= F_HOVER_GROUP;
    }
    if n.vis.hover().a > 0.0
        || vc_hover_paint
        || hover_group
        || n.vis.press().a > 0.0
        || vc_press_paint
        || press_hand
        || vc_group_motion
        || vc_scale
    {
        bits |= F_HOVER_OR_PRESS;
    }
    if let Some(t) = n.text_spec() {
        if t.redacted {
            bits |= F_REDACTED_TEXT;
        }
        if let Some(tc) = t.cold.get() {
            if tc.on_link_hover.is_some() {
                bits |= F_LINK_HOVER;
            }
            if tc.on_hover_offset.is_some() {
                bits |= F_TEXT_HOVER_OFFSET;
            }
            if tc.links.iter().any(|l| l.help.is_some()) {
                bits |= F_LINK_HELP;
            }
            if tc
                .pills
                .iter()
                .any(|p| p.bare.as_deref().is_some_and(|b| b.help.is_some()))
            {
                bits |= F_ICON_HELP;
            }
            if !tc.helps.is_empty() {
                bits |= F_TEXT_HELP;
            }
            if tc.pills.iter().any(crate::text::PillChip::has_image) {
                bits |= F_LIVE_PIXELS;
            }
        }
    }
    if n.vis_flags.raise() {
        bits |= F_RAISE;
    }
    if n.vis.paint_order != 0 {
        bits |= F_PAINT_ORDER;
    }
    bits
}

impl RuntimeCore {
    /// Returns `true` when the commit's sparse `FlagSummary` already proves no mounted node in
    /// `0..present_len` carries `El::data`, letting [`RuntimeCore::picked`] skip its ancestor
    /// walk in O(1) without touching `PickGrid` or walking `Node::cold`.
    #[inline]
    #[doc(hidden)] pub fn knows_no_el_data(&self) -> bool {
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let summary = &self.commit.apply_scratch.prev_summary;
        summary.matches(
            self.tree.nodes_gen(),
            present_len,
            self.tree.nodes.len(),
            self.tree.nodes.as_ptr() as usize,
        ) && summary.flags.el_data_nodes.is_empty()
    }

    /// Returns `(modal_exempt_nodes, above_backdrops)` for `0..present_len` when the commit's
    /// sparse `FlagSummary` matches the current `TreeState::nodes`.
    #[inline]
    pub(crate) fn fresh_modal_summary(&self) -> Option<(&[usize], &[usize])> {
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let summary = &self.commit.apply_scratch.prev_summary;
        summary
            .matches(
                self.tree.nodes_gen(),
                present_len,
                self.tree.nodes.len(),
                self.tree.nodes.as_ptr() as usize,
            )
            .then_some((
                summary.flags.modal_exempt_nodes.as_slice(),
                summary.flags.above_backdrops.as_slice(),
            ))
    }
}

#[doc(hidden)] pub fn propagate_secure_flags(nodes: &mut [Node], preorder: bool) {
    if preorder {
        for i in 0..nodes.len() {
            if nodes[i].in_secure() {
                continue;
            }
            let secure =
                nodes[i].is_secure() || nodes[i].parent().is_some_and(|p| nodes[p].in_secure());
            if secure {
                nodes[i].flags.set(types::NodeFlags::IN_SECURE, true);
            }
        }
    } else {
        for i in 0..nodes.len() {
            if !nodes[i].in_secure() && types::TreeState::node_is_secure_in(nodes, i) {
                nodes[i].flags.set(types::NodeFlags::IN_SECURE, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::commit::apply::scan::{TreeScanSummary, scan_new_tree};
    use crate::runtime::commit::memo_reuse::ReusedSpan;

    fn bare_node(id: u64, parent: Option<usize>) -> Node {
        Node {
            id: NodeId(id),
            path: types::NodePath::empty(),
            key: types::NodeKey::NONE,
            handlers: Default::default(),
            cold: types::NodeColdSlot::NONE,
            vis: Visual::default(),
            taffy: rune_layout::SlotId::default(),
            epoch: 1,
            flags: types::NodeFlags::default(),
            parent_idx: types::ParentIdx::from_option(parent),
            role_tag: crate::el::RoleTag::GROUP,
            vis_flags: crate::el::VisualFlags::default(),
            hover_within_idx: types::NodeTables::NO_HOVER_WITHIN,
            motion_idx: types::NodeTables::DEFAULT_MOTION,
            geom_flags: types::NodeGeomFlags::ZERO,
            layout_flags: types::NodeLayoutFlags::default(),
            lang_idx: types::NodeTables::NO_LANG,
        }
    }

    #[test]
    fn flag_summary_preserves_retained_and_settle_bits_across_reused_spans() {
        let root = bare_node(1, None);
        let mut aspect = bare_node(2, Some(0));
        aspect.cold.rare.aspect_fit = Some(Box::new((16.0 / 9.0, CompactStyle::default())));

        let mut redacted = bare_node(3, Some(0));
        let mut spec = TextSpec::new(crate::el::TextStr::from_static("secret"));
        spec.redacted = true;
        redacted.cold = types::NodeColdSlot::from_parts(
            Some(types::NodeText::new(crate::cold::SharedBox::new(spec))),
            crate::cold::Cold::NONE,
        );

        let mut settle = bare_node(4, Some(0));
        let mut el = crate::el::el();
        el.set_settle_announce(1, String::from("ready"), crate::el::LiveRegion::Polite);
        settle.cold.a11y = std::mem::take(&mut el.cold_mut().a11y);

        let mut fit_anchor = bare_node(5, None);
        fit_anchor.cold.rare.above = Some(crate::el::Anchor {
            key: String::new(),
            rect: None,
            side: crate::el::Side::Bottom,
            align: Align::Start,
            gap: 0.0,
            margin: crate::el::Anchor::DEFAULT_MARGIN,
            fit: true,
            unscaled: false,
            round: false,
            backdrop: true,
            flip: true,
            flip_align: true,
            shift: true,
        });

        let mut non_fit_anchor = bare_node(6, None);
        non_fit_anchor.cold.rare.above = fit_anchor.cold.rare.above.as_ref().map(|a| {
            let mut copy = a.clone();
            copy.fit = false;
            copy
        });

        let scene = Scene::new();
        let mut prev_nodes = vec![root, aspect, redacted, settle, fit_anchor, non_fit_anchor];
        let mut prev = TreeScanSummary::default();
        scan_new_tree(&mut prev_nodes, &scene, &[], None, false, &mut prev);
        prev.mark_valid(1, prev_nodes.len(), prev_nodes.len(), prev_nodes.as_ptr() as usize);

        let all_three = F_ASPECT_OR_ABOVE_FIT | F_REDACTED_TEXT | F_SETTLE_ANNOUNCE;
        assert_eq!(prev.flags.flag_bits & all_three, all_three);

        let mut plain_prefix = bare_node(10, None);
        let mut shifted_nodes = vec![
            plain_prefix.clone(),
            bare_node(1, Some(0)),
            bare_node(2, Some(1)),
            bare_node(3, Some(1)),
            bare_node(4, Some(1)),
            prev_nodes[5].clone(),
        ];
        let reused = [ReusedSpan {
            new_start: 1,
            old_start: 0,
            len: 4,
            same_path: true,
            moved: true,
        }];
        let mut next = TreeScanSummary::default();
        scan_new_tree(&mut shifted_nodes, &scene, &reused, Some(&prev), false, &mut next);
        assert_eq!(next.flags.flag_bits & all_three, all_three);
        assert!(next.flags.flag_nodes.contains(&(2, F_ASPECT_OR_ABOVE_FIT)));
        assert!(next.flags.flag_nodes.iter().any(|&(i, b)| i == 3 && (b & F_REDACTED_TEXT) != 0));
        assert!(next.flags.flag_nodes.iter().any(|&(i, b)| i == 4 && (b & F_SETTLE_ANNOUNCE) != 0));

        // Dropping the flagged nodes outside the carried span clears the bits.
        plain_prefix.id = NodeId(11);
        let mut unflagged = vec![plain_prefix, prev_nodes[5].clone()];
        let mut cleared = TreeScanSummary::default();
        scan_new_tree(&mut unflagged, &scene, &[], Some(&prev), false, &mut cleared);
        assert_eq!(cleared.flags.flag_bits & all_three, 0);

        // A fitted backdrop anchor sets F_ASPECT_OR_ABOVE_FIT even without aspect_fit.
        let mut fit_only = vec![prev_nodes[4].clone()];
        let mut fit_summary = TreeScanSummary::default();
        scan_new_tree(&mut fit_only, &scene, &[], None, false, &mut fit_summary);
        assert_eq!(fit_summary.flags.flag_bits & all_three, F_ASPECT_OR_ABOVE_FIT);
        assert_eq!(fit_summary.flags.above_backdrops, vec![0]);
        assert!(fit_summary.flags.above_overlays.is_empty());
        assert_eq!(prev.flags.above_backdrops, vec![4, 5]);
    }
}
