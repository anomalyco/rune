//! Subtree splicing and node/Taffy emission for virtual remount passes.

use std::ops::Range;
use std::rc::Rc;

use super::*;

#[doc(hidden)] pub struct ListPlan {
    #[doc(hidden)] pub path: String,
    #[doc(hidden)] pub old_list_idx: usize,
    #[doc(hidden)] pub list_subtree_end: usize,
    #[doc(hidden)] pub range: Range<usize>,
    #[doc(hidden)] pub grid_cols: usize,
    #[doc(hidden)] pub col_range: Range<usize>,
    #[doc(hidden)] pub grid_col_style: Option<(usize, f32, f32, f32, bool)>,
    #[doc(hidden)] pub pinned_headers: crate::el::virtual_list::PinnedHeaders,
    #[doc(hidden)] pub pinned_tops: crate::el::virtual_list::PinnedSlot<f32>,
    #[doc(hidden)] pub pad_start: f32,
    #[doc(hidden)] pub pad_end: f32,
    #[doc(hidden)] pub horizontal: bool,
    #[doc(hidden)] pub mounted_rows: HashMap<String, (usize, usize)>,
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

/// Whether every node in `range` still owns a live slot in `taffy`, preventing reuse of
/// Taffy slots freed by an earlier aborted remount pass's `finish_flatten()`.
#[inline]
#[doc(hidden)] pub fn subtree_taffy_live(nodes: &[Node], taffy: &LayoutEngine, range: Range<usize>) -> bool {
    nodes[range].iter().all(|n| taffy.mounted_style(n.id.0, n.taffy).is_some())
}

#[inline]
#[doc(hidden)] pub fn can_reuse_item(
    nodes: &[Node],
    taffy: &LayoutEngine,
    plan: &virtual_items::ItemsPlan,
    key: &str,
) -> bool {
    plan.mounted_items
        .get(key)
        .is_some_and(|&(rs, re)| subtree_taffy_live(nodes, taffy, rs..re))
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

    #[doc(hidden)] pub fn can_reuse_row(&self, nodes: &[Node], taffy: &LayoutEngine, key: &str, row_i: usize) -> bool {
        let Some(&(rs, re)) = self.mounted_rows.get(key) else { return false };
        if !subtree_taffy_live(nodes, taffy, rs..re) {
            return false;
        }
        if let Some(ppos) = self.pinned_headers.position(row_i) {
            let pinned_top = self.pinned_tops.as_slice()[ppos];
            !nodes[rs].in_flow()
                && taffy.style(nodes[rs].taffy).inset().top
                    == LengthPercentageAuto::length(pinned_top)
        } else {
            nodes[rs].in_flow()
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

impl Node {
    #[inline]
    #[doc(hidden)] pub fn take_moved(slot: &mut Self) -> Self {
        Self::take_moved_inner(slot, true)
    }

    #[inline]
    #[doc(hidden)] pub fn take_moved_inner(slot: &mut Self, check_secure: bool) -> Self {
        debug_assert!(
            !slot.has_table_overflow(),
            "Node::take_moved must not replace a table-overflow slot with moved_stub"
        );
        debug_assert!(
            check_secure || !slot.is_secure(),
            "Node::take_moved_inner(slot, false) called on a secure node"
        );
        let stub = Self::moved_stub(slot);
        let mut n = std::mem::replace(slot, stub);
        if check_secure && n.is_secure() {
            n.set_text_layout(None);
            n.set_elided(None);
            n.clear_tabular_layout();
            n.clear_run_layout();
        } else if let Some(rare) = n.cold.get().and_then(|c| c.rare.get()) {
            let clear_tab =
                rare.tabular_layout.is_some() && !n.text().is_some_and(|t| t.cold.live.is_some());
            let clear_run = rare.run_layout.is_some();
            if clear_tab || clear_run {
                let rare_mut = n.cold_mut().rare_mut();
                if clear_tab {
                    rare_mut.tabular_layout = None;
                }
                if clear_run {
                    rare_mut.run_layout = None;
                }
            }
        }
        n.clear_commit_marks();
        n
    }

    /// Clones a reusable slot carrying a rare table-overflow payload without replacing it with
    /// `moved_stub`, preserving non-secure `text_layout`, `elided`, and `epoch` for `PaintKeep`.
    #[doc(hidden)] pub fn clone_moved(slot: &Self) -> Self {
        let mut n = slot.clone();
        if n.is_secure() {
            n.set_text_layout(None);
            n.set_elided(None);
            n.clear_tabular_layout();
        } else if !n.text().is_some_and(|t| t.cold.live.is_some()) {
            n.clear_tabular_layout();
        }
        n.clear_commit_marks();
        n.clear_run_layout();
        n
    }
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn move_slice(
    old_nodes: &mut [Node],
    range: Range<usize>,
    nodes: &mut Vec<Node>,
    old_to_new: &mut [u32],
    taffy: &mut LayoutEngine,
    reused: &mut Vec<memo_reuse::ReusedSpan>,
    root_virtual_mount: Option<bool>,
    mut boundary: Option<&mut boundary::EmitBoundary>,
) {
    if range.is_empty() {
        return;
    }
    let start = range.start;
    let len = range.len();
    let new_start = nodes.len();
    let mut has_input = false;
    for (k, old_idx) in range.enumerate() {
        let new_idx = new_start + k;
        old_to_new[old_idx] = new_idx as u32;
        let slot = &mut old_nodes[old_idx];
        taffy.reuse_slot(slot.taffy, new_idx as u32);
        let old_parent = slot.parent();
        let virtual_mount = if k == 0 { root_virtual_mount.unwrap_or(false) } else { false };
        let n = if slot.input.is_some() {
            has_input = true;
            let keep_paragraphs = matches!(slot.text_layout(), Some(TextLayout::Paragraphs(_)));
            let mut copy = slot.clone();
            if !keep_paragraphs {
                copy.set_text_layout(None);
            }
            copy.set_elided(None);
            copy.clear_tabular_layout();
            copy.epoch = crate::runtime::paint::state::next_epoch();
            copy.clear_commit_marks();
            copy.set_scale_track(false);
            copy.set_group_fade(false);
            copy.set_virtual_mount(virtual_mount);
            copy.set_parent(old_parent.map(|p| old_to_new[p] as usize));
            copy.geom_flags = types::NodeGeomFlags::ZERO;
            copy.clear_run_layout();
            copy
        } else {
            let mut n = if slot.has_table_overflow() {
                has_input = true;
                Node::clone_moved(slot)
            } else {
                Node::take_moved(slot)
            };
            n.set_scale_track(false);
            n.set_group_fade(false);
            n.set_virtual_mount(virtual_mount);
            n.set_parent(old_parent.map(|p| old_to_new[p] as usize));
            n.geom_flags = types::NodeGeomFlags::ZERO;
            n
        };
        if let Some(b) = boundary.as_deref_mut() {
            b.on_moved_node(old_idx, new_idx, &n);
        }
        nodes.push(n);
    }
    reused.push(memo_reuse::ReusedSpan {
        new_start,
        old_start: start,
        len,
        same_path: true,
        moved: !has_input,
    });
}

#[doc(hidden)] pub struct EmitCtx<'a> {
    #[doc(hidden)] pub old_nodes: &'a mut [Node],
    #[doc(hidden)] pub node_index: &'a NodeIndex,
    #[doc(hidden)] pub committing: bool,
    #[doc(hidden)] pub empty_committed: &'a HashMap<u64, memo_reuse::FlattenedMemo>,
    #[doc(hidden)] pub path_ids: &'a mut HashMap<types::NodePath, NodeId>,
    #[doc(hidden)] pub next_id: &'a mut u64,
    #[doc(hidden)] pub tables: &'a mut types::NodeTables,
    #[doc(hidden)] pub prev_overrides: Option<&'a HashMap<NodeId, MRect>>,
    #[doc(hidden)] pub hidden_boxes: &'a [(NodeId, rune_layout::BoxLayout)],
    #[doc(hidden)] pub foreground: Option<Color>,
    #[doc(hidden)] pub frozen_texts: Option<&'a selectable::freeze::FrozenMap>,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub virtuals: &'a HashMap<String, crate::el::virtual_list::VirtualList>,
    #[doc(hidden)] pub on_spine: &'a [bool],
    #[doc(hidden)] pub plans: Vec<(usize, Option<Plan>)>,
    #[doc(hidden)] pub plan_cursor: usize,
    #[doc(hidden)] pub taffy: LayoutEngine,
    #[doc(hidden)] pub nodes: Vec<Node>,
    #[doc(hidden)] pub pending: Vec<memo_reuse::PendingFlat>,
    #[doc(hidden)] pub reused: Vec<memo_reuse::ReusedSpan>,
    #[doc(hidden)] pub path_buf: String,
    #[doc(hidden)] pub old_to_new: Vec<u32>,
    #[doc(hidden)] pub boundary: Option<boundary::EmitBoundary>,
}

impl EmitCtx<'_> {
    #[doc(hidden)] pub fn take_plan(&mut self, old_idx: usize) -> Option<Plan> {
        while self.plan_cursor < self.plans.len() && self.plans[self.plan_cursor].1.is_none() {
            self.plan_cursor += 1;
        }
        let &(cur_idx, _) = self.plans.get(self.plan_cursor)?;
        if old_idx < cur_idx {
            return None;
        }
        if old_idx == cur_idx {
            let plan = self.plans[self.plan_cursor].1.take();
            self.plan_cursor += 1;
            return plan;
        }
        let rel = self.plans[self.plan_cursor + 1..].partition_point(|&(idx, _)| idx < old_idx);
        let slot = self.plans.get_mut(self.plan_cursor + 1 + rel)?;
        (slot.0 == old_idx).then(|| slot.1.take()).flatten()
    }

    #[doc(hidden)] pub fn has_plan_in(&self, range: Range<usize>) -> bool {
        let slice = &self.plans[self.plan_cursor..];
        let Some(&(first_idx, _)) = slice.first() else { return false };
        if range.end <= first_idx {
            return false;
        }
        let start = slice.partition_point(|&(idx, _)| idx < range.start);
        slice[start..]
            .iter()
            .take_while(|&&(idx, _)| idx < range.end)
            .any(|(_, p)| p.is_some())
    }

    fn move_container(&mut self, old_idx: usize, virtual_mount: bool) -> (usize, NodeId, SlotId, Spring, RowLayout) {
        let new_idx = self.nodes.len();
        if let Some(b) = self.boundary.as_mut() {
            b.on_moved_container(old_idx, new_idx);
        }
        self.old_to_new[old_idx] = new_idx as u32;
        let slot = &mut self.old_nodes[old_idx];
        let old_parent = slot.parent();
        let moved = !slot.has_table_overflow();
        let mut n = if moved { Node::take_moved(slot) } else { Node::clone_moved(slot) };
        n.set_scale_track(false);
        n.set_group_fade(false);
        n.set_virtual_mount(virtual_mount);
        n.set_parent(old_parent.map(|p| self.old_to_new[p] as usize));
        n.geom_flags = types::NodeGeomFlags::ZERO;
        let info = (new_idx, n.id, n.taffy, self.tables.node_motion(&n), n.in_row());
        self.nodes.push(n);
        self.reused.push(memo_reuse::ReusedSpan {
            new_start: new_idx,
            old_start: old_idx,
            len: 1,
            same_path: true,
            moved,
        });
        info
    }

    fn flatten_child(
        &mut self,
        el: El,
        parent_idx: usize,
        pos: usize,
        motion: Spring,
        in_row: RowLayout,
        parent_row: bool,
    ) -> (SlotId, bool) {
        self.path_buf.clear();
        self.path_buf.push_str(&self.nodes[parent_idx].path);
        let mut memo_ctx = memo_reuse::MemoFlattenCtx {
            old_nodes: &mut *self.old_nodes,
            old_present_len: 0,
            old_node_index: self.node_index,
            old_cursor: 0,
            committing: self.committing,
            committed: self.empty_committed,
            committed_lists: self.empty_committed,
            committed_siblings: None,
            parked: None,
            retained: None,
            pending: std::mem::take(&mut self.pending),
            reused: std::mem::take(&mut self.reused),
            path_ids: &mut *self.path_ids,
            next_id: &mut *self.next_id,
            tables: &mut *self.tables,
            prev_overrides: self.prev_overrides,
            hidden_boxes: self.hidden_boxes,
            foreground: self.foreground,
            live_clock: None,
            lands: false,
            missed_virtual_memo: false,
            frozen_texts: self.frozen_texts,
            frozen_applied: 0,
        };
        let res = flatten::flatten_with_buf(
            el,
            flatten::Place::child(parent_idx, pos, motion, in_row, parent_row),
            &mut flatten::FlattenTarget { path_buf: &mut self.path_buf, taffy: &mut self.taffy, nodes: &mut self.nodes, scale: self.scale, memo_ctx: &mut memo_ctx },
        );
        self.pending = memo_ctx.pending;
        self.reused = memo_ctx.reused;
        res
    }

    fn sync_container(
        &mut self,
        new_idx: usize,
        id: NodeId,
        expected_taffy: SlotId,
        style: CompactStyle,
        child_slots: Vec<SlotId>,
        children_dirty: bool,
    ) -> bool {
        let child_mark = self.taffy.begin_children();
        for s in child_slots {
            self.taffy.push_child(s);
        }
        let (slot, dirty) = self.taffy.sync_node(id.0, new_idx as u32, style, None, false, child_mark, children_dirty);
        debug_assert_eq!(slot, expected_taffy);
        if dirty {
            let stop_at = self
                .boundary
                .as_ref()
                .filter(|b| b.blocker.is_none())
                .and_then(|b| b.new_scroll_idx);
            if let Some(boundary_idx) = stop_at {
                let mut cur = self.nodes[new_idx].parent();
                self.taffy.mark_dirty_and_ancestors(
                    expected_taffy,
                    std::iter::from_fn(|| {
                        let p = cur?;
                        if p < boundary_idx {
                            cur = None;
                            return None;
                        }
                        cur = self.nodes[p].parent();
                        Some(self.nodes[p].taffy)
                    }),
                );
            } else {
                self.taffy.mark_dirty_and_ancestors(
                    expected_taffy,
                    std::iter::successors(self.nodes[new_idx].parent(), |&p| self.nodes[p].parent())
                        .map(|p| self.nodes[p].taffy),
                );
            }
        }
        dirty
    }

    /// Emits old nodes in `range`, splicing any `Plan`s at their old indices (including nested
    /// `virtual_rows` inside staying rows of an outer `virtual_rows`). Returns whether any plan
    /// inside `range` dirtied layout.
    #[doc(hidden)] pub fn emit_range(&mut self, range: Range<usize>, root_virtual_mount: Option<bool>) -> bool {
        let mut any_dirty = false;
        let mut old_idx = range.start;
        while old_idx < range.end {
            let root_vm = (old_idx == range.start).then_some(root_virtual_mount).flatten();
            if let Some(plan) = self.take_plan(old_idx) {
                match plan {
                    Plan::List(plan) => {
                        let (new_list_idx, list_id, list_taffy, list_motion, list_in_row) =
                            self.move_container(old_idx, root_vm.unwrap_or(false));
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
                        let mut row_slots = Vec::with_capacity(mounted_iter.size_hint().0);
                        let mut any_row_dirty = false;
                        let no_built_rows = plan.built_rows.is_empty();
                        let mut built_iter = plan.built_rows.into_iter().peekable();
                        let keys = &self.virtuals[&plan.path].keys;
                        for (pos, row_i) in mounted_iter.enumerate() {
                            if built_iter.peek().is_some_and(|(p, _, _)| *p == pos) {
                                let (_, _, row_el) = built_iter.next().unwrap();
                                let (kid_slot, kid_dirty) =
                                    self.flatten_child(row_el, new_list_idx, pos, list_motion, list_in_row, parent_row);
                                row_slots.push(kid_slot);
                                any_row_dirty |= kid_dirty;
                            } else {
                                let &(rs, re) = &plan.mounted_rows[keys[row_i].as_str()];
                                let row_taffy = self.old_nodes[rs].taffy;
                                if self.has_plan_in(rs..re) {
                                    any_row_dirty |= self.emit_range(rs..re, Some(plan.quiet[pos]));
                                } else {
                                    move_slice(self.old_nodes, rs..re, &mut self.nodes, &mut self.old_to_new, &mut self.taffy, &mut self.reused, Some(plan.quiet[pos]), self.boundary.as_mut());
                                }
                                row_slots.push(row_taffy);
                            }
                        }
                        any_dirty |= self.sync_container(new_list_idx, list_id, list_taffy, list_style, row_slots, any_row_dirty);
                        if no_built_rows
                            && !any_row_dirty
                            && let Some((flat_id, inherited, hover_within)) = plan.keep_flat
                        {
                            self.pending.push(memo_reuse::PendingFlat {
                                target: memo_reuse::FlatTarget::List(flat_id),
                                start: new_list_idx,
                                len: self.nodes.len() - new_list_idx,
                                inherited,
                                hover_within,
                            });
                        }
                        old_idx = plan.list_subtree_end;
                    }
                    Plan::Items(plan) => {
                        let (new_container_idx, container_id, container_taffy, container_motion, container_in_row) =
                            self.move_container(old_idx, root_vm.unwrap_or(false));
                        let container_style = self.taffy.style(container_taffy).clone();
                        let parent_row = matches!(container_style.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse);

                        let mut item_slots = Vec::with_capacity(plan.next_mounted.len());
                        let mut any_item_dirty = false;
                        let mut built_iter = plan.built_items.into_iter().peekable();
                        for (pos, key) in plan.next_mounted.iter().enumerate() {
                            if built_iter.peek().is_some_and(|(p, _)| *p == pos) {
                                let (_, item_el) = built_iter.next().unwrap();
                                let (kid_slot, kid_dirty) =
                                    self.flatten_child(item_el, new_container_idx, pos, container_motion, container_in_row, parent_row);
                                item_slots.push(kid_slot);
                                any_item_dirty |= kid_dirty;
                            } else {
                                let &(rs, re) = &plan.mounted_items[key];
                                let item_taffy = self.old_nodes[rs].taffy;
                                move_slice(self.old_nodes, rs..re, &mut self.nodes, &mut self.old_to_new, &mut self.taffy, &mut self.reused, Some(false), self.boundary.as_mut());
                                item_slots.push(item_taffy);
                            }
                        }
                        any_dirty |= self.sync_container(new_container_idx, container_id, container_taffy, container_style, item_slots, any_item_dirty);
                        old_idx = plan.subtree_end;
                    }
                }
            } else if self.on_spine[old_idx] {
                move_slice(self.old_nodes, old_idx..old_idx + 1, &mut self.nodes, &mut self.old_to_new, &mut self.taffy, &mut self.reused, root_vm, self.boundary.as_mut());
                old_idx += 1;
            } else {
                let mut sub_end = old_idx + 1;
                while sub_end < range.end && self.old_nodes[sub_end].parent().is_some_and(|p| p >= old_idx) {
                    sub_end += 1;
                }
                move_slice(self.old_nodes, old_idx..sub_end, &mut self.nodes, &mut self.old_to_new, &mut self.taffy, &mut self.reused, root_vm, self.boundary.as_mut());
                old_idx = sub_end;
            }
        }
        any_dirty
    }
}

/// Verifies every staying uniform `virtual_grid` cell has height `hb`, zero definite vertical
/// margins, and row-to-row `local.y` track spacing matching `f32::from_bits(hb) + v.gap`.
#[doc(hidden)] pub fn staying_grid_rows_match_uniform(
    nodes: &[Node],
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
        let Some(&(rs, _)) = plan.mounted_rows.get(v.keys[row_i].as_str()) else { continue };
        let m = layout.style(nodes[rs].taffy).margin();
        let rl = geom.local(nodes, rs);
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
