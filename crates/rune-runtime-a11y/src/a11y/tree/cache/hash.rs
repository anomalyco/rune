//! Heap accounting (`A11Y_GAUGE`), `Vec` hysteresis helpers, inherited walk
//! context hashing, and per-node focus/geometry fingerprint helpers for [`super`].

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use std::hash::{Hash, Hasher};

use rune_a11y::Role;
use rune_core::fx::FxHasher;

use super::super::super::node::A11yModalMask;
use super::super::{Slot, Walk, WalkFlags, scroll};
use super::NONE;
use crate::runtime::Node;
use crate::runtime::semantic::SemanticView;

#[doc(hidden)] pub static A11Y_GAUGE: procwatch::Gauge =
    procwatch::Gauge::heap("rune.runtime.a11y");

/// Per-`A11yTree` lease feeding `rune.runtime.a11y`, defaulting to zero so inactive runtimes stay
/// uncounted and `A11yTree` retains `#[derive(Default)]`.
#[doc(hidden)] pub struct A11yGauge(procwatch::Lease);

impl Default for A11yGauge {
    fn default() -> Self {
        Self(procwatch::Lease::empty(&A11Y_GAUGE))
    }
}

impl A11yGauge {
    #[inline]
    #[doc(hidden)] pub fn set(&mut self, bytes: usize) {
        self.0.set(bytes);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn bytes(&self) -> usize {
        self.0.bytes()
    }
}

#[inline]
#[doc(hidden)] pub fn vec_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}
#[inline]
#[doc(hidden)] pub fn cap_vec<T>(v: &mut Vec<T>, max_cap: usize) {
    if v.capacity() > max_cap {
        v.shrink_to(max_cap);
    }
}
/// Target retained capacity after shrinking: ~1.25x live length (`len + len / 4`), floored at
/// `min_cap`.
#[inline]
#[doc(hidden)] pub fn target_cap(len: usize, min_cap: usize) -> usize {
    len.saturating_add(len / 4).max(min_cap)
}
/// Whether a `hashbrown` map/set with `cap` usable entries exceeds both `max(live_len * 2,
/// OVERSIZED_FLOOR)` and `hash_usable_cap(target_cap(live_len, min_cap))`, keeping shrinks
/// strictly idempotent (e.g. `live_len = 400`, `cap = 896`).
#[inline]
#[doc(hidden)] pub fn is_hash_oversized(cap: usize, live_len: usize, min_cap: usize) -> bool {
    let thresh = live_len.saturating_mul(2).max(super::OVERSIZED_FLOOR);
    cap > thresh.max(crate::runtime::hash_usable_cap(target_cap(live_len, min_cap)))
}
#[inline]
#[doc(hidden)] pub fn shrink_vec<T>(v: &mut Vec<T>, min_cap: usize) {
    cap_vec(v, target_cap(v.len(), min_cap));
}
#[inline]
#[doc(hidden)] pub fn clear_cap<T>(v: &mut Vec<T>, max_cap: usize) {
    v.clear();
    cap_vec(v, max_cap);
}
#[inline]
#[doc(hidden)] pub fn trim_vec<T>(v: &mut Vec<T>, clear: bool, max_cap: usize, min_cap: usize) {
    if clear {
        clear_cap(v, max_cap);
    } else {
        cap_vec(v, max_cap.max(v.len()).max(min_cap));
    }
}

#[inline]
fn pack_bits(flags: &[bool]) -> u16 {
    flags
        .iter()
        .enumerate()
        .fold(0u16, |acc, (k, &on)| acc | (u16::from(on) << k))
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(transparent)]
struct InhFlags(u16);

impl InhFlags {
    const ANC_A11Y_DISABLED: u16 = 1 << 0;
    const ANC_FOCUS_DISABLED: u16 = 1 << 1;
    const ANC_INVISIBLE: u16 = 1 << 2;
    const ANC_EXITING: u16 = 1 << 3;
    const ANC_READ_ONLY: u16 = 1 << 4;
    const ANC_SECONDARY_PRESS: u16 = 1 << 5;
    const ANC_IN_FOCUS_GROUP: u16 = 1 << 6;
    const PARENT_HAS_INLINE_WIDGETS: u16 = 1 << 7;
    const PARENT_IS_LEAF_CONTROL: u16 = 1 << 8;
    const ANC_PRESS_DISABLED: u16 = 1 << 9;
    const ANC_IN_DOCUMENT: u16 = 1 << 10;
    const HASH_MASK: u16 = (1 << 8) - 1;

    #[inline]
    const fn has(self, bit: u16) -> bool {
        (self.0 & bit) != 0
    }
}

/// Inherited walk and ancestor state entering direct children of a node, precomputed once per
/// visited parent.
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct InhState {
    #[doc(hidden)] pub walk: Walk,
    #[doc(hidden)] pub hash: u64,
    flags: InhFlags,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<InhState>() <= 96);

impl InhState {
    #[inline]
    #[doc(hidden)] pub const fn parent_is_leaf_control(&self) -> bool {
        self.flags.has(InhFlags::PARENT_IS_LEAF_CONTROL)
    }

    #[doc(hidden)] pub fn compute_hash(
        &self,
        parent_role: Role,
        direct_parent: bool,
        ordered_list: bool,
    ) -> u64 {
        let mut h = FxHasher::default();
        let bits = u32::from(self.walk.flags.0)
            | (u32::from(self.flags.0 & InhFlags::HASH_MASK) << 9)
            | (u32::from(direct_parent) << 17)
            | (u32::from(ordered_list) << 18)
            | (u32::from(self.flags.has(InhFlags::ANC_PRESS_DISABLED)) << 19)
            | (u32::from(self.flags.has(InhFlags::ANC_IN_DOCUMENT)) << 20);
        (bits, parent_role as u8).hash(&mut h);
        // Inside a transform-origin container (`in_transform == true`), every descendant validates
        // its container-local bounds in `node_geom_hash` and any `long_field` reading `clip_y` is
        // `F_DYNAMIC`. Omitting raw `shift` and `clip_y` lets `WalkCache` skip clean subtrees
        // across rigid container translations, while `hash_clip` hashes any descendant
        // `El::a11y_clip` viewport shifted into the active container/scroll coordinate space so
        // scrolling or moving a clip viewport relative to its children still invalidates cleanly.
        if !self.walk.flags.has(WalkFlags::IN_TRANSFORM) {
            (
                self.walk.shift.map(f64::to_bits),
                self.walk.clip_y.map(f32::to_bits),
            )
                .hash(&mut h);
            self.walk
                .clip
                .map(|r| [r.x0, r.y0, r.x1, r.y1].map(f64::to_bits))
                .hash(&mut h);
        } else {
            self.walk.hash_clip(&mut h);
        }
        h.finish()
    }
}

#[doc(hidden)] pub fn step_child_inh(
    view: SemanticView<'_>,
    p: usize,
    up: &InhState,
    post: Walk,
    slots: &[Slot],
    has_exiting: bool,
) -> InhState {
    let pn = view.node(p);
    let mut cw = Walk {
        flags: post.flags.with(
            WalkFlags::GONE,
            post.flags.has(WalkFlags::GONE) || post.flags.has(WalkFlags::SECURE),
        ),
        ..post
    };
    let p_role = (slots[post.slot].element == Some(p)).then_some(slots[post.slot].role);
    let anc_exiting = up.flags.has(InhFlags::ANC_EXITING) || (has_exiting && view.is_exiting(pn.id));
    scroll::enter_with_exiting(view, p, p_role, anc_exiting, &mut cw);
    let anc_a11y_disabled = up.flags.has(InhFlags::ANC_A11Y_DISABLED) || pn.a11y.disabled;
    let anc_secondary_press = view.allowed(p)
        && ((!(pn.input.is_some() && anc_a11y_disabled)
            && pn
                .handlers
                .get()
                .is_some_and(|h| h.on_secondary_press.is_some()))
            || up.flags.has(InhFlags::ANC_SECONDARY_PRESS));
    let anc_in_focus_group = if pn.focus.group {
        true
    } else if view.takes_focus(pn) {
        false
    } else {
        up.flags.has(InhFlags::ANC_IN_FOCUS_GROUP)
    };
    let parent_slot = &slots[cw.slot];
    let parent_role = parent_slot.role;
    let ordered_list = parent_role == Role::List
        && parent_slot.element.is_some_and(|pe| {
            view.node(pe)
                .a11y
                .more
                .as_deref()
                .is_some_and(|m| m.list_start.is_some())
        });
    let mut raw = 0u16;
    if anc_a11y_disabled {
        raw |= InhFlags::ANC_A11Y_DISABLED;
    }
    if up.flags.has(InhFlags::ANC_FOCUS_DISABLED) || pn.focus.disabled {
        raw |= InhFlags::ANC_FOCUS_DISABLED;
    }
    if up.flags.has(InhFlags::ANC_PRESS_DISABLED)
        || pn.focus.disabled
        || (pn.a11y.disabled && !pn.a11y.disabled_pressable())
    {
        raw |= InhFlags::ANC_PRESS_DISABLED;
    }
    if up.flags.has(InhFlags::ANC_INVISIBLE) || pn.inert() || pn.hidden() || pn.vis.opacity <= 0.0 {
        raw |= InhFlags::ANC_INVISIBLE;
    }
    if anc_exiting {
        raw |= InhFlags::ANC_EXITING;
    }
    let pn_has_line_widgets = pn.text_spec().is_some_and(|t| !t.cold.line_widgets.is_empty());
    if up.flags.has(InhFlags::ANC_READ_ONLY) || (!pn_has_line_widgets && pn.a11y.more.as_ref().is_some_and(|m| m.read_only())) {
        raw |= InhFlags::ANC_READ_ONLY;
    }
    if anc_secondary_press {
        raw |= InhFlags::ANC_SECONDARY_PRESS;
    }
    if anc_in_focus_group {
        raw |= InhFlags::ANC_IN_FOCUS_GROUP;
    }
    if pn
        .text_spec()
        .is_some_and(|t| !t.cold.inline_boxes.is_empty() || !t.cold.line_widgets.is_empty())
    {
        raw |= InhFlags::PARENT_HAS_INLINE_WIDGETS;
    }
    if crate::a11y::roles::leaf_control(parent_role) {
        raw |= InhFlags::PARENT_IS_LEAF_CONTROL;
    }
    let anc_in_doc = if pn.input.is_some() || pn.is_secure() {
        false
    } else {
        match p_role {
            Some(Role::Document | Role::RootWebArea) => true,
            Some(r) if crate::a11y::text::is_non_document_text_scope(r) => false,
            _ => up.flags.has(InhFlags::ANC_IN_DOCUMENT),
        }
    };
    if anc_in_doc {
        raw |= InhFlags::ANC_IN_DOCUMENT;
    }
    let mut child = InhState {
        walk: cw,
        hash: 0,
        flags: InhFlags(raw),
    };
    child.hash = child.compute_hash(parent_role, parent_slot.element == Some(p), ordered_list);
    child
}

#[inline]
#[doc(hidden)] pub fn input_focus_hash(view: SemanticView<'_>, n: &Node) -> u64 {
    crate::runtime::hooks::a11y_input_focus_hash(view, n)
}

#[doc(hidden)] pub fn input_focus_hash_impl(view: SemanticView<'_>, n: &Node) -> u64 {
    let Some(input) = n.input.as_deref() else {
        return 0;
    };
    let e = &input.edit;
    let mut h = FxHasher::default();
    let spell_state = (!e.is_secure() && input.spellcheck).then(|| {
        (
            crate::runtime::hooks::spell_revision(),
            if e.focused {
                view.spell_pause_caret(&n.path, e.range())
            } else {
                None
            },
        )
    });
    (
        e.focused,
        e.anchor,
        e.focus,
        e.affinity == rune_core::Affinity::Upstream,
        e.text.len(),
        e.preedit().map(|p| (p.0.len(), p.1)),
        view.input_scroll(&n.path).map(f32::to_bits),
        spell_state,
    )
        .hash(&mut h);
    h.finish()
}

#[inline]
fn sample_node_geom(view: SemanticView<'_>, i: usize, h: &mut FxHasher) {
    let Some(n) = view.get_node(i) else { return };
    (
        { let (w, h_dim) = view.node_size(n); [w.to_bits(), h_dim.to_bits()] },
        view.node_inset(n).map(f32::to_bits),
    )
        .hash(h);
    if let Some(d) = view.drawn_get(i) {
        d.map(f32::to_bits).hash(h);
    }
    view.drawn_scale().get(i).copied().unwrap_or(1.0).to_bits().hash(h);
}

#[inline]
#[doc(hidden)] pub fn live_geom_hash(view: SemanticView<'_>, i: usize, s0: u32, s1: u32) -> u64 {
    let mut h = FxHasher::default();
    sample_node_geom(view, i, &mut h);
    if s0 != NONE {
        sample_node_geom(view, s0 as usize, &mut h);
    }
    if s1 != NONE {
        sample_node_geom(view, s1 as usize, &mut h);
    }
    h.finish()
}

#[inline]
#[doc(hidden)] pub fn node_has_relation(n: &Node) -> bool {
    n.owns_portal()
        || n.a11y.more.as_deref().is_some_and(|m| {
            m.labelled_by.is_some()
                || m.described_by.is_some()
                || m.controls.is_some()
                || m.owns.is_some()
                || m.active.is_some()
        })
}

#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn node_geom_hash(
    view: SemanticView<'_>,
    i: usize,
    n: &Node,
    modal_mask: Option<&A11yModalMask>,
    has_sticky: bool,
    is_exiting: bool,
    in_scene: bool,
    entering_shift: [f64; 2],
    is_tf: bool,
    in_sticky: bool,
) -> u64 {
    let mut h = FxHasher::default();
    let tl_addr = n.text_layout().map_or(0, crate::text::TextLayout::address);
    let waiting = match &n.text_layout() {
        Some(crate::text::TextLayout::Paragraphs(p)) => u32::from(p.waiting()),
        _ => 0,
    };
    (
        tl_addr,
        waiting,
        n.text_epoch(),
        n.elided.map(|e| (e.head, e.tail, e.ellipsis_len)),
    )
        .hash(&mut h);
    (
        { let (w, h_dim) = view.node_size(n); [w.to_bits(), h_dim.to_bits()] },
        view.node_inset(n).map(f32::to_bits),
    )
        .hash(&mut h);
    if let Some(d) = view.drawn_get(i) {
        let r = super::super::rect(d, entering_shift);
        [r.x0, r.y0, r.x1, r.y1].map(f64::to_bits).hash(&mut h);
        if is_tf || in_sticky {
            [
                f64::from(d[0]) + entering_shift[0],
                f64::from(d[1]) + entering_shift[1],
            ]
            .map(f64::to_bits)
            .hash(&mut h);
        }
    }
    view.drawn_scale()
        .get(i)
        .copied()
        .unwrap_or(1.0)
        .to_bits()
        .hash(&mut h);
    if n.scroll.is_some() {
        if let Some(st) = view.scroll_state(n.id) {
            let c2w = view.content_to_window_f64(i, [f64::from(st.drawn_x), st.drawn.y()]);
            (
                1u8,
                [
                    st.offset.to_bits(),
                    st.max.to_bits(),
                    st.x.offset.to_bits(),
                    st.x.max.to_bits(),
                ],
                [f64::from(st.drawn_x), st.drawn.y(), c2w[0], c2w[1]].map(f64::to_bits),
            )
                .hash(&mut h);
        } else {
            0u8.hash(&mut h);
        }
    }
    let has_sticky_own = view.has_anchor(i) || (has_sticky && view.has_sticky_at(i));
    pack_bits(&[
        is_exiting,
        in_scene,
        has_sticky_own,
        modal_mask.is_none_or(|m| m.visible(i)),
        view.allowed(i),
        modal_mask.is_some() && view.is_scoped_modal(i),
        n.text_cut(view.geom(), view.scale()),
        { let g = view.geom(); g.target_of(n, g.origin(i)) == [0.0; 4] },
        n.hidden(),
        n.inert(),
        is_tf,
    ])
    .hash(&mut h);
    h.finish()
}
