//! Heap accounting (`A11Y_GAUGE`, `node_heap_bytes`), `Vec` hysteresis helpers, inherited walk
//! context hashing, and per-node focus/geometry fingerprint helpers for [`super`].

use std::hash::{Hash, Hasher};

use accesskit::{Node as AkNode, NodeId as AkId, Role};
use rustc_hash::FxHasher;

use super::NONE;
use super::super::super::node::A11yModalMask;
use super::super::{Slot, Walk, scroll};
use crate::runtime::Node;
use crate::runtime::semantic::SemanticView;

pub(in super::super) static A11Y_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.a11y");

/// Per-`A11yTree` lease feeding `rune.runtime.a11y`, defaulting to zero so inactive runtimes stay
/// uncounted and `A11yTree` retains `#[derive(Default)]`.
pub(in super::super) struct A11yGauge(procwatch::Lease);

impl Default for A11yGauge {
    fn default() -> Self { Self(procwatch::Lease::empty(&A11Y_GAUGE)) }
}

impl A11yGauge {
    #[inline]
    pub(in super::super) fn set(&mut self, bytes: usize) { self.0.set(bytes); }

    #[cfg(test)]
    #[inline]
    pub(in super::super) fn bytes(&self) -> usize { self.0.bytes() }
}

/// Approximate heap bytes owned by one retained `accesskit::Node`.
#[inline]
pub(in super::super) fn node_heap_bytes(node: &AkNode) -> usize {
    node.children().len().saturating_mul(std::mem::size_of::<AkId>())
        .saturating_add(node.label().map_or(0, str::len))
        .saturating_add(node.value().map_or(0, str::len))
        .saturating_add(node.description().map_or(0, str::len))
        .saturating_add(node.placeholder().map_or(0, str::len))
        .saturating_add(node.character_lengths().len())
        .saturating_add(node.character_positions().map_or(0, std::mem::size_of_val))
        .saturating_add(node.character_widths().map_or(0, std::mem::size_of_val))
}

#[inline] pub(super) fn vec_bytes<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(std::mem::size_of::<T>()) }
#[inline] pub(super) fn cap_vec<T>(v: &mut Vec<T>, max_cap: usize) { if v.capacity() > max_cap { v.shrink_to(max_cap); } }
#[inline] pub(super) fn shrink_vec<T>(v: &mut Vec<T>, min_cap: usize) { cap_vec(v, v.len().saturating_mul(2).max(min_cap)); }
#[inline] pub(super) fn clear_cap<T>(v: &mut Vec<T>, max_cap: usize) { v.clear(); cap_vec(v, max_cap); }
#[inline] pub(super) fn trim_vec<T>(v: &mut Vec<T>, clear: bool, max_cap: usize, min_cap: usize) {
    if clear { clear_cap(v, max_cap); } else { shrink_vec(v, min_cap); }
}

#[inline]
fn pack_bits(flags: &[bool]) -> u16 {
    flags.iter().enumerate().fold(0u16, |acc, (k, &on)| acc | (u16::from(on) << k))
}

/// Inherited walk and ancestor state entering direct children of a node, precomputed once per
/// visited parent.
#[derive(Clone, Copy, Default)]
pub(super) struct InhState {
    pub(super) walk: Walk,
    anc_a11y_disabled: bool,
    anc_focus_disabled: bool,
    anc_invisible: bool,
    anc_exiting: bool,
    anc_read_only: bool,
    anc_secondary_press: bool,
    anc_in_focus_group: bool,
    parent_has_inline_widgets: bool,
    pub(super) parent_is_leaf_control: bool,
    pub(super) hash: u64,
}

impl InhState {
    pub(super) fn compute_hash(&self, parent_role: Role, direct_parent: bool, ordered_list: bool) -> u64 {
        let mut h = FxHasher::default();
        let bits = pack_bits(&[
            self.walk.gone, self.walk.modal_gone, self.walk.scrolled, self.walk.in_sticky,
            self.walk.secure, self.walk.delegated_a11y, self.anc_a11y_disabled, self.anc_focus_disabled,
            self.anc_invisible, self.anc_exiting, self.anc_read_only, self.anc_secondary_press,
            self.anc_in_focus_group, self.parent_has_inline_widgets, direct_parent, ordered_list,
        ]);
        (bits, parent_role as u8, self.walk.shift.map(f64::to_bits), self.walk.clip_y.map(f32::to_bits)).hash(&mut h);
        self.walk.clip.map(|r| [r.x0, r.y0, r.x1, r.y1].map(f64::to_bits)).hash(&mut h);
        h.finish()
    }
}

pub(super) fn step_child_inh(view: SemanticView<'_>, p: usize, up: &InhState, post: Walk, slots: &[Slot]) -> InhState {
    let nodes = view.nodes();
    let pn = &nodes[p];
    let mut cw = Walk { gone: post.gone || post.secure, ..post };
    scroll::enter(view, p, &mut cw);
    let anc_a11y_disabled = up.anc_a11y_disabled || pn.a11y.disabled;
    let anc_secondary_press = view.allowed(p) && ((!(pn.input.is_some() && anc_a11y_disabled)
        && pn.handlers.get().is_some_and(|h| h.on_secondary_press.is_some())) || up.anc_secondary_press);
    let anc_in_focus_group = if pn.focus.group { true } else if view.takes_focus(pn) { false } else { up.anc_in_focus_group };
    let parent_slot = &slots[cw.slot];
    let parent_role = parent_slot.role;
    let ordered_list = parent_role == Role::List
        && parent_slot.element.is_some_and(|pe| nodes[pe].a11y.more.as_deref().is_some_and(|m| m.list_start.is_some()));
    let mut child = InhState {
        walk: cw,
        anc_a11y_disabled,
        anc_focus_disabled: up.anc_focus_disabled || pn.focus.disabled,
        anc_invisible: up.anc_invisible || pn.inert || pn.hidden || pn.vis.opacity <= 0.0,
        anc_exiting: up.anc_exiting || view.is_exiting(pn.id),
        anc_read_only: up.anc_read_only || pn.a11y.more.as_ref().is_some_and(|m| m.read_only),
        anc_secondary_press,
        anc_in_focus_group,
        parent_has_inline_widgets: pn.text_spec().is_some_and(|t| !t.cold.inline_boxes.is_empty() || !t.cold.line_widgets.is_empty()),
        parent_is_leaf_control: crate::a11y::roles::leaf_control(parent_role),
        hash: 0,
    };
    child.hash = child.compute_hash(parent_role, parent_slot.element == Some(p), ordered_list);
    child
}

#[inline]
pub(super) fn input_focus_hash(view: SemanticView<'_>, n: &Node) -> u64 {
    let Some(input) = n.input.as_deref() else { return 0 };
    let e = &input.edit;
    let mut h = FxHasher::default();
    (
        e.focused, e.anchor, e.focus, e.affinity == parley::Affinity::Upstream, e.text.len(),
        e.preedit().map(|p| (p.0.len(), p.1)), view.input_scroll(&n.path).map(f32::to_bits),
    ).hash(&mut h);
    h.finish()
}

#[inline]
fn sample_node_geom(view: SemanticView<'_>, i: usize, h: &mut FxHasher) {
    let Some(n) = view.nodes().get(i) else { return };
    ([n.local.w.to_bits(), n.local.h.to_bits()], n.inset.map(f32::to_bits)).hash(h);
    if let Some(d) = view.drawn().get(i) { d.map(f32::to_bits).hash(h); }
    view.drawn_scale().get(i).copied().map(f32::to_bits).hash(h);
}

#[inline]
pub(super) fn live_geom_hash(view: SemanticView<'_>, i: usize, s0: u32, s1: u32) -> u64 {
    let mut h = FxHasher::default();
    sample_node_geom(view, i, &mut h);
    if s0 != NONE { sample_node_geom(view, s0 as usize, &mut h); }
    if s1 != NONE { sample_node_geom(view, s1 as usize, &mut h); }
    h.finish()
}

#[inline]
pub(super) fn node_has_relation(n: &Node) -> bool {
    n.owns_portal() || n.a11y.more.as_deref().is_some_and(|m| {
        m.labelled_by.is_some() || m.described_by.is_some() || m.controls.is_some() || m.owns.is_some() || m.active.is_some()
    })
}

#[inline]
pub(super) fn node_geom_hash(
    view: SemanticView<'_>, i: usize, n: &Node, modal_mask: Option<&A11yModalMask>, has_sticky: bool, is_exiting: bool,
) -> u64 {
    let mut h = FxHasher::default();
    let tl_addr = n.text_layout().map_or(0, crate::text::TextLayout::address);
    let waiting = match &n.text_layout() {
        Some(crate::text::TextLayout::Paragraphs(p)) => u32::from(p.waiting()),
        _ => 0,
    };
    (tl_addr, waiting, n.text_epoch(), n.elided.map(|e| (e.head, e.tail, e.ellipsis_len))).hash(&mut h);
    sample_node_geom(view, i, &mut h);
    if n.scroll.is_some() {
        if let Some(st) = view.scroll_state(n.id) {
            let c2w = view.content_to_window_f64(i, [f64::from(st.drawn_x), st.drawn.y()]);
            (
                1u8,
                [st.offset.to_bits(), st.max.to_bits(), st.x.offset.to_bits(), st.x.max.to_bits()],
                [f64::from(st.drawn_x), st.drawn.y(), c2w[0], c2w[1]].map(f64::to_bits),
            ).hash(&mut h);
        } else {
            0u8.hash(&mut h);
        }
    }
    let has_sticky_own = view.has_anchor(i) || (has_sticky && view.has_sticky_at(i));
    pack_bits(&[
        is_exiting, view.scene_contains(n.id), n.is_moved_stub(), has_sticky_own,
        modal_mask.is_none_or(|m| m.visible(i)), view.allowed(i),
        modal_mask.is_some() && view.is_scoped_modal(i), n.text_cut(view.scale()),
        n.target == [0.0; 4], n.hidden,
    ]).hash(&mut h);
    h.finish()
}
