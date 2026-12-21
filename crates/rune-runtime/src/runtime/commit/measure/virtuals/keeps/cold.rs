//! Outlined cold nested-virtual-list verification, rollback, and finalization helpers for
//! [`super`].

#![forbid(unsafe_code)]

use crate::el::virtual_list::{
    Mounted, SelectBudget, VirtualGridSpec, VirtualList, VirtualParkEnv, norm_f32_bits,
};
use crate::runtime::commit::parked_virtuals::ParkedVirtual;
use crate::runtime::memo_reuse::ParkedVirtualMeta;

use super::super::{AxisScrollCtx, HashMap, Measurement, Node, Tx, nested_anchor};
use super::*;

struct NestedScrollCtx<'a> {
    scroll_idx: usize,
    spec: crate::el::ScrollSpec,
    node: &'a Node,
    outer_scroll: AxisScrollCtx<'a>,
}

pub(super) struct ParkedNestedInput<'a> {
    pub(super) meta: &'a ParkedVirtualMeta,
    pub(super) meta_idx: usize,
    pub(super) outer: &'a ParkedProbe,
    pub(super) outer_meta: &'a ParkedVirtualMeta,
    pub(super) outer_scroll: AxisScrollCtx<'a>,
    pub(super) outer_group: Option<&'a str>,
}

#[inline]
fn nested_group_ok(group: Option<&str>, outer_group: Option<&str>, outer_path: &str) -> bool {
    group == outer_group
        || group.is_some_and(|g| g == outer_path || is_descendant_path(g, outer_path))
}

impl NestedSnapshot {
    #[cold]
    #[inline(never)]
    pub(super) fn restore(self, v: &mut VirtualList) {
        v.set_passed(self.passed);
        v.range = self.range;
        v.col_range = self.col_range;
        v.pad_left_grid = self.pad_left_grid;
        v.pad_right_grid = self.pad_right_grid;
        v.before = self.before;
        v.after = self.after;
        v.before_f64 = self.before_f64;
        v.after_f64 = self.after_f64;
        v.layout_origin = self.layout_origin;
        v.tail_omitted = self.tail_omitted;
        v.pinned_headers = self.pinned_headers;
        v.set_overscan_fill(self.overscan_fill);
        v.anchor = self.anchor;
        v.anchor_offset = self.anchor_offset;
    }
}

#[cold]
#[inline(never)]
fn restore_all(virtuals: &mut HashMap<String, VirtualList>, snapshots: Vec<NestedSnapshot>) {
    for snap in snapshots {
        if let Some(v) = virtuals.get_mut(&snap.path) {
            snap.restore(v);
        }
    }
}

#[cold]
#[inline(never)]
pub(super) fn verify_nested_lists(
    m: &mut Measurement<'_>,
    candidates: &[(String, usize)],
    outers: &[OuterKeepMeta<'_>],
    tx: &Tx,
    force_all: bool,
) -> Option<Vec<NestedSnapshot>> {
    if tx.relayout || force_all {
        return None;
    }
    let env = park_env(m);
    let mut snapshots = Vec::with_capacity(candidates.len());
    for (inner_path, owner_idx) in candidates {
        let Some(outer) = outers.get(*owner_idx) else {
            restore_all(m.virtuals, snapshots);
            return None;
        };
        let Some((raw_offset, held, inner_idx, scroll_idx)) = precheck_nested(m, inner_path, outer, env, tx) else {
            restore_all(m.virtuals, snapshots);
            return None;
        };
        let v = m.virtuals.get_mut(inner_path).expect("checked in precheck_nested");
        let anchor = v.anchor.take();
        let snap = NestedSnapshot::capture(inner_path.clone(), Some((inner_idx, scroll_idx)), raw_offset, held, v, anchor);
        let (list_offset, list_pinned) = eg::locate_in_tree(
            m.nodes, crate::runtime::types::NodeGeom::prev(m.layout, m.prev_overrides, m.exiting_boxes, m.hidden_boxes, m.prev_origins), inner_idx, scroll_idx, m.motion, v, raw_offset, held, eg::TreeGrowthMode::Applied,
        );
        let shown = std::mem::take(&mut v.shown);
        let full_virtual_window = tx.cold.as_deref().is_some_and(|c| c.full_virtual_window);
        let budget = if v.indexed && m.pass.spreads_rows() && !tx.commit.lands() && !full_virtual_window && v.fill_mode() != crate::el::VirtualFill::Eager {
            SelectBudget::Scroll(&shown)
        } else {
            SelectBudget::None
        };
        if m.hold_windows && m.pass.spreads_rows() && !v.needs_window(list_offset, list_pinned) {
            v.hold(list_offset, list_pinned);
        } else {
            v.select_with(list_offset, list_pinned, budget, false);
        }
        if held { v.anchor = None; v.anchor_offset = None; }
        v.shown = shown;
        let same_window = v.mounted == Some(Mounted::of(v));
        if !same_window {
            snap.restore(v);
            restore_all(m.virtuals, snapshots);
            return None;
        }
        snapshots.push(snap);
    }
    Some(snapshots)
}

#[cold]
#[inline(never)]
fn precheck_nested(
    m: &Measurement<'_>,
    inner_path: &str,
    outer: &OuterKeepMeta<'_>,
    env: VirtualParkEnv,
    tx: &Tx,
) -> Option<(f64, bool, usize, usize)> {
    if m.windowed.contains_key(inner_path) {
        return None;
    }
    let outer_idx = m.committed_node(outer.path)?;
    let outer_node = m.nodes.get(outer_idx)?;
    if outer_node.is_moved_stub()
        || !outer_node.virtual_list()
        || outer_node.path != outer.path
        || m.layout.mounted_node_index(outer_node.id.0) != Some(outer_idx)
    {
        return None;
    }
    let inner_idx = m.committed_node(inner_path)?;
    if inner_idx <= outer_idx {
        return None;
    }
    let inner_node = m.nodes.get(inner_idx)?;
    if inner_node.is_moved_stub()
        || !inner_node.virtual_list()
        || inner_node.path != inner_path
        || m.layout.mounted_node_index(inner_node.id.0) != Some(inner_idx)
    {
        return None;
    }
    let v = m.virtuals.get(inner_path)?;
    if !v.indexed
        || v.mounted.is_none()
        || v.is_restored_pending()
        || v.has_deferred_overscan_fill()
        || v.reveal_selected.is_some()
        || v.set_pos.is_some()
        || v.eager_set_items.is_some()
        || v.grid_measured_width.is_some()
        || has_offscreen_focus(v, inner_path, m.focused)
        || has_offscreen_pin(v)
    {
        return None;
    }
    if !nested_group_ok(v.selection.scope.group_path.as_deref(), outer.group, outer.path) {
        return None;
    }
    let rows = v.selection.pins.source().and_then(|s| s.rebuild())?;
    if rows.count != v.keys.len() || v.keys_evicted != rows.evicted || rows.deps.is_none() || !rows.is_tracked() || !v.row_reads.hold() {
        return None;
    }
    let mgeom = m.prev_geom(m.layout);
    let (inner_w, inner_h) = mgeom.size(inner_node);
    if v.is_grid() {
        if v.is_col_windowed() || !(inner_w > 0.0 && inner_w.is_finite()) {
            return None;
        }
        let spec = VirtualGridSpec {
            cell_w: v.grid_cell_w,
            cols: v.grid_fixed_cols,
        };
        if spec.cols_for_width(inner_w, v.pad_left, v.pad_right, v.grid_col_gap) != v.grid_cols {
            return None;
        }
        if v.has_grid_full_rows() && (inner_w - v.grid_avail_w).abs() > 0.5 {
            return None;
        }
    }
    let scroll_idx = m.committed_node(&v.scroll_path)?;
    let scroll_node = m.nodes.get(scroll_idx)?;
    if scroll_node.is_moved_stub()
        || scroll_node.path != v.scroll_path
        || m.layout.mounted_node_index(scroll_node.id.0) != Some(scroll_idx)
    {
        return None;
    }
    let scroll_spec = scroll_node.scroll?;
    let axis_ok = if v.horizontal {
        scroll_node.scroll_axes.x()
    } else {
        scroll_node.scroll_axes.y()
    };
    if !axis_ok {
        return None;
    }
    if !m.resize_proportions.is_empty() && scroll_node.scroll_edges.resize_proportion {
        return None;
    }
    let extent = if v.horizontal { mgeom.w(scroll_node) } else { mgeom.h(scroll_node) };
    if !extent.is_finite()
        || norm_f32_bits(extent) != norm_f32_bits(v.viewport)
    {
        return None;
    }
    let shared_scroll_cross_bound = ancestor_chain_valid(
        m,
        outer_idx,
        inner_idx,
        v,
        NestedScrollCtx { scroll_idx, spec: scroll_spec, node: scroll_node, outer_scroll: outer.scroll },
    )?;
    let committed_cross = Some(if v.horizontal { inner_h } else { inner_w });
    if !v.nested_heights_hold(env, committed_cross, shared_scroll_cross_bound, m.state_unchanged) {
        return None;
    }
    if !m.state_unchanged && v.keys_version.is_none() {
        let state = m.app.states_ref();
        if !rows.all_keys_match(state, &v.keys) {
            return None;
        }
    }
    let old_scroll = m.scrolls.get(&scroll_node.id);
    let kept_req = m.scroll_requests.keeps().any(|k| k.viewport == v.scroll_path);
    let held = !v.horizontal
        && scroll_spec.stick_bottom
        && (tx.commit.pins_bottom() || (!kept_req && old_scroll.is_none_or(|s| s.pinned())));
    let raw_offset = if v.horizontal {
        old_scroll.map_or(0.0, |s| s.x.offset)
    } else {
        old_scroll.map_or(0.0, |s| s.offset)
    };
    if !raw_offset.is_finite() {
        return None;
    }
    Some((raw_offset, held, inner_idx, scroll_idx))
}

/// Validates the live ancestor chain from `inner_idx` up to `outer_idx`. Returns `Some(None)` when
/// an independent inner `.scroll(..)` owns `v`, or `Some(Some(cross_bound))` when `v` shares
/// `outer_scroll` (carrying the new frame's cross-axis bound for `nested_heights_hold`).
#[cold]
#[inline(never)]
fn ancestor_chain_valid(
    m: &Measurement<'_>,
    outer_idx: usize,
    inner_idx: usize,
    v: &VirtualList,
    scroll: NestedScrollCtx<'_>,
) -> Option<Option<f32>> {
    let mut child = inner_idx;
    let mut steps = 0usize;
    let mut first_scroll: Option<usize> = None;
    let mut nested_before_scroll = false;
    loop {
        steps += 1;
        if steps > m.nodes.len() {
            return None;
        }
        let p = m.nodes[child].parent()?;
        let pn = m.nodes.get(p)?;
        if pn.is_moved_stub()
            || pn.virtual_items()
            || m.layout.mounted_node_index(pn.id.0) != Some(p)
        {
            return None;
        }
        // Check `.scroll(..)` on the matching axis before `virtual_list`, matching
        // `AxisScrollCtx::step_for_children` where `.scroll_x()` preserves an enclosing vertical
        // viewport while starting a fresh horizontal one.
        let matches_axis = if v.horizontal { pn.scroll_axes.x() } else { pn.scroll_axes.y() };
        if first_scroll.is_none() && pn.scroll.is_some() && matches_axis {
            first_scroll = Some(p);
        }
        if pn.virtual_list() {
            let row_key = m.nodes[child].key.as_deref()?;
            let pv = m.virtuals.get(pn.path.as_str())?;
            if !pv.shown.contains(row_key)
                || !pv.index_of(row_key).is_some_and(|i| pv.is_mounted(i))
                || !pv.selection.pins.source().and_then(|s| s.rebuild()).is_some_and(|r| r.is_tracked())
            {
                return None;
            }
            if first_scroll.is_none() {
                nested_before_scroll = true;
            }
        }
        if p == outer_idx {
            break;
        }
        child = p;
    }
    match first_scroll {
        Some(fs) => (fs == scroll.scroll_idx && nested_before_scroll == v.nested).then_some(None),
        None => {
            if !v.nested || scroll.scroll_idx >= outer_idx {
                return None;
            }
            let osc = if v.horizontal { scroll.outer_scroll.x } else { scroll.outer_scroll.y }?;
            if osc.path != v.scroll_path
                || osc.sticky != scroll.spec.stick_bottom
                || osc.axes != scroll.node.scroll_axes
                || osc.no_anchor != scroll.node.scroll_edges.no_anchor
                || osc.anchor_off_top != scroll.node.scroll_edges.anchor_off_top()
                || osc.resize_proportion != scroll.node.scroll_edges.resize_proportion
            {
                return None;
            }
            Some(Some(if v.horizontal { osc.bound } else { osc.bound_w }))
        }
    }
}

#[cold]
#[inline(never)]
pub(super) fn commit_nested_keeps(
    m: &mut Measurement<'_>,
    nested: Vec<NestedSnapshot>,
    commits: u64,
    tags: &mut Vec<u64>,
) {
    for snap in nested {
        let can_anchor = nested_anchor::list_may_own_anchor(m.virtuals, &snap.path, true, snap.raw_offset);
        let v = m.virtuals.get_mut(&snap.path).expect("verified nested list");
        let geom = crate::runtime::types::NodeGeom::prev(
            m.layout, m.prev_overrides, m.exiting_boxes, m.hidden_boxes, m.prev_origins,
        );
        let (list_offset, list_pinned) = match snap.indices {
            Some((li, si)) => eg::locate_in_tree(
                m.nodes, geom, li, si, m.motion, v, snap.raw_offset, snap.held, eg::TreeGrowthMode::Applied,
            ),
            None => v.locate(snap.raw_offset, snap.held),
        };
        v.hold(list_offset, list_pinned);
        if snap.held || !can_anchor { v.anchor = None; v.anchor_offset = None; }
        debug_assert_eq!(v.mounted, Some(Mounted::of(v)));
        v.replay_heights_reads();
        let quiet: Vec<bool> = v.mounted_indices().map(|i| v.mounts_quietly(i, commits)).collect();
        v.row_reads.replay();
        tags.extend(v.mounted_indices().map(|i| crate::memo::virtual_row_tag(&snap.path, &v.keys[i])));
        m.kept_lists.push((snap.path, quiet));
    }
}

#[cold]
#[inline(never)]
fn restore_parked_nested_entry(
    m: &mut Measurement<'_>,
    lru_idx: usize,
    mut entry: ParkedVirtual,
    snap: NestedSnapshot,
    layout_gen: u64,
) {
    snap.restore(&mut entry.list);
    entry.list.layout_gen = layout_gen;
    entry.list.viewport = 0.0;
    entry.list.viewport_end_inset = 0.0;
    entry.list.top = 0.0;
    entry.list.tail = 0.0;
    entry.list.sole_scroll_child = false;
    entry.list.visible_inset = (0.0, 0.0);
    m.recent_virtuals.restore_raw(lru_idx, entry);
}

#[cold]
#[inline(never)]
pub(super) fn rollback_parked_nested(m: &mut Measurement<'_>, nested: Vec<ParkedNestedProbe>) {
    #[cfg(any(test, feature = "test-helpers"))]
    let had_any = !nested.is_empty();
    for np in nested.into_iter().rev() {
        restore_parked_nested_entry(m, np.lru_idx, np.entry, np.snap, np.layout_gen);
    }
    #[cfg(any(test, feature = "test-helpers"))]
    if had_any {
        m.recent_virtuals.record_rollback_snapshot();
    }
}

#[cold]
#[inline(never)]
pub(super) fn probe_parked_nested(
    m: &mut Measurement<'_>,
    input: ParkedNestedInput<'_>,
    env: VirtualParkEnv,
    tx: &Tx,
    force_all: bool,
) -> Option<ParkedNestedProbe> {
    let ParkedNestedInput { meta, meta_idx, outer, outer_meta, outer_scroll, outer_group } = input;
    let nm = meta.nested.as_deref()?;
    let path = meta.path.as_ref();
    if force_all
        || outer.seed_scroll.is_some()
        || !outer.rows.is_tracked()
        || meta.horizontal != outer_meta.horizontal
        || meta.grid_cols != 0
        || meta.scroll_path.as_ref() != outer_meta.scroll_path.as_ref()
        || norm_f32_bits(outer.viewport) != nm.viewport_bits
        || m.virtuals.contains_key(path)
        || m.windowed.contains_key(path)
        || (!m.resize_proportions.is_empty() && nm.scroll_resize_proportion)
        || tx.cold().is_some_and(|c| c.scroll_affects_path_ignoring_anchored(path))
        || !meta.row_reads.hold()
        || nm.rows.deps.is_none()
        || meta.deps_gen != nm.rows.deps.as_ref().map(crate::memo::deferred::Deferred::generation)
        || !nm.rows.is_tracked()
    {
        return None;
    }
    if !nested_group_ok(meta.group_path.as_deref(), outer_group, &outer.path) {
        return None;
    }
    let osc = if meta.horizontal { outer_scroll.x } else { outer_scroll.y }?;
    if osc.path != meta.scroll_path.as_ref()
        || osc.sticky != nm.scroll_sticky
        || osc.axes != nm.scroll_axes
        || osc.no_anchor != nm.scroll_no_anchor
        || osc.anchor_off_top != nm.scroll_anchor_off_top
        || osc.resize_proportion != nm.scroll_resize_proportion
        || !osc.enclosing_growth.is_empty()
    {
        return None;
    }
    let cross_bound = Some(if meta.horizontal { osc.bound } else { osc.bound_w });
    {
        let v = m.recent_virtuals.peek(path)?;
        if !v.indexed
            || !v.nested
            || v.horizontal != meta.horizontal
            || v.grid_cols != 0
            || v.scroll_path.as_str() != meta.scroll_path.as_ref()
            || v.measured_env() != Some(env)
            || norm_f32_bits(v.last_measured_viewport) != nm.viewport_bits
            || nm.rows.count != v.keys.len() || v.keys_evicted != nm.rows.evicted
            || v.has_unhydrated_prefix()
            || v.is_restored_pending()
            || v.has_deferred_overscan_fill()
            || v.reveal_selected_enabled
            || v.sticky_headers.is_some()
            || v.set_pos.is_some()
            || v.row_labels.is_some()
            || v.eager_set_items.is_some()
            || v.reveal_selected.is_some()
            || (v.fill_mode() == crate::el::VirtualFill::Lazy && meta.deferred_row_range.is_some())
            || !v.nested_heights_hold(
                env,
                Some(f32::from_bits(nm.committed_cross_bits)),
                cross_bound,
                false,
            )
            || (v.keys_version.is_none() && !nm.rows.all_keys_match(m.app.states_ref(), &v.keys))
            || has_offscreen_focus(v, path, m.focused)
        {
            return None;
        }
    }
    let (lru_idx, mut entry) = m.recent_virtuals.take_raw(path)?;
    let layout_gen = entry.list.layout_gen;
    let snap = NestedSnapshot::capture(
        String::new(), None, outer.raw_offset, outer.held, &entry.list, entry.list.anchor.clone(),
    );
    let ok = {
        let v = &mut entry.list;
        v.viewport = f32::from_bits(nm.viewport_bits);
        v.viewport_end_inset = f32::from_bits(nm.viewport_end_inset_bits);
        v.top = meta.top;
        v.tail = nm.tail;
        v.sole_scroll_child = nm.sole_scroll_child;
        v.visible_inset = nm.visible_inset;
        let (list_offset, list_pinned) = v.locate(outer.raw_offset, outer.held);
        v.select_with(list_offset, list_pinned, SelectBudget::None, m.committing);
        v.anchor = None;
        v.anchor_offset = None;
        if let Some(motion) = m.motion {
            motion.launches().mount_destinations(path, v);
        }
        let exact_match = Mounted::of(v) == meta.mounted
            && !v.has_deferred_overscan_fill();
        let deferred_match = !exact_match
            && try_match_deferred_parked(
                v, meta, list_offset, list_pinned, outer.held, &snap.range, force_all, false, tx,
            )
            && {
                if let Some(motion) = m.motion {
                    motion.launches().mount_destinations(path, v);
                }
                Mounted::of(v) == meta.mounted
            };
        (exact_match || deferred_match)
            && v.mounted_indices()
                .map(|i| v.keys[i].as_str())
                .eq(meta.mounted_keys.iter().map(AsRef::as_ref))
            && !has_offscreen_focus(v, path, m.focused)
    };
    if !ok {
        restore_parked_nested_entry(m, lru_idx, entry, snap, layout_gen);
        return None;
    }
    Some(ParkedNestedProbe {
        lru_idx,
        entry,
        snap,
        layout_gen,
        meta_idx,
        rows: std::rc::Rc::clone(&nm.rows),
        skip_eager_selection: nm.skip_eager_selection,
    })
}

#[cold]
#[inline(never)]
pub(super) fn finalize_parked_nested(
    m: &mut Measurement<'_>,
    nested: Vec<ParkedNestedProbe>,
    metas: &[ParkedVirtualMeta],
    env: VirtualParkEnv,
    tags: &mut Vec<u64>,
) {
    let commits = m.commits;
    for np in nested {
        let meta = &metas[np.meta_idx];
        let path = np.entry.path.into_string();
        let mut v = np.entry.list;
        v.mark_restored(meta.horizontal, env);
        v.mounted = Some(meta.mounted.clone());
        v.row_reads = meta.row_reads.clone();
        v.selection.scope = meta.selection_scope.clone();
        v.selection.skip_eager_selection = np.skip_eager_selection;
        v.selection.pins.set_source(crate::runtime::selectable::virtual_selection::Source::Rebuild(np.rows));
        v.anchor = None;
        v.anchor_offset = None;
        v.replay_heights_reads();
        v.row_reads.replay();
        let quiet: Vec<bool> = v.mounted_indices().map(|i| v.mounts_quietly(i, commits)).collect();
        tags.extend(v.mounted_indices().map(|i| crate::memo::virtual_row_tag(&path, &v.keys[i])));
        m.kept_lists.push((path.clone(), quiet));
        m.virtuals.insert(path, v);
    }
}
