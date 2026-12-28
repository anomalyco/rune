//! In-place subtree splicing and node/Taffy reconciliation for virtual remount passes.

use std::cmp::Ordering;
use std::ops::Range;
use std::rc::Rc;

use super::*;

/// Compares two present slots in `tree`'s pre-order traversal (`SlotTopo` sibling order) without
/// assuming slot indices increase in pre-order.
pub(crate) fn cmp_preorder(tree: &types::TreeState, a: usize, b: usize) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let limit = tree.slot_cap();
    let depth = |mut s: usize| {
        let mut d = 0usize;
        while let Some(p) = tree.parent_of(s) {
            d += 1;
            if d > limit || p == s {
                break;
            }
            s = p;
        }
        d
    };
    let mut da = depth(a);
    let mut db = depth(b);
    let mut ca = a;
    let mut cb = b;
    while da > db {
        let Some(p) = tree.parent_of(ca) else { break };
        if p == cb {
            return Ordering::Greater;
        }
        ca = p;
        da -= 1;
    }
    while db > da {
        let Some(p) = tree.parent_of(cb) else { break };
        if p == ca {
            return Ordering::Less;
        }
        cb = p;
        db -= 1;
    }
    let mut up_steps = 0usize;
    while let (Some(pa), Some(pb)) = (tree.parent_of(ca), tree.parent_of(cb)) {
        if pa == pb {
            let mut fa = tree.next_sibling(ca);
            let mut fb = tree.next_sibling(cb);
            let mut sib_steps = 0usize;
            while fa.is_some() || fb.is_some() {
                if fa == Some(cb) {
                    return Ordering::Less;
                }
                if fb == Some(ca) {
                    return Ordering::Greater;
                }
                sib_steps += 1;
                if sib_steps > limit {
                    break;
                }
                fa = fa.and_then(|s| tree.next_sibling(s));
                fb = fb.and_then(|s| tree.next_sibling(s));
            }
            break;
        }
        up_steps += 1;
        if up_steps > limit || pa == ca || pb == cb {
            break;
        }
        ca = pa;
        cb = pb;
    }
    ca.cmp(&cb)
}

#[doc(hidden)] pub struct ListPlan {
    #[doc(hidden)] pub path: String,
    #[doc(hidden)] pub old_list_idx: usize,
    #[doc(hidden)] pub range: Range<usize>,
    #[doc(hidden)] pub grid_cols: usize,
    #[doc(hidden)] pub col_range: Range<usize>,
    #[doc(hidden)] pub grid_col_style: Option<(usize, f32, f32, f32, bool)>,
    #[doc(hidden)] pub pinned_headers: crate::el::virtual_list::PinnedHeaders,
    #[doc(hidden)] pub pinned_tops: crate::el::virtual_list::PinnedSlot<f32>,
    #[doc(hidden)] pub pad_start: f32,
    #[doc(hidden)] pub pad_end: f32,
    #[doc(hidden)] pub horizontal: bool,
    #[doc(hidden)] pub mounted_rows: HashMap<String, usize>,
    #[doc(hidden)] pub focused: Option<usize>,
    #[doc(hidden)] pub pinned: Vec<usize>,
    #[doc(hidden)] pub rows: Rc<crate::el::virtual_rows::RowSource>,
    #[doc(hidden)] pub list_group: Option<String>,
    #[doc(hidden)] pub inert: bool,
    #[doc(hidden)] pub selection_off: bool,
    #[doc(hidden)] pub freeze_while_selected: bool,
    #[doc(hidden)] pub in_secure: bool,
    #[doc(hidden)] pub quiet: Vec<bool>,
    #[doc(hidden)] pub built_rows: Vec<(usize, usize, El)>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub keep_flat: Option<(u64, memo_reuse::InheritedFlatten, Option<(Anim, Anim)>)>,
}

pub(super) fn build_indexed_row(
    rows: &crate::el::virtual_rows::RowSource,
    state: crate::states::StatesRef<'_>,
    path: &str,
    key: &str,
    i: usize,
    enclosing_region: Option<u64>,
    key_diagnostics: &mut crate::input::key_diagnostics::KeyDiagnostics,
) -> El {
    let tag = crate::memo::virtual_row_tag(path, key);
    let build_row = || crate::memo::in_virtual_row(tag, || rows.build_row(state, i));
    let mut row = match enclosing_region {
        Some(region_id) => crate::memo::in_retained_region(region_id, build_row),
        None => build_row(),
    }
    .key(key.to_owned());
    if crate::input::key_diagnostics::clean(&row) {
        return row;
    }
    let duplicates = crate::input::key_diagnostics::repair_at(&mut row, &format!("{path}/{key}"));
    key_diagnostics.record_duplicates(duplicates);
    row
}

/// Whether every present node in `root`'s subtree still owns a live slot in `taffy`, preventing
/// reuse of Taffy slots freed by an earlier aborted pass.
#[inline]
#[doc(hidden)] pub fn subtree_taffy_live(
    tree: &types::TreeState,
    taffy: &LayoutEngine,
    root: usize,
) -> bool {
    tree.is_present(root)
        && tree.walk_present_from(root).all(|s| {
            let n = tree.node(s);
            taffy.mounted_style(n.id.0, n.taffy).is_some()
        })
}

#[inline]
#[doc(hidden)] pub fn can_reuse_item(
    tree: &types::TreeState,
    taffy: &LayoutEngine,
    plan: &virtual_items::ItemsPlan,
    key: &str,
) -> bool {
    plan.mounted_items
        .get(key)
        .is_some_and(|&root| subtree_taffy_live(tree, taffy, root))
}

impl ListPlan {
    #[doc(hidden)] pub fn mounted_indices(&self) -> impl Iterator<Item = usize> + Clone + use<> {
        crate::el::virtual_list::VirtualList::mounted_indices_of(
            &self.pinned_headers,
            self.range.clone(),
            self.grid_cols,
            self.col_range.clone(),
        )
    }

    #[doc(hidden)] pub fn can_reuse_row(
        &self,
        tree: &types::TreeState,
        taffy: &LayoutEngine,
        key: &str,
        row_i: usize,
    ) -> bool {
        let Some(&rs) = self.mounted_rows.get(key) else { return false };
        if !subtree_taffy_live(tree, taffy, rs) {
            return false;
        }
        let node = tree.node(rs);
        if let Some(ppos) = self.pinned_headers.position(row_i) {
            let pinned_top = self.pinned_tops.as_slice()[ppos];
            !node.in_flow()
                && taffy.style(node.taffy).inset().top
                    == LengthPercentageAuto::length(pinned_top)
        } else {
            node.in_flow()
        }
    }
}

#[doc(hidden)] pub enum Plan {
    List(ListPlan),
    Items(virtual_items::ItemsPlan),
}

impl Plan {
    #[inline]
    #[doc(hidden)] pub fn old_idx(&self) -> usize {
        match self {
            Plan::List(p) => p.old_list_idx,
            Plan::Items(p) => p.old_idx,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn path(&self) -> &str {
        match self {
            Plan::List(p) => p.path.as_str(),
            Plan::Items(p) => p.path.as_str(),
        }
    }
}

#[doc(hidden)] pub struct EmitCtx<'a> {
    #[doc(hidden)] pub tree: &'a mut types::TreeState,
    #[doc(hidden)] pub delta: &'a mut types::CommitDelta,
    #[doc(hidden)] pub undo: &'a mut types::CommitUndo,
    #[doc(hidden)] pub committing: bool,
    #[doc(hidden)] pub empty_committed: &'a HashMap<u64, memo_reuse::FlattenedMemo>,
    #[doc(hidden)] pub foreground: Option<Color>,
    #[doc(hidden)] pub frozen_texts: Option<&'a selectable::freeze::FrozenMap>,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub virtuals: &'a HashMap<String, crate::el::virtual_list::VirtualList>,
    #[doc(hidden)] pub taffy: LayoutEngine,
    #[doc(hidden)] pub pending: Vec<memo_reuse::PendingFlat>,
    #[doc(hidden)] pub path_buf: String,
    #[doc(hidden)] pub boundary: Option<boundary::EmitBoundary>,
}

impl EmitCtx<'_> {
    #[inline]
    fn update_virtual_mount(&mut self, row_slot: usize, quiet: bool) {
        if self.tree.node(row_slot).virtual_mount() != quiet {
            self.tree.record_node_mutation(row_slot, self.undo, Some(self.delta));
            self.tree.node_mut(row_slot).set_virtual_mount(quiet);
        }
    }

    fn flatten_child(
        &mut self,
        el: El,
        parent_slot: usize,
        pos: usize,
        motion: Spring,
        in_row: RowLayout,
        parent_row: bool,
    ) -> (SlotId, bool) {
        self.path_buf.clear();
        self.path_buf.push_str(&self.tree.node(parent_slot).path);
        let mut memo_ctx = memo_reuse::MemoFlattenCtx {
            committing: self.committing,
            committed: self.empty_committed,
            committed_lists: self.empty_committed,
            committed_siblings: None,
            parked: None,
            retained: None,
            pending: std::mem::take(&mut self.pending),
            foreground: self.foreground,
            live_clock: None,
            lands: false,
            missed_virtual_memo: false,
            frozen_texts: self.frozen_texts,
            frozen_applied: 0,
            reused_count: 0,
            scope_parent: Some(parent_slot),
        };
        let res = flatten::flatten_with_buf(
            el,
            flatten::Place::child(parent_slot, pos, motion, in_row, parent_row),
            &mut flatten::FlattenTarget {
                path_buf: &mut self.path_buf,
                taffy: &mut self.taffy,
                tree: self.tree,
                delta: self.delta,
                undo: self.undo,
                scale: self.scale,
                memo_ctx: &mut memo_ctx,
            },
        );
        self.pending = memo_ctx.pending;
        res
    }

    fn sync_container(
        &mut self,
        container_slot: usize,
        id: NodeId,
        expected_taffy: SlotId,
        style: CompactStyle,
        child_slots: &[SlotId],
        children_dirty: bool,
    ) -> bool {
        debug_assert_eq!(expected_taffy.0 as usize, container_slot);
        let child_mark = self.taffy.begin_children();
        for &s in child_slots {
            super::super::flatten::push_layout_slot(self.tree, &mut self.taffy, s);
        }
        let (slot, dirty) = self.taffy.sync_node_hinted(
            id.0,
            Some(expected_taffy),
            container_slot as u32,
            style,
            None,
            false,
            child_mark,
            children_dirty,
        );
        debug_assert_eq!(slot, expected_taffy);
        if dirty {
            let stop_at = self
                .boundary
                .as_ref()
                .filter(|b| b.blocker.is_none())
                .map(|b| b.scroll_idx);
            let tree = &*self.tree;
            if let Some(boundary_idx) = stop_at {
                let mut cur = tree.parent_of(container_slot);
                let mut steps = 0usize;
                let limit = tree.slot_cap();
                self.taffy.mark_dirty_and_ancestors(
                    expected_taffy,
                    std::iter::from_fn(|| {
                        let p = cur?;
                        steps += 1;
                        if steps > limit {
                            cur = None;
                            return None;
                        }
                        if p == boundary_idx {
                            cur = None;
                        } else {
                            cur = tree.parent_of(p);
                        }
                        Some(tree.node(p).taffy)
                    }),
                );
            } else {
                self.taffy.mark_dirty_and_ancestors(
                    expected_taffy,
                    std::iter::successors(tree.parent_of(container_slot), |&p| tree.parent_of(p))
                        .map(|p| tree.node(p).taffy),
                );
            }
        }
        dirty
    }

    fn apply_list_plan(&mut self, plan: ListPlan, dirty_plans: &[usize]) -> bool {
        let list_slot = plan.old_list_idx;
        let (list_id, list_taffy, list_motion, list_in_row) = {
            let n = self.tree.node(list_slot);
            (n.id, n.taffy, self.tree.tables.node_motion(n), n.in_row())
        };
        let mut list_style = self.taffy.style(list_taffy).clone();
        if plan.horizontal {
            list_style.set_pad_left(plan.pad_start);
            list_style.set_pad_right(plan.pad_end);
        } else {
            list_style.set_pad_top(plan.pad_start);
            list_style.set_pad_bottom(plan.pad_end);
            if let Some((cols, cell_w, pad_l, pad_r, update_tracks)) = plan.grid_col_style {
                if update_tracks
                    && (cfg!(feature = "hot") || crate::el::used::virtual_grid_used())
                    && cell_w > 0.0
                {
                    let tracks = vec![(cell_w, 0.0); cols.max(1)];
                    list_style.set_grid_columns(&tracks);
                }
                list_style.set_pad_left(pad_l);
                list_style.set_pad_right(pad_r);
            }
        }
        let parent_row = matches!(list_style.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse);

        let mounted_iter = plan.mounted_indices();
        let cap = mounted_iter.size_hint().0;
        let mut row_taffy_slots = Vec::with_capacity(cap);
        let mut new_row_slots = Vec::with_capacity(cap);
        let mut any_row_dirty = false;
        let no_built_rows = plan.built_rows.is_empty();
        let mut built_iter = plan.built_rows.into_iter().peekable();
        let keys = &self.virtuals[&plan.path].keys;
        for (pos, row_i) in mounted_iter.enumerate() {
            if built_iter.peek().is_some_and(|(p, _, _)| *p == pos) {
                let (_, _, row_el) = built_iter.next().unwrap();
                let (kid_slot, kid_dirty) =
                    self.flatten_child(row_el, list_slot, pos, list_motion, list_in_row, parent_row);
                row_taffy_slots.push(kid_slot);
                new_row_slots.push(kid_slot.0 as usize);
                any_row_dirty |= kid_dirty;
            } else {
                let rs = plan.mounted_rows[keys[row_i].as_str()];
                self.update_virtual_mount(rs, plan.quiet[pos]);
                if !dirty_plans.is_empty()
                    && dirty_plans.iter().any(|&ps| self.tree.contains_descendant(rs, ps))
                {
                    any_row_dirty = true;
                }
                row_taffy_slots.push(self.tree.node(rs).taffy);
                new_row_slots.push(rs);
            }
        }
        self.tree.replace_children(list_slot, &new_row_slots, self.undo, self.delta);
        let dirty = self.sync_container(list_slot, list_id, list_taffy, list_style, &row_taffy_slots, any_row_dirty);
        if no_built_rows
            && !any_row_dirty
            && let Some((flat_id, inherited, hover_within)) = plan.keep_flat
        {
            self.pending.push(memo_reuse::PendingFlat {
                target: memo_reuse::FlatTarget::List(flat_id),
                root_slot: list_slot,
                sibling_roots: rune_core::SmallVec::new(),
                node_count: self.tree.walk_present_from(list_slot).count(),
                inherited,
                hover_within,
            });
        }
        dirty
    }

    fn apply_items_plan(&mut self, plan: virtual_items::ItemsPlan, dirty_plans: &[usize]) -> bool {
        let container_slot = plan.old_idx;
        let (container_id, container_taffy, container_motion, container_in_row) = {
            let n = self.tree.node(container_slot);
            (n.id, n.taffy, self.tree.tables.node_motion(n), n.in_row())
        };
        let container_style = self.taffy.style(container_taffy).clone();
        let parent_row = matches!(container_style.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse);

        let mut item_taffy_slots = Vec::with_capacity(plan.next_mounted.len());
        let mut new_item_slots = Vec::with_capacity(plan.next_mounted.len());
        let mut any_item_dirty = false;
        let mut built_iter = plan.built_items.into_iter().peekable();
        for (pos, key) in plan.next_mounted.iter().enumerate() {
            if built_iter.peek().is_some_and(|(p, _)| *p == pos) {
                let (_, item_el) = built_iter.next().unwrap();
                let (kid_slot, kid_dirty) =
                    self.flatten_child(item_el, container_slot, pos, container_motion, container_in_row, parent_row);
                item_taffy_slots.push(kid_slot);
                new_item_slots.push(kid_slot.0 as usize);
                any_item_dirty |= kid_dirty;
            } else {
                let rs = plan.mounted_items[key];
                self.update_virtual_mount(rs, false);
                if !dirty_plans.is_empty()
                    && dirty_plans.iter().any(|&ps| self.tree.contains_descendant(rs, ps))
                {
                    any_item_dirty = true;
                }
                item_taffy_slots.push(self.tree.node(rs).taffy);
                new_item_slots.push(rs);
            }
        }
        self.tree.replace_children(container_slot, &new_item_slots, self.undo, self.delta);
        self.sync_container(container_slot, container_id, container_taffy, container_style, &item_taffy_slots, any_item_dirty)
    }

    /// Applies pre-order-sorted `plans` bottom-up (innermost nested lists first) directly in place
    /// on `self.tree` inside an active `LayoutStore::begin_partial_commit`. Staying rows remain
    /// mounted untouched except for `virtual_mount(quiet)` updates; outgoing slots are removed by
    /// the caller after all plans complete.
    #[doc(hidden)] pub fn apply_plans(&mut self, plans: Vec<Plan>) {
        let mut dirty_plans: rune_core::SmallVec<usize, 4> = rune_core::SmallVec::new();
        for plan in plans.into_iter().rev() {
            let slot = plan.old_idx();
            let dirty = match plan {
                Plan::List(p) => self.apply_list_plan(p, &dirty_plans),
                Plan::Items(p) => self.apply_items_plan(p, &dirty_plans),
            };
            if dirty {
                dirty_plans.push(slot);
            }
        }
    }
}

/// Verifies every staying uniform `virtual_grid` cell has height `hb`, zero definite vertical
/// margins, and row-to-row `local.y` track spacing matching `f32::from_bits(hb) + v.gap`.
#[doc(hidden)] pub fn staying_grid_rows_match_uniform(
    tree: &types::TreeState,
    layout: &LayoutEngine,
    geom: types::NodeGeom<'_>,
    v: &crate::el::virtual_list::VirtualList,
    plan: &ListPlan,
    hb: u32,
) -> bool {
    let stride = f32::from_bits(hb) + v.gap_val();
    let cols = v.grid_cols.max(1);
    let zero_len = |raw: CompactLength| {
        raw.tag() == CompactLength::LENGTH_TAG && raw.value() == 0.0
    };
    let mut prev_row_y: Option<(usize, f32)> = None;
    for row_i in plan.mounted_indices() {
        let Some(&rs) = plan.mounted_rows.get(v.keys[row_i].as_str()) else { continue };
        let m = layout.style(tree.node(rs).taffy).margin();
        let rl = geom.local_tree(tree, rs);
        if rl.h.to_bits() != hb || !zero_len(m.top.into_raw()) || !zero_len(m.bottom.into_raw()) {
            return false;
        }
        let (gr, y) = (row_i / cols, rl.y);
        if let Some((pr, py)) = prev_row_y {
            if (y - (py + gr.saturating_sub(pr) as f32 * stride)).abs() > 0.5 {
                return false;
            }
        } else {
            prev_row_y = Some((gr, y));
        }
    }
    true
}
