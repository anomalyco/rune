//! Shared reusable [`cx::CxCore`] wiring, child flattening, override seeding, bounds verification,
//! and cold rollback helpers for isolated [`RetainedRegion`](crate::RetainedRegion) splices.
//!
//! Marked `#[inline(never)]` / `#[cold]` outside `splice_retained_cold` and
//! `try_splice_retained_inplace` so both splice paths share one copy of Taffy container-style
//! cloning, `MemoFlattenCtx` construction, `next_overrides` filtering, and moved-node restoration
//! without inflating the main splice function body.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use crate::memo::retained::RetainedFallbackReason;

use super::eligibility::{arr_close, el_splice_blocker_with_focus, path_eq_or_under, rect_close};
use super::solve::{has_definite_size, mark_plans_dirty_to_root};
use super::*;

/// Immutable baseline settings and stage-mutable `CxCore` fields captured once from `Measurement`
/// before running dirty `RetainedRegion` builders on a single reused [`cx::CxCore`].
pub(super) struct SpliceCxBase<'a> {
    pub(super) a11y_active: bool,
    pub(super) zoom: f32,
    pub(super) reduced_motion: bool,
    pub(super) time_scale: f32,
    pub(super) defaults: &'a cx::ViewDefaults,
    pub(super) titlebar: crate::titlebar::TitlebarSet,
    pub(super) env: Env,
    pub(super) window_size: (f32, f32),
    pub(super) viewport_metrics: cx::viewport::ViewportMetrics,
    pub(super) window_key: &'a Option<Rc<str>>,
    pub(super) wm_state: crate::WindowManagerState,
    pub(super) titlebar_inset: f32,
    pub(super) chrome: crate::ChromeInsets,
    pub(super) maximized: bool,
    pub(super) full_screen: bool,
    pub(super) has_native_menubar: bool,
    pub(super) app_menu_title: &'a Option<Rc<str>>,
    pub(super) window_backdrop: crate::WindowBackdrop,
    pub(super) window_backdrop_supported: u8,
    pub(super) renderer_kind: crate::RendererKind,
    pub(super) render_tier: Option<crate::RenderTier>,
    pub(super) gpu_adapter_info: &'a Option<Arc<rune_core::AdapterInfo>>,
}

/// Accumulated host-level read latches observed across dirty `RetainedRegion` builders.
#[derive(Default)]
pub(super) struct SpliceBuilderReads {
    pub(super) a11y: bool,
    pub(super) caret: bool,
    pub(super) edr: bool,
    pub(super) network: bool,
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

/// Applies committed view-setting baselines onto a fresh [`cx::CxCore`] once before iterating
/// dirty plans.
#[inline(never)]
pub(super) fn init_splice_cx(cx: &mut cx::CxCore, base: &SpliceCxBase<'_>) {
    cx.a11y_active = base.a11y_active;
    cx.zoom = base.zoom;
    cx.reduced_motion = base.reduced_motion;
    cx.time_scale = base.time_scale;
    cx.defaults.clone_from(base.defaults);
    cx.titlebar = base.titlebar;
}

#[inline]
fn sync_opt_rc<T: ?Sized>(dst: &mut Option<Rc<T>>, src: &Option<Rc<T>>) {
    let same = (dst.is_none() && src.is_none())
        || dst.as_ref().zip(src.as_ref()).is_some_and(|(a, b)| Rc::ptr_eq(a, b));
    if !same {
        dst.clone_from(src);
    }
}

#[inline]
fn sync_opt_arc<T: ?Sized>(dst: &mut Option<Arc<T>>, src: &Option<Arc<T>>) {
    let same = (dst.is_none() && src.is_none())
        || dst.as_ref().zip(src.as_ref()).is_some_and(|(a, b)| Arc::ptr_eq(a, b));
    if !same {
        dst.clone_from(src);
    }
}

/// Resets every mutable setting, stage field, read latch, and scratch read buffer on a reused
/// [`cx::CxCore`] between dirty plans so zero state leaks from `plans[i]` into `plans[i + 1]`.
///
/// Exhaustively destructures `CxCore` (without `..`) so any newly added field fails to compile
/// until it is classified here as reset or immutable.
#[inline(never)]
fn reset_splice_cx(cx: &mut cx::CxCore, base: &SpliceCxBase<'_>) {
    let cx::CxCore {
        env, window_key, a11y_active, a11y_read, system_screen_reader_read,
        titlebar_inset, chrome, maximized, full_screen, has_native_menubar, app_menu_title,
        window_backdrop, window_backdrop_supported, renderer_kind, render_tier, gpu_adapter_info,
        caption_color, defaults, titlebar, window_focused_read, reduced_motion, time_scale, zoom,
        window_size, viewport_metrics, window_size_read, caret_read, wm_state, wm_state_read,
        primary_pointer_read, app_drag_read, keyboard_inset_read, edr_headroom_read,
        shader_status_reads, network_status_read, clock_generation_read,
        shortcuts_inhibit_status_read, blur_allowed_read, wall_wake, layout_reads, provided,
        // Immutable snapshot fields and shared host cells (never mutated through `Cx<S>`).
        current_url: _, system_screen_reader: _, keep_awake: _, system_chrome: _,
        system_accent: _, system_contrast: _, system_increased_contrast: _, system_text_scale: _,
        large_content_viewer_enabled: _, system_reduced_transparency: _, system_bold_text: _,
        system_button_shapes: _, system_differentiate_without_color: _, system_invert_colors: _,
        system_scroll_bars: _, system_languages: _, system_hour_cycle: _, system_reduced_motion: _,
        double_click_interval: _, pointer_locked: _, window_focused: _, pointer_mode: _,
        caret: _, primary_pointer: _, app_drag_pointer: _, safe_area: _,
        keyboard_inset: _, keyboard_inset_target: _, popup_fallback_open: _, keymap: _,
        edr_headroom: _, shader_statuses: _, network_status: _, clock_generation: _,
        shortcuts_inhibit_status: _, blur_allowed: _, wall_now_ns: _, display_features: _,
        layout: _,
    } = cx;
    *env = base.env;
    *window_size = base.window_size;
    *viewport_metrics = base.viewport_metrics;
    *wm_state = base.wm_state;
    *titlebar_inset = base.titlebar_inset;
    *chrome = base.chrome;
    *maximized = base.maximized;
    *full_screen = base.full_screen;
    *has_native_menubar = base.has_native_menubar;
    *window_backdrop = base.window_backdrop;
    *window_backdrop_supported = base.window_backdrop_supported;
    *renderer_kind = base.renderer_kind;
    *render_tier = base.render_tier;
    sync_opt_rc(window_key, base.window_key);
    sync_opt_rc(app_menu_title, base.app_menu_title);
    sync_opt_arc(gpu_adapter_info, base.gpu_adapter_info);
    *a11y_active = base.a11y_active;
    *zoom = base.zoom;
    *reduced_motion = base.reduced_motion;
    *time_scale = base.time_scale;
    *caption_color = None;
    *titlebar = base.titlebar;
    defaults.clone_from(base.defaults);
    for flag in [
        a11y_read, system_screen_reader_read, window_focused_read, caret_read, wm_state_read,
        primary_pointer_read, edr_headroom_read, network_status_read, clock_generation_read,
        shortcuts_inhibit_status_read, blur_allowed_read,
    ] {
        flag.set(false);
    }
    window_size_read.set(cx::WindowSizeRead::NONE);
    app_drag_read.set(0);
    wall_wake.set(None);
    *keyboard_inset_read = measure::scratch::acquire_keyboard_inset_read();
    shader_status_reads.get_mut().clear();
    layout_reads.get_mut().clear();
    *provided = None;
}

/// Runs every dirty plan's builder in ingress order, reusing one [`cx::CxCore`] (and draining its
/// read buffers in place) instead of cloning a template `CxCore` and `ViewDefaults` per plan.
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
    let mut reusable_cx = Some(initial_cx);
    let mut fallback = None;
    crate::text::lend(&mut *text, || {
        for (plan_idx, plan) in plans.iter_mut().enumerate() {
            ctx.active_plan_idx.set(Some(plan_idx));
            let Some(mut sub_cx) = reusable_cx.take() else {
                unreachable!("reusable splice Cx present for every plan");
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
            for hash in child_cx.shader_status_reads.get_mut().drain(..) {
                cx::shader_status::note_shader_read(ctx.extra_shader_reads, hash);
            }
            reads.network |= child_cx.network_status_read.get();
            reads.shortcuts_inhibit |= child_cx.shortcuts_inhibit_status_read.get();
            for read in child_cx.layout_reads.get_mut().drain(..) {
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
            if plan_idx + 1 < plan_count {
                reset_splice_cx(&mut child_cx, base);
                reusable_cx = Some(child_cx);
            }
        }
    });
    fallback
}

/// Coordinates and memo-reuse bounds for flattening one dirty retained host's child subtree.
#[derive(Clone, Copy)]
pub(super) struct SpliceChildSpec {
    pub(super) parent_in_buf: usize,
    pub(super) taffy_node_idx: u32,
    pub(super) old_cursor: usize,
    pub(super) old_present_len: usize,
    pub(super) allow_memo_reuse: bool,
    pub(super) scale: f32,
}

/// Mutable target buffers shared by `splice_retained_cold` and `try_splice_retained_inplace`.
pub(super) struct SpliceFlattenBufs<'a> {
    pub(super) taffy: &'a mut LayoutEngine,
    pub(super) nodes: &'a mut Vec<Node>,
    pub(super) path_buf: &'a mut String,
    pub(super) pending: &'a mut Vec<memo_reuse::PendingFlat>,
    pub(super) reused: &'a mut Vec<memo_reuse::ReusedSpan>,
}

/// Owned staging buffers rolled back and recycled on full-buffer splice fallback.
pub(super) struct SpliceRollback {
    pub(super) taffy: LayoutEngine,
    pub(super) nodes: Vec<Node>,
    pub(super) pending: Vec<memo_reuse::PendingFlat>,
    pub(super) reused: Vec<memo_reuse::ReusedSpan>,
    pub(super) dirty_plans: bool,
    pub(super) reason: RetainedFallbackReason,
}

/// Inputs for post-solve focus, spine-bounds, and virtual-window verification.
pub(super) struct FullSpliceBounds<'a> {
    pub(super) plans: &'a [SplicePlan],
    pub(super) nodes: &'a [Node],
    pub(super) layout: &'a LayoutEngine,
    pub(super) spine_nodes: &'a [(usize, usize)],
    pub(super) spine_siblings: &'a [(usize, usize)],
    pub(super) too_many_siblings: bool,
    pub(super) any_dirty_virtual: bool,
}

/// Completed full-buffer or in-place splice payload assembled into [`Measured`].
pub(super) struct SpliceMeasuredParts {
    pub(super) layout: LayoutEngine,
    pub(super) nodes: Vec<Node>,
    pub(super) pending: Vec<memo_reuse::PendingFlat>,
    pub(super) reused: Vec<memo_reuse::ReusedSpan>,
    pub(super) above_fit_styles: Vec<(usize, CompactStyle)>,
    pub(super) carried_non_reused: bool,
    pub(super) in_place_retained: Option<InPlaceRetainedPatch>,
}

/// Clears transient per-commit flags on a copied/moved retained host container and sets its parent.
#[inline]
pub(super) fn reset_container_node(node: &mut Node, parent: Option<usize>) {
    node.set_parent(parent);
    node.set_scale_track(false);
    node.set_group_fade(false);
    node.set_virtual_mount(false);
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

/// Removes local layout overrides belonging to any node in `nodes`.
#[inline]
pub(super) fn strip_node_overrides(next_overrides: &mut HashMap<NodeId, MRect>, nodes: &[Node]) {
    for old in nodes {
        if old.geom_flags.has_local_override() {
            next_overrides.remove(&old.id);
        }
    }
}

/// Copies committed root-space origins for every reused span into `next_origins`.
#[inline(never)]
pub(super) fn copy_reused_origins(
    next_origins: &mut Vec<[f32; 2]>,
    prev_origins: &[[f32; 2]],
    reused: &[memo_reuse::ReusedSpan],
    new_len: usize,
) {
    next_origins.resize(new_len, [0.0; 2]);
    for s in reused {
        if s.old_start + s.len <= prev_origins.len() && s.new_start + s.len <= new_len {
            next_origins[s.new_start..s.new_start + s.len]
                .copy_from_slice(&prev_origins[s.old_start..s.old_start + s.len]);
        }
    }
}

/// Clears and returns `pending` and `reused` staging vectors to `memo_reuse`.
#[inline]
pub(super) fn recycle_pending_reused(
    memo_reuse: &mut memo_reuse::MemoReuseCache,
    mut pending: Vec<memo_reuse::PendingFlat>,
    mut reused: Vec<memo_reuse::ReusedSpan>,
) {
    pending.clear();
    reused.clear();
    memo_reuse.pending_scratch = pending;
    memo_reuse.reused_scratch = reused;
}

impl Measurement<'_> {
    /// Extracts `plan`'s child element, flattens it under `bufs.nodes[spec.parent_in_buf]` with
    /// bounded memo reuse, and syncs the container's Taffy node. Returns the container's dirty bit.
    #[inline(never)]
    pub(super) fn flatten_splice_child(
        &mut self,
        plan: &mut SplicePlan,
        spec: SpliceChildSpec,
        bufs: &mut SpliceFlattenBufs<'_>,
    ) -> bool {
        let (container_id, container_taffy, container_motion, container_in_row) = {
            let c = &bufs.nodes[spec.parent_in_buf];
            (c.id, c.taffy, self.tables.node_motion(c), c.in_row())
        };
        let (container_style, parent_row) = clone_container_style(bufs.taffy, container_taffy);
        bufs.path_buf.clear();
        bufs.path_buf.push_str(&bufs.nodes[spec.parent_in_buf].path);
        let empty_committed = HashMap::default();
        let mut memo_ctx = memo_reuse::MemoFlattenCtx {
            old_nodes: &mut *self.nodes,
            old_present_len: spec.old_present_len,
            old_node_index: self.node_index,
            old_cursor: spec.old_cursor,
            committing: self.committing,
            committed: if spec.allow_memo_reuse { &self.memo_reuse.flattened } else { &empty_committed },
            committed_lists: &empty_committed,
            committed_siblings: None,
            parked: None,
            retained: None,
            pending: std::mem::take(bufs.pending),
            reused: std::mem::take(bufs.reused),
            path_ids: &mut *self.path_ids,
            next_id: &mut *self.next_id,
            tables: &mut *self.tables,
            prev_overrides: Some(self.prev_overrides),
            hidden_boxes: self.hidden_boxes,
            foreground: self.defaults.foreground,
            live_clock: Some((self.live_clock, self.clock)),
            lands: false,
            missed_virtual_memo: false,
            frozen_texts: self.frozen_texts,
            frozen_applied: 0,
        };
        let (kid_slot, kid_dirty) = flatten::flatten_with_buf(
            take_plan_child(plan),
            flatten::Place::child(spec.parent_in_buf, 0, container_motion, container_in_row, parent_row),
            &mut flatten::FlattenTarget {
                path_buf: bufs.path_buf,
                taffy: bufs.taffy,
                nodes: bufs.nodes,
                scale: spec.scale,
                memo_ctx: &mut memo_ctx,
            },
        );
        *bufs.pending = memo_ctx.pending;
        *bufs.reused = memo_ctx.reused;
        let child_mark = bufs.taffy.begin_children();
        bufs.taffy.push_child(kid_slot);
        let (synced_slot, dirty) = bufs.taffy.sync_node(
            container_id.0, spec.taffy_node_idx, container_style, None, false, child_mark, kid_dirty,
        );
        debug_assert_eq!(synced_slot, container_taffy);
        dirty
    }

    /// Clears `self.next_overrides` and clones `self.prev_overrides` into it when non-empty.
    #[inline(never)]
    pub(super) fn reset_next_overrides_from_prev(&mut self) -> bool {
        self.next_overrides.clear();
        if self.prev_overrides.is_empty() {
            return false;
        }
        self.next_overrides.clone_from(self.prev_overrides);
        true
    }

    #[cold]
    #[inline(never)]
    pub(super) fn restore_moved_splice_nodes(
        &mut self,
        taffy: &LayoutEngine,
        nodes: &mut [Node],
        reused: &[memo_reuse::ReusedSpan],
    ) {
        memo_reuse::restore_moved_nodes(
            self.nodes,
            nodes,
            types::NodeGeom::prev(taffy, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins),
            types::NodeGeom::with_overrides(taffy, &self.next_overrides),
            reused,
            self.departing_glides,
        );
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
    pub(super) fn rollback_splice(
        &mut self,
        plans: &[SplicePlan],
        mut rb: SpliceRollback,
    ) -> SpliceOutcome {
        if rb.dirty_plans {
            mark_plans_dirty_to_root(&mut rb.taffy, &rb.nodes, plans, true);
        }
        self.restore_moved_splice_nodes(&rb.taffy, &mut rb.nodes, &rb.reused);
        self.next_origins.clear();
        self.node_index.rebuild(self.nodes.len());
        for (i, n) in self.nodes.iter().enumerate() {
            self.node_index.insert(n.id, i);
        }
        rb.nodes.clear();
        *self.spare_nodes = rb.nodes;
        recycle_pending_reused(self.memo_reuse, rb.pending, rb.reused);
        *self.layout = rb.taffy;
        self.rollback_splice_undo();
        self.splice_fallback(rb.reason)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn reset_and_mark_full_solve(
        &mut self,
        taffy: &mut LayoutEngine,
        nodes: &mut [Node],
        plans: &[SplicePlan],
        can_subtree: bool,
        text_epoch_changed: bool,
    ) {
        self.next_overrides.clear();
        self.next_origins.clear();
        for n in nodes.iter_mut() {
            n.geom_flags = types::NodeGeomFlags::ZERO;
        }
        mark_plans_dirty_to_root(taffy, nodes, plans, can_subtree);
        if text_epoch_changed {
            for n in nodes.iter().filter(|n| n.text().is_some()) {
                taffy.mark_dirty_and_ancestors(
                    n.taffy,
                    std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                );
            }
        }
    }

    #[inline(never)]
    pub(super) fn verify_full_splice_bounds(
        &mut self,
        tx: &Tx,
        b: &FullSpliceBounds<'_>,
    ) -> Option<RetainedFallbackReason> {
        if !self.focused_controls_survived(b.plans, b.nodes, self.curr_geom(b.layout)) {
            return Some(RetainedFallbackReason::FocusOrIme);
        }
        if b.too_many_siblings
            && !b.plans.iter().all(|p| has_definite_size(b.layout.style(b.nodes[p.new_idx].taffy)))
        {
            return Some(RetainedFallbackReason::LayoutBoundsChanged);
        }
        let (old_g, new_g) = (self.prev_geom(b.layout), self.curr_geom(b.layout));
        let pair_ok = |oi: usize, ni: usize| {
            rect_close(old_g.local(self.nodes, oi), new_g.local(b.nodes, ni))
                && arr_close(old_g.target(self.nodes, oi), new_g.target(b.nodes, ni))
        };
        let bounds_ok = b.plans.iter().all(|p| pair_ok(p.old_idx, p.new_idx))
            && b.spine_nodes.iter().all(|&(oi, ni)| pair_ok(oi, ni))
            && b.spine_siblings.iter().all(|&(oi, ni)| pair_ok(oi, ni));
        if !bounds_ok {
            return Some(RetainedFallbackReason::LayoutBoundsChanged);
        }
        if crate::el::used::USED_VIRTUAL.load(std::sync::atomic::Ordering::Relaxed)
            && (!self.virtuals.is_empty() || !self.virtual_items.is_empty())
        {
            let in_dirty = |p: &str| b.plans.iter().any(|plan| path_eq_or_under(p, &plan.path));
            let dirty_retry = b.any_dirty_virtual
                && self.measure_virtuals_matching(b.nodes, b.layout, tx.commit.pins_bottom(), Some(tx), in_dirty);
            if dirty_retry || self.windows_move_excluding(b.nodes, b.layout, in_dirty) {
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
            layout: parts.layout, owns_layout: true,
            nodes: parts.nodes, root_origins: self.next_origins, local_overrides: self.next_overrides,
            reduced_motion: self.reduced_motion, time_scale: self.time_scale, zoom: self.zoom,
            defaults: self.defaults, titlebar: self.titlebar,
            caret_read: self.caret_read, window_size_read: None, wm_state_read: None,
            window_focused_read: None, primary_pointer_read: None,
            edr_headroom_read: Some(self.edr_headroom_read),
            shader_status_reads: Some(self.shader_status_reads),
            shader_reads_epoch: self.shader_reads_epoch.get(),
            network_status_read: Some(self.network_status_read),
            shortcuts_inhibit_status_read: Some(self.shortcuts_inhibit_status_read),
            blur_allowed_read: None, system_screen_reader_read: None,
            clock_generation_read: None, keyboard_inset_read: None,
            view_wall_wake: None, app_drag_read: None,
            layout_reads: self.layout_reads,
            memo_flattened: Some(parts.pending), memo_reused: parts.reused,
            selection: Vec::new(),
            above_fit_styles: parts.above_fit_styles, root_authored_height: None,
            carried_non_reused: parts.carried_non_reused,
            retained_rebuilt, retained_region_reads,
            eager_scroll_culls: self.eager_scroll_culls.take(),
            virtual_splice_rollback: self.splice_undo.take().map(Box::new),
            in_place_retained: parts.in_place_retained,
            #[cfg(debug_assertions)]
            retained_snapshots,
        })
    }
}
