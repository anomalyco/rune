//! Expansion, isolated splicing, automatic fallback, and explicit debug staleness verification for
//! [`RetainedRegion`](crate::RetainedRegion).

use std::rc::Rc;

use crate::memo::retained::{RetainedBuilderFn, RetainedFallbackReason};

use super::*;

mod apply;
mod bounds;
#[doc(hidden)] pub mod eligibility;
#[doc(hidden)] pub mod expand;
mod inplace;
#[doc(hidden)] pub mod plan;
#[doc(hidden)] pub mod solve;
mod topology;
#[doc(hidden)] pub mod virtuals;
#[doc(hidden)] pub use virtuals::VirtualSpliceCheckpoint;
// `repair_child_keys` is also consumed by `expand.rs` and `apply.rs` via `use super::*`.
use eligibility::{path_eq_or_under, repair_child_keys};
use solve::{UntouchedScan, is_independent_subtree_container};

/// Whether isolated `CommitKind::Retained` subtree splicing is compiled in. When off,
/// `El::retained` still expands normally during full rebuilds and falls back to `Rebuild`.
#[inline(always)]
#[doc(hidden)] pub const fn retained_splice_enabled() -> bool {
    cfg!(any(feature = "retained-region", test, feature = "test-helpers"))
}

/// Whether `RetainedRegion` runtime paths may execute in this process (`true` unconditionally
/// under `hot` so a freshly reloaded `cdylib` can mount a region before the host latch flips).
#[inline(always)]
#[doc(hidden)] pub fn retained_region_active() -> bool {
    cfg!(feature = "hot") || crate::el::used::retained_region_used()
}

/// Maximum direct children of spine ancestors whose rects are checked individually after a splice.
/// Beyond this threshold, isolated full-solve splicing requires explicit definite width and height
/// on every dirty host container.
const MAX_CHECKED_SIBLINGS: usize = 256;

#[allow(
    clippy::large_enum_variant,
    reason = "built, matched and dropped in one call; boxing would only add an extra allocation"
)]
#[doc(hidden)] pub enum SpliceOutcome {
    Measured(Measured),
    Fallback,
}

#[doc(hidden)] pub struct SplicePlan {
    #[doc(hidden)] pub id: u64,
    #[doc(hidden)] pub path: String,
    #[doc(hidden)] pub container_slot: usize,
    old_interior: Vec<usize>,
    old_local: MRect,
    old_target: [f32; 4],
    #[cfg(debug_assertions)]
    old_inset: [f32; 4],
    #[doc(hidden)] pub dirty: bool,
    provided: Option<Rc<cx::provided::ScopeNode>>,
    builder: RetainedBuilderFn,
    #[doc(hidden)] pub child: Option<El>,
    region_reads: crate::memo::RetainedRegionReads,
    prev_keyboard_shift: Option<crate::KeyboardShift>,
    #[doc(hidden)] pub expected_focused_input: Option<String>,
    expected_focused_control: Option<plan::ExpectedFocusedControl>,
    #[doc(hidden)] pub windowed_virtuals: Vec<String>,
    #[cfg(debug_assertions)]
    snapshot: Vec<String>,
}

impl Measurement<'_> {
    /// Re-runs only dirty [`RetainedRegion`](crate::RetainedRegion) builders in deterministic
    /// first-seen ingress order, splices their flattened subtrees directly into `self.tree` under
    /// `CommitPhase::PartialFlattening` without calling root `view()`, and rolls back cleanly to
    /// [`SpliceOutcome::Fallback`] if layout bounds, focus/IME, window settings, parent presence,
    /// or subtree eligibility fail.
    #[inline]
    #[doc(hidden)] pub fn splice_retained(
        mut self,
        text: &mut TextSystem,
        tx: &Tx,
        prev_above_fit: &[(usize, CompactStyle)],
        ingress_order: Vec<u64>,
        allow_in_place: bool,
    ) -> SpliceOutcome {
        if !retained_splice_enabled() || !retained_region_active() {
            self.recycle_all_scratch();
            return SpliceOutcome::Fallback;
        }
        self.splice_retained_cold(text, tx, prev_above_fit, ingress_order, allow_in_place)
    }

    #[cold]
    #[inline(never)]
    fn splice_retained_cold(
        mut self,
        text: &mut TextSystem,
        tx: &Tx,
        prev_above_fit: &[(usize, CompactStyle)],
        ingress_order: Vec<u64>,
        allow_in_place: bool,
    ) -> SpliceOutcome {
        if ingress_order.is_empty() {
            self.recycle_all_scratch();
            return SpliceOutcome::Fallback;
        }
        if self.retained.has_redacted {
            return self.splice_fallback(RetainedFallbackReason::UnsupportedSubtree);
        }
        if !self.tree.topo_is_synced() {
            self.tree.sync_topo();
        }
        let has_global_fit = self.retained.has_non_reusable_global || !prev_above_fit.is_empty();

        let mut rs = plan::take_retained_splice_scratch();
        let plan::RetainedSpliceScratch {
            dirty_ids,
            extra_shader_reads,
            extra_layout_reads,
            dirty_slots,
            interior_slots,
            inline_undo_ids,
            spine_nodes,
            spine_siblings,
            old_scratch,
        } = &mut *rs;
        if dirty_ids.capacity() < ingress_order.len() {
            dirty_ids.reserve(ingress_order.len());
        }
        let mut plans: Vec<SplicePlan> = Vec::with_capacity(ingress_order.len());

        for region_id in ingress_order {
            match self.plan_splice(region_id, &plans) {
                Ok(plan) => {
                    dirty_ids.insert(region_id);
                    plans.push(plan);
                }
                Err(reason) => return self.splice_fallback(reason),
            }
        }
        if has_global_fit
            && (!self.layout.supports_subtree_layout()
                || self.content_sizing.fits_any()
                || !plans.iter().all(|p| {
                    is_independent_subtree_container(self.layout, &self.tree, p.container_slot)
                }))
        {
            return self.splice_fallback(RetainedFallbackReason::UnsupportedSubtree);
        }

        let capture_loc = self.panic.enabled() && self.panic.capture_location();
        let emptied = self.panic.enabled().then(|| self.memo.emptied());
        let boundaries = self.enter_boundaries(false);
        let caret = self.caret.take();
        let memo_guard = crate::memo::enter_retained(
            std::mem::take(self.memo),
            &*dirty_ids,
            self.env,
            self.system_accent,
            self.system_reduced_motion,
            self.system_reduced_transparency,
            self.system_increased_contrast,
            self.languages_gen,
            crate::theme::blends_srgb(),
            self.memo_chrome_bits(),
            self.window_size,
            self.viewport_metrics,
            self.window_focused,
            self.a11y_active,
            caret.clone(),
            // `LayoutRects` wraps `Rc`-backed maps and slices; cloning bumps refcounts in O(1).
            self.layout_seen.clone(),
        );
        let view_time =
            crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::View);
        let base_a11y_active = self.a11y_active;
        let mut initial_cx = self.fresh_cx();
        initial_cx.caret = caret;
        let cx_base = apply::SpliceCxBase {
            a11y_active: base_a11y_active,
            zoom: self.zoom,
            reduced_motion: self.reduced_motion,
            time_scale: self.time_scale,
            defaults: &self.defaults,
            titlebar: self.titlebar,
        };
        apply::init_splice_cx(&mut initial_cx, &cx_base);
        self.key_diagnostics.begin_commit();
        let active_plan_idx = std::cell::Cell::new(None::<usize>);
        let mut reads = apply::SpliceBuilderReads::default();
        #[cfg(any(test, feature = "test-helpers"))]
        reads.built_order.reserve(plans.len());
        let mut builder_ctx = apply::SpliceBuilderCtx {
            base: &cx_base,
            state: self.app.states_ref(),
            cues: self.keyboard_cues,
            menubar: self.has_native_menubar,
            key_diagnostics: &mut *self.key_diagnostics,
            active_plan_idx: &active_plan_idx,
            extra_shader_reads: &mut *extra_shader_reads,
            extra_layout_reads: &mut *extra_layout_reads,
        };

        let mut emptied = emptied;
        let fallback = if self.panic.enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(capture_loc);
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                apply::run_splice_builders(
                    &mut plans,
                    &mut *text,
                    initial_cx,
                    &mut builder_ctx,
                    &mut reads,
                )
            })) {
                Ok(reason) => reason,
                Err(payload) => {
                    drop((memo_guard, view_time));
                    let el_ctx = active_plan_idx
                        .get()
                        .and_then(|idx| plans.get(idx))
                        .map(|p| p.path.as_str().to_owned());
                    self.note_remount_panic(
                        emptied.take().expect("panic recovery emptied cache"),
                        el_ctx.as_deref(),
                        payload,
                    );
                    boundaries.finish(self.panic);
                    return self.splice_fallback(RetainedFallbackReason::BuilderPanicked);
                }
            }
        } else {
            apply::run_splice_builders(
                &mut plans,
                &mut *text,
                initial_cx,
                &mut builder_ctx,
                &mut reads,
            )
        };
        if let Some(reason) = fallback {
            let (memo, _) = memo_guard.finish();
            boundaries.finish(self.panic);
            drop(view_time);
            self.restore_memo(memo);
            return self.splice_fallback(reason);
        }

        // Builders ran in deterministic ingress order above; sort plans by tree pre-order for
        // deterministic virtual windowing and in-place flattening.
        if plans.len() > 1 {
            let tree: &types::TreeState = &self.tree;
            rune_core::sort::small_sort_unstable_by(&mut plans, |a, b| {
                topology::preorder_less(tree, a.container_slot, b.container_slot)
            });
        }
        let any_plan_has_virtual = plans.iter().any(|p| {
            p.child
                .as_ref()
                .is_some_and(|c| c.flags.has(crate::el::ElFlags::HAS_VIRTUAL))
        });
        let any_dirty_virtual = any_plan_has_virtual
            || self
                .virtuals
                .keys()
                .any(|p| plans.iter().any(|plan| path_eq_or_under(p, &plan.path)))
            || self
                .virtual_items
                .keys()
                .any(|p| plans.iter().any(|plan| path_eq_or_under(p, &plan.path)));
        self.splice_undo = (any_dirty_virtual || !self.virtual_culled.is_empty())
            .then(|| VirtualSpliceCheckpoint::capture(&self, &plans));

        // Anchor only virtual lists under dirty plans while `self.tree` still holds live scroll
        // viewports, leaving exterior untouched lists completely unmutated.
        if any_dirty_virtual && !self.virtuals.is_empty() {
            self.anchor_virtuals_matching(|p| {
                plans.iter().any(|plan| path_eq_or_under(p, &plan.path))
            });
        }
        // Clear stale culled virtual row paths from prior commits before windowing/splicing
        // (saved in `splice_undo` for atomic rollback on fallback or discard).
        self.virtual_culled.clear();

        if any_plan_has_virtual {
            let win_res = if self.panic.enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(capture_loc);
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::text::lend(&mut *text, || self.window_retained_plans(&mut plans, tx))
                })) {
                    Ok(res) => res,
                    Err(payload) => {
                        drop((memo_guard, view_time));
                        self.rollback_splice_undo();
                        self.note_remount_panic(
                            emptied.take().expect("panic recovery emptied cache"),
                            None,
                            payload,
                        );
                        boundaries.finish(self.panic);
                        return self.splice_fallback(RetainedFallbackReason::BuilderPanicked);
                    }
                }
            } else {
                crate::text::lend(&mut *text, || self.window_retained_plans(&mut plans, tx))
            };
            if let Err(reason) = win_res {
                let (memo, _) = memo_guard.finish();
                boundaries.finish(self.panic);
                drop(view_time);
                self.restore_memo(memo);
                self.rollback_splice_undo();
                return self.splice_fallback(reason);
            }
        }

        let (memo, replayed) = memo_guard.finish();
        boundaries.finish(self.panic);
        drop(view_time);
        self.restore_memo(memo);
        let extra_a11y_read = reads.a11y || replayed.a11y_active;
        self.caret_read |= reads.caret || replayed.caret;
        self.edr_headroom_read |= reads.edr || replayed.edr_headroom;
        for hash in extra_shader_reads.drain(..).chain(replayed.shader_statuses) {
            cx::shader_status::note_shader_read(&mut self.shader_status_reads, hash);
        }
        self.network_status_read |= reads.network || replayed.network_status;
        self.input_source_read |= reads.input_source || replayed.input_source;
        self.shortcuts_inhibit_status_read |=
            reads.shortcuts_inhibit || replayed.shortcuts_inhibit_status;
        for read in extra_layout_reads.drain(..).chain(replayed.layout) {
            layout_read::note_read_at(&mut self.layout_reads, &read.key, read.same, read.at);
        }

        let scale = self.env.scale;
        let prev_text_epoch = text.text_epoch();
        text.sync_external_fonts();
        let text_epoch = text.text_epoch();
        let mut taffy = std::mem::replace(self.layout, LayoutEngine::with_capacity(0));
        let mut can_subtree = taffy.supports_subtree_layout()
            && !self.content_sizing.fits_any()
            && text_epoch == prev_text_epoch
            && plans
                .iter()
                .all(|p| is_independent_subtree_container(&taffy, &self.tree, p.container_slot));
        let exterior_clean = allow_in_place
            && can_subtree
            && plans.len() == 1
            && !any_dirty_virtual
            && !has_global_fit
            && self.layout_reads.is_empty()
            && !self.reflow_widths.is_some_and(|m| !m.is_empty())
            && !self.frozen_texts.is_some_and(|m| !m.is_empty());

        inplace::begin_partial_commit(
            &mut taffy,
            &self.tree,
            &plans,
            dirty_slots,
            &mut self.undo,
            &mut self.delta,
        );
        if !self.tree.local_overrides.is_empty() {
            for plan in &plans {
                apply::strip_slot_overrides(&mut self.tree, &plan.old_interior, &mut self.undo);
            }
        }
        let mut pending = std::mem::take(&mut self.memo_reuse.pending_scratch);
        let mut memo_reused_count = 0usize;
        pending.clear();
        let mut path_buf = std::mem::take(&mut self.memo_reuse.path_scratch);
        let mut post_flatten_blocker: Option<RetainedFallbackReason> = None;

        for plan in &mut plans {
            let container_slot = plan.container_slot;
            apply::reset_container_node(
                &mut self.tree,
                container_slot,
                &mut self.undo,
                &mut self.delta,
            );
            let allow_memo_reuse = !self.tree.node(container_slot).has_table_overflow()
                && post_flatten_blocker.is_none();
            let dirty = self.flatten_splice_child(
                plan,
                allow_memo_reuse,
                scale,
                &mut apply::SpliceFlattenBufs {
                    taffy: &mut taffy,
                    path_buf: &mut path_buf,
                    pending: &mut pending,
                    reused_count: &mut memo_reused_count,
                },
            );
            plan.dirty = dirty;
            inplace::remove_unmounted_interior(
                &taffy,
                &mut self.tree,
                container_slot,
                &plan.old_interior,
                &mut self.undo,
                &mut self.delta,
            );
            if let Some(reason) = plan.verify_flattened(
                &self.tree,
                self.retained,
                self.defaults.web_focus,
                &mut can_subtree,
            ) && (reason == RetainedFallbackReason::FocusOrIme
                || post_flatten_blocker.is_none())
            {
                post_flatten_blocker = Some(reason);
            }
        }
        path_buf.clear();
        self.memo_reuse.path_scratch = path_buf;

        if let Some(reason) = post_flatten_blocker {
            return self.rollback_splice(apply::SpliceRollback { taffy, pending, reason });
        }
        let Some(root_slot) = self.tree.root_slot() else {
            return self.rollback_splice(apply::SpliceRollback {
                taffy,
                pending,
                reason: RetainedFallbackReason::ParentMissing,
            });
        };
        let root_id = self.tree.node(root_slot).taffy;

        let mut scan = UntouchedScan::new(text_epoch, scale.to_bits());
        let (preserved_above_fit, above_fit_ok) = if can_subtree && has_global_fit {
            topology::preserve_above_fit(prev_above_fit, &self.tree, &plans)
        } else {
            (Vec::new(), prev_above_fit.is_empty())
        };
        if can_subtree && !exterior_clean {
            can_subtree =
                topology::scan_exterior_for_subtree(&self.tree, &plans, has_global_fit, &mut scan);
            if can_subtree && !scan.external_dep_nodes.is_empty() {
                old_scratch.populate(self.tree.slot_cap(), &self.undo, &self.delta.inserted);
                let touches = {
                    let old_view = self.tree.old_tree_view(old_scratch, &self.undo);
                    solve::external_deps_touch_plans(
                        &scan.external_dep_nodes,
                        &self.tree,
                        old_view,
                        &plans,
                    )
                };
                old_scratch.reset(&self.undo);
                if touches {
                    can_subtree = false;
                }
            }
            if can_subtree && has_global_fit {
                can_subtree = above_fit_ok && self.global_fit_unchanged(&taffy, &scan);
            }
        }
        #[cfg(debug_assertions)]
        if can_subtree {
            debug_assert!(plans.iter().all(|p| {
                is_independent_subtree_container(&taffy, &self.tree, p.container_slot)
            }));
        }

        let mut too_many_siblings = false;
        let (layout, above_fit_styles, carried_non_reused) = if can_subtree
            && self.try_solve_retained_subtrees(
                text,
                &mut taffy,
                &plans,
                &scan,
                old_scratch,
                interior_slots,
                inline_undo_ids,
                text_epoch,
            )
        {
            (taffy, preserved_above_fit, false)
        } else if has_global_fit {
            let reason = if can_subtree && text.text_epoch() == text_epoch {
                RetainedFallbackReason::LayoutBoundsChanged
            } else {
                RetainedFallbackReason::UnsupportedSubtree
            };
            return self.rollback_splice(apply::SpliceRollback { taffy, pending, reason });
        } else {
            let text_epoch_changed = text.text_epoch() != text_epoch;
            let mut on_spine = std::mem::take(&mut self.memo_reuse.remount_spine);
            topology::build_spine_mask(&self.tree, &plans, &mut on_spine);
            if text_epoch_changed {
                old_scratch.populate(self.tree.slot_cap(), &self.undo, &self.delta.inserted);
                too_many_siblings = {
                    let old_view = self.tree.old_tree_view(old_scratch, &self.undo);
                    let prev_g = self.prev_geom(&taffy);
                    inplace::snapshot_spine_bounds(
                        &self.tree,
                        &plans,
                        &on_spine,
                        spine_nodes,
                        spine_siblings,
                        |s| (prev_g.local_old(&old_view, s), prev_g.target_old(&old_view, s)),
                    )
                };
                old_scratch.reset(&self.undo);
            } else {
                let prev_g = self.prev_geom(&taffy);
                too_many_siblings = inplace::snapshot_spine_bounds(
                    &self.tree,
                    &plans,
                    &on_spine,
                    spine_nodes,
                    spine_siblings,
                    |s| (prev_g.local_tree(&self.tree, s), prev_g.target_tree(&self.tree, s)),
                );
            }
            on_spine.clear();
            self.memo_reuse.remount_spine = on_spine;
            self.reset_and_mark_full_solve(&mut taffy, &plans, can_subtree, text_epoch_changed);
            self.solve(text, taffy, root_id)
        };

        if let Some(reason) = self.verify_full_splice_bounds(
            tx,
            &apply::FullSpliceBounds {
                plans: &plans,
                layout: &layout,
                spine_nodes: spine_nodes.as_slice(),
                spine_siblings: spine_siblings.as_slice(),
                too_many_siblings,
                any_dirty_virtual,
            },
        ) {
            return self.rollback_splice(apply::SpliceRollback {
                taffy: layout,
                pending,
                reason,
            });
        }

        // Leave `layout` in `CommitPhase::PartialFlattening`: `finalize_apply` calls
        // `finish_partial_commit()` after `mark_slot_exiting`, while `discard_measured` calls
        // `abort_partial_commit()` + `rollback_undo` if `settle_reads_and_focus` retries.
        let parts = apply::SpliceMeasuredParts {
            layout,
            pending,
            memo_reused_count,
            above_fit_styles,
            carried_non_reused,
        };
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.retained.last_splice_order = reads.built_order;
        }
        self.finish_measured_splice(plans, base_a11y_active, extra_a11y_read, parts)
    }
}
