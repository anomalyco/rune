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
#[doc(hidden)] pub use inplace::{InPlaceApplyInfo, InPlaceRetainedPatch, restore_in_place_patch};
use inplace::InPlaceAttempt;
#[doc(hidden)] pub mod plan;
#[doc(hidden)] pub mod solve;
mod topology;
#[doc(hidden)] pub mod virtuals;
#[doc(hidden)] pub use virtuals::VirtualSpliceCheckpoint;
// `repair_child_keys` is also consumed by `expand.rs` and `apply.rs` via `use super::*`.
use eligibility::{
    extend_coalesceable_keyed_leaf_run, move_slice_preserving_inputs, path_eq_or_under,
    repair_child_keys,
};
use solve::{UntouchedScan, is_independent_subtree_container};

/// Whether `RetainedRegion` runtime paths may execute in this process (`true` unconditionally
/// under `hot` so a freshly reloaded `cdylib` can mount a region before the host latch flips).
#[inline(always)]
#[doc(hidden)] pub fn retained_region_active() -> bool {
    cfg!(feature = "hot") || crate::el::used::retained_region_used()
}

/// Maximum direct children of spine ancestors whose rects are checked individually after a splice.
/// Beyond this threshold, isolated splicing requires explicit definite width and height on every
/// dirty host container.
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
    old_idx: usize,
    subtree_end: usize,
    #[doc(hidden)] pub new_idx: usize,
    #[doc(hidden)] pub new_subtree_end: usize,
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
    /// first-seen ingress order, splices their flattened subtrees into the committed tree without
    /// calling root `view()`, and rolls back cleanly to [`SpliceOutcome::Fallback`] if layout
    /// bounds, focus/IME, window settings, parent presence, or subtree eligibility fail.
    #[inline]
    #[doc(hidden)] pub fn splice_retained(
        mut self,
        text: &mut TextSystem,
        tx: &Tx,
        prev_above_fit: &[(usize, CompactStyle)],
        ingress_order: Vec<u64>,
        allow_in_place: bool,
    ) -> SpliceOutcome {
        if !retained_region_active() {
            self.recycle_all_scratch(); return SpliceOutcome::Fallback;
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
            self.recycle_all_scratch(); return SpliceOutcome::Fallback;
        }
        if self.retained.has_redacted {
            return self.splice_fallback(RetainedFallbackReason::UnsupportedSubtree);
        }
        let has_global_fit = self.retained.has_non_reusable_global || !prev_above_fit.is_empty();

        let old_len = self.nodes.len();
        let mut rs = plan::take_retained_splice_scratch(); let plan::RetainedSpliceScratch { dirty_ids, extra_shader_reads, extra_layout_reads, parked_prev, spine_nodes, spine_siblings } = &mut *rs; if dirty_ids.capacity() < ingress_order.len() { dirty_ids.reserve(ingress_order.len()); }
        let mut plans: Vec<SplicePlan> = Vec::with_capacity(ingress_order.len());

        for region_id in ingress_order {
            match self.plan_splice(region_id, old_len, &plans) {
                Ok(plan) => {
                    dirty_ids.insert(region_id);
                    plans.push(plan);
                }
                Err(reason) => return self.splice_fallback(reason),
            }
        }
        if has_global_fit
            && {
                let layout: &LayoutEngine = self.layout;
                let old_nodes: &[Node] = self.nodes;
                !layout.supports_subtree_layout()
                    || self.content_sizing.fits_any()
                    || !plans
                        .iter()
                        .all(|p| is_independent_subtree_container(layout, old_nodes, p.old_idx))
            }
        {
            return self.splice_fallback(RetainedFallbackReason::UnsupportedSubtree);
        }

        let capture_loc = self.panic.enabled() && self.panic.capture_location();
        let emptied = self.panic.enabled().then(|| self.memo.emptied()); let boundaries = self.enter_boundaries(false);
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
            self.window_focused, self.a11y_active,
            caret.clone(),
            // `LayoutRects` wraps `Rc`-backed maps and slices; cloning bumps refcounts in O(1).
            self.layout_seen.clone(),
        );
        let view_time = crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::View);
        let base_a11y_active = self.a11y_active;
        let mut initial_cx = self.fresh_cx();
        initial_cx.caret = caret;
        let cx_base = apply::SpliceCxBase {
            a11y_active: base_a11y_active, zoom: self.zoom,
            reduced_motion: self.reduced_motion, time_scale: self.time_scale,
            defaults: &self.defaults, titlebar: self.titlebar,
            env: self.env, window_size: self.window_size,
            viewport_metrics: self.viewport_metrics, window_key: &self.window_key,
            wm_state: self.wm_state, titlebar_inset: self.titlebar_inset,
            chrome: self.chrome, maximized: self.maximized, full_screen: self.full_screen,
            has_native_menubar: self.has_native_menubar, app_menu_title: &self.app_menu_title,
            window_backdrop: self.window_backdrop,
            window_backdrop_supported: self.window_backdrop_supported,
            renderer_kind: self.renderer_kind, render_tier: self.render_tier,
            gpu_adapter_info: &self.gpu_adapter_info,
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
                apply::run_splice_builders(&mut plans, &mut *text, initial_cx, &mut builder_ctx, &mut reads)
            })) {
                Ok(reason) => reason,
                Err(payload) => {
                    drop((memo_guard, view_time));
                    let el_ctx = active_plan_idx.get().and_then(|idx| plans.get(idx)).map(|p| p.path.as_str().to_owned());
                    self.note_remount_panic(emptied.take().expect("panic recovery emptied cache"), el_ctx.as_deref(), payload); boundaries.finish(self.panic);
                    return self.splice_fallback(RetainedFallbackReason::BuilderPanicked);
                }
            }
        } else {
            apply::run_splice_builders(&mut plans, &mut *text, initial_cx, &mut builder_ctx, &mut reads)
        };
        if let Some(reason) = fallback {
            let (memo, _) = memo_guard.finish(); boundaries.finish(self.panic);
            drop(view_time);
            self.restore_memo(memo);
            return self.splice_fallback(reason);
        }

        // Builders ran in deterministic ingress order above; now sort plans by tree pre-order for
        // virtual windowing and linear emission into the dense `Vec<Node>` buffer.
        rune_core::sort::small_sort_unstable_by(&mut plans, |a, b| a.old_idx < b.old_idx);
        let any_plan_has_virtual = plans.iter().any(|p| {
            p.child
                .as_ref()
                .is_some_and(|c| c.flags.has(crate::el::ElFlags::HAS_VIRTUAL))
        });
        let any_dirty_virtual = any_plan_has_virtual
            || self.virtuals.keys().any(|p| plans.iter().any(|plan| path_eq_or_under(p, &plan.path)))
            || self.virtual_items.keys().any(|p| plans.iter().any(|plan| path_eq_or_under(p, &plan.path)));
        self.splice_undo = (any_dirty_virtual || !self.virtual_culled.is_empty())
            .then(|| VirtualSpliceCheckpoint::capture(&self, &plans));

        // Anchor only virtual lists under dirty plans while `self.nodes` still holds live scroll
        // viewports, leaving exterior untouched lists completely unmutated.
        if any_dirty_virtual && !self.virtuals.is_empty() {
            self.anchor_virtuals_matching(|p| plans.iter().any(|plan| path_eq_or_under(p, &plan.path)));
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
                        self.note_remount_panic(emptied.take().expect("panic recovery emptied cache"), None, payload); boundaries.finish(self.panic);
                        return self.splice_fallback(RetainedFallbackReason::BuilderPanicked);
                    }
                }
            } else {
                crate::text::lend(&mut *text, || self.window_retained_plans(&mut plans, tx))
            };
            if let Err(reason) = win_res {
                let (memo, _) = memo_guard.finish(); boundaries.finish(self.panic);
                drop(view_time);
                self.restore_memo(memo);
                self.rollback_splice_undo();
                return self.splice_fallback(reason);
            }
        }

        let (memo, replayed) = memo_guard.finish(); boundaries.finish(self.panic);
        drop(view_time);
        self.restore_memo(memo);
        let extra_a11y_read = reads.a11y || replayed.a11y_active;
        self.caret_read |= reads.caret || replayed.caret;
        self.edr_headroom_read |= reads.edr || replayed.edr_headroom;
        for hash in extra_shader_reads.drain(..).chain(replayed.shader_statuses) {
            cx::shader_status::note_shader_read(&mut self.shader_status_reads, hash);
        }
        self.network_status_read |= reads.network || replayed.network_status;
        self.shortcuts_inhibit_status_read |= reads.shortcuts_inhibit || replayed.shortcuts_inhibit_status;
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
                .all(|p| is_independent_subtree_container(&taffy, self.nodes, p.old_idx));
        let in_place_ready = if allow_in_place
            && can_subtree
            && plans.len() == 1
            && !any_dirty_virtual
            && !has_global_fit
        {
            match self.try_splice_retained_inplace(text, &mut taffy, &mut plans, text_epoch, scale) {
                InPlaceAttempt::Skip => None,
                InPlaceAttempt::Ready(ready) => Some(ready),
                InPlaceAttempt::Fallback(reason) => {
                    *self.layout = taffy;
                    self.rollback_splice_undo();
                    return self.splice_fallback(reason);
                }
            }
        } else {
            None
        };
        let parts = if let Some(ready) = in_place_ready {
            apply::SpliceMeasuredParts {
                layout: taffy, nodes: Vec::new(), pending: ready.pending, reused: ready.reused,
                above_fit_styles: Vec::new(), carried_non_reused: false,
                in_place_retained: Some(ready.patch),
            }
        } else {
        if self.reset_next_overrides_from_prev() {
            for plan in &plans {
                apply::strip_node_overrides(
                    &mut self.next_overrides,
                    &self.nodes[(plan.old_idx + 1)..plan.subtree_end],
                );
            }
        }
        let mut on_spine = std::mem::take(&mut self.memo_reuse.remount_spine);
        topology::build_spine_mask(self.nodes, &plans, &mut on_spine);
        let mut scan = UntouchedScan::new(text_epoch, scale.to_bits());
        taffy.begin_commit();
        let mut nodes = std::mem::take(self.spare_nodes);
        nodes.clear();
        types::reserve_quarter_octave(&mut nodes, old_len.max(32));
        let mut pending = std::mem::take(&mut self.memo_reuse.pending_scratch);
        pending.clear();
        let mut reused = std::mem::take(&mut self.memo_reuse.reused_scratch);
        reused.clear();
        let mut path_buf = std::mem::take(&mut self.memo_reuse.path_scratch);
        let mut old_to_new = std::mem::take(&mut self.memo_reuse.remount_old_to_new);
        old_to_new.clear();
        old_to_new.resize(old_len, u32::MAX);
        let mut too_many_siblings = false;
        let mut post_flatten_blocker: Option<RetainedFallbackReason> = None;

        let mut plan_cursor = 0usize;
        let mut old_idx = 0usize;
        while old_idx < old_len {
            if plan_cursor < plans.len() && plans[plan_cursor].old_idx == old_idx {
                let has_more_plans = plan_cursor + 1 < plans.len();
                let plan = &mut plans[plan_cursor];
                plan_cursor += 1;

                let new_container_idx = nodes.len();
                plan.new_idx = new_container_idx;
                old_to_new[old_idx] = new_container_idx as u32;
                let slot = &mut self.nodes[old_idx];
                let old_parent = slot.parent();
                let container_moved = !slot.has_table_overflow();
                let mut container = if container_moved { Node::take_moved(slot) } else { Node::clone_moved(slot) };
                apply::reset_container_node(&mut container, old_parent.map(|p| old_to_new[p] as usize));
                // Keep prior target/local/inset intact for subtree-layout placement (cleared on full-solve fallback).
                nodes.push(container);
                reused.push(memo_reuse::ReusedSpan {
                    new_start: new_container_idx,
                    old_start: old_idx,
                    len: 1,
                    same_path: true,
                    moved: container_moved,
                });

                // Bound reuse strictly to `plan.old_idx + 1..plan.subtree_end`: earlier exterior
                // nodes already marked their Taffy slots used, earlier dirty plans' unclaimed slots
                // are parked as `Node::moved_stub` in `parked_prev`, `plan.old_idx` itself is a
                // `moved_stub` whenever `container_moved` is true, and `plan_old_limit` caps the
                // upper bound below trailing exterior nodes and later dirty plans.
                let plan_old_limit = self.memo.present_len.min(plan.subtree_end);
                let allow_memo_reuse = container_moved && post_flatten_blocker.is_none();
                #[cfg(debug_assertions)]
                let reused_before = reused.len();
                let dirty = self.flatten_splice_child(
                    plan,
                    apply::SpliceChildSpec {
                        parent_in_buf: new_container_idx,
                        taffy_node_idx: new_container_idx as u32,
                        old_cursor: (plan.old_idx + 1).min(plan_old_limit),
                        old_present_len: plan_old_limit,
                        allow_memo_reuse,
                        scale,
                    },
                    &mut apply::SpliceFlattenBufs {
                        taffy: &mut taffy,
                        nodes: &mut nodes,
                        path_buf: &mut path_buf,
                        pending: &mut pending,
                        reused: &mut reused,
                    },
                );
                #[cfg(debug_assertions)]
                for span in &reused[reused_before..] {
                    debug_assert!(
                        span.old_start > plan.old_idx && span.old_start + span.len <= plan.subtree_end,
                        "retained splice reused span {}..{} outside dirty plan {}..{}",
                        span.old_start,
                        span.old_start + span.len,
                        plan.old_idx + 1,
                        plan.subtree_end,
                    );
                }
                plan.dirty = dirty;
                plan.new_subtree_end = nodes.len();
                if let Some(reason) = plan.verify_flattened(
                    &nodes,
                    self.retained,
                    self.defaults.web_focus,
                    &mut can_subtree,
                ) && (reason == RetainedFallbackReason::FocusOrIme
                    || post_flatten_blocker.is_none())
                {
                    post_flatten_blocker = Some(reason);
                }
                if has_more_plans && post_flatten_blocker.is_none() {
                    for k in (plan.old_idx + 1)..plan.subtree_end {
                        if !self.nodes[k].is_moved_stub() {
                            let stub = Node::moved_stub(&self.nodes[k]);
                            parked_prev.push((k, std::mem::replace(&mut self.nodes[k], stub)));
                        }
                    }
                }
                old_idx = plan.subtree_end;
            } else if on_spine[old_idx] {
                if can_subtree && has_global_fit && self.nodes[old_idx].has_aspect_or_above_fit() {
                    can_subtree = false;
                }
                spine_nodes.push((old_idx, nodes.len()));
                let active_scan = if post_flatten_blocker.is_none()
                    && can_subtree
                    && !scan.has_external_dep
                {
                    Some(&mut scan)
                } else {
                    None
                };
                move_slice_preserving_inputs(
                    self.nodes,
                    old_idx..old_idx + 1,
                    &mut nodes,
                    &mut old_to_new,
                    &mut taffy,
                    &mut reused,
                    active_scan,
                );
                old_idx += 1;
            } else {
                let mut sub_end = old_idx + 1;
                while sub_end < old_len
                    && self.nodes[sub_end].parent().is_some_and(|p| p >= old_idx)
                {
                    sub_end += 1;
                }
                let old_parent = self.nodes[old_idx].parent();
                let is_spine_sibling = old_parent.is_some_and(|p| on_spine[p]);
                if is_spine_sibling {
                    if spine_siblings.len() < MAX_CHECKED_SIBLINGS {
                        spine_siblings.push((old_idx, nodes.len()));
                    } else {
                        too_many_siblings = true;
                    }
                }
                if sub_end == old_idx + 1
                    && sub_end < old_len
                    && self.nodes[old_idx].in_flow()
                    && let Some(old_p) = old_parent
                {
                    let limit = plans.get(plan_cursor).map_or(old_len, |p| p.old_idx.min(old_len));
                    sub_end = extend_coalesceable_keyed_leaf_run(
                        self.nodes,
                        &nodes,
                        &old_to_new,
                        &on_spine,
                        &taffy,
                        old_idx,
                        old_p,
                        limit,
                    );
                    if is_spine_sibling && !too_many_siblings && sub_end > old_idx + 1 {
                        let remaining = MAX_CHECKED_SIBLINGS - spine_siblings.len();
                        let extra = sub_end - old_idx - 1;
                        let new_base = nodes.len();
                        for k in 1..=extra.min(remaining) {
                            spine_siblings.push((old_idx + k, new_base + k));
                        }
                        if extra > remaining {
                            too_many_siblings = true;
                        }
                    }
                }
                let active_scan = if post_flatten_blocker.is_none()
                    && can_subtree
                    && !scan.has_external_dep
                {
                    Some(&mut scan)
                } else {
                    None
                };
                move_slice_preserving_inputs(
                    self.nodes,
                    old_idx..sub_end,
                    &mut nodes,
                    &mut old_to_new,
                    &mut taffy,
                    &mut reused,
                    active_scan,
                );
                old_idx = sub_end;
            }
        }

        for (k, orig) in parked_prev.drain(..) {
            self.nodes[k] = orig;
        }
        let (reindexed_above_fit, above_fit_ok) =
            topology::reindex_above_fit(prev_above_fit, &on_spine, &old_to_new, nodes.len());
        on_spine.clear();
        self.memo_reuse.remount_spine = on_spine;
        old_to_new.clear();
        self.memo_reuse.remount_old_to_new = old_to_new;
        path_buf.clear();
        self.memo_reuse.path_scratch = path_buf;

        taffy.finish_flatten();
        if let Some(reason) = post_flatten_blocker {
            return self.rollback_splice(
                &plans,
                apply::SpliceRollback { taffy, nodes, pending, reused, dirty_plans: true, reason },
            );
        }
        let root_id = nodes[0].taffy;
        let mut can_subtree = can_subtree
            && !scan.has_external_dep
            && (scan.external_dep_nodes.is_empty()
                || !solve::external_deps_touch_plans(
                    &scan.external_dep_nodes,
                    self.nodes,
                    &nodes,
                    &plans,
                ));
        self.next_origins.clear();
        if can_subtree {
            apply::copy_reused_origins(&mut self.next_origins, self.prev_origins, &reused, nodes.len());
        }
        if can_subtree && has_global_fit {
            can_subtree = above_fit_ok && self.global_fit_unchanged(&taffy, &nodes, &scan);
        }
        #[cfg(debug_assertions)]
        if can_subtree {
            debug_assert!(
                plans
                    .iter()
                    .all(|p| is_independent_subtree_container(&taffy, &nodes, p.new_idx))
            );
        }
        let (layout, nodes, above_fit_styles, carried_non_reused) = if can_subtree
            && self.try_solve_retained_subtrees(
                text,
                &mut taffy,
                &mut nodes,
                &plans,
                &reused,
                &scan,
                text_epoch,
            )
        {
            (taffy, nodes, reindexed_above_fit, false)
        } else if has_global_fit {
            let reason = if can_subtree && text.text_epoch() == text_epoch {
                RetainedFallbackReason::LayoutBoundsChanged
            } else {
                RetainedFallbackReason::UnsupportedSubtree
            };
            return self.rollback_splice(
                &plans,
                apply::SpliceRollback { taffy, nodes, pending, reused, dirty_plans: true, reason },
            );
        } else {
            let text_epoch_changed = text.text_epoch() != text_epoch;
            self.reset_and_mark_full_solve(&mut taffy, &mut nodes, &plans, can_subtree, text_epoch_changed);
            self.solve(text, taffy, root_id, nodes, &reused)
        };

        if let Some(reason) = self.verify_full_splice_bounds(
            tx,
            &apply::FullSpliceBounds {
                plans: &plans,
                nodes: &nodes,
                layout: &layout,
                spine_nodes: spine_nodes.as_slice(),
                spine_siblings: spine_siblings.as_slice(),
                too_many_siblings,
                any_dirty_virtual,
            },
        ) {
            return self.rollback_splice(
                &plans,
                apply::SpliceRollback {
                    taffy: layout,
                    nodes,
                    pending,
                    reused,
                    dirty_plans: can_subtree,
                    reason,
                },
            );
        }
        apply::SpliceMeasuredParts {
            layout, nodes, pending, reused, above_fit_styles, carried_non_reused,
            in_place_retained: None,
        }
        };

        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.retained.last_splice_order = reads.built_order;
        }
        self.finish_measured_splice(plans, base_a11y_active, extra_a11y_read, parts)
    }
}
