//! Expansion, isolated splicing, automatic fallback, and explicit debug staleness verification for
//! [`RetainedRegion`](crate::RetainedRegion).

use std::rc::Rc;

use crate::memo::retained::{RetainedBuilderFn, RetainedFallbackReason};

use super::*;

mod bounds;
#[doc(hidden)] pub mod eligibility;
#[doc(hidden)] pub mod expand;
mod inplace;
#[doc(hidden)] pub use inplace::{InPlaceApplyInfo, InPlaceRetainedPatch, restore_in_place_patch};
use inplace::InPlaceAttempt;
#[doc(hidden)] pub mod plan;
#[doc(hidden)] pub mod solve;
#[doc(hidden)] pub mod virtuals;
#[doc(hidden)] pub use virtuals::VirtualSpliceCheckpoint;
use eligibility::{
    arr_close, el_splice_blocker_with_focus, extend_coalesceable_keyed_leaf_run,
    move_slice_preserving_inputs, path_eq_or_under, rect_close, repair_child_keys,
};
use solve::{
    UntouchedScan, has_definite_size, is_independent_subtree_container, mark_plans_dirty_to_root,
};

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
        self,
        text: &mut TextSystem,
        tx: &Tx,
        prev_above_fit: &[(usize, CompactStyle)],
        ingress_order: Vec<u64>,
        allow_in_place: bool,
    ) -> SpliceOutcome {
        if !retained_region_active() {
            return SpliceOutcome::Fallback;
        }
        self.splice_retained_cold(text, tx, prev_above_fit, ingress_order, allow_in_place)
    }

    #[allow(clippy::too_many_arguments)]
    fn rollback_splice(
        &mut self,
        mut taffy: LayoutEngine,
        mut nodes: Vec<Node>,
        plans: &[SplicePlan],
        mut pending: Vec<memo_reuse::PendingFlat>,
        mut reused: Vec<memo_reuse::ReusedSpan>,
        dirty_plans: bool,
        reason: RetainedFallbackReason,
    ) -> SpliceOutcome {
        if dirty_plans {
            mark_plans_dirty_to_root(&mut taffy, &nodes, plans, true);
        }
        memo_reuse::restore_moved_nodes(self.nodes, &mut nodes, types::NodeGeom::prev(&taffy, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins), types::NodeGeom::with_overrides(&taffy, &self.next_overrides), &reused, self.departing_glides); self.next_origins.clear();
        self.node_index.rebuild(self.nodes.len());
        for (i, n) in self.nodes.iter().enumerate() {
            self.node_index.insert(n.id, i);
        }
        nodes.clear();
        *self.spare_nodes = nodes;
        pending.clear();
        reused.clear();
        self.memo_reuse.pending_scratch = pending;
        self.memo_reuse.reused_scratch = reused;
        *self.layout = taffy;
        if let Some(cp) = self.splice_undo.take() {
            cp.rollback_measurement(self);
        }
        self.retained.note_fallback(reason);
        SpliceOutcome::Fallback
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
            return SpliceOutcome::Fallback;
        }
        if self.retained.has_redacted {
            self.retained
                .note_fallback(RetainedFallbackReason::UnsupportedSubtree);
            return SpliceOutcome::Fallback;
        }
        let has_global_fit = self.retained.has_non_reusable_global || !prev_above_fit.is_empty();

        let old_len = self.nodes.len();
        let mut dirty_ids = HashSet::with_capacity_and_hasher(ingress_order.len(), Default::default());
        let mut plans: Vec<SplicePlan> = Vec::with_capacity(ingress_order.len());

        for region_id in ingress_order {
            match self.plan_splice(region_id, old_len, &plans) {
                Ok(plan) => {
                    dirty_ids.insert(region_id);
                    plans.push(plan);
                }
                Err(reason) => {
                    self.retained.note_fallback(reason);
                    return SpliceOutcome::Fallback;
                }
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
            self.retained
                .note_fallback(RetainedFallbackReason::UnsupportedSubtree);
            return SpliceOutcome::Fallback;
        }

        let capture_loc = self.panic.enabled() && self.panic.capture_location();
        let emptied = self.panic.enabled().then(|| self.memo.emptied()); let boundaries = self.enter_boundaries(false);
        let memo_guard = crate::memo::enter_retained(
            std::mem::take(self.memo),
            &dirty_ids,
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
            self.caret.clone(),
            self.layout_seen.clone(),
        );
        let view_time = crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::View);
        let base_a11y_active = self.a11y_active;
        let base_zoom = self.zoom;
        let base_reduced_motion = self.reduced_motion;
        let base_time_scale = self.time_scale;
        let base_defaults = self.defaults.clone();
        let base_titlebar = self.titlebar;
        let cues = self.keyboard_cues;
        let menubar = self.has_native_menubar;
        let template_cx = self.fresh_cx();
        let state = self.app.states_ref();
        let mut fallback: Option<RetainedFallbackReason> = None;
        let mut extra_a11y_read = false;
        let mut extra_caret_read = false;
        let mut extra_edr_read = false;
        let mut extra_shader_reads = Vec::new();
        let mut extra_network_read = false;
        let mut extra_shortcuts_inhibit_read = false;
        let mut extra_layout_reads = layout_read::LayoutReads::new();
        #[cfg(any(test, feature = "test-helpers"))]
        let mut built_order = Vec::with_capacity(plans.len());

        self.key_diagnostics.begin_commit();
        let key_diagnostics = &mut *self.key_diagnostics;
        let active_plan_idx = std::cell::Cell::new(None::<usize>);
        let mut run_builders = || {
            crate::text::lend(&mut *text, || {
                for (plan_idx, plan) in plans.iter_mut().enumerate() {
                    active_plan_idx.set(Some(plan_idx));
                    let mut sub_cx = template_cx.clone();
                    sub_cx.keyboard_inset_read = std::rc::Rc::new(std::cell::Cell::new(false));
                    sub_cx.a11y_active = base_a11y_active;
                    sub_cx.zoom = base_zoom;
                    sub_cx.reduced_motion = base_reduced_motion;
                    sub_cx.time_scale = base_time_scale;
                    sub_cx.defaults = base_defaults.clone();
                    sub_cx.titlebar = base_titlebar;
                    sub_cx.provided = plan.provided.clone();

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
                        region_replayed.keyboard_shift.unwrap_or(base_defaults.keyboard_shift);
                    #[cfg(any(test, feature = "test-helpers"))]
                    built_order.push(plan.id);
                    repair_child_keys(&mut child, &plan.path, key_diagnostics);
                    if child_cx.zoom.to_bits() != base_zoom.to_bits()
                        || child_cx.reduced_motion != base_reduced_motion
                        || child_cx.time_scale.to_bits() != base_time_scale.to_bits()
                        || child_cx.defaults != base_defaults
                        || region_replayed.keyboard_shift != plan.prev_keyboard_shift
                        || child_cx.titlebar != base_titlebar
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
                    extra_a11y_read |= child_cx.a11y_read.get();
                    extra_caret_read |= child_cx.caret_read.get();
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
                    extra_edr_read |= child_cx.edr_headroom_read.get();
                    for hash in child_cx.shader_status_reads.into_inner() {
                        cx::shader_status::note_shader_read(&mut extra_shader_reads, hash);
                    }
                    extra_network_read |= child_cx.network_status_read.get();
                    extra_shortcuts_inhibit_read |= child_cx.shortcuts_inhibit_status_read.get();
                    for read in child_cx.layout_reads.into_inner() {
                        layout_read::note_read_at(
                            &mut extra_layout_reads,
                            &read.key,
                            read.same,
                            read.at,
                        );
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
        };

        let mut emptied = emptied;
        if self.panic.enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(capture_loc);
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_builders))
            {
                drop((memo_guard, view_time));
                let el_ctx = active_plan_idx.get().and_then(|idx| plans.get(idx)).map(|p| p.path.as_str().to_owned());
                self.note_remount_panic(emptied.take().expect("panic recovery emptied cache"), el_ctx.as_deref(), payload); boundaries.finish(self.panic);
                self.retained
                    .note_fallback(RetainedFallbackReason::BuilderPanicked);
                return SpliceOutcome::Fallback;
            }
        } else {
            run_builders();
        }
        if let Some(reason) = fallback {
            let (memo, _) = memo_guard.finish(); boundaries.finish(self.panic);
            drop(view_time);
            self.restore_memo(memo);
            self.retained.note_fallback(reason);
            return SpliceOutcome::Fallback;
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
                        if let Some(cp) = self.splice_undo.take() {
                            cp.rollback_measurement(&mut self);
                        }
                        self.note_remount_panic(emptied.take().expect("panic recovery emptied cache"), None, payload); boundaries.finish(self.panic);
                        self.retained
                            .note_fallback(RetainedFallbackReason::BuilderPanicked);
                        return SpliceOutcome::Fallback;
                    }
                }
            } else {
                crate::text::lend(&mut *text, || self.window_retained_plans(&mut plans, tx))
            };
            if let Err(reason) = win_res {
                let (memo, _) = memo_guard.finish(); boundaries.finish(self.panic);
                drop(view_time);
                self.restore_memo(memo);
                if let Some(cp) = self.splice_undo.take() {
                    cp.rollback_measurement(&mut self);
                }
                self.retained.note_fallback(reason);
                return SpliceOutcome::Fallback;
            }
        }

        let (memo, replayed) = memo_guard.finish(); boundaries.finish(self.panic);
        drop(view_time);
        self.restore_memo(memo);
        extra_a11y_read |= replayed.a11y_active;
        self.caret_read |= extra_caret_read || replayed.caret;
        self.edr_headroom_read |= extra_edr_read || replayed.edr_headroom;
        for hash in extra_shader_reads.into_iter().chain(replayed.shader_statuses) {
            cx::shader_status::note_shader_read(&mut self.shader_status_reads, hash);
        }
        self.network_status_read |= extra_network_read || replayed.network_status;
        self.shortcuts_inhibit_status_read |= extra_shortcuts_inhibit_read || replayed.shortcuts_inhibit_status;
        for read in extra_layout_reads.into_iter().chain(replayed.layout) {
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
                    if let Some(cp) = self.splice_undo.take() {
                        cp.rollback_measurement(&mut self);
                    }
                    self.retained.note_fallback(reason);
                    return SpliceOutcome::Fallback;
                }
            }
        } else {
            None
        };
        let (layout, nodes, pending, reused, above_fit_styles, carried_non_reused, in_place_retained) =
            if let Some(ready) = in_place_ready {
                (taffy, Vec::new(), ready.pending, ready.reused, Vec::new(), false, Some(ready.patch))
            } else {
        self.next_overrides = if self.prev_overrides.is_empty() { HashMap::default() } else { let mut m = self.prev_overrides.clone(); for plan in &plans { for old in &self.nodes[(plan.old_idx + 1)..plan.subtree_end] { if old.geom_flags.has_local_override() { m.remove(&old.id); } } } m };
        let mut on_spine = std::mem::take(&mut self.memo_reuse.remount_spine);
        on_spine.clear();
        on_spine.resize(old_len, false);
        for plan in &plans {
            on_spine[plan.old_idx] = true;
            let mut cur = self.nodes[plan.old_idx].parent();
            while let Some(p) = cur {
                if on_spine[p] {
                    break;
                }
                on_spine[p] = true;
                cur = self.nodes[p].parent();
            }
        }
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
        path_buf.clear();
        let mut old_to_new = std::mem::take(&mut self.memo_reuse.remount_old_to_new);
        old_to_new.clear();
        old_to_new.resize(old_len, u32::MAX);
        let empty_committed = HashMap::default();
        let mut parked_prev: Vec<(usize, Node)> = Vec::new();
        let mut spine_nodes: Vec<(usize, usize)> = Vec::new();
        let mut spine_siblings: Vec<(usize, usize)> = Vec::new();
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
                container.set_scale_track(false);
                container.set_group_fade(false);
                container.set_virtual_mount(false);
                container.set_parent(old_parent.map(|p| old_to_new[p] as usize));
                // Keep prior target/local/inset intact for subtree-layout placement (cleared on full-solve fallback).
                let container_id = container.id;
                let container_taffy = container.taffy;
                let container_motion = self.tables.node_motion(&container);
                let container_in_row = container.in_row();
                nodes.push(container);
                reused.push(memo_reuse::ReusedSpan {
                    new_start: new_container_idx,
                    old_start: old_idx,
                    len: 1,
                    same_path: true,
                    moved: container_moved,
                });

                let container_style = taffy.style(container_taffy).clone();
                let parent_row = matches!(
                    container_style.flex_direction(),
                    FlexDirection::Row | FlexDirection::RowReverse
                );
                path_buf.clear();
                path_buf.push_str(&nodes[new_container_idx].path);
                // Bound reuse strictly to `plan.old_idx + 1..plan.subtree_end`: earlier exterior
                // nodes already marked their Taffy slots used, earlier dirty plans' unclaimed slots
                // are parked as `Node::moved_stub` in `parked_prev`, `plan.old_idx` itself is a
                // `moved_stub` whenever `container_moved` is true, and `plan_old_limit` caps the
                // upper bound below trailing exterior nodes and later dirty plans.
                let plan_old_limit = self.memo.present_len.min(plan.subtree_end);
                let allow_memo_reuse = container_moved && post_flatten_blocker.is_none();
                #[cfg(debug_assertions)]
                let reused_before = reused.len();
                let mut memo_ctx = memo_reuse::MemoFlattenCtx {
                    old_nodes: &mut *self.nodes,
                    old_present_len: plan_old_limit,
                    old_node_index: self.node_index,
                    old_cursor: (plan.old_idx + 1).min(plan_old_limit),
                    committing: self.committing,
                    committed: if allow_memo_reuse {
                        &self.memo_reuse.flattened
                    } else {
                        &empty_committed
                    },
                    committed_lists: &empty_committed,
                    committed_siblings: None,
                    parked: None,
                    retained: None,
                    pending,
                    reused,
                    path_ids: &mut *self.path_ids,
                    next_id: &mut *self.next_id,
                    tables: &mut *self.tables,
                    prev_overrides: Some(self.prev_overrides), hidden_boxes: self.hidden_boxes,
                    foreground: self.defaults.foreground,
                    live_clock: Some((self.live_clock, self.clock)),
                    lands: false,
                    missed_virtual_memo: false,
                    frozen_texts: self.frozen_texts,
                    frozen_applied: 0,
                };
                let (kid_slot, kid_dirty) = if let Some(child_el) = plan.child.take() {
                    flatten::flatten_with_buf(
                        child_el,
                        flatten::Place::child(
                            new_container_idx,
                            0,
                            container_motion,
                            container_in_row,
                            parent_row,
                        ),
                        &mut flatten::FlattenTarget {
                            path_buf: &mut path_buf,
                            taffy: &mut taffy,
                            nodes: &mut nodes,
                            scale,
                            memo_ctx: &mut memo_ctx,
                        },
                    )
                } else {
                    unreachable!("every splice plan produced a child element");
                };
                pending = memo_ctx.pending;
                reused = memo_ctx.reused;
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

                let child_mark = taffy.begin_children();
                taffy.push_child(kid_slot);
                let (synced_slot, dirty) = taffy.sync_node(
                    container_id.0,
                    new_container_idx as u32,
                    container_style,
                    None,
                    false,
                    child_mark,
                    kid_dirty,
                );
                debug_assert_eq!(synced_slot, container_taffy);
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
        let (reindexed_above_fit, above_fit_ok) = if prev_above_fit.is_empty() {
            (Vec::new(), true)
        } else if prev_above_fit.iter().all(|&(old_i, _)| {
            !on_spine.get(old_i).copied().unwrap_or(true)
                && old_to_new
                    .get(old_i)
                    .is_some_and(|&ni| ni != u32::MAX && (ni as usize) < nodes.len())
        }) {
            (
                prev_above_fit
                    .iter()
                    .map(|&(old_i, ref orig)| (old_to_new[old_i] as usize, orig.clone()))
                    .collect(),
                true,
            )
        } else {
            (Vec::new(), false)
        };
        on_spine.clear();
        self.memo_reuse.remount_spine = on_spine;
        old_to_new.clear();
        self.memo_reuse.remount_old_to_new = old_to_new;
        path_buf.clear();
        self.memo_reuse.path_scratch = path_buf;

        taffy.finish_flatten();
        if let Some(reason) = post_flatten_blocker {
            return self.rollback_splice(taffy, nodes, &plans, pending, reused, true, reason);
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
        self.next_origins.clear(); if can_subtree { self.next_origins.resize(nodes.len(), [0.0; 2]); for s in &reused { if s.old_start + s.len <= self.prev_origins.len() && s.new_start + s.len <= nodes.len() { self.next_origins[s.new_start..s.new_start + s.len].copy_from_slice(&self.prev_origins[s.old_start..s.old_start + s.len]); } } }
        if can_subtree && has_global_fit {
            can_subtree = above_fit_ok
                && scan.external_dep_nodes.iter().all(|&ni| {
                    let Some(a) = nodes[ni].above.as_ref().filter(|a| a.fit) else {
                        return true;
                    };
                    if nodes[ni].deferred_offscreen() {
                        return false;
                    }
                    let j = anchor::anchor_index(&nodes, ni, a);
                    let b = anchor::boundary_index(&nodes, ni);
                    self.above_placement_and_fit_unchanged(&nodes, self.curr_geom(&taffy), ni, a, j, b)
                });
        }
        #[cfg(debug_assertions)]
        if can_subtree {
            debug_assert!(
                plans
                    .iter()
                    .all(|p| is_independent_subtree_container(&taffy, &nodes, p.new_idx))
            );
        }
        let (layout, mut nodes, above_fit_styles, carried_non_reused) = if can_subtree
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
            return self.rollback_splice(taffy, nodes, &plans, pending, reused, true, reason);
        } else {
            self.next_overrides.clear(); self.next_origins.clear();
            for n in &mut nodes {
                n.geom_flags = types::NodeGeomFlags::ZERO;
            }
            mark_plans_dirty_to_root(&mut taffy, &nodes, &plans, can_subtree);
            if text.text_epoch() != text_epoch {
                for n in nodes.iter().filter(|n| n.text().is_some()) {
                    taffy.mark_dirty_and_ancestors(
                        n.taffy,
                        std::iter::successors(n.parent(), |&p| nodes[p].parent())
                            .map(|p| nodes[p].taffy),
                    );
                }
            }
            self.solve(text, taffy, root_id, nodes, &reused)
        };

        let focus_fallback = (!self.focused_controls_survived(&plans, &nodes, self.curr_geom(&layout)))
            .then_some(RetainedFallbackReason::FocusOrIme);
        let mut bounds_ok = focus_fallback.is_none()
            && (!too_many_siblings
                || plans
                    .iter()
                    .all(|p| has_definite_size(layout.style(nodes[p.new_idx].taffy))));
        let (old_g, new_g) = (self.prev_geom(&layout), self.curr_geom(&layout));
        if bounds_ok {
            bounds_ok = plans.iter().all(|p| {
                rect_close(old_g.local(self.nodes, p.old_idx), new_g.local(&nodes, p.new_idx))
                    && arr_close(old_g.target(self.nodes, p.old_idx), new_g.target(&nodes, p.new_idx))
            });
        }
        if bounds_ok {
            bounds_ok = spine_nodes.iter().all(|&(oi, ni)| {
                rect_close(old_g.local(self.nodes, oi), new_g.local(&nodes, ni))
                    && arr_close(old_g.target(self.nodes, oi), new_g.target(&nodes, ni))
            });
        }
        if bounds_ok {
            bounds_ok = spine_siblings.iter().all(|&(oi, ni)| {
                rect_close(old_g.local(self.nodes, oi), new_g.local(&nodes, ni))
                    && arr_close(old_g.target(self.nodes, oi), new_g.target(&nodes, ni))
            });
        }
        if crate::el::used::USED_VIRTUAL.load(std::sync::atomic::Ordering::Relaxed)
            && bounds_ok
            && (!self.virtuals.is_empty() || !self.virtual_items.is_empty())
        {
            let in_dirty = |p: &str| plans.iter().any(|plan| path_eq_or_under(p, &plan.path));
            let dirty_retry = any_dirty_virtual
                && self.measure_virtuals_matching(&nodes, &layout, tx.commit.pins_bottom(), Some(tx), in_dirty);
            if dirty_retry || self.windows_move_excluding(&nodes, &layout, in_dirty) {
                bounds_ok = false;
            }
        }

        if let Some(reason) = focus_fallback
            .or_else(|| (!bounds_ok).then_some(RetainedFallbackReason::LayoutBoundsChanged))
        {
            return self.rollback_splice(layout, nodes, &plans, pending, reused, can_subtree, reason);
        }
        (layout, nodes, pending, reused, above_fit_styles, carried_non_reused, None)
            };

        if let Some(read) = &mut self.a11y_view
            && (read.is_some() || extra_a11y_read)
        {
            **read = Some(base_a11y_active);
        }
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.retained.last_splice_order = built_order;
        }
        let retained_rebuilt = plans.len() as u64;
        let retained_region_reads: Vec<(u64, crate::memo::RetainedRegionReads)> = plans
            .iter()
            .map(|p| (p.id, p.region_reads))
            .collect();
        #[cfg(debug_assertions)]
        let retained_snapshots: Vec<(u64, Vec<String>)> = plans
            .into_iter()
            .map(|p| (p.id, p.snapshot))
            .collect();

        SpliceOutcome::Measured(Measured {
            kind: relayout::CommitKind::Retained,
            layout,
            owns_layout: true,
            nodes, root_origins: self.next_origins, local_overrides: self.next_overrides,
            reduced_motion: self.reduced_motion,
            time_scale: self.time_scale,
            zoom: self.zoom,
            defaults: self.defaults.clone(),
            titlebar: self.titlebar,
            caret_read: self.caret_read,
            window_size_read: None,
            wm_state_read: None,
            window_focused_read: None,
            primary_pointer_read: None,
            edr_headroom_read: Some(self.edr_headroom_read),
            shader_status_reads: Some(self.shader_status_reads),
            network_status_read: Some(self.network_status_read),
            shortcuts_inhibit_status_read: Some(self.shortcuts_inhibit_status_read),
            blur_allowed_read: None,
            system_screen_reader_read: None,
            clock_generation_read: None, keyboard_inset_read: None,
            view_wall_wake: None,
            app_drag_read: None,
            layout_reads: self.layout_reads,
            memo_flattened: Some(pending),
            memo_reused: reused,
            selection: Vec::new(),
            above_fit_styles,
            root_authored_height: None,
            carried_non_reused,
            retained_rebuilt,
            retained_region_reads,
            eager_scroll_culls: self.eager_scroll_culls.take(),
            virtual_splice_rollback: self.splice_undo.take().map(Box::new),
            in_place_retained,
            #[cfg(debug_assertions)]
            retained_snapshots,
        })
    }
}
