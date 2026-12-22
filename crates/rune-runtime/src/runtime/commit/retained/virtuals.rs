//! Interior virtual-list windowing, spine context reconstruction, and atomic rollback for
//! isolated [`RetainedRegion`](crate::RetainedRegion) splices.


use crate::el::ElFlags;
use crate::el::virtual_list::{VirtualList, VirtualListUndo};
use crate::memo::retained::RetainedFallbackReason;
use crate::runtime::commit::path::node_path;

use super::eligibility::{el_splice_blocker, path_eq_or_under};
use super::*;

struct VirtualSpliceCheckpointInner {
    dirty_prefixes: Option<Vec<String>>,
    saved_virtuals: HashMap<String, VirtualListUndo>,
    saved_recent: Option<parked_virtuals::RecentVirtuals>,
    saved_items: Vec<(String, virtual_items::ItemContainer)>,
    saved_scrolls: HashMap<NodeId, ScrollState>,
    saved_touch_scroll: Option<scroll_touch::TouchScroll>,
    saved_resize_proportions: measure::ResizeProportions,
    saved_virtual_inputs: Vec<(String, Box<InputSpec>)>,
    saved_virtual_focus: Option<Box<crate::runtime::input::focus::virtual_focus::VirtualFocus>>,
    saved_virtual_culled: HashSet<String>,
    saved_key_diagnostics: Option<crate::input::key_diagnostics::KeyDiagnostics>,
    saved_next_id: Option<u64>,
}

/// Pre-pass snapshot of virtual-list and scroll state mutated by interior virtual windowing
/// and `measure_virtuals`, so in-pass `RetainedRegion` fallbacks and `CommitState::discard_measured`
/// (including discarded non-committing probes) restore exact prior state.
///
/// Dirty `VirtualList` entries start as `O(visible)` [`VirtualListUndo::Delta`] journals and
/// only promote to a full clone lazily before an `O(total_rows)` destructive mutation.
#[doc(hidden)] pub struct VirtualSpliceCheckpoint(Option<VirtualSpliceCheckpointInner>);

impl Drop for VirtualSpliceCheckpoint {
    #[inline]
    fn drop(&mut self) {
        if let Some(inner) = self.0.take() {
            drop_checkpoint_cold(inner);
        }
    }
}

#[cold]
#[inline(never)]
fn drop_checkpoint_cold(inner: VirtualSpliceCheckpointInner) {
    drop(inner);
}

impl VirtualSpliceCheckpointInner {
    #[cold]
    #[inline(never)]
    fn promote_full_cold(&mut self, path: &str, v: &VirtualList) {
        if let Some(undo) = self.saved_virtuals.get_mut(path) {
            undo.promote_full(v);
        }
    }

    #[cold]
    #[inline(never)]
    fn record_measured_row_cold(&mut self, path: &str, v: &VirtualList, row: usize) {
        if let Some(undo) = self.saved_virtuals.get_mut(path) {
            undo.record_measured_row(v, row);
        }
    }

    #[cold]
    #[inline(never)]
    fn record_no_anchor_cold(&mut self, path: &str, v: &VirtualList, index: usize, next: bool) {
        if let Some(undo) = self.saved_virtuals.get_mut(path) {
            undo.record_no_anchor(v, index, next);
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn rollback_cold(
        self,
        virtuals: &mut HashMap<String, VirtualList>,
        recent_virtuals: &mut parked_virtuals::RecentVirtuals,
        virtual_items: &mut virtual_items::VirtualItemsState,
        scrolls: &mut HashMap<NodeId, ScrollState>,
        touch_scroll: &mut Option<scroll_touch::TouchScroll>,
        resize_proportions: &mut measure::ResizeProportions,
        virtual_inputs: &mut HashMap<String, Box<InputSpec>>,
        virtual_focus: &mut Option<Box<crate::runtime::input::focus::virtual_focus::VirtualFocus>>,
        virtual_culled: &mut HashSet<String>,
    ) {
        let is_dirty = |path: &str| {
            self.dirty_prefixes
                .as_deref()
                .is_none_or(|prefixes| prefixes.iter().any(|prefix| path_eq_or_under(path, prefix)))
        };

        virtuals.retain(|path, _| !is_dirty(path) || self.saved_virtuals.contains_key(path));
        for (path, undo) in self.saved_virtuals {
            if let Some(v) = virtuals.get_mut(&path) {
                undo.restore(v);
            } else if let VirtualListUndo::Full(orig) = undo {
                virtuals.insert(path, orig);
            }
        }
        if let Some(recent) = self.saved_recent {
            *recent_virtuals = recent;
        } else { recent_virtuals.rollback_dropped_under(&is_dirty); }
        virtual_items.restore_under(is_dirty, self.saved_items);
        *scrolls = self.saved_scrolls;
        *touch_scroll = self.saved_touch_scroll;
        *resize_proportions = self.saved_resize_proportions;
        virtual_inputs.retain(|path, _| !is_dirty(path));
        for (path, input) in self.saved_virtual_inputs {
            virtual_inputs.insert(path, input);
        }
        if virtual_focus.as_deref().is_some_and(|vf| is_dirty(&vf.path)) {
            *virtual_focus = None;
        }
        if let Some(vf) = self.saved_virtual_focus {
            *virtual_focus = Some(vf);
        }
        *virtual_culled = self.saved_virtual_culled;
    }
}

impl VirtualSpliceCheckpoint {
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn empty() -> Self {
        Self(None)
    }

    /// Captures all pre-splice virtual and scroll state for dirty `plans` in `O(visible)`.
    #[doc(hidden)] pub fn capture(m: &Measurement<'_>, plans: &[SplicePlan]) -> Self {
        Self::capture_inner(m, Some(plans.iter().map(|p| p.path.clone()).collect()))
    }

    /// Captures all virtual and scroll state for a full non-committing probe (`O(visible)`,
    /// zero heap allocation when virtual and scroll maps are empty).
    #[doc(hidden)] pub fn capture_all(m: &Measurement<'_>) -> Self {
        Self::capture_inner(m, None)
    }

    fn capture_inner(m: &Measurement<'_>, dirty_prefixes: Option<Vec<String>>) -> Self {
        let is_dirty = |path: &str| {
            dirty_prefixes
                .as_deref()
                .is_none_or(|prefixes| prefixes.iter().any(|prefix| path_eq_or_under(path, prefix)))
        };

        let mut saved_virtuals = HashMap::default();
        for (path, v) in m.virtuals.iter() {
            if is_dirty(path) {
                saved_virtuals.insert(path.clone(), VirtualListUndo::capture(v));
            }
        }
        // Non-committing probes never pop `recent_virtuals` entries; they only append to
        // `probe_paths`, which `CommitState::discard_measured` drains via `rollback_probes`.
        let saved_recent = m
            .committing
            .then(|| m.recent_virtuals.snapshot_if_any_under(is_dirty))
            .flatten();
        let saved_items = m.virtual_items.snapshot_under(is_dirty);
        let saved_virtual_inputs = m
            .virtual_inputs
            .iter()
            .filter(|(p, _)| is_dirty(p))
            .map(|(p, inp)| (p.clone(), inp.clone()))
            .collect();
        let saved_virtual_focus = m
            .virtual_focus
            .as_ref()
            .filter(|vf| is_dirty(&vf.path))
            .cloned();

        Self(Some(VirtualSpliceCheckpointInner {
            dirty_prefixes,
            saved_virtuals,
            saved_recent,
            saved_items,
            saved_scrolls: m.scrolls.clone(),
            saved_touch_scroll: *m.touch_scroll,
            saved_resize_proportions: m.resize_proportions.clone(),
            saved_virtual_inputs,
            saved_virtual_focus,
            saved_virtual_culled: m.virtual_culled.clone(),
            saved_key_diagnostics: (!m.committing).then(|| m.key_diagnostics.clone()),
            saved_next_id: (!m.committing).then_some(m.tree.next_id),
        }))
    }

    /// Promotes `path`'s rollback entry from `Delta` to a full pre-splice clone immediately
    /// before an `O(total_rows)` destructive mutation runs on `v`.
    #[inline]
    #[doc(hidden)] pub fn promote_full(&mut self, path: &str, v: &VirtualList) {
        if let Some(inner) = self.0.as_mut() {
            inner.promote_full_cold(path, v);
        }
    }

    /// Records the pre-splice measured height & explicit extent of mounted row `row` while in
    /// `Delta` mode (`O(1)` per visible row).
    #[inline]
    #[doc(hidden)] pub fn record_measured_row(
        &mut self,
        path: &str,
        v: &VirtualList,
        row: usize,
    ) {
        if let Some(inner) = self.0.as_mut() {
            inner.record_measured_row_cold(path, v, row);
        }
    }

    /// Records the pre-splice `row_no_anchor[index]` bit before mutating it while in `Delta` mode.
    #[inline]
    #[doc(hidden)] pub fn record_no_anchor(
        &mut self,
        path: &str,
        v: &VirtualList,
        index: usize,
        next: bool,
    ) {
        if let Some(inner) = self.0.as_mut() {
            inner.record_no_anchor_cold(path, v, index, next);
        }
    }

    /// Takes saved pre-probe key diagnostics (present only for non-committing probe checkpoints).
    #[inline]
    #[doc(hidden)] pub fn take_probe_key_diagnostics(
        &mut self,
    ) -> Option<crate::input::key_diagnostics::KeyDiagnostics> {
        self.0.as_mut().and_then(|inner| inner.saved_key_diagnostics.take())
    }

    /// Returns the saved pre-probe monotonic `next_id` (present only for non-committing probes).
    #[inline]
    #[doc(hidden)] pub fn saved_next_id(&self) -> Option<u64> {
        self.0.as_ref().and_then(|inner| inner.saved_next_id)
    }

    /// Restores pre-splice virtual and scroll state atomically across all dirty prefixes.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn rollback(
        mut self,
        virtuals: &mut HashMap<String, VirtualList>,
        recent_virtuals: &mut parked_virtuals::RecentVirtuals,
        virtual_items: &mut virtual_items::VirtualItemsState,
        scrolls: &mut HashMap<NodeId, ScrollState>,
        touch_scroll: &mut Option<scroll_touch::TouchScroll>,
        resize_proportions: &mut measure::ResizeProportions,
        virtual_inputs: &mut HashMap<String, Box<InputSpec>>,
        virtual_focus: &mut Option<Box<crate::runtime::input::focus::virtual_focus::VirtualFocus>>,
        virtual_culled: &mut HashSet<String>,
    ) {
        if let Some(inner) = self.0.take() {
            inner.rollback_cold(
                virtuals,
                recent_virtuals,
                virtual_items,
                scrolls,
                touch_scroll,
                resize_proportions,
                virtual_inputs,
                virtual_focus,
                virtual_culled,
            );
        }
    }

    /// Rolls back pre-splice virtual and scroll state directly on an active [`Measurement`].
    #[doc(hidden)] pub fn rollback_measurement(self, m: &mut Measurement<'_>) {
        self.rollback(
            m.virtuals,
            m.recent_virtuals,
            m.virtual_items,
            m.scrolls,
            m.touch_scroll,
            m.resize_proportions,
            m.virtual_inputs,
            m.virtual_focus,
            m.virtual_culled,
        );
        m.windowed.clear();
        m.kept_lists.clear(); m.parked_scroll_seed = None;
    }
}

struct SpineWindowCtx {
    bounds_xy: (f32, f32),
    inert: bool,
    disabled: bool,
    selection_off: bool,
    freeze_while_selected: bool,
    in_secure: bool,
    group: Option<String>,
    flow: crate::el::Flow,
}

/// Whether `n` carries a `live_width` or `live_height` binding whose Taffy style was substituted
/// after `window_tree` ran on the last `Rebuild` (so committed Taffy style may differ from the
/// authored style `window_tree` sees on `Rebuild`).
#[inline]
fn node_has_live_size(n: &Node) -> bool {
    n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| {
        r.live.iter().any(|b| {
            matches!(
                b.property,
                crate::live::Property::Width | crate::live::Property::Height
            )
        })
    })
}

/// Walks the committed ancestor spine `0 -> ... -> container_idx` in `nodes` + `layout` to
/// reconstruct the exact `window_tree` context (`bounds_xy`, inherited focus/selection/secure
/// flags, selection group, and `Flow`) that full `Rebuild` passes to `plan.child`.
///
/// Fails closed with `UnsupportedSubtree` when any spine ancestor or flex sibling carries
/// `live_width`/`live_height`, or when a spine ancestor scrolls horizontally (whose children
/// underwent `apply_scroll_x_child` post-`window_tree` style rewrites), preserving bit-exact
/// `KnownHeightsKey` parity with full `Rebuild`.
fn reconstruct_spine_ctx(
    tree: &types::TreeState,
    layout: &LayoutEngine,
    viewport: (f32, f32),
    content_sizing: crate::ContentSizing,
    container_slot: usize,
    child: &El,
) -> Result<SpineWindowCtx, RetainedFallbackReason> {
    let mut spine = Vec::new();
    let mut cur = Some(container_slot);
    let mut limit = tree.live_len();
    while let Some(idx) = cur {
        if limit == 0 || !tree.is_alive(idx) {
            return Err(RetainedFallbackReason::UnsupportedSubtree);
        }
        spine.push(idx);
        cur = tree.parent_of(idx);
        limit -= 1;
    }
    spine.reverse();

    let mut avail_w = if content_sizing.fits_width() {
        f32::INFINITY
    } else {
        viewport.0
    };
    let mut avail_h = if content_sizing.fits_height() {
        f32::INFINITY
    } else {
        viewport.1
    };
    let mut disabled = false;
    let mut group: Option<String> = None;
    let mut child_styles: Vec<&CompactStyle> = Vec::new();

    for (step, &idx) in spine.iter().enumerate() {
        let node = tree.node(idx);
        if node_has_live_size(node) {
            return Err(RetainedFallbackReason::UnsupportedSubtree);
        }
        disabled |= node.focus.disabled;
        if node.selection_group() {
            group = Some(node.path.as_str().to_owned());
        }
        let style = layout.style(node.taffy);
        let bound_w = crate::el::virtual_list::width_bound(style, avail_w);
        let bound_h = crate::el::virtual_list::height_bound(style, avail_h);

        if step + 1 < spine.len() {
            let next_idx = spine[step + 1];
            let next_style = layout.style(tree.node(next_idx).taffy);
            let scrolls_x = node.scroll.is_some() && node.scroll_axes.x();
            let scrolls_y = node.scroll.is_some() && node.scroll_axes.y();
            if scrolls_x {
                return Err(RetainedFallbackReason::UnsupportedSubtree);
            }
            let row_flex = style.display() == Display::Flex
                && style.flex_wrap() == FlexWrap::NoWrap
                && matches!(
                    style.flex_direction(),
                    FlexDirection::Row | FlexDirection::RowReverse
                );
            let col_flex = !scrolls_y
                && style.display() == Display::Flex
                && style.flex_wrap() == FlexWrap::NoWrap
                && matches!(
                    style.flex_direction(),
                    FlexDirection::Column | FlexDirection::ColumnReverse
                );
            child_styles.clear();
            if row_flex || col_flex {
                for c in tree.children(idx) {
                    if !tree.is_present(c) {
                        continue;
                    }
                    let cn = tree.node(c);
                    if node_has_live_size(cn) {
                        return Err(RetainedFallbackReason::UnsupportedSubtree);
                    }
                    child_styles.push(layout.style(cn.taffy));
                }
            }
            let bx = crate::el::virtual_list::child_bounds_x_styles(
                style,
                false,
                bound_w,
                &child_styles,
            );
            let by = crate::el::virtual_list::child_bounds_styles(
                style,
                scrolls_y,
                bound_h,
                &child_styles,
            );
            avail_w = bx.of_style(next_style);
            avail_h = by.of_style(next_style);
        } else {
            let kids = std::slice::from_ref(child);
            let bx = crate::el::virtual_list::child_bounds_x(style, false, bound_w, kids);
            let by = crate::el::virtual_list::child_bounds(style, false, bound_h, kids);
            avail_w = bx.of(child);
            avail_h = by.of(child);
        }
    }

    let container = tree.node(container_slot);
    Ok(SpineWindowCtx {
        bounds_xy: (avail_w, avail_h),
        inert: container.inert(),
        disabled,
        selection_off: container.selection_off(),
        freeze_while_selected: container.freeze_while_selected(),
        in_secure: container.in_secure(),
        group,
        flow: container.flow(),
    })
}

/// Records every virtual list and `virtual_items` path populated during `window_tree_inner`, so
/// post-flatten validation rejects any virtual container injected later by `El::bind_path`.
fn collect_windowed_virtual_paths(el: &El, parent: &str, index: usize, out: &mut Vec<String>) {
    if !el.flags.has(ElFlags::HAS_VIRTUAL) {
        return;
    }
    let path = node_path(parent, el.key.as_deref(), index);
    if el
        .cold
        .get()
        .is_some_and(|c| c.virtual_estimate.is_some() || c.virtual_items.is_some())
    {
        out.push(path.clone());
    }
    for (i, child) in el.all_children().enumerate() {
        collect_windowed_virtual_paths(child, &path, i, out);
    }
}

impl Measurement<'_> {
    /// Captures pre-probe virtual-list and scroll state so `CommitState::discard_measured` rolls
    /// back mutations performed by a non-committing measurement pass.
    #[doc(hidden)] pub fn arm_probe_rollback(&mut self) {
        self.splice_undo = Some(VirtualSpliceCheckpoint::capture_all(self));
    }

    /// Windows every dirty `RetainedRegion` plan whose built child contains virtual containers,
    /// re-checking populated rows/items against splice eligibility before returning.
    #[doc(hidden)] pub fn window_retained_plans(
        &mut self,
        plans: &mut [SplicePlan],
        tx: &Tx,
    ) -> Result<(), RetainedFallbackReason> {
        let saved_state_unchanged = self.state_unchanged;
        self.state_unchanged = false;
        let mut result = Ok(());

        for plan in plans.iter_mut() {
            let Some(child) = plan.child.as_mut() else {
                continue;
            };
            if !child.flags.has(ElFlags::HAS_VIRTUAL) {
                continue;
            }
            let ctx = match reconstruct_spine_ctx(
                &self.tree,
                self.layout,
                self.viewport,
                self.content_sizing,
                plan.container_slot,
                child,
            ) {
                Ok(ctx) => ctx,
                Err(reason) => {
                    result = Err(reason);
                    break;
                }
            };
            let ((), row_reads) =
                crate::memo::in_retained_region_reads(plan.id, || {
                    self.window_tree_inner(
                        child,
                        &plan.path,
                        0,
                        None,
                        tx,
                        false,
                        ctx.bounds_xy,
                        ctx.inert,
                        ctx.disabled,
                        ctx.selection_off,
                        ctx.freeze_while_selected,
                        ctx.in_secure,
                        ctx.group.as_deref(),
                        false,
                        false,
                        false,
                        ctx.flow,
                    );
                });
            plan.region_reads = plan.region_reads.merge(row_reads);
            if let Some(reason) = el_splice_blocker(child, &plan.path, None) {
                result = Err(reason);
                break;
            }
            if self
                .virtual_inputs
                .keys()
                .any(|p| path_eq_or_under(p, &plan.path))
                || self
                    .virtual_focus
                    .as_deref()
                    .is_some_and(|vf| path_eq_or_under(&vf.path, &plan.path))
            {
                result = Err(RetainedFallbackReason::FocusOrIme);
                break;
            }
            collect_windowed_virtual_paths(child, &plan.path, 0, &mut plan.windowed_virtuals);
        }

        self.state_unchanged = saved_state_unchanged;
        result
    }
}
