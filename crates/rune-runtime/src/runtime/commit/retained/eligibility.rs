//! Subtree eligibility checks, bounds comparisons, and input-preserving node moves for
//! isolated [`RetainedRegion`](crate::RetainedRegion) splices.

use std::ops::Range;

use crate::el::ElFlags;
use crate::memo::retained::{EnvStamp, RetainedFallbackReason};

use super::solve::UntouchedScan;
use super::*;

/// Tolerance (in logical view points) for fixed-footprint layout equality checks.
const BOUNDS_EPS: f32 = 1e-4;

#[inline]
#[doc(hidden)] pub fn close(a: f32, b: f32) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= BOUNDS_EPS
}

#[inline]
#[doc(hidden)] pub fn rect_close(a: MRect, b: MRect) -> bool {
    close(a.x, b.x) && close(a.y, b.y) && close(a.w, b.w) && close(a.h, b.h)
}

#[inline]
#[doc(hidden)] pub fn arr_close(a: [f32; 4], b: [f32; 4]) -> bool {
    close(a[0], b[0]) && close(a[1], b[1]) && close(a[2], b[2]) && close(a[3], b[3])
}

#[inline]
#[doc(hidden)] pub fn node_has_external_layout_dep(n: &Node) -> bool {
    n.cold
        .get()
        .and_then(|c| c.rare.get())
        .is_some_and(|r| r.above.is_some() || r.span_y_of.is_some() || r.aspect_fit.is_some())
}

#[inline]
#[doc(hidden)] pub fn path_eq_or_under(path: &str, ancestor: &str) -> bool {
    path == ancestor
        || path
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether `nodes[idx]` has an enclosing `.scroll()` viewport strictly inside `container_idx`.
#[doc(hidden)] pub fn has_interior_scrollport(nodes: &[Node], container_idx: usize, idx: usize) -> bool {
    let mut cur = nodes[idx].parent();
    while let Some(p) = cur {
        if p <= container_idx {
            return false;
        }
        if nodes[p].scroll.is_some() {
            return true;
        }
        cur = nodes[p].parent();
    }
    false
}

#[doc(hidden)] pub fn node_base_spliceable(n: &Node) -> bool {
    !n.ime_cursor()
        && !n.is_secure()
        && !n.has_portal_state()
        && n.handlers.get().is_none_or(|h| h.modal.is_none())
        && n.cold.get().is_none_or(|c| {
            c.rare.get().is_none_or(|r| {
                r.above.is_none() && r.aspect_fit.is_none() && r.matched.is_none()
            })
        })
}

#[doc(hidden)] pub fn node_input_eligible(n: &Node) -> bool {
    !n.is_secure()
        && !n.in_secure()
        && !n.focus.disabled
        && !n.focus.opt_out
        && !n.inert()
        && !n.hidden()
        && n.input.as_deref().is_some_and(|inp| {
            inp.edit.focused && !inp.edit.is_secure()
        })
}

#[doc(hidden)] pub fn node_subtree_spliceable(n: &Node, expected_focused_input: Option<&str>) -> bool {
    if !node_base_spliceable(n) {
        return false;
    }
    if n.input.is_some() {
        return node_input_eligible(n) && expected_focused_input == Some(n.path.as_str());
    }
    true
}

/// Whether `el` (or any memoized or portaled descendant) introduces a modal focus trap.
fn el_has_modal(el: &El) -> bool {
    if el.handlers.get().is_some_and(|h| h.modal.is_some()) {
        return true;
    }
    if let Some(p) = el.cold.get().and_then(|c| c.portal.as_deref())
        && p.portals.iter().any(|entry| el_has_modal(&entry.content))
    {
        return true;
    }
    if let Some(shared) = el.memo_children()
        && shared.children.iter().any(el_has_modal)
    {
        return true;
    }
    el.children.iter().any(el_has_modal)
}

#[doc(hidden)] pub fn el_splice_blocker(
    el: &El,
    region_path: &str,
    expected_focused_input: Option<&str>,
) -> Option<RetainedFallbackReason> {
    el_splice_blocker_with_focus(el, region_path, expected_focused_input, false)
}

pub(super) fn el_splice_blocker_with_focus(
    el: &El,
    region_path: &str,
    expected_focused_input: Option<&str>,
    has_focused_control: bool,
) -> Option<RetainedFallbackReason> {
    let mut path_buf = if expected_focused_input.is_some() {
        region_path.to_owned()
    } else {
        String::new()
    };
    let mut matched_expected = false;
    let mut unsupported = false;
    if let Some(reason) = el_splice_blocker_inner(
        el,
        0,
        false,
        false,
        &mut path_buf,
        expected_focused_input,
        has_focused_control,
        &mut matched_expected,
        &mut unsupported,
    ) {
        return Some(reason);
    }
    if expected_focused_input.is_some() && !matched_expected {
        return Some(RetainedFallbackReason::FocusOrIme);
    }
    unsupported.then_some(RetainedFallbackReason::UnsupportedSubtree)
}

#[allow(clippy::too_many_arguments)]
fn el_splice_blocker_inner(
    el: &El,
    child_idx: usize,
    has_interior_scroll: bool,
    ancestor_input_blocked: bool,
    path_buf: &mut String,
    expected_focused_input: Option<&str>,
    has_focused_control: bool,
    matched_expected: &mut bool,
    unsupported: &mut bool,
) -> Option<RetainedFallbackReason> {
    let prev_len = path_buf.len();
    if expected_focused_input.is_some() {
        super::super::path::push_segment(path_buf, el.key.as_deref(), child_idx);
    }
    let focus_in_region = expected_focused_input.is_some() || has_focused_control;
    let result = (|| {
        let mut own_scroll = false;
        let mut self_input_blocked =
            ancestor_input_blocked || el.style.is_hidden() || el.flags.has(ElFlags::INERT);
        if let Some(c) = el.cold.get() {
            if c.retained.is_some() {
                return Some(RetainedFallbackReason::NestedRetained);
            }
            self_input_blocked |= c.a11y.secure || c.focus.disabled;
            if let Some(inp) = c.input.as_deref() {
                let Some(exp_path) = expected_focused_input else {
                    return Some(RetainedFallbackReason::FocusOrIme);
                };
                if self_input_blocked
                    || c.focus.opt_out
                    || !inp.edit.focused
                    || inp.edit.is_secure()
                    || *matched_expected
                    || path_buf.as_str() != exp_path
                {
                    return Some(RetainedFallbackReason::FocusOrIme);
                }
                *matched_expected = true;
            }
            let is_virtual = c.virtual_estimate.is_some()
                || c.virtual_rows.is_some()
                || c.virtual_items.is_some();
            if focus_in_region
                && (is_virtual
                    || (has_focused_control && c.focus.return_to.is_some())
                    || c.portal.as_deref().is_some_and(|p| {
                        p.portals.iter().any(|entry| el_has_modal(&entry.content))
                    }))
            {
                return Some(RetainedFallbackReason::FocusOrIme);
            }
            if c.a11y.secure
                || c.above.is_some()
                || c.portal.is_some()
                || c.aspect_fit > 0.0
                || c.matched.is_some()
                || ((c.virtual_estimate.is_some() || c.virtual_rows.is_some())
                    && !has_interior_scroll)
            {
                if focus_in_region {
                    *unsupported = true;
                } else {
                    return Some(RetainedFallbackReason::UnsupportedSubtree);
                }
            }
            own_scroll = c.scroll.is_some();
        }
        if el.flags.has(ElFlags::IME_CURSOR) {
            return Some(RetainedFallbackReason::FocusOrIme);
        }
        if el.handlers.get().is_some_and(|h| h.modal.is_some()) {
            return Some(if focus_in_region {
                RetainedFallbackReason::FocusOrIme
            } else {
                RetainedFallbackReason::UnsupportedSubtree
            });
        }
        if el.text.as_ref().is_some_and(|t| t.redacted) {
            if focus_in_region {
                *unsupported = true;
            } else {
                return Some(RetainedFallbackReason::UnsupportedSubtree);
            }
        }
        let child_scroll = has_interior_scroll || own_scroll;
        let mut shared_len = 0usize;
        if let Some(shared) = el.memo_children() {
            if shared.has_retained {
                return Some(RetainedFallbackReason::NestedRetained);
            }
            if shared.focused_input && expected_focused_input.is_none() {
                return Some(RetainedFallbackReason::FocusOrIme);
            }
            if shared.has_portal || shared.has_overlay_target {
                if focus_in_region {
                    *unsupported = true;
                } else {
                    return Some(RetainedFallbackReason::UnsupportedSubtree);
                }
            }
            shared_len = shared.children.len();
            for (idx, child) in shared.children.iter().enumerate() {
                if let Some(reason) = el_splice_blocker_inner(
                    child,
                    idx,
                    child_scroll,
                    self_input_blocked,
                    path_buf,
                    expected_focused_input,
                    has_focused_control,
                    matched_expected,
                    unsupported,
                ) {
                    return Some(reason);
                }
            }
        }
        for (idx, child) in el.children.iter().enumerate() {
            if let Some(reason) = el_splice_blocker_inner(
                child,
                shared_len + idx,
                child_scroll,
                self_input_blocked,
                path_buf,
                expected_focused_input,
                has_focused_control,
                matched_expected,
                unsupported,
            ) {
                return Some(reason);
            }
        }
        None
    })();
    path_buf.truncate(prev_len);
    result
}

#[doc(hidden)] pub fn repair_child_keys(
    child: &mut El,
    parent_path: &str,
    key_diagnostics: &mut crate::input::key_diagnostics::KeyDiagnostics,
) {
    if crate::input::key_diagnostics::clean(child) {
        return;
    }
    let duplicates = crate::input::key_diagnostics::repair_at(child, parent_path);
    key_diagnostics.record_duplicates(duplicates);
}

/// Whether `n` is a plain, in-flow, keyed leaf candidate whose adjacent siblings may be moved
/// together as one `same_path`, `moved` [`memo_reuse::ReusedSpan`] during an isolated retained
/// splice (matching `plain_reuse`'s grouping invariants).
#[inline]
fn is_coalesceable_keyed_leaf(n: &Node) -> bool {
    n.in_flow()
        && !n.is_moved_stub()
        && !n.has_table_overflow()
        && n.id != NodeId(0)
        && n.key.is_some()
        && n.cold.get().is_none()
        && n.text().is_none()
        && n.handlers.is_empty()
        && n.vis.cold.is_empty()
        && n.flow() == crate::el::Flow::Ltr
        && n.in_row() == RowLayout::Free
        && !n.virtual_list()
        && !n.virtual_items()
        && !n.virtual_mount()
        && !n.hidden()
        && !n.in_secure()
        && !n.deferred_offscreen()
        && !n.ime_cursor()
        && !n.directed()
        && !n.streaming()
        && !n.whole()
        && n.pin() == crate::el::Pin::Flowing
        && !n.collapsing()
        && !n.width_leads()
        && !n.animated_changes()
        && !n.selection_group()
        && n.vis_flags == crate::el::VisualFlags::default()
}

/// Extends a single-node leaf at `old_idx` (whose parent is `old_parent`) into a maximal
/// contiguous run of plain, in-flow, keyed leaf siblings strictly before `limit` that share
/// `old_parent`, stopping at spine ancestors, unkeyed or out-of-flow nodes, handlers, text, cold
/// metadata, cold visuals, nested subtrees, and unsupported parents via `plain_reuse`'s parent
/// predicates.
///
/// Callers should check `old_nodes[old_idx].in_flow()` before calling so out-of-flow sibling runs
/// skip the helper. Caller guarantees `old_idx < limit <= old_nodes.len()`, `!on_spine[old_idx]`,
/// `old_nodes[old_idx]` is a leaf with `parent() == Some(old_parent)`, and no dirty `SplicePlan`
/// lies in `old_idx..limit`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn extend_coalesceable_keyed_leaf_run(
    old_nodes: &[Node],
    nodes: &[Node],
    old_to_new: &[u32],
    on_spine: &[bool],
    taffy: &LayoutEngine,
    old_idx: usize,
    old_parent: usize,
    limit: usize,
) -> usize {
    let mut end = old_idx + 1;
    if end >= limit || old_parent >= old_idx {
        return end;
    }
    let Some(&new_parent) = old_to_new.get(old_parent) else {
        return end;
    };
    if new_parent == u32::MAX {
        return end;
    }
    let Some(parent_node) = nodes.get(new_parent as usize) else {
        return end;
    };
    if !flatten::plain_reuse::is_plain_reuse_parent(parent_node)
        || !flatten::plain_reuse::can_coalesce_keyed_parent(parent_node, taffy)
        || !is_coalesceable_keyed_leaf(&old_nodes[old_idx])
    {
        return end;
    }
    let old_len = old_nodes.len();
    while end < limit {
        if on_spine[end] {
            break;
        }
        let cand = &old_nodes[end];
        if cand.parent() != Some(old_parent) || !is_coalesceable_keyed_leaf(cand) {
            break;
        }
        if end + 1 < old_len && old_nodes[end + 1].parent().is_some_and(|p| p >= end) {
            break;
        }
        end += 1;
    }
    end
}

/// Moves `range` out of `old_nodes` into `nodes`, cloning only `input.is_some()` slots so
/// `sync_requested_focus`, IME composition, and `apply` keep access to the prior commit's
/// `old.input` (matching `memo_reuse::reuse_flattened_slice`). Preserves `local`, `target`, and
/// inset so the subtree-layout splice path avoids zeroing and re-copying untouched nodes (the cold
/// `Measurement::solve` fallback clears them before re-placement).
#[doc(hidden)] pub fn move_slice_preserving_inputs(
    old_nodes: &mut [Node],
    range: Range<usize>,
    nodes: &mut Vec<Node>,
    old_to_new: &mut [u32],
    taffy: &mut LayoutEngine,
    reused: &mut Vec<memo_reuse::ReusedSpan>,
    mut scan: Option<&mut UntouchedScan>,
) {
    if range.is_empty() {
        return;
    }
    let start = range.start;
    let len = range.len();
    let new_start = nodes.len();
    taffy.reuse_slots_iter(
        old_nodes[start..start + len].iter().map(|n| n.taffy),
        new_start as u32,
    );
    let mut has_input = false;
    for (k, old_idx) in range.enumerate() {
        let new_idx = new_start + k;
        old_to_new[old_idx] = new_idx as u32;
        let slot = &mut old_nodes[old_idx];
        let old_parent = slot.parent();
        let n = if slot.input.is_some() {
            has_input = true;
            let keep_paragraphs =
                matches!(slot.text_layout(), Some(crate::text::TextLayout::Paragraphs(_)));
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
            copy.set_virtual_mount(false);
            copy.set_parent(old_parent.map(|p| old_to_new[p] as usize));
            copy.clear_run_layout();
            copy
        } else {
            let mut moved = if slot.has_table_overflow() {
                has_input = true;
                Node::clone_moved(slot)
            } else {
                Node::take_moved(slot)
            };
            moved.set_scale_track(false);
            moved.set_group_fade(false);
            moved.set_virtual_mount(false);
            moved.set_parent(old_parent.map(|p| old_to_new[p] as usize));
            moved
        };
        let drop_scan = if let Some(active_scan) = scan.as_deref_mut() {
            active_scan.record(&n, new_idx);
            active_scan.has_external_dep
        } else {
            false
        };
        if drop_scan {
            scan = None;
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

impl RuntimeCore {
    #[doc(hidden)] pub fn retained_env_stamp(&self) -> EnvStamp {
        let [leading, trailing, height, top] =
            self.host.titlebar.insets.zoomed(self.host.zoom.k).bits();
        let flags = u32::from(self.host.maximized)
            | (u32::from(self.host.full_screen) << 1)
            | (u32::from(self.pointer_locked()) << 2)
            | (u32::from(self.host.window_backdrop.to_u8()) << 3)
            | (u32::from(self.host.renderer_kind.to_u8()) << 6)
            | (self.host.wm_state.bits() << 8)
            | (u32::from(self.host.window_backdrop_supported) << 25)
            | (u32::from(self.pointer_mode().to_u8()) << 26)
            | (u32::from(self.host.has_native_menubar) << 31);
        let chrome = [
            (self.host.titlebar_inset / self.host.zoom.k).to_bits(),
            leading,
            trailing,
            height,
            top,
            flags,
        ];
        let memo_env = crate::memo::env_hash(
            self.env,
            self.host.system_accent,
            self.host.system_reduced_motion,
            self.host.system_reduced_transparency,
            self.host.system_increased_contrast,
            self.host.languages_gen,
            self.paint.srgb_blend(),
            chrome,
            Some(self.host.scroll_bars.state),
        );
        EnvStamp::new(
            memo_env,
            self.text.text_epoch(),
            self.viewport,
            self.cx_window_size(),
            self.cx_viewport_metrics(),
        )
    }

    /// Checks window-wide preconditions for taking `CommitKind::Retained`, returning the reason
    /// when a full `Rebuild` is required instead.
    #[inline]
    #[doc(hidden)] pub fn retained_global_blocker(&self, tx: &Tx) -> Option<RetainedFallbackReason> {
        if !retained_region_active() {
            return Some(RetainedFallbackReason::GlobalBlocked);
        }
        self.retained_global_blocker_cold(tx)
    }

    #[cold]
    #[inline(never)]
    fn retained_global_blocker_cold(&self, tx: &Tx) -> Option<RetainedFallbackReason> {
        if self.commit.commits == 0 || self.tree.nodes.is_empty() {
            return Some(RetainedFallbackReason::GlobalBlocked);
        }
        if tx.commit.lands()
            || self.tree.has_playground
            || self.patch_pending()
            || self.frame.has_hot()
            || self.checking_live_only()
            || self.commit.panic.caught_in_frame()
        {
            return Some(RetainedFallbackReason::GlobalBlocked);
        }
        if self.host.content_sizing.fits_any() {
            return Some(RetainedFallbackReason::ContentSizingWindow);
        }
        if self.kbd.focus_request.is_some()
            || self.kbd.pending_virtual_focus.is_some()
            || (self.kbd.pending_nav_key && self.commit.defaults.focus_into_popovers)
            || (self.edit.ime_empty_preedit
                && self
                    .kbd
                    .focus
                    .path()
                    .is_some_and(|p| self.commit.retained.enclosing_id(p).is_some()))
        {
            return Some(RetainedFallbackReason::FocusOrIme);
        }
        if self.commit.layout.live_count() != self.tree.nodes.len() {
            return Some(RetainedFallbackReason::ExitingNodesActive);
        }
        if self.commit.reuse.read_moved {
            return Some(RetainedFallbackReason::LayoutBoundsChanged);
        }
        if self.commit.reuse.scale != self.env.scale
            || self.window_size_moved()
            || self.commit.reuse.srgb != Some(self.paint.srgb_blend())
            || self.a11y_view_changed()
            || !self.commit.retained.env_matches(self.retained_env_stamp())
        {
            return Some(RetainedFallbackReason::EnvironmentChanged);
        }
        // Exterior `anchored_fit` overlays and `above_fit_styles` are validated per-splice in
        // `splice_retained_cold` (unrelated overlays stay preserved on the subtree path while
        // `aspect_fit` still falls back via `UntouchedScan`). Keep `has_redacted` fail-closed.
        if !self.tree.aspect_snap.is_empty()
            || !relayout::pixel_aspects_unchanged(&self.tree)
            || self.commit.retained.has_redacted
        {
            return Some(RetainedFallbackReason::UnsupportedSubtree);
        }
        None
    }

    /// Explicitly checks every mounted [`RetainedRegion`](crate::RetainedRegion) in debug builds
    /// by re-running each builder under [`crate::memo::Verification`] (paused tracked reads, zero
    /// commits, zero mutation of `stats.rebuilds` or `RetainedStats`) and comparing against its
    /// last committed element snapshot.
    ///
    /// Returns one human-readable warning per stale region; always empty in release builds.
    #[inline]
    #[doc(hidden)] pub fn verify_retained_regions(&mut self, app: &dyn ViewDriver) -> Vec<String> {
        #[cfg(not(debug_assertions))]
        {
            let _ = app;
            Vec::new()
        }
        #[cfg(debug_assertions)]
        {
            if !retained_region_active() {
                return Vec::new();
            }
            self.verify_retained_regions_cold(app)
        }
    }

    #[cfg(debug_assertions)]
    #[cold]
    #[inline(never)]
    fn verify_retained_regions_cold(&mut self, app: &dyn ViewDriver) -> Vec<String> {
        if self.commit.retained.mounted.is_empty() {
            return Vec::new();
        }
        let entries: Vec<_> = self
            .commit
            .retained
            .mounted
            .values()
            .filter(|e| {
                !e.snapshot.is_empty()
                    && e.hub
                        .upgrade()
                        .is_some_and(|h| h.generation_matches(e.generation))
            })
            .map(|e| (e.path.clone(), e.provided.clone(), e.builder.clone(), e.snapshot.clone()))
            .collect();
        if entries.is_empty() {
            return Vec::new();
        }
        let _blend = crate::theme::scope(self.paint.srgb_blend());
        let _bars = crate::runtime::host_hooks::scroll_bars_scope(
            self.host.scroll_bars.state,
            self.host.scroll_bars.runtime_id,
        );
        let _verify = crate::memo::Verification::enter();
        let base_zoom = self.host.zoom.k;
        let base_reduced = self.reduced_motion;
        let base_time_scale = self.time_scale;
        let base_defaults = self.commit.defaults.clone();
        let base_titlebar = self.titlebar_set();
        let cues = self.kbd.access_keys.show_cues();
        let menubar = self.host.has_native_menubar;
        let saved_unchanged = self.commit.state_unchanged;
        let state = app.states_ref();
        let (m, text) = self.measurement(app, false);
        let mut warnings = Vec::new();
        crate::text::lend(&mut *text, || {
            for (path, provided, builder, prev_snap) in entries {
                let mut sub_cx = m.fresh_cx();
                sub_cx.zoom = base_zoom;
                sub_cx.reduced_motion = base_reduced;
                sub_cx.time_scale = base_time_scale;
                sub_cx.defaults = base_defaults.clone();
                sub_cx.titlebar = base_titlebar;
                sub_cx.provided = provided.clone();
                let (mut fresh, _) = crate::runtime::with_provided(provided.as_ref(), || {
                    input::focus::access_keys::with_keyboard_cues(cues, || {
                        input::focus::access_keys::with_native_menubar(menubar, || {
                            builder(state, sub_cx)
                        })
                    })
                });
                if !crate::input::key_diagnostics::clean(&fresh) {
                    let _ = crate::input::key_diagnostics::repair_at(&mut fresh, &path);
                }
                let mut cur_snap = Vec::new();
                crate::memo::print_el(&fresh, "", &mut cur_snap);
                if let Some(i) = (0..prev_snap.len().max(cur_snap.len()))
                    .find(|&i| prev_snap.get(i) != cur_snap.get(i))
                {
                    warnings.push(format!(
                        "rune: retained region {path:?} is stale at element {i}: committed {:?}, built {:?}. Call invalidate() after mutating state it reads.",
                        prev_snap.get(i).map_or("(none)", String::as_str),
                        cur_snap.get(i).map_or("(none)", String::as_str),
                    ));
                }
            }
        });
        drop(m);
        self.commit.state_unchanged = saved_unchanged;
        rune_core::sort::small_sort_unstable_by(&mut warnings, |a, b| a < b);
        warnings
    }
}
