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

const L_VERSIONED_SHAPES: u32 = 1 << 0;
const L_RETURN_TO: u32 = 1 << 1;
const L_KEY_LAYERS: u32 = 1 << 2;
const L_ABOVE_OVERLAYS: u32 = 1 << 3;
const L_ABOVE_BACKDROPS: u32 = 1 << 4;
const L_SPAN_Y: u32 = 1 << 5;
const L_INPUTS: u32 = 1 << 6;
const L_DEFAULT_BUTTONS: u32 = 1 << 7;
const L_ESCAPE: u32 = 1 << 8;
const L_KEY_UP: u32 = 1 << 9;
const L_ANY_PRESS: u32 = 1 << 10;
const L_MODAL: u32 = 1 << 11;
const L_PORTAL_ROOTS: u32 = 1 << 12;
const L_MODAL_EXEMPT: u32 = 1 << 13;
const L_EL_DATA: u32 = 1 << 14;
const L_MOUNT: u32 = 1 << 15;
const L_UNMOUNT: u32 = 1 << 16;
const L_BACK_GESTURE: u32 = 1 << 17;

#[inline]
fn add_flag_bits(counts: &mut [u32; 64], flag_bits: &mut u64, mut bits: u64) {
    while bits != 0 {
        let bit = bits.trailing_zeros() as usize;
        bits &= bits - 1;
        counts[bit] = counts[bit].saturating_add(1);
        *flag_bits |= 1u64 << bit;
    }
}

#[inline]
fn sub_flag_bits(counts: &mut [u32; 64], flag_bits: &mut u64, mut bits: u64) {
    while bits != 0 {
        let bit = bits.trailing_zeros() as usize;
        bits &= bits - 1;
        let next = counts[bit].saturating_sub(1);
        counts[bit] = next;
        if next == 0 {
            *flag_bits &= !(1u64 << bit);
        }
    }
}

#[inline]
fn insert_sorted(v: &mut Vec<usize>, idx: usize) {
    if v.last().is_none_or(|&last| last < idx) {
        v.push(idx);
    } else if let Err(pos) = v.binary_search(&idx) {
        v.insert(pos, idx);
    }
}

#[inline]
fn remove_sorted(v: &mut Vec<usize>, idx: usize) {
    if v.last() == Some(&idx) {
        v.pop();
    } else if let Ok(pos) = v.binary_search(&idx) {
        v.remove(pos);
    }
}

/// Sparse node-flag and input-routing summary for present slots, updated incrementally in place in
/// `O(|delta|)` so `apply` and `prune_exited` populate `TreeState` flags and `InputIndices`
/// without a full-tree scan.
#[doc(hidden)] pub struct FlagSummary {
    /// Sorted `(node_idx, bits)` entries for present slots with any non-zero flag bit.
    #[doc(hidden)] pub flag_nodes: Vec<(usize, u64)>,
    /// Bitwise OR of every `bits` entry in `flag_nodes`.
    #[doc(hidden)] pub flag_bits: u64,
    /// Per-bit refcount backing `flag_bits` for O(1) incremental flag clears.
    #[doc(hidden)] pub flag_counts: [u32; 64],
    /// Sorted `(node_idx, packed_stops)` for present slots specifying explicit `ScrollFade::stops`.
    #[doc(hidden)] pub fade_stops: Vec<(usize, [f32; 2])>,
    #[doc(hidden)] pub versioned_shape_nodes: Vec<usize>,
    /// Sorted present slots with `focus.return_to.is_some()`.
    #[doc(hidden)] pub return_to: Vec<usize>,
    #[doc(hidden)] pub key_layers: Vec<usize>,
    #[doc(hidden)] pub above_overlays: Vec<usize>,
    /// Sorted present slots carrying `El::anchored_backdrop` (`above.backdrop`).
    #[doc(hidden)] pub above_backdrops: Vec<usize>,
    #[doc(hidden)] pub span_y_nodes: Vec<usize>,
    #[doc(hidden)] pub inputs: Vec<usize>,
    #[doc(hidden)] pub default_buttons: Vec<usize>,
    #[doc(hidden)] pub escape_nodes: Vec<usize>,
    #[doc(hidden)] pub key_up_nodes: Vec<usize>,
    #[doc(hidden)] pub any_press_nodes: Vec<usize>,
    #[doc(hidden)] pub modal_nodes: Vec<usize>,
    #[doc(hidden)] pub portal_roots: Vec<usize>,
    /// Sorted present slots carrying `El::modal_exempt` or a built-in window caption key
    /// (`BUTTONS_KEY`, `EDGES_KEY`, `HEADERBAR_KEY`).
    #[doc(hidden)] pub modal_exempt_nodes: Vec<usize>,
    /// Sorted present slots carrying one or more `El::data` attachments.
    #[doc(hidden)] pub el_data_nodes: Vec<usize>,
    /// Sorted present slots carrying an `El::on_mount` handler.
    #[doc(hidden)] pub mount_nodes: Vec<usize>,
    /// Sorted present slots carrying an `El::on_unmount` handler.
    #[doc(hidden)] pub unmount_nodes: Vec<usize>,
    /// Sorted present slots carrying an `El::on_back_gesture` handler.
    #[doc(hidden)] pub back_gesture_nodes: Vec<usize>,
}

impl Default for FlagSummary {
    fn default() -> Self {
        Self {
            flag_nodes: Vec::new(),
            flag_bits: 0,
            flag_counts: [0; 64],
            fade_stops: Vec::new(),
            versioned_shape_nodes: Vec::new(),
            return_to: Vec::new(),
            key_layers: Vec::new(),
            above_overlays: Vec::new(),
            above_backdrops: Vec::new(),
            span_y_nodes: Vec::new(),
            inputs: Vec::new(),
            default_buttons: Vec::new(),
            escape_nodes: Vec::new(),
            key_up_nodes: Vec::new(),
            any_press_nodes: Vec::new(),
            modal_nodes: Vec::new(),
            portal_roots: Vec::new(),
            modal_exempt_nodes: Vec::new(),
            el_data_nodes: Vec::new(),
            mount_nodes: Vec::new(),
            unmount_nodes: Vec::new(),
            back_gesture_nodes: Vec::new(),
        }
    }
}

impl FlagSummary {
    #[inline(always)]
    fn sparse_lists_mut(&mut self) -> [&mut Vec<usize>; 18] {
        [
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
            &mut self.back_gesture_nodes,
        ]
    }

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
        self.flag_counts = [0; 64];
        self.fade_stops.clear();
        for v in self.sparse_lists_mut() {
            v.clear();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn record_node(&mut self, node_idx: usize, n: &Node) {
        let (bits, mut mask, fade) = inspect_node_flags(node_idx, n);
        if mask != 0 {
            let mut lists = self.sparse_lists_mut();
            while mask != 0 {
                let k = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                lists[k].push(node_idx);
            }
        }
        if let Some(packed) = fade {
            self.fade_stops.push((node_idx, packed));
        }
        if bits != 0 {
            self.flag_nodes.push((node_idx, bits));
            add_flag_bits(&mut self.flag_counts, &mut self.flag_bits, bits);
        }
    }

    /// Sorts `flag_nodes`, `fade_stops`, and every sparse slot list ascending by `NodeSlot` after
    /// a full traversal in non-monotonic slot order (e.g. `TreeState::walk_present_nodes`).
    #[doc(hidden)] pub fn sort_lists(&mut self) {
        if self.flag_nodes.len() > 1 && !self.flag_nodes.windows(2).all(|w| w[0].0 < w[1].0) {
            self.flag_nodes.sort_unstable_by_key(|&(i, _)| i);
        }
        if self.fade_stops.len() > 1 && !self.fade_stops.windows(2).all(|w| w[0].0 < w[1].0) {
            self.fade_stops.sort_unstable_by_key(|&(i, _)| i);
        }
        for v in self.sparse_lists_mut() {
            if v.len() > 1 && !v.windows(2).all(|w| w[0] < w[1]) {
                v.sort_unstable();
            }
        }
    }

    /// Removes `node_idx` (whose prior payload was `n`) from every sparse list it belonged to and
    /// decrements `flag_counts` using the stored `flag_nodes` mask (so later in-place `IN_SECURE`
    /// propagation on `n` never drifts `flag_counts`).
    #[inline]
    #[doc(hidden)] pub fn remove_node(&mut self, node_idx: usize, n: &Node) {
        let (bits, mut mask, fade) = inspect_node_flags(node_idx, n);
        if bits != 0 && !self.flag_nodes.is_empty() {
            if self.flag_nodes.last().is_some_and(|&(i, _)| i == node_idx) {
                let (_, old_bits) = self.flag_nodes.pop().unwrap_or((0, 0));
                sub_flag_bits(&mut self.flag_counts, &mut self.flag_bits, old_bits);
            } else if let Ok(pos) = self.flag_nodes.binary_search_by_key(&node_idx, |&(i, _)| i) {
                let (_, old_bits) = self.flag_nodes.remove(pos);
                sub_flag_bits(&mut self.flag_counts, &mut self.flag_bits, old_bits);
            }
        }
        if fade.is_some()
            && !self.fade_stops.is_empty()
            && let Ok(pos) = self.fade_stops.binary_search_by_key(&node_idx, |&(i, _)| i)
        {
            self.fade_stops.remove(pos);
        }
        if mask != 0 {
            let mut lists = self.sparse_lists_mut();
            while mask != 0 {
                let k = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                remove_sorted(lists[k], node_idx);
            }
        }
    }

    /// Inserts `node_idx` (whose current payload is `n`) into every sparse list it belongs to,
    /// keeping every list sorted ascending by `NodeSlot`, and updates `flag_counts` / `flag_bits`.
    #[inline]
    #[doc(hidden)] pub fn insert_node_sorted(&mut self, node_idx: usize, n: &Node) {
        let (bits, mut mask, fade) = inspect_node_flags(node_idx, n);
        if mask != 0 {
            let mut lists = self.sparse_lists_mut();
            while mask != 0 {
                let k = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                insert_sorted(lists[k], node_idx);
            }
        }
        if let Some(packed) = fade {
            if self.fade_stops.last().is_none_or(|&(i, _)| i < node_idx) {
                self.fade_stops.push((node_idx, packed));
            } else {
                match self.fade_stops.binary_search_by_key(&node_idx, |&(i, _)| i) {
                    Ok(pos) => self.fade_stops[pos].1 = packed,
                    Err(pos) => self.fade_stops.insert(pos, (node_idx, packed)),
                }
            }
        }
        if bits != 0 {
            if self.flag_nodes.last().is_none_or(|&(i, _)| i < node_idx) {
                self.flag_nodes.push((node_idx, bits));
                add_flag_bits(&mut self.flag_counts, &mut self.flag_bits, bits);
            } else {
                match self.flag_nodes.binary_search_by_key(&node_idx, |&(i, _)| i) {
                    Ok(pos) => {
                        let prev = self.flag_nodes[pos].1;
                        if prev != bits {
                            sub_flag_bits(&mut self.flag_counts, &mut self.flag_bits, prev);
                            add_flag_bits(&mut self.flag_counts, &mut self.flag_bits, bits);
                            self.flag_nodes[pos].1 = bits;
                        }
                    }
                    Err(pos) => {
                        self.flag_nodes.insert(pos, (node_idx, bits));
                        add_flag_bits(&mut self.flag_counts, &mut self.flag_bits, bits);
                    }
                }
            }
        }
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        use crate::runtime::rest::shrink_vec;
        shrink_vec(&mut self.flag_nodes, 16);
        shrink_vec(&mut self.fade_stops, 16);
        for v in self.sparse_lists_mut() {
            shrink_vec(v, 16);
        }
    }

    #[doc(hidden)] pub fn rest_clear(&mut self) {
        use crate::runtime::rest::shrink_clear;
        self.flag_bits = 0;
        self.flag_counts = [0; 64];
        shrink_clear(&mut self.flag_nodes, 16);
        shrink_clear(&mut self.fade_stops, 16);
        for v in self.sparse_lists_mut() {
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
                &self.back_gesture_nodes,
            ]
            .into_iter()
            .map(|v| v.capacity() * size_of::<usize>())
            .sum::<usize>()
    }
}

#[inline]
fn inspect_node_flags(node_idx: usize, n: &Node) -> (u64, u32, Option<[f32; 2]>) {
    let mut bits = 0u64;
    let mut list_mask = 0u32;
    let mut fade_stops = None;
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
            list_mask |= L_MOUNT;
        }
        if h.on_unmount.is_some() {
            bits |= F_UNMOUNT;
            list_mask |= L_UNMOUNT;
        }
        if h.key_layer_up.is_some() {
            bits |= F_KEY_UP;
        }
        if h.key_layer.is_some() || h.key_layer_up.is_some() {
            list_mask |= L_KEY_LAYERS;
        }
        if h.on_escape.is_some() {
            list_mask |= L_ESCAPE;
        }
        if h.on_back_gesture.is_some() {
            list_mask |= L_BACK_GESTURE;
        }
        if h.on_any_press.is_some() {
            list_mask |= L_ANY_PRESS;
        }
        if h.modal.is_some() {
            list_mask |= L_MODAL;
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
        if c.modal_exempt {
            list_mask |= L_MODAL_EXEMPT;
        }
        if !c.data.is_empty() {
            list_mask |= L_EL_DATA;
        }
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
                list_mask |= L_KEY_UP;
            }
            if f.default && has_on_press {
                list_mask |= L_DEFAULT_BUTTONS;
            }
            if f.return_to.is_some() {
                list_mask |= L_RETURN_TO;
            }
        }
        if let Some(r) = c.rare.get() {
            if r.input.is_some() {
                list_mask |= L_INPUTS;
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
                    list_mask |= L_ABOVE_OVERLAYS;
                } else {
                    list_mask |= L_ABOVE_BACKDROPS;
                    if r.above_boundary.is_some() || a.fit {
                        bits |= F_BACKDROP_BOUNDARY;
                    }
                }
            }
            if r.span_y_of.is_some() {
                list_mask |= L_SPAN_Y;
            }
            if r.portal.as_deref().is_some_and(|p| p.meta.is_some()) {
                list_mask |= L_PORTAL_ROOTS;
            }
            if r.looping.is_some() {
                bits |= F_LOOP;
            }
            if let Some(packed) = r.scroll_edges.fade_style.packed_stops() {
                fade_stops = Some(packed);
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
            list_mask |= L_VERSIONED_SHAPES;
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
    if matches!(
        n.key.as_deref(),
        Some(
            crate::titlebar::BUTTONS_KEY
                | crate::titlebar::EDGES_KEY
                | crate::titlebar::HEADERBAR_KEY
        )
    ) {
        list_mask |= L_MODAL_EXEMPT;
    }
    (bits, list_mask, fade_stops)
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
    let (bits, mask, fade) = inspect_node_flags(node_idx, n);
    if mask != 0 {
        if (mask & L_KEY_LAYERS) != 0 { key_layers.push(node_idx); }
        if (mask & L_ABOVE_OVERLAYS) != 0 { above_overlays.push(node_idx); }
        if (mask & L_SPAN_Y) != 0 { span_y_nodes.push(node_idx); }
        if (mask & L_INPUTS) != 0 { inputs.push(node_idx); }
        if (mask & L_DEFAULT_BUTTONS) != 0 { default_buttons.push(node_idx); }
        if (mask & L_ESCAPE) != 0 { escape_nodes.push(node_idx); }
        if (mask & L_KEY_UP) != 0 { key_up_nodes.push(node_idx); }
        if (mask & L_ANY_PRESS) != 0 { any_press_nodes.push(node_idx); }
        if (mask & L_MODAL) != 0 { modal_nodes.push(node_idx); }
        if (mask & L_PORTAL_ROOTS) != 0 { portal_roots.push(node_idx); }
        if (mask & L_VERSIONED_SHAPES) != 0 { versioned_shape_nodes.push(node_idx); }
        if (mask & L_RETURN_TO) != 0 { on_return_to(node_idx); }
    }
    if let Some(packed) = fade {
        on_fade_stops(packed);
    }
    bits
}

impl RuntimeCore {
    /// Returns `true` when the commit's sparse `FlagSummary` already proves no mounted present node
    /// carries `El::data`, letting [`RuntimeCore::picked`] skip its ancestor walk in O(1) without
    /// touching `PickGrid` or walking `Node::cold`.
    #[inline]
    #[doc(hidden)] pub fn knows_no_el_data(&self) -> bool {
        let summary = &self.commit.apply_scratch.prev_summary;
        summary.matches(
            self.tree.nodes_gen(),
            self.tree.present_count(),
            self.tree.live_len(),
            self.tree.slot_cap(),
            self.tree.storage_ptr(),
        ) && summary.flags.el_data_nodes.is_empty()
    }

    /// Returns `(modal_exempt_nodes, above_backdrops)` for present slots when the commit's
    /// sparse `FlagSummary` matches the current `TreeState`.
    #[inline]
    pub(crate) fn fresh_modal_summary(&self) -> Option<(&[usize], &[usize])> {
        let summary = &self.commit.apply_scratch.prev_summary;
        summary
            .matches(
                self.tree.nodes_gen(),
                self.tree.present_count(),
                self.tree.live_len(),
                self.tree.slot_cap(),
                self.tree.storage_ptr(),
            )
            .then_some((
                summary.flags.modal_exempt_nodes.as_slice(),
                summary.flags.above_backdrops.as_slice(),
            ))
    }

    /// Returns the sorted present slots carrying `El::on_back_gesture` when the commit's sparse
    /// `FlagSummary` matches the current `TreeState`.
    #[inline]
    pub(crate) fn fresh_back_gesture_nodes(&self) -> Option<&[usize]> {
        let summary = &self.commit.apply_scratch.prev_summary;
        if !summary.matches(
            self.tree.nodes_gen(),
            self.tree.present_count(),
            self.tree.live_len(),
            self.tree.slot_cap(),
            self.tree.storage_ptr(),
        ) {
            return None;
        }
        let list = summary.flags.back_gesture_nodes.as_slice();
        #[cfg(any(test, feature = "test-helpers"))]
        debug_assert!(
            list.iter().copied().eq(
                self.tree
                    .iter_present_slot_nodes()
                    .filter(|&(_, n)| {
                        n.handlers.get().is_some_and(|h| h.on_back_gesture.is_some())
                    })
                    .map(|(i, _)| i),
            ),
            "sparse back_gesture_nodes diverged from present nodes",
        );
        Some(list)
    }
}

/// Propagates `NodeFlags::IN_SECURE` across every live (present and exiting) slot in `tree`.
#[doc(hidden)] pub fn propagate_secure_flags(tree: &mut types::TreeState) {
    let preorder = tree.fresh_input_indices().is_some_and(|ix| ix.preorder);
    let types::TreeLayoutMut { nodes, alive, .. } = tree.split_layout_mut();
    let len = nodes.len();
    for (wi, &raw) in alive.iter().enumerate() {
        let base = wi << 6;
        if base >= len {
            break;
        }
        let mut w = raw;
        while w != 0 {
            let i = base | (w.trailing_zeros() as usize);
            w &= w - 1;
            if i >= len {
                break;
            }
            if nodes[i].in_secure() {
                continue;
            }
            let secure = if preorder {
                nodes[i].is_secure()
                    || nodes[i].parent().is_some_and(|p| nodes[p].in_secure())
            } else {
                types::TreeState::node_is_secure_in(nodes, i)
            };
            if secure {
                nodes[i].flags.set(types::NodeFlags::IN_SECURE, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::commit::apply::scan::TreeScanSummary;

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
    fn flag_summary_preserves_and_clears_retained_and_settle_bits_via_delta() {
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

        let mut fit_anchor = bare_node(5, Some(0));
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

        let mut non_fit_anchor = bare_node(6, Some(0));
        non_fit_anchor.cold.rare.above = fit_anchor.cold.rare.above.as_ref().map(|a| {
            let mut copy = a.clone();
            copy.fit = false;
            copy
        });

        let mut tree = types::TreeState::new();
        for n in [root, aspect, redacted, settle, fit_anchor, non_fit_anchor] {
            tree.push_node_for_test(n);
        }
        tree.sync_topo();

        let mut old_scratch = types::OldTreeScratch::default();
        let mut undo = types::CommitUndo::default();
        let mut delta = types::CommitDelta::default();
        let mut summary = TreeScanSummary::default();
        old_scratch.populate(tree.slot_cap(), &undo, &delta.inserted);
        {
            let old = tree.old_tree_view(&old_scratch, &undo);
            summary.apply_delta(&old, &tree, &delta, false);
        }
        old_scratch.reset(&undo);
        summary.mark_valid(
            tree.nodes_gen(),
            tree.present_count(),
            tree.live_len(),
            tree.slot_cap(),
            tree.storage_ptr(),
        );

        let all_three = F_ASPECT_OR_ABOVE_FIT | F_REDACTED_TEXT | F_SETTLE_ANNOUNCE;
        assert_eq!(summary.flags.flag_bits & all_three, all_three);
        assert_eq!(summary.flags.above_backdrops, vec![4, 5]);
        assert!(summary.flags.above_overlays.is_empty());

        // Remove aspect, redacted, and settle incrementally; fit_anchor keeps F_ASPECT_OR_ABOVE_FIT.
        undo.clear();
        delta.clear();
        tree.save_commit_scalars(&mut undo);
        tree.remove_slot(1, &mut undo, &mut delta);
        tree.remove_slot(2, &mut undo, &mut delta);
        tree.remove_slot(3, &mut undo, &mut delta);
        old_scratch.populate(tree.slot_cap(), &undo, &delta.inserted);
        {
            let old = tree.old_tree_view(&old_scratch, &undo);
            summary.apply_delta(&old, &tree, &delta, true);
        }
        old_scratch.reset(&undo);
        assert_eq!(summary.flags.flag_bits & all_three, F_ASPECT_OR_ABOVE_FIT);
        assert_eq!(summary.flags.above_backdrops, vec![4, 5]);

        // Removing fit_anchor clears F_ASPECT_OR_ABOVE_FIT while non_fit_anchor stays in above_backdrops.
        undo.clear();
        delta.clear();
        tree.save_commit_scalars(&mut undo);
        tree.remove_slot(4, &mut undo, &mut delta);
        old_scratch.populate(tree.slot_cap(), &undo, &delta.inserted);
        {
            let old = tree.old_tree_view(&old_scratch, &undo);
            summary.apply_delta(&old, &tree, &delta, true);
        }
        old_scratch.reset(&undo);
        assert_eq!(summary.flags.flag_bits & all_three, 0);
        assert_eq!(summary.flags.above_backdrops, vec![5]);
    }
}
