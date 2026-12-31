//! Checking one dirty [`RetainedRegion`](crate::RetainedRegion) for an isolated splice: its
//! host container is still mounted under an unbroken parent chain, holds no host-level
//! blockers (focus, IME, scrolling, growth, sticky positioning, virtual lists, text,
//! portals, extra static children, or `on_path`), contains no nested regions or interior
//! blockers (unfocused/secure inputs, IME cursors, portals, anchored overlays, matched geometry,
//! or unscrolled virtual lists relying on an exterior scrollport — a single surviving focused
//! non-secure input or non-input control without virtual lists, interior scroll viewports, sticky
//! headers, growth stacks, scrolled virtual lists, and `virtual_items` are spliceable), and
//! overlaps no other plan.
use std::cell::RefCell;

use super::eligibility::{
    exiting_blocks_region, has_interior_scrollport, node_base_spliceable,
    node_has_external_layout_dep, node_input_eligible, node_subtree_spliceable, path_eq_or_under,
};
use super::*;
use crate::runtime::commit::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, clear_shrink_set, rest_slot, set_cap_bytes, take_slot,
    trim_slot, vec_cap_bytes,
};
use crate::runtime::rest::shrink_clear;

#[derive(Default)]
pub(super) struct RetainedSpliceScratch {
    pub(super) dirty_ids: HashSet<u64>,
    pub(super) extra_shader_reads: Vec<u64>,
    pub(super) extra_layout_reads: layout_read::LayoutReads,
    pub(super) dirty_slots: Vec<usize>,
    pub(super) interior_slots: Vec<usize>,
    pub(super) inline_undo_ids: Vec<(usize, NodeId, Option<MRect>)>,
    pub(super) spine_nodes: Vec<(usize, MRect, [f32; 4])>,
    pub(super) spine_siblings: Vec<(usize, MRect, [f32; 4])>,
    pub(super) old_scratch: types::OldTreeScratch,
}

impl ScratchBuf for RetainedSpliceScratch {
    #[inline]
    fn clear(&mut self) {
        self.dirty_ids.clear();
        self.extra_shader_reads.clear();
        self.extra_layout_reads.clear();
        self.dirty_slots.clear();
        self.interior_slots.clear();
        self.inline_undo_ids.clear();
        self.spine_nodes.clear();
        self.spine_siblings.clear();
    }
    fn cap(&mut self) {
        clear_shrink_set(&mut self.dirty_ids, 64);
        shrink_clear(&mut self.extra_shader_reads, 64);
        shrink_clear(&mut self.extra_layout_reads, 64);
        shrink_clear(&mut self.dirty_slots, 128);
        shrink_clear(&mut self.interior_slots, 128);
        shrink_clear(&mut self.inline_undo_ids, 16);
        shrink_clear(&mut self.spine_nodes, 128);
        shrink_clear(&mut self.spine_siblings, super::MAX_CHECKED_SIBLINGS);
        self.old_scratch.trim();
    }
    fn trim(&mut self) {
        clear_shrink_set(&mut self.dirty_ids, 16);
        shrink_clear(&mut self.extra_shader_reads, 16);
        shrink_clear(&mut self.extra_layout_reads, 16);
        shrink_clear(&mut self.dirty_slots, 32);
        shrink_clear(&mut self.interior_slots, 32);
        shrink_clear(&mut self.inline_undo_ids, 8);
        shrink_clear(&mut self.spine_nodes, 32);
        shrink_clear(&mut self.spine_siblings, 32);
        self.old_scratch.trim();
    }
    #[inline]
    fn retained_bytes(&self) -> usize {
        set_cap_bytes(&self.dirty_ids)
            .saturating_add(vec_cap_bytes(&self.extra_shader_reads))
            .saturating_add(vec_cap_bytes(&self.extra_layout_reads))
            .saturating_add(vec_cap_bytes(&self.dirty_slots))
            .saturating_add(vec_cap_bytes(&self.interior_slots))
            .saturating_add(vec_cap_bytes(&self.inline_undo_ids))
            .saturating_add(vec_cap_bytes(&self.spine_nodes))
            .saturating_add(vec_cap_bytes(&self.spine_siblings))
            .saturating_add(self.old_scratch.heap_bytes())
    }
}

rune_core::tls::thread_local! {
    static RETAINED_SPLICE_SCRATCH: RefCell<ScratchSlot<RetainedSpliceScratch>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_retained_splice_scratch() { rest_slot(&RETAINED_SPLICE_SCRATCH); }
fn trim_retained_splice_scratch() { trim_slot(&RETAINED_SPLICE_SCRATCH); }

#[inline]
pub(super) fn take_retained_splice_scratch() -> ScratchGuard<RetainedSpliceScratch> {
    take_slot(&RETAINED_SPLICE_SCRATCH, rest_retained_splice_scratch, trim_retained_splice_scratch)
}

impl Measurement<'_> {
    #[inline]
    pub(super) fn splice_fallback(
        &mut self,
        reason: crate::memo::retained::RetainedFallbackReason,
    ) -> super::SpliceOutcome {
        self.retained.note_fallback(reason);
        self.recycle_all_scratch();
        super::SpliceOutcome::Fallback
    }
}

#[inline]
fn has_return_to(n: &Node) -> bool {
    n.cold
        .get()
        .and_then(|c| c.focus.get())
        .is_some_and(|f| f.return_to.is_some())
}

/// Whether `slot` and every ancestor strictly inside `container_slot` carry a non-empty explicit
/// key so unkeyed positional segments (`#<index>`) cannot alias a replacement.
#[inline]
fn has_explicit_key_chain(tree: &types::TreeState, container_slot: usize, slot: usize) -> bool {
    if slot == container_slot || !tree.is_alive(slot) {
        return false;
    }
    let mut cur = slot;
    let mut limit = tree.live_len();
    while cur != container_slot {
        if limit == 0 {
            return false;
        }
        let Some(n) = tree.get_node(cur) else {
            return false;
        };
        if n.key.as_deref().is_none_or(str::is_empty) {
            return false;
        }
        let Some(parent) = n.parent() else {
            return false;
        };
        if parent == cur {
            return false;
        }
        cur = parent;
        limit -= 1;
    }
    true
}

/// Whether `slot` is an item of a `focus_follows()` group whose post-commit `sync_follows` pass
/// can redirect focus to a selected sibling.
#[inline]
fn in_focus_follows_group(tree: &types::TreeState, slot: usize, web_focus: bool) -> bool {
    input::focus::query::node_focus_group_tree(tree, slot, web_focus)
        .is_some_and(|g| tree.node(g).focus.follows == crate::el::FocusFollows::Always)
}

#[inline]
fn focused_control_node_eligible(n: &Node, web_focus: bool) -> bool {
    n.input.is_none()
        && !n.hidden()
        && !n.inert()
        && !n.is_secure()
        && !n.in_secure()
        && n.vis.opacity > 0.0
        && n.native_view.is_none()
        && !n.focus.caret_browsing
        && crate::runtime::selection::links::link_count(n) == 0
        && input::focus::node_takes_focus(n, web_focus)
}

/// Snapshot of a single focused non-input control inside a dirty `RetainedRegion` whose identity,
/// role, focus-group metadata, and solved focusability must survive the splice; otherwise the
/// commit falls back with [`RetainedFallbackReason::FocusOrIme`] so ordinary focus repair runs.
pub(super) struct ExpectedFocusedControl {
    path: String,
    id: NodeId,
    key: types::NodeKey,
    role: &'static str,
    selected: bool,
    follows: crate::el::FocusFollows,
    group_opt_out: bool,
    new_slot: Option<usize>,
}

impl ExpectedFocusedControl {
    fn capture(n: &Node) -> Self {
        Self {
            path: n.path.to_string(),
            id: n.id,
            key: n.key.clone(),
            role: n.role(),
            selected: n.focus.selected,
            follows: n.focus.follows,
            group_opt_out: n.focus.group_opt_out,
            new_slot: None,
        }
    }

    fn match_flattened(
        &mut self,
        tree: &types::TreeState,
        container_slot: usize,
        web_focus: bool,
    ) -> bool {
        self.new_slot = None;
        if tree.get_node(container_slot).is_some_and(has_return_to) {
            return false;
        }
        let mut matched: Option<usize> = None;
        for slot in tree.walk_present_from(container_slot).skip(1) {
            let n = tree.node(slot);
            if n.virtual_list() || n.virtual_items() || has_return_to(n) {
                return false;
            }
            if n.path.as_str() != self.path.as_str() {
                continue;
            }
            if matched.is_some()
                || !has_explicit_key_chain(tree, container_slot, slot)
                || n.key.as_deref() != self.key.as_deref()
                || n.role() != self.role
                || n.focus.selected != self.selected
                || n.focus.follows != self.follows
                || n.focus.group_opt_out != self.group_opt_out
                || !focused_control_node_eligible(n, web_focus)
                || in_focus_follows_group(tree, slot, web_focus)
            {
                return false;
            }
            matched = Some(slot);
        }
        self.new_slot = matched;
        matched.is_some()
    }
}

impl SplicePlan {
    #[inline]
    pub(super) fn virtual_focus_blocker(&self, child: &El) -> Option<RetainedFallbackReason> {
        (self.expected_focused_control.is_some()
            && child.flags.has(crate::el::ElFlags::HAS_VIRTUAL))
        .then_some(RetainedFallbackReason::FocusOrIme)
    }

    /// Re-checks newly flattened descendants (including `bind_path` injections) and confirms any
    /// expected focused non-input control survived at its original path, key, and role.
    pub(super) fn verify_flattened(
        &mut self,
        tree: &types::TreeState,
        retained: &crate::memo::retained::RetainedRegistry,
        web_focus: bool,
        can_subtree: &mut bool,
    ) -> Option<RetainedFallbackReason> {
        let container_slot = self.container_slot;
        let has_focus =
            self.expected_focused_input.is_some() || self.expected_focused_control.is_some();
        let mut unsupported = false;
        for slot in tree.walk_present_from(container_slot).skip(1) {
            let n = tree.node(slot);
            let unwindowed_virtual = (n.virtual_list() || n.virtual_items())
                && !self.windowed_virtuals.iter().any(|p| p == n.path.as_str());
            let missing_scrollport =
                n.virtual_list() && !has_interior_scrollport(tree, container_slot, slot);
            if !node_subtree_spliceable(n, self.expected_focused_input.as_deref())
                || unwindowed_virtual
                || missing_scrollport
                || n.text().is_some_and(|t| t.redacted)
                || retained.path_to_id.contains_key(n.path.as_str())
            {
                if n.input.is_some()
                    || n.ime_cursor()
                    || (has_focus
                        && (n.handlers.get().is_some_and(|h| h.modal.is_some())
                            || n.virtual_list()
                            || n.virtual_items()))
                {
                    return Some(RetainedFallbackReason::FocusOrIme);
                }
                if retained.path_to_id.contains_key(n.path.as_str()) {
                    return Some(RetainedFallbackReason::NestedRetained);
                }
                if has_focus {
                    unsupported = true;
                    continue;
                }
                return Some(RetainedFallbackReason::UnsupportedSubtree);
            }
            if *can_subtree
                && (node_has_external_layout_dep(n)
                    || n.text_spec().is_some_and(|t| {
                        t.cold.trailing_last_line.is_some() || t.cold.ellipsis_el.is_some() || inline::has_auto_line_widgets(t)
                    }))
            {
                *can_subtree = false;
            }
        }
        if let Some(expected) = self.expected_focused_control.as_mut()
            && !expected.match_flattened(tree, container_slot, web_focus)
        {
            return Some(RetainedFallbackReason::FocusOrIme);
        }
        unsupported.then_some(RetainedFallbackReason::UnsupportedSubtree)
    }
}

impl Measurement<'_> {
    pub(super) fn focused_controls_survived(
        &self,
        plans: &[SplicePlan],
        geom: types::NodeGeom<'_>,
    ) -> bool {
        let tree: &types::TreeState = &self.tree;
        plans.iter().all(|plan| {
            let Some(expected) = plan.expected_focused_control.as_ref() else {
                return true;
            };
            let Some(slot) = expected.new_slot else {
                return false;
            };
            if !tree.is_present(slot) {
                return false;
            }
            let n = tree.node(slot);
            n.id == expected.id
                && n.path.as_str() == expected.path.as_str()
                && input::focus::node_takes_focus(n, self.defaults.web_focus)
                && input::focus::node_sized_tree(tree, geom, slot)
                && input::focus::node_visible_tree(tree, slot)
                && !input::focus::ancestor_disabled_tree(tree, slot)
                && !in_focus_follows_group(tree, slot, self.defaults.web_focus)
        })
    }

    /// The splice plan for mounted region `region_id` against the last commit's tree and the
    /// `plans` already made, or why the whole commit falls back to a full rebuild.
    #[doc(hidden)]
    pub fn plan_splice(
        &self,
        region_id: u64,
        plans: &[SplicePlan],
    ) -> Result<SplicePlan, RetainedFallbackReason> {
        let tree: &types::TreeState = &self.tree;
        let Some(root_slot) = tree.root_slot() else {
            return Err(RetainedFallbackReason::ParentMissing);
        };
        let Some(entry) = self.retained.mounted.get(&region_id) else {
            return Err(RetainedFallbackReason::ParentMissing);
        };
        if entry.duplicate_in_pass {
            return Err(RetainedFallbackReason::DuplicateRegion);
        }
        if entry.had_static_children || entry.had_on_path {
            return Err(RetainedFallbackReason::UnsupportedSubtree);
        }
        let Some(&node_id) = tree.path_ids.get(entry.path.as_str()) else {
            return Err(RetainedFallbackReason::ParentMissing);
        };
        let Some(container_slot) = tree.node_index.get(&node_id) else {
            return Err(RetainedFallbackReason::ParentMissing);
        };
        if container_slot == root_slot || !tree.is_present(container_slot) {
            return Err(if container_slot != root_slot && tree.is_exiting(container_slot) {
                RetainedFallbackReason::ExitingNodesActive
            } else {
                RetainedFallbackReason::ParentMissing
            });
        }
        let container = tree.node(container_slot);
        if container.id != node_id || container.path != entry.path {
            return Err(RetainedFallbackReason::ParentMissing);
        }
        // Verify unbroken parent chain up to `root_slot` and whether any ancestor blocks focus.
        let mut container_input_blocked = container.is_secure()
            || container.in_secure()
            || container.inert()
            || container.focus.disabled
            || container.hidden();
        let mut cur = container_slot;
        let mut limit = tree.live_len();
        while cur != root_slot {
            let Some(p) = (limit > 0).then(|| tree.node(cur).parent()).flatten() else {
                return Err(RetainedFallbackReason::ParentMissing);
            };
            if p == cur || !tree.is_present(p) {
                return Err(if p != cur && tree.is_exiting(p) {
                    RetainedFallbackReason::ExitingNodesActive
                } else {
                    RetainedFallbackReason::ParentMissing
                });
            }
            let pn = tree.node(p);
            container_input_blocked |=
                pn.is_secure() || pn.in_secure() || pn.inert() || pn.focus.disabled || pn.hidden();
            cur = p;
            limit -= 1;
        }
        if tree.has_exiting() && exiting_blocks_region(tree, container_slot, &entry.path) {
            return Err(RetainedFallbackReason::ExitingNodesActive);
        }
        let direct_in_growth = container.in_row() == RowLayout::Free
            && container.parent().is_some_and(|p| tree.node(p).growth.is_some());
        if direct_in_growth
            || container.hidden()
            || container.scroll.is_some()
            || container.growth.is_some()
            || container.sticky.is_some()
            || container.virtual_list()
            || container.virtual_items()
            || container.has_portal_state()
            || container.text().is_some()
            || container.input.is_some()
            || container.is_secure()
            || !relayout::reusable(container)
        {
            return Err(RetainedFallbackReason::UnsupportedSubtree);
        }
        if self
            .virtual_inputs
            .keys()
            .any(|p| path_eq_or_under(p, &entry.path))
            || self
                .virtual_focus
                .as_deref()
                .is_some_and(|vf| path_eq_or_under(&vf.path, &entry.path))
        {
            return Err(RetainedFallbackReason::FocusOrIme);
        }
        let focused_in_region = self
            .focused
            .filter(|f| path_eq_or_under(f, &entry.path));
        if focused_in_region == Some(entry.path.as_str()) {
            return Err(RetainedFallbackReason::FocusOrIme);
        }
        let old_interior: Vec<usize> = tree.walk_present_from(container_slot).skip(1).collect();
        let prev_g = self.prev_geom(self.layout);
        let mut old_focused_input: Option<String> = None;
        let mut old_focused_control: Option<ExpectedFocusedControl> = None;
        let mut region_has_virtual = false;
        let mut region_has_return_to = has_return_to(container);
        for &slot in &old_interior {
            let n = tree.node(slot);
            if self.retained.path_to_id.contains_key(n.path.as_str()) {
                return Err(RetainedFallbackReason::NestedRetained);
            }
            if !node_base_spliceable(n) {
                let reason = if n.input.is_some()
                    || n.ime_cursor()
                    || (focused_in_region.is_some()
                        && n.handlers.get().is_some_and(|h| h.modal.is_some()))
                {
                    RetainedFallbackReason::FocusOrIme
                } else {
                    RetainedFallbackReason::UnsupportedSubtree
                };
                return Err(reason);
            }
            if has_return_to(n) {
                region_has_return_to = true;
            }
            if n.input.is_some() {
                if container_input_blocked
                    || !node_input_eligible(n)
                    || focused_in_region != Some(n.path.as_str())
                    || old_focused_input.is_some()
                    || old_focused_control.is_some()
                {
                    return Err(RetainedFallbackReason::FocusOrIme);
                }
                let mut anc = n.parent();
                while let Some(p) = anc {
                    if p == container_slot {
                        break;
                    }
                    let pn = tree.node(p);
                    if pn.is_secure()
                        || pn.in_secure()
                        || pn.inert()
                        || pn.focus.disabled
                        || pn.hidden()
                    {
                        return Err(RetainedFallbackReason::FocusOrIme);
                    }
                    anc = pn.parent();
                }
                old_focused_input = Some(n.path.to_string());
            } else if focused_in_region == Some(n.path.as_str()) {
                if container_input_blocked
                    || old_focused_input.is_some()
                    || old_focused_control.is_some()
                    || n.id == NodeId(0)
                    || !has_explicit_key_chain(tree, container_slot, slot)
                    || !focused_control_node_eligible(n, self.defaults.web_focus)
                    || !input::focus::node_sized_tree(tree, prev_g, slot)
                    || !input::focus::node_visible_tree(tree, slot)
                    || input::focus::ancestor_disabled_tree(tree, slot)
                    || in_focus_follows_group(tree, slot, self.defaults.web_focus)
                {
                    return Err(RetainedFallbackReason::FocusOrIme);
                }
                old_focused_control = Some(ExpectedFocusedControl::capture(n));
            }
            if n.virtual_items() {
                region_has_virtual = true;
            }
            if n.virtual_list() {
                region_has_virtual = true;
                let interior_scroll = has_interior_scrollport(tree, container_slot, slot)
                    && self.virtuals.get(n.path.as_str()).is_some_and(|v| {
                        v.scroll_path != entry.path
                            && path_eq_or_under(&v.scroll_path, &entry.path)
                    });
                if !interior_scroll {
                    return Err(if focused_in_region.is_some() {
                        RetainedFallbackReason::FocusOrIme
                    } else {
                        RetainedFallbackReason::UnsupportedSubtree
                    });
                }
            }
        }
        let has_focused_input = old_focused_input.is_some();
        let has_focused_control = old_focused_control.is_some();
        if (focused_in_region.is_some() && !has_focused_input && !has_focused_control)
            || ((has_focused_input || has_focused_control) && region_has_virtual)
            || (has_focused_control && region_has_return_to)
        {
            return Err(RetainedFallbackReason::FocusOrIme);
        }
        if plans.iter().any(|p| {
            tree.contains_descendant(p.container_slot, container_slot)
                || tree.contains_descendant(container_slot, p.container_slot)
        }) {
            return Err(RetainedFallbackReason::NestedRetained);
        }
        let old_local = prev_g.local_tree(tree, container_slot);
        let old_target = prev_g.target_tree(tree, container_slot);
        #[cfg(debug_assertions)]
        let old_inset = prev_g.inset(container);
        Ok(SplicePlan {
            id: region_id,
            path: entry.path.clone(),
            container_slot,
            old_interior,
            old_local,
            old_target,
            #[cfg(debug_assertions)]
            old_inset,
            dirty: false,
            provided: entry.provided.clone(),
            builder: entry.builder.clone(),
            child: None,
            region_reads: crate::memo::RetainedRegionReads::NONE,
            prev_keyboard_shift: entry.region_reads.keyboard_shift,
            expected_focused_input: old_focused_input,
            expected_focused_control: old_focused_control,
            windowed_virtuals: Vec::new(),
            #[cfg(debug_assertions)]
            snapshot: Vec::new(),
        })
    }
}
