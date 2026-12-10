//! Expansion, isolated splicing, automatic fallback, and explicit debug staleness verification for
//! [`RetainedRegion`](crate::RetainedRegion).

use std::rc::Rc;

use crate::el::ElFlags;
use crate::memo::retained::{
    RetainedBuilderFn, RetainedFallbackReason, StagedRegion,
};

use super::*;

mod eligibility;
use eligibility::{
    UntouchedScan, arr_close, el_splice_blocker, has_definite_size,
    is_independent_subtree_container, mark_plans_dirty_to_root, move_slice_preserving_inputs,
    node_has_external_layout_dep, node_subtree_spliceable, path_eq_or_under, rect_close,
    repair_child_keys,
};

/// Maximum direct children of spine ancestors whose rects are checked individually after a splice.
/// Beyond this threshold, isolated splicing requires explicit definite width and height on every
/// dirty host container.
const MAX_CHECKED_SIBLINGS: usize = 256;

/// Maximum recursive expansion depth for nested `RetainedRegion` elements during full `Rebuild`.
const MAX_NESTED_DEPTH: u8 = 32;

#[allow(
    clippy::large_enum_variant,
    reason = "built, matched and dropped in one call; boxing would only add an extra allocation"
)]
pub(in crate::runtime) enum SpliceOutcome {
    Measured(Measured),
    Fallback,
}

pub(super) struct SplicePlan {
    id: u64,
    path: String,
    old_idx: usize,
    subtree_end: usize,
    pub(super) new_idx: usize,
    pub(super) new_subtree_end: usize,
    pub(super) dirty: bool,
    provided: Option<Rc<cx::provided::ScopeNode>>,
    builder: RetainedBuilderFn,
    child: Option<El>,
    #[cfg(debug_assertions)]
    snapshot: Vec<String>,
}

impl Measurement<'_> {
    /// Expands every [`El::retained`](crate::El::retained) container encountered in `root` during
    /// a full rebuild (`O(1)` no-op when no retained region was created or reused in this pass).
    pub(super) fn expand_retained(&mut self, root: &mut El, cx_out: &mut cx::CxCore) {
        if !crate::memo::take_retained_seen() {
            return;
        }
        self.expand_retained_node(root, "", 0, cx_out, 0, true);
        // Any nested `RetainedRegion` constructed during expansion was already expanded
        // recursively above; clear the flag so the post-`window_tree` pass stays an O(1) no-op
        // unless `window_tree` itself built a retained region inside a virtual row.
        let _ = crate::memo::take_retained_seen();
    }

    /// Cheap scan (`O(1)` across memo placeholders without retained descendants) checking whether
    /// `el` contains any unexpanded [`El::retained`](crate::El::retained) container directly in
    /// its subtree (excluding nested `El::portal` attachments, handled when those finalize).
    pub(super) fn may_have_retained_in(el: &El) -> bool {
        el.cold.get().is_some_and(|c| c.retained.is_some())
            || el.cold.memo_ref().is_some_and(|b| b.has_retained)
            || el.children.iter().any(Self::may_have_retained_in)
    }

    /// Expands any [`El::retained`](crate::El::retained) containers under `el` using `parent` and
    /// `index` as its resolved tree path prefix (used inside `finalize_portal_content` because
    /// portal content lives outside `el.children` during the initial root expansion pass).
    pub(super) fn expand_retained_subtree(
        &mut self,
        el: &mut El,
        parent: &str,
        index: usize,
        cx_out: &mut cx::CxCore,
    ) {
        self.expand_retained_node(el, parent, index, cx_out, 0, false);
        let _ = crate::memo::take_retained_seen();
    }

    fn expand_retained_node(
        &mut self,
        el: &mut El,
        parent: &str,
        index: usize,
        cx_out: &mut cx::CxCore,
        depth: u8,
        allow_sibling_reuse: bool,
    ) -> bool {
        if depth >= MAX_NESTED_DEPTH {
            return el.flags.has(ElFlags::HAS_VIRTUAL);
        }
        let own_retained = el.cold.get().is_some_and(|c| c.retained.is_some());
        if !own_retained
            && el.children.is_empty()
            && el.cold.memo_ref().is_some_and(|b| !b.has_retained)
        {
            return el.flags.has(ElFlags::HAS_VIRTUAL);
        }
        let retained_plan_built = memo_reuse::take_retained_sibling_candidate(el, allow_sibling_reuse && !own_retained);
        if el.cold.memo_ref().is_some_and(|b| b.has_retained) {
            el.expand_memo();
        }
        let path = node_path(parent, el.key.as_deref(), index);
        let mut child_has_virtual = el.flags.has(ElFlags::HAS_VIRTUAL);

        // Consume `retained` on expansion (`take()`) so a second pass after `window_tree` never
        // re-expands this container or pushes a duplicate child. `Built::placeholder` and
        // `expand_memo` already cloned cached memo elements before reaching here, so `MemoCache`
        // keeps its original descriptor intact for future warm hits.
        if let Some(spec) = el.cold.get_mut_if_some().and_then(|c| c.retained.take()) {
            let had_static_children = !el.children.is_empty();
            let had_on_path = el.cold.get().is_some_and(|c| c.on_path.is_some());
            let mut sub_cx = self.fresh_cx();
            sub_cx.zoom = cx_out.zoom;
            sub_cx.reduced_motion = cx_out.reduced_motion;
            sub_cx.time_scale = cx_out.time_scale;
            sub_cx.defaults = cx_out.defaults.clone();
            sub_cx.titlebar = cx_out.titlebar;
            sub_cx.provided = spec.provided.clone();

            let state = self.app.states_ref();
            let cues = self.keyboard_cues;
            let (mut child, child_cx) = crate::memo::in_retained_region(spec.id, || {
                crate::runtime::with_provided(spec.provided.as_ref(), || {
                    input::focus::access_keys::with_keyboard_cues(cues, || {
                        (spec.builder)(state, sub_cx)
                    })
                })
            });
            let child_path = node_path(&path, child.key.as_deref(), el.children.len());
            repair_child_keys(&mut child, &child_path, self.key_diagnostics);
            #[cfg(debug_assertions)]
            let snapshot = {
                let mut out = Vec::new();
                crate::memo::print_el(&child, "", &mut out);
                out
            };
            if child_cx.caption_color.is_some() {
                cx_out.caption_color = child_cx.caption_color;
            }
            cx_out.titlebar = child_cx.titlebar;
            cx_out.absorb(child_cx);

            if child.flags.has(ElFlags::HAS_VIRTUAL) {
                child_has_virtual = true;
            }
            el.children.push(child);
            if had_static_children {
                repair_child_keys(el, &path, self.key_diagnostics);
            }
            self.retained.stage(StagedRegion {
                id: spec.id,
                path: path.clone(),
                hub: spec.hub.clone(),
                provided: spec.provided.clone(),
                builder: spec.builder.clone(),
                duplicate_in_pass: false,
                had_static_children,
                had_on_path,
                #[cfg(debug_assertions)]
                snapshot,
            });
        }

        let child_allow = allow_sibling_reuse && !own_retained;
        for (i, child) in el.children.iter_mut().enumerate() {
            child_has_virtual |=
                self.expand_retained_node(child, &path, i, cx_out, depth.saturating_add(1), child_allow);
        }
        if let Some(built) = retained_plan_built {
            memo_reuse::attach_retained_sibling_plan(el, &path, built, self.focused, self.retained);
        }
        if child_has_virtual {
            el.flags.set(ElFlags::HAS_VIRTUAL, true);
        }
        child_has_virtual
    }

    /// Re-runs only dirty [`RetainedRegion`](crate::RetainedRegion) builders in deterministic
    /// first-seen ingress order, splices their flattened subtrees into the committed tree without
    /// calling root `view()`, and rolls back cleanly to [`SpliceOutcome::Fallback`] if layout
    /// bounds, focus/IME, window settings, parent presence, or subtree eligibility fail.
    pub(in crate::runtime) fn splice_retained(
        mut self,
        text: &mut TextSystem,
        _tx: &Tx,
    ) -> SpliceOutcome {
        let ingress_order = self.retained.drain_live_order();
        if ingress_order.is_empty() {
            return SpliceOutcome::Fallback;
        }
        if self.retained.has_non_reusable_global || self.retained.has_redacted {
            self.retained
                .note_fallback(RetainedFallbackReason::UnsupportedSubtree);
            return SpliceOutcome::Fallback;
        }

        let old_len = self.nodes.len();
        let mut dirty_ids = HashSet::with_capacity_and_hasher(ingress_order.len(), Default::default());
        let mut plans: Vec<SplicePlan> = Vec::with_capacity(ingress_order.len());

        for region_id in ingress_order {
            let Some(entry) = self.retained.mounted.get(&region_id) else {
                self.retained
                    .note_fallback(RetainedFallbackReason::ParentMissing);
                return SpliceOutcome::Fallback;
            };
            if entry.duplicate_in_pass {
                self.retained
                    .note_fallback(RetainedFallbackReason::DuplicateRegion);
                return SpliceOutcome::Fallback;
            }
            if entry.had_static_children || entry.had_on_path {
                self.retained
                    .note_fallback(RetainedFallbackReason::UnsupportedSubtree);
                return SpliceOutcome::Fallback;
            }
            let Some(&node_id) = self.path_ids.get(entry.path.as_str()) else {
                self.retained
                    .note_fallback(RetainedFallbackReason::ParentMissing);
                return SpliceOutcome::Fallback;
            };
            let Some(&old_idx) = self.node_index.get(&node_id) else {
                self.retained
                    .note_fallback(RetainedFallbackReason::ParentMissing);
                return SpliceOutcome::Fallback;
            };
            let Some(container) = self.nodes.get(old_idx) else {
                self.retained
                    .note_fallback(RetainedFallbackReason::ParentMissing);
                return SpliceOutcome::Fallback;
            };
            if old_idx == 0
                || container.id != node_id
                || container.path != entry.path
                || container.is_moved_stub()
            {
                self.retained
                    .note_fallback(RetainedFallbackReason::ParentMissing);
                return SpliceOutcome::Fallback;
            }
            // Verify unbroken parent chain up to root 0.
            let mut cur = old_idx;
            while cur > 0 {
                let Some(p) = self.nodes[cur].parent() else {
                    self.retained
                        .note_fallback(RetainedFallbackReason::ParentMissing);
                    return SpliceOutcome::Fallback;
                };
                if p >= cur || self.nodes[p].is_moved_stub() {
                    self.retained
                        .note_fallback(RetainedFallbackReason::ParentMissing);
                    return SpliceOutcome::Fallback;
                }
                cur = p;
            }
            let direct_in_growth = container.in_row() == RowLayout::Free
                && container.parent().is_some_and(|p| self.nodes[p].growth.is_some());
            if direct_in_growth
                || container.hidden()
                || container.scroll.is_some()
                || container.growth.is_some()
                || container.virtual_list()
                || container.virtual_items()
                || container.has_portal_state()
                || container.text().is_some()
                || container.input.is_some()
                || container.is_secure()
                || !relayout::reusable(container)
            {
                self.retained
                    .note_fallback(RetainedFallbackReason::UnsupportedSubtree);
                return SpliceOutcome::Fallback;
            }
            if self
                .focused
                .is_some_and(|f| path_eq_or_under(f, &entry.path))
            {
                self.retained
                    .note_fallback(RetainedFallbackReason::FocusOrIme);
                return SpliceOutcome::Fallback;
            }
            let mut subtree_end = old_idx + 1;
            while subtree_end < old_len
                && self.nodes[subtree_end].parent().is_some_and(|p| p >= old_idx)
            {
                subtree_end += 1;
            }
            for n in &self.nodes[old_idx + 1..subtree_end] {
                if self.retained.path_to_id.contains_key(n.path.as_str()) {
                    self.retained
                        .note_fallback(RetainedFallbackReason::NestedRetained);
                    return SpliceOutcome::Fallback;
                }
                if !node_subtree_spliceable(n) {
                    let reason = if n.input.is_some() || n.ime_cursor() {
                        RetainedFallbackReason::FocusOrIme
                    } else {
                        RetainedFallbackReason::UnsupportedSubtree
                    };
                    self.retained.note_fallback(reason);
                    return SpliceOutcome::Fallback;
                }
            }
            if plans
                .iter()
                .any(|p| old_idx < p.subtree_end && p.old_idx < subtree_end)
            {
                self.retained
                    .note_fallback(RetainedFallbackReason::NestedRetained);
                return SpliceOutcome::Fallback;
            }
            dirty_ids.insert(region_id);
            plans.push(SplicePlan {
                id: region_id,
                path: entry.path.clone(),
                old_idx,
                subtree_end,
                new_idx: 0,
                new_subtree_end: 0,
                dirty: false,
                provided: entry.provided.clone(),
                builder: entry.builder.clone(),
                child: None,
                #[cfg(debug_assertions)]
                snapshot: Vec::new(),
            });
        }

        let emptied = self.panic.enabled().then(|| self.memo.emptied());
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
            self.caret.clone(),
            self.layout_seen.clone(),
        );
        let view_time = crate::frame::profile::Scope::new(crate::frame::profile::Phase::View);
        let base_zoom = self.zoom;
        let base_reduced_motion = self.reduced_motion;
        let base_time_scale = self.time_scale;
        let base_defaults = self.defaults.clone();
        let base_titlebar = self.titlebar;
        let cues = self.keyboard_cues;
        let template_cx = self.fresh_cx();
        let state = self.app.states_ref();
        let mut fallback: Option<RetainedFallbackReason> = None;
        let mut extra_caret_read = false;
        let mut extra_window_size_read = false;
        let mut extra_edr_read = false;
        let mut extra_layout_reads = layout_read::LayoutReads::new();
        #[cfg(test)]
        let mut built_order = Vec::with_capacity(plans.len());

        self.key_diagnostics.begin_commit();
        let key_diagnostics = &mut *self.key_diagnostics;
        let mut run_builders = || {
            crate::text::lend(&mut *text, || {
                for plan in &mut plans {
                    let mut sub_cx = template_cx.clone();
                    sub_cx.zoom = base_zoom;
                    sub_cx.reduced_motion = base_reduced_motion;
                    sub_cx.time_scale = base_time_scale;
                    sub_cx.defaults = base_defaults.clone();
                    sub_cx.titlebar = base_titlebar;
                    sub_cx.provided = plan.provided.clone();

                    let (mut child, child_cx) = crate::memo::in_retained_region(plan.id, || {
                        crate::runtime::with_provided(plan.provided.as_ref(), || {
                            input::focus::access_keys::with_keyboard_cues(cues, || {
                                (plan.builder)(state, sub_cx)
                            })
                        })
                    });
                    #[cfg(test)]
                    built_order.push(plan.id);
                    repair_child_keys(&mut child, &plan.path, key_diagnostics);
                    if child_cx.zoom.to_bits() != base_zoom.to_bits()
                        || child_cx.reduced_motion != base_reduced_motion
                        || child_cx.time_scale.to_bits() != base_time_scale.to_bits()
                        || child_cx.defaults != base_defaults
                        || child_cx.titlebar != base_titlebar
                        || child_cx.caption_color.is_some()
                        || child_cx.a11y_read.get()
                        || child_cx.wm_state_read.get()
                        || child_cx.primary_pointer_read.get()
                        || child_cx.app_drag_read.get() != 0
                    {
                        fallback = Some(RetainedFallbackReason::WindowSettingsChanged);
                        break;
                    }
                    if let Some(reason) = el_splice_blocker(&child) {
                        fallback = Some(reason);
                        break;
                    }
                    extra_caret_read |= child_cx.caret_read.get();
                    extra_window_size_read |= child_cx.window_size_read.get();
                    extra_edr_read |= child_cx.edr_headroom_read.get();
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
                        crate::memo::print_el(&child, "", &mut plan.snapshot);
                    }
                    plan.child = Some(child);
                }
            });
        };

        if let Some(emptied) = emptied {
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_builders))
            {
                drop((memo_guard, view_time));
                self.note_remount_panic(emptied, payload);
                self.retained
                    .note_fallback(RetainedFallbackReason::BuilderPanicked);
                return SpliceOutcome::Fallback;
            }
        } else {
            run_builders();
        }
        let (memo, replayed) = memo_guard.finish();
        drop(view_time);
        *self.memo = memo;
        if let Some(reason) = fallback {
            self.retained.note_fallback(reason);
            return SpliceOutcome::Fallback;
        }
        self.caret_read |= extra_caret_read || replayed.caret;
        self.window_size_read |= extra_window_size_read || replayed.window_size;
        self.edr_headroom_read |= extra_edr_read || replayed.edr_headroom;
        for read in extra_layout_reads.into_iter().chain(replayed.layout) {
            layout_read::note_read_at(&mut self.layout_reads, &read.key, read.same, read.at);
        }

        // Anchor scrolled virtual lists while `self.nodes` still holds live scroll viewports,
        // so `measure_virtuals` does not re-apply a stale `anchor_delta()` on sibling transcripts.
        if !self.virtuals.is_empty() {
            self.anchor_virtuals();
        }
        // Builders ran in deterministic ingress order above; now sort plans by tree pre-order for
        // linear emission into the dense `Vec<Node>` buffer.
        plans.sort_unstable_by_key(|p| p.old_idx);

        let mut on_spine = std::mem::take(&mut self.memo.remount_spine);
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

        let scale = self.env.scale;
        let prev_text_epoch = text.text_epoch();
        text.sync_external_fonts();
        let text_epoch = text.text_epoch();
        let mut taffy = std::mem::replace(self.layout, LayoutEngine::with_capacity(0));
        let mut can_subtree = taffy.supports_subtree_layout()
            && !self.content_sizing.fits_any()
            && text_epoch == prev_text_epoch;
        let mut scan = UntouchedScan::new(text_epoch, scale.to_bits());
        taffy.begin_commit();
        let mut nodes = std::mem::take(self.spare_nodes);
        nodes.clear();
        nodes.reserve(old_len.max(32));
        let mut pending = std::mem::take(&mut self.memo.pending_scratch);
        pending.clear();
        let mut reused = std::mem::take(&mut self.memo.reused_scratch);
        reused.clear();
        let mut path_buf = std::mem::take(&mut self.memo.path_scratch);
        path_buf.clear();
        let mut old_to_new = std::mem::take(&mut self.memo.remount_old_to_new);
        old_to_new.clear();
        old_to_new.resize(old_len, u32::MAX);
        let empty_committed = HashMap::default();
        let mut spine_nodes: Vec<(usize, usize)> = Vec::new();
        let mut spine_siblings: Vec<(usize, usize)> = Vec::new();
        let mut too_many_siblings = false;

        let mut plan_cursor = 0usize;
        let mut old_idx = 0usize;
        while old_idx < old_len {
            if plan_cursor < plans.len() && plans[plan_cursor].old_idx == old_idx {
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
                container.target = [0.0; 4];
                container.local = MRect::ZERO;
                container.clear_inset();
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
                let mut memo_ctx = memo_reuse::MemoFlattenCtx {
                    old_nodes: &mut *self.nodes,
                    old_present_len: 0,
                    old_node_index: self.node_index,
                    old_cursor: 0,
                    committing: self.committing,
                    committed: &empty_committed,
                    committed_lists: &empty_committed,
                    committed_siblings: None,
                    retained: None,
                    pending,
                    reused,
                    path_ids: &mut *self.path_ids,
                    next_id: &mut *self.next_id,
                    tables: &mut *self.tables,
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
                if can_subtree {
                    for n in &nodes[(new_container_idx + 1)..plan.new_subtree_end] {
                        if node_has_external_layout_dep(n)
                            || n.text_spec().is_some_and(|t| t.cold.trailing_last_line.is_some())
                        {
                            can_subtree = false;
                            break;
                        }
                    }
                }
                old_idx = plan.subtree_end;
            } else if on_spine[old_idx] {
                spine_nodes.push((old_idx, nodes.len()));
                move_slice_preserving_inputs(
                    self.nodes,
                    old_idx..old_idx + 1,
                    &mut nodes,
                    &mut old_to_new,
                    &mut taffy,
                    &mut reused,
                    &mut scan,
                );
                old_idx += 1;
            } else {
                let mut sub_end = old_idx + 1;
                while sub_end < old_len
                    && self.nodes[sub_end].parent().is_some_and(|p| p >= old_idx)
                {
                    sub_end += 1;
                }
                if self.nodes[old_idx].parent().is_some_and(|p| on_spine[p]) {
                    if spine_siblings.len() < MAX_CHECKED_SIBLINGS {
                        spine_siblings.push((old_idx, nodes.len()));
                    } else {
                        too_many_siblings = true;
                    }
                }
                move_slice_preserving_inputs(
                    self.nodes,
                    old_idx..sub_end,
                    &mut nodes,
                    &mut old_to_new,
                    &mut taffy,
                    &mut reused,
                    &mut scan,
                );
                old_idx = sub_end;
            }
        }

        on_spine.clear();
        self.memo.remount_spine = on_spine;
        old_to_new.clear();
        self.memo.remount_old_to_new = old_to_new;
        path_buf.clear();
        self.memo.path_scratch = path_buf;

        taffy.finish_flatten();
        let root_id = nodes[0].taffy;
        let can_subtree = can_subtree
            && !scan.has_external_dep
            && plans
                .iter()
                .all(|p| is_independent_subtree_container(&taffy, &nodes, p.new_idx));
        let (layout, mut nodes, above_fit_styles) = if can_subtree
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
            (taffy, nodes, Vec::new())
        } else {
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

        let mut bounds_ok = !too_many_siblings
            || plans
                .iter()
                .all(|p| has_definite_size(layout.style(nodes[p.new_idx].taffy)));
        if bounds_ok {
            bounds_ok = plans.iter().all(|p| {
                rect_close(self.nodes[p.old_idx].local, nodes[p.new_idx].local)
                    && arr_close(self.nodes[p.old_idx].target, nodes[p.new_idx].target)
            });
        }
        if bounds_ok {
            bounds_ok = spine_nodes.iter().all(|&(oi, ni)| {
                rect_close(self.nodes[oi].local, nodes[ni].local)
                    && arr_close(self.nodes[oi].target, nodes[ni].target)
            });
        }
        if bounds_ok {
            bounds_ok = spine_siblings.iter().all(|&(oi, ni)| {
                rect_close(self.nodes[oi].local, nodes[ni].local)
                    && arr_close(self.nodes[oi].target, nodes[ni].target)
            });
        }
        if bounds_ok && (!self.virtuals.is_empty() || !self.virtual_items.is_empty()) {
            let saved_scrolls = self.scrolls.clone();
            let saved_touch = *self.touch_scroll;
            if self.measure_virtuals(&nodes, false, None) || self.windows_move(&nodes) {
                *self.scrolls = saved_scrolls;
                *self.touch_scroll = saved_touch;
                bounds_ok = false;
            }
        }

        if !bounds_ok {
            let mut layout = layout;
            if can_subtree {
                mark_plans_dirty_to_root(&mut layout, &nodes, &plans, true);
            }
            memo_reuse::restore_moved_nodes(self.nodes, &mut nodes, &reused);
            self.node_index.rebuild(self.nodes.len());
            for (i, n) in self.nodes.iter().enumerate() {
                self.node_index.insert(n.id, i);
            }
            nodes.clear();
            *self.spare_nodes = nodes;
            pending.clear();
            reused.clear();
            self.memo.pending_scratch = pending;
            self.memo.reused_scratch = reused;
            *self.layout = layout;
            self.retained
                .note_fallback(RetainedFallbackReason::LayoutBoundsChanged);
            return SpliceOutcome::Fallback;
        }

        #[cfg(test)]
        {
            self.retained.last_splice_order = built_order;
        }
        let retained_rebuilt = plans.len() as u64;
        #[cfg(debug_assertions)]
        let retained_snapshots: Vec<(u64, Vec<String>)> = plans
            .into_iter()
            .map(|p| (p.id, p.snapshot))
            .collect();

        SpliceOutcome::Measured(Measured {
            kind: relayout::CommitKind::Retained,
            layout,
            nodes,
            reduced_motion: self.reduced_motion,
            time_scale: self.time_scale,
            zoom: self.zoom,
            defaults: self.defaults.clone(),
            titlebar: self.titlebar,
            caret_read: self.caret_read,
            window_size_read: Some(self.window_size_read),
            wm_state_read: None,
            primary_pointer_read: None,
            edr_headroom_read: Some(self.edr_headroom_read),
            app_drag_read: None,
            layout_reads: self.layout_reads,
            memo_flattened: Some(pending),
            memo_reused: reused,
            selection: Vec::new(),
            above_fit_styles,
            retained_rebuilt,
            #[cfg(debug_assertions)]
            retained_snapshots,
        })
    }
}

#[cfg(test)]
mod subtree_layout_tests;
