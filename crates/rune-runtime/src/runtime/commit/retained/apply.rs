//! Shared [`cx::CxCore`] template wiring, child flattening, override seeding, bounds verification,
//! and cold rollback helpers for isolated [`RetainedRegion`](crate::RetainedRegion) splices.
//!
//! Marked `#[inline(never)]` / `#[cold]` outside `splice_retained_cold` so Taffy container-style
//! cloning, `MemoFlattenCtx` construction, override filtering, and rollback stay outlined without
//! inflating the main splice function body.

use std::cell::Cell;

use crate::memo::retained::RetainedFallbackReason;

use super::eligibility::{arr_close, el_splice_blocker_with_focus, path_eq_or_under, rect_close};
use super::solve::{has_definite_size, mark_plans_dirty_to_root};
use super::*;

/// Committed view-setting baselines borrowed/copied once from `Measurement` before building
/// dirty `RetainedRegion` plans.
pub(super) struct SpliceCxBase<'a> {
    pub(super) a11y_active: bool,
    pub(super) zoom: f32,
    pub(super) reduced_motion: bool,
    pub(super) time_scale: f32,
    pub(super) defaults: &'a cx::ViewDefaults,
    pub(super) titlebar: crate::titlebar::TitlebarSet,
}

/// Accumulated host-level read latches observed across dirty `RetainedRegion` builders.
#[derive(Default)]
pub(super) struct SpliceBuilderReads {
    pub(super) a11y: bool,
    pub(super) caret: bool,
    pub(super) edr: bool,
    pub(super) network: bool,
    pub(super) input_source: bool,
    pub(super) shortcuts_inhibit: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    pub(super) built_order: Vec<u64>,
}

/// Shared read/write context forwarded into [`run_splice_builders`].
pub(super) struct SpliceBuilderCtx<'a, 'b> {
    pub(super) base: &'a SpliceCxBase<'b>,
    pub(super) state: crate::states::StatesRef<'b>,
    pub(super) cues: bool,
    pub(super) menubar: bool,
    pub(super) key_diagnostics: &'a mut crate::input::key_diagnostics::KeyDiagnostics,
    pub(super) active_plan_idx: &'a Cell<Option<usize>>,
    pub(super) extra_shader_reads: &'a mut Vec<u64>,
    pub(super) extra_layout_reads: &'a mut layout_read::LayoutReads,
}

/// Applies committed view-setting baselines onto a pristine [`cx::CxCore`] template once before
/// iterating dirty plans so multi-plan clones do not overwrite `defaults` a second time.
#[inline(never)]
pub(super) fn init_splice_cx(cx: &mut cx::CxCore, base: &SpliceCxBase<'_>) {
    cx.a11y_active = base.a11y_active;
    cx.zoom = base.zoom;
    cx.reduced_motion = base.reduced_motion;
    cx.time_scale = base.time_scale;
    cx.defaults.clone_from(base.defaults);
    cx.titlebar = base.titlebar;
}

/// Runs every dirty plan's builder in ingress order from a pristine [`cx::CxCore`] template:
/// - `plans.len() == 1`: moves `initial_cx` directly into the lone plan (`0` `CxCore::clone()`).
/// - `plans.len() > 1`: clones the untouched template for plans `0..N - 1` (assigning each clone a
///   fresh pooled `keyboard_inset_read` cell) and moves the untouched template into the final plan
///   (`N - 1` clones).
///
/// The returned `child_cx` is never reused for a later plan, so even a builder that replaces its
/// entire context via `*cx = saved.retype()` cannot leak fields into sibling plans.
#[inline(never)]
pub(super) fn run_splice_builders(
    plans: &mut [SplicePlan],
    text: &mut TextSystem,
    initial_cx: cx::CxCore,
    ctx: &mut SpliceBuilderCtx<'_, '_>,
    reads: &mut SpliceBuilderReads,
) -> Option<RetainedFallbackReason> {
    let (base, state, cues, menubar) = (ctx.base, ctx.state, ctx.cues, ctx.menubar);
    let plan_count = plans.len();
    let mut template_cx = Some(initial_cx);
    let mut fallback = None;
    crate::text::lend(&mut *text, || {
        for (plan_idx, plan) in plans.iter_mut().enumerate() {
            ctx.active_plan_idx.set(Some(plan_idx));
            let mut sub_cx = if plan_idx + 1 < plan_count {
                let mut cloned = template_cx
                    .as_ref()
                    .expect("pristine splice Cx present for every plan")
                    .clone();
                // `CxCore::clone()` shares `keyboard_inset_read`'s `Rc<Cell<bool>>`; give each
                // cloned plan its own pooled cell while keeping the template's cell untouched.
                cloned.keyboard_inset_read = measure::scratch::acquire_keyboard_inset_read();
                cloned
            } else {
                template_cx
                    .take()
                    .expect("pristine splice Cx present for every plan")
            };
            sub_cx.provided.clone_from(&plan.provided);

            let ((mut child, mut child_cx), region_replayed) =
                crate::memo::in_retained_region_reads(plan.id, || {
                    crate::runtime::with_provided(plan.provided.as_ref(), || {
                        input::focus::access_keys::with_keyboard_cues(cues, || {
                            input::focus::access_keys::with_native_menubar(menubar, || {
                                (plan.builder)(state, sub_cx)
                            })
                        })
                    })
                });
            child_cx.defaults.keyboard_shift =
                region_replayed.keyboard_shift.unwrap_or(base.defaults.keyboard_shift);
            #[cfg(any(test, feature = "test-helpers"))]
            reads.built_order.push(plan.id);
            repair_child_keys(&mut child, &plan.path, ctx.key_diagnostics);
            if child_cx.zoom.to_bits() != base.zoom.to_bits()
                || child_cx.reduced_motion != base.reduced_motion
                || child_cx.time_scale.to_bits() != base.time_scale.to_bits()
                || child_cx.defaults != *base.defaults
                || region_replayed.keyboard_shift != plan.prev_keyboard_shift
                || child_cx.titlebar != base.titlebar
                || child_cx.caption_color.is_some()
                || child_cx.wm_state_read.get()
                || child_cx.primary_pointer_read.get()
                || child_cx.app_drag_read.get() != 0
            {
                fallback = Some(RetainedFallbackReason::WindowSettingsChanged);
                break;
            }
            let blocker = el_splice_blocker_with_focus(
                &child,
                &plan.path,
                plan.expected_focused_input.as_deref(),
                plan.expected_focused_control.is_some(),
            );
            if let Some(reason) = match blocker {
                Some(RetainedFallbackReason::UnsupportedSubtree) | None => {
                    plan.virtual_focus_blocker(&child).or(blocker)
                }
                Some(_) => blocker,
            } {
                fallback = Some(reason);
                break;
            }
            reads.a11y |= child_cx.a11y_read.get();
            reads.caret |= child_cx.caret_read.get();
            plan.region_reads = crate::memo::RetainedRegionReads {
                window_size: child_cx.window_size_read.get(),
                window_focused: child_cx.window_focused_read.get(),
                system_screen_reader: child_cx.system_screen_reader_read.get(),
                clock_generation: child_cx.clock_generation_read.get(),
                keyboard_inset: child_cx.keyboard_inset_read.get(),
                blur_allowed: child_cx.blur_allowed_read.get(),
                wall_wake: child_cx.wall_wake.get(),
                keyboard_shift: None,
            }
            .merge(region_replayed);
            reads.edr |= child_cx.edr_headroom_read.get();
            for hash in child_cx.shader_status_reads.into_inner() {
                cx::shader_status::note_shader_read(ctx.extra_shader_reads, hash);
            }
            reads.network |= child_cx.network_status_read.get();
            reads.input_source |= child_cx.input_source_read.get();
            reads.shortcuts_inhibit |= child_cx.shortcuts_inhibit_status_read.get();
            for read in child_cx.layout_reads.into_inner() {
                layout_read::note_read_at(ctx.extra_layout_reads, &read.key, read.same, read.at);
            }
            #[cfg(debug_assertions)]
            {
                plan.snapshot.clear();
                if crate::memo::verify::region_verify_enabled() {
                    crate::memo::print_el(&child, "", &mut plan.snapshot);
                }
            }
            plan.child = Some(child);
        }
    });
    fallback
}

/// Mutable target buffers for flattening one dirty retained host's child subtree in place.
pub(super) struct SpliceFlattenBufs<'a> {
    pub(super) taffy: &'a mut LayoutEngine,
    pub(super) path_buf: &'a mut String,
    pub(super) pending: &'a mut Vec<memo_reuse::PendingFlat>,
    pub(super) reused_count: &'a mut usize,
}

/// Owned staging buffers rolled back and recycled on isolated splice fallback.
pub(super) struct SpliceRollback {
    pub(super) taffy: LayoutEngine,
    pub(super) pending: Vec<memo_reuse::PendingFlat>,
    pub(super) reason: RetainedFallbackReason,
}

/// Inputs for post-solve focus, spine-bounds, and virtual-window verification.
pub(super) struct FullSpliceBounds<'a> {
    pub(super) plans: &'a [SplicePlan],
    pub(super) layout: &'a LayoutEngine,
    pub(super) spine_nodes: &'a [(usize, MRect, [f32; 4])],
    pub(super) spine_siblings: &'a [(usize, MRect, [f32; 4])],
    pub(super) too_many_siblings: bool,
    pub(super) any_dirty_virtual: bool,
}

/// Completed in-place splice payload assembled into [`Measured`].
pub(super) struct SpliceMeasuredParts {
    pub(super) layout: LayoutEngine,
    pub(super) pending: Vec<memo_reuse::PendingFlat>,
    pub(super) memo_reused_count: usize,
    pub(super) above_fit_styles: Vec<(usize, CompactStyle)>,
    pub(super) carried_non_reused: bool,
}

/// Clears transient per-commit flags on a retained host container in place (zero writes when
/// already clear), recording the pre-commit snapshot in `undo` and `delta` when changed.
#[inline]
pub(super) fn reset_container_node(
    tree: &mut types::TreeState,
    slot: usize,
    undo: &mut types::CommitUndo,
    delta: &mut types::CommitDelta,
) {
    let n = tree.node(slot);
    if n.scale_track() || n.group_fade() || n.virtual_mount() {
        tree.record_node_mutation(slot, undo, Some(delta));
        let n = tree.node_mut(slot);
        n.set_scale_track(false);
        n.set_group_fade(false);
        n.set_virtual_mount(false);
    }
}

#[inline]
fn clone_container_style(taffy: &LayoutEngine, slot: SlotId) -> (CompactStyle, bool) {
    let style = taffy.style(slot).clone();
    let parent_row = matches!(style.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse);
    (style, parent_row)
}

#[inline]
fn take_plan_child(plan: &mut SplicePlan) -> El {
    plan.child.take().expect("every splice plan produced a child element")
}

/// Removes local layout overrides belonging to any live slot in `slots`, recording each removed
/// entry in `undo` so `OldTreeView` and rollback retain the exact pre-commit override map.
#[inline]
pub(super) fn strip_slot_overrides(
    tree: &mut types::TreeState,
    slots: &[usize],
    undo: &mut types::CommitUndo,
) {
    if tree.local_overrides.is_empty() {
        return;
    }
    for &s in slots {
        if let Some(n) = tree.get_node(s)
            && n.geom_flags.has_local_override()
        {
            let id = n.id;
            tree.clear_override(id, Some(undo));
        }
    }
}

/// Clears and returns `pending` staging vector to `memo_reuse`.
#[inline]
pub(super) fn recycle_pending(
    memo_reuse: &mut memo_reuse::MemoReuseCache,
    mut pending: Vec<memo_reuse::PendingFlat>,
) {
    pending.clear();
    memo_reuse.pending_scratch = pending;
}

impl Measurement<'_> {
    /// Extracts `plan`'s child element, flattens it directly into `self.tree` under
    /// `plan.container_slot` with `scope_parent = Some(container_slot)`, replaces the container's
    /// direct child list in `SlotTopo`, and syncs the container's Taffy node via
    /// `sync_node_hinted`. Returns the container's dirty bit.
    #[inline(never)]
    pub(super) fn flatten_splice_child(
        &mut self,
        plan: &mut SplicePlan,
        allow_memo_reuse: bool,
        scale: f32,
        bufs: &mut SpliceFlattenBufs<'_>,
    ) -> bool {
        let container_slot = plan.container_slot;
        let tree: &mut types::TreeState = &mut self.tree;
        let (container_id, container_taffy, container_motion, container_in_row) = {
            let c = tree.node(container_slot);
            (c.id, c.taffy, tree.tables.node_motion(c), c.in_row())
        };
        let (container_style, parent_row) = clone_container_style(bufs.taffy, container_taffy);
        bufs.path_buf.clear();
        bufs.path_buf.push_str(tree.node(container_slot).path.as_str());
        let empty_committed = HashMap::default();
        let mut memo_ctx = memo_reuse::MemoFlattenCtx {
            committing: self.committing,
            committed: if allow_memo_reuse { &self.memo_reuse.flattened } else { &empty_committed },
            committed_lists: &empty_committed,
            committed_siblings: None,
            parked: None,
            retained: None,
            pending: std::mem::take(bufs.pending),
            foreground: self.defaults.foreground,
            live_clock: Some((self.live_clock, self.clock)),
            lands: false,
            missed_virtual_memo: false,
            frozen_texts: self.frozen_texts,
            frozen_applied: 0,
            reused_count: 0,
            scope_parent: Some(container_slot),
        };
        let (kid_slot, kid_dirty) = flatten::flatten_with_buf(
            take_plan_child(plan),
            flatten::Place::child(container_slot, 0, container_motion, container_in_row, parent_row),
            &mut flatten::FlattenTarget {
                path_buf: bufs.path_buf,
                taffy: bufs.taffy,
                tree,
                delta: &mut self.delta,
                undo: &mut self.undo,
                scale,
                memo_ctx: &mut memo_ctx,
            },
        );
        *bufs.pending = memo_ctx.pending;
        *bufs.reused_count += memo_ctx.reused_count;
        let new_children = [kid_slot.0 as usize];
        tree.replace_children(container_slot, &new_children, &mut self.undo, &mut self.delta);
        let child_mark = bufs.taffy.begin_children();
        super::super::flatten::push_layout_slot(tree, bufs.taffy, kid_slot);
        let (synced_slot, dirty) = bufs.taffy.sync_node_hinted(
            container_id.0,
            Some(container_taffy),
            container_slot as u32,
            container_style,
            None,
            false,
            child_mark,
            kid_dirty,
        );
        debug_assert_eq!(synced_slot, container_taffy);
        debug_assert_eq!(synced_slot.0 as usize, container_slot);
        dirty
    }

    #[cold]
    #[inline(never)]
    pub(super) fn rollback_splice_undo(&mut self) {
        if let Some(cp) = self.splice_undo.take() {
            cp.rollback_measurement(self);
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn rollback_splice(&mut self, mut rb: SpliceRollback) -> SpliceOutcome {
        rb.taffy.abort_partial_commit();
        self.tree.rollback_undo(&mut self.undo);
        self.delta.clear();
        self.tree.node_index.clear_solve_meta();
        measurement::restore_departing_glides(&mut self.tree, self.departing_glides);
        recycle_pending(self.memo_reuse, rb.pending);
        *self.layout = rb.taffy;
        self.rollback_splice_undo();
        self.splice_fallback(rb.reason)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn reset_and_mark_full_solve(
        &mut self,
        taffy: &mut LayoutEngine,
        plans: &[SplicePlan],
        can_subtree: bool,
        text_epoch_changed: bool,
    ) {
        let tree: &types::TreeState = &self.tree;
        mark_plans_dirty_to_root(taffy, tree, plans, can_subtree);
        if text_epoch_changed {
            for s in tree.walk_present() {
                let n = tree.node(s);
                if n.text().is_some() {
                    taffy.mark_dirty_and_ancestors(
                        n.taffy,
                        std::iter::successors(n.parent(), |&p| tree.parent_of(p))
                            .map(|p| tree.node(p).taffy),
                    );
                }
            }
        }
    }

    #[inline(never)]
    pub(super) fn verify_full_splice_bounds(
        &mut self,
        tx: &Tx,
        b: &FullSpliceBounds<'_>,
    ) -> Option<RetainedFallbackReason> {
        if !self.focused_controls_survived(b.plans, self.curr_geom(b.layout)) {
            return Some(RetainedFallbackReason::FocusOrIme);
        }
        if b.too_many_siblings
            && !b.plans.iter().all(|p| {
                has_definite_size(b.layout.style(self.tree.node(p.container_slot).taffy))
            })
        {
            return Some(RetainedFallbackReason::LayoutBoundsChanged);
        }
        let bounds_ok = {
            let new_g = self.curr_geom(b.layout);
            let tree: &types::TreeState = &self.tree;
            let pair_ok = |slot: usize, old_local: MRect, old_target: [f32; 4]| {
                rect_close(old_local, new_g.local_tree(tree, slot))
                    && arr_close(old_target, new_g.target_tree(tree, slot))
            };
            b.plans.iter().all(|p| pair_ok(p.container_slot, p.old_local, p.old_target))
                && b.spine_nodes.iter().all(|&(s, ol, ot)| pair_ok(s, ol, ot))
                && b.spine_siblings.iter().all(|&(s, ol, ot)| pair_ok(s, ol, ot))
        };
        if !bounds_ok {
            return Some(RetainedFallbackReason::LayoutBoundsChanged);
        }
        if crate::el::used::USED_VIRTUAL.load(std::sync::atomic::Ordering::Relaxed)
            && (!self.virtuals.is_empty() || !self.virtual_items.is_empty())
        {
            let in_dirty = |p: &str| b.plans.iter().any(|plan| path_eq_or_under(p, &plan.path));
            let dirty_retry = b.any_dirty_virtual
                && self.measure_virtuals_matching(
                    b.layout,
                    tx.commit.pins_bottom(),
                    Some(tx),
                    in_dirty,
                );
            if dirty_retry || self.windows_move_excluding(b.layout, in_dirty) {
                return Some(RetainedFallbackReason::LayoutBoundsChanged);
            }
        }
        None
    }

    #[inline(never)]
    pub(super) fn finish_measured_splice(
        mut self,
        plans: Vec<SplicePlan>,
        base_a11y_active: bool,
        extra_a11y_read: bool,
        parts: SpliceMeasuredParts,
    ) -> SpliceOutcome {
        if let Some(read) = &mut self.a11y_view
            && (read.is_some() || extra_a11y_read)
        {
            **read = Some(base_a11y_active);
        }
        let retained_rebuilt = plans.len() as u64;
        let retained_region_reads: Vec<(u64, crate::memo::RetainedRegionReads)> =
            plans.iter().map(|p| (p.id, p.region_reads)).collect();
        #[cfg(debug_assertions)]
        let retained_snapshots: Vec<(u64, Vec<String>)> =
            plans.into_iter().map(|p| (p.id, p.snapshot)).collect();

        self.recycle_windowed_scratch();
        SpliceOutcome::Measured(Measured {
            kind: relayout::CommitKind::Retained,
            layout: parts.layout,
            owns_layout: true,
            rehydrated_layout: false,
            delta: std::mem::take(&mut self.delta),
            undo: std::mem::take(&mut self.undo),
            commit_phase: measurement::LayoutCommitPhase::Partial,
            probe_tree: None,
            memo_reused_count: parts.memo_reused_count,
            reduced_motion: self.reduced_motion,
            time_scale: self.time_scale,
            zoom: self.zoom,
            defaults: self.defaults,
            titlebar: self.titlebar,
            caret_read: self.caret_read,
            window_size_read: None,
            wm_state_read: None,
            window_focused_read: None,
            primary_pointer_read: None,
            edr_headroom_read: Some(self.edr_headroom_read),
            shader_status_reads: Some(self.shader_status_reads),
            shader_reads_epoch: self.shader_reads_epoch.get(),
            network_status_read: Some(self.network_status_read),
            input_source_read: Some(self.input_source_read),
            shortcuts_inhibit_status_read: Some(self.shortcuts_inhibit_status_read),
            blur_allowed_read: None,
            system_screen_reader_read: None,
            clock_generation_read: None,
            keyboard_inset_read: None,
            view_wall_wake: None,
            app_drag_read: None,
            layout_reads: self.layout_reads,
            memo_flattened: Some(parts.pending),
            selection: Vec::new(),
            above_fit_styles: parts.above_fit_styles,
            root_authored_height: None,
            carried_non_reused: parts.carried_non_reused,
            retained_rebuilt,
            retained_region_reads,
            eager_scroll_culls: self.eager_scroll_culls.take(),
            virtual_splice_rollback: self.splice_undo.take().map(Box::new),
            #[cfg(debug_assertions)]
            retained_snapshots,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use crate::{Cx, El, Env, RetainedRegion, Runtime, col, el};

    #[test]
    fn retype_replacement_in_retained_builder_does_not_leak_to_next_plan() {
        struct State {
            region_a: RetainedRegion,
            region_b: RetainedRegion,
            saved: RefCell<Option<Cx<()>>>,
            replace_a: bool,
            seen_b_url: RefCell<Option<String>>,
            views: Cell<u32>,
        }

        fn view(s: &State, _cx: &mut Cx<State>) -> El {
            s.views.set(s.views.get() + 1);
            let panel_a = s
                .region_a
                .view("panel-a", |s: &State, cx: &mut Cx<State>| {
                    if s.saved.borrow().is_none() {
                        *s.saved.borrow_mut() = Some(cx.retype());
                    } else if s.replace_a {
                        let saved = s.saved.borrow();
                        if let Some(prev) = saved.as_ref() {
                            *cx = prev.retype();
                        }
                    }
                    el().key("a").w_full().h_full()
                })
                .size(160.0, 40.0);
            let panel_b = s
                .region_b
                .view("panel-b", |s: &State, cx: &mut Cx<State>| {
                    *s.seen_b_url.borrow_mut() = cx.current_url().map(str::to_owned);
                    el().key("b").w_full().h_full()
                })
                .size(160.0, 40.0);
            col().key("root").w_full().h_full().child(panel_a).child(panel_b)
        }

        let mut rt = Runtime::new(
            State {
                region_a: RetainedRegion::new(),
                region_b: RetainedRegion::new(),
                saved: RefCell::new(None),
                replace_a: false,
                seen_b_url: RefCell::new(None),
                views: Cell::new(0),
            },
            view,
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.set_current_url(Some("https://app.example/old"));
        rt.frame(0.0);
        assert_eq!(rt.state.views.get(), 1);
        assert_eq!(rt.state.seen_b_url.borrow().as_deref(), Some("https://app.example/old"));

        rt.set_current_url(Some("https://app.example/new"));
        rt.frame(0.0);
        assert_eq!(rt.state.views.get(), 2);
        assert_eq!(rt.state.seen_b_url.borrow().as_deref(), Some("https://app.example/new"));

        rt.update_retained(|s, tx| {
            s.replace_a = true;
            tx.instant();
            assert!(s.region_a.invalidate());
            assert!(s.region_b.invalidate());
        });
        rt.frame(0.0);
        assert_eq!(rt.state.views.get(), 2);
        assert_eq!(rt.retained_stats().splices, 1);
        assert_eq!(rt.retained_stats().fallbacks, 0);
        assert_eq!(rt.state.seen_b_url.borrow().as_deref(), Some("https://app.example/new"));
    }
}
