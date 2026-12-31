//! Subtree eligibility checks and bounds comparisons for isolated
//! [`RetainedRegion`](crate::RetainedRegion) splices.

use crate::el::ElFlags;
use crate::memo::retained::{EnvStamp, RetainedFallbackReason};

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
        .is_some_and(|r| r.above.is_some() || r.span_y_of.is_some() || r.aspect_fit.is_some() || r.contents)
}

#[inline]
#[doc(hidden)] pub fn path_eq_or_under(path: &str, ancestor: &str) -> bool {
    path == ancestor
        || path
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Returns `true` when any currently exiting node in `tree` overlaps `container_slot` /
/// `region_path` (inside, equal to, or an ancestor of the dirty region) or still collapses/holds
/// layout space directly under an ancestor on the dirty region's spine (including an enclosing
/// `growth` container).
#[cold]
#[inline(never)]
pub(super) fn exiting_blocks_region(
    tree: &types::TreeState,
    container_slot: usize,
    region_path: &str,
) -> bool {
    for &es in tree.exiting_slots_slice() {
        let Some(n) = tree.get_node(es) else {
            return true;
        };
        if !n.geom_flags.is_exiting() {
            return true;
        }
        let ep = n.path.as_str();
        if tree.contains_descendant(container_slot, es)
            || tree.contains_descendant(es, container_slot)
            || (!ep.is_empty()
                && !region_path.is_empty()
                && (path_eq_or_under(ep, region_path) || path_eq_or_under(region_path, ep)))
        {
            return true;
        }
        if let Some(p) = n.parent()
            && (n.collapsing()
                || (n.in_flow() && tree.get_node(p).is_some_and(|pn| pn.growth.is_some())))
            && tree.contains_descendant(p, container_slot)
        {
            return true;
        }
    }
    false
}

/// Whether `slot` has an enclosing `.scroll()` viewport strictly inside `container_slot`.
#[doc(hidden)] pub fn has_interior_scrollport(tree: &types::TreeState, container_slot: usize, slot: usize) -> bool {
    let mut cur = tree.parent_of(slot);
    let mut limit = tree.live_len();
    while let Some(p) = cur {
        if p == container_slot || limit == 0 {
            return false;
        }
        let Some(pn) = tree.get_node(p) else {
            return false;
        };
        if pn.scroll.is_some() {
            return true;
        }
        cur = pn.parent();
        limit -= 1;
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
fn el_has_modal(root: &El) -> bool {
    let mut stack = vec![root];
    while let Some(el) = stack.pop() {
        if el.handlers.get().is_some_and(|h| h.modal.is_some()) {
            return true;
        }
        stack.extend(el.children.iter().rev());
        if let Some(shared) = el.memo_children() {
            stack.extend(shared.children.iter().rev());
        }
        if let Some(p) = el.cold.get().and_then(|c| c.portal.as_deref()) {
            stack.extend(p.portals.iter().rev().map(|entry| &entry.content));
        }
    }
    false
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
    enum Step<'a> {
        Enter {
            el: &'a El,
            child_idx: usize,
            has_interior_scroll: bool,
            ancestor_input_blocked: bool,
        },
        Exit(usize),
    }
    let focus_in_region = expected_focused_input.is_some() || has_focused_control;
    let mut stack = vec![Step::Enter {
        el,
        child_idx,
        has_interior_scroll,
        ancestor_input_blocked,
    }];
    while let Some(step) = stack.pop() {
        let (el, child_idx, has_interior_scroll, ancestor_input_blocked) = match step {
            Step::Enter { el, child_idx, has_interior_scroll, ancestor_input_blocked } => {
                (el, child_idx, has_interior_scroll, ancestor_input_blocked)
            }
            Step::Exit(prev_len) => {
                path_buf.truncate(prev_len);
                continue;
            }
        };
        let prev_len = path_buf.len();
        if expected_focused_input.is_some() {
            super::super::path::push_segment(path_buf, el.key.as_deref(), child_idx);
        }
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
        let shared = el.memo_children();
        let mut shared_len = 0usize;
        if let Some(shared) = shared {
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
        }
        if shared_len == 0 && el.children.is_empty() {
            path_buf.truncate(prev_len);
            continue;
        }
        stack.push(Step::Exit(prev_len));
        stack.extend(el.children.iter().enumerate().rev().map(|(idx, child)| Step::Enter {
            el: child,
            child_idx: shared_len + idx,
            has_interior_scroll: child_scroll,
            ancestor_input_blocked: self_input_blocked,
        }));
        if let Some(shared) = shared {
            stack.extend(shared.children.iter().enumerate().rev().map(|(idx, child)| Step::Enter {
                el: child,
                child_idx: idx,
                has_interior_scroll: child_scroll,
                ancestor_input_blocked: self_input_blocked,
            }));
        }
    }
    None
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
            | (u32::from(self.host.native_view_under_supported) << 30)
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
        if !retained_splice_enabled() || !retained_region_active() {
            return Some(RetainedFallbackReason::GlobalBlocked);
        }
        self.retained_global_blocker_cold(tx)
    }

    #[cold]
    #[inline(never)]
    fn retained_global_blocker_cold(&self, tx: &Tx) -> Option<RetainedFallbackReason> {
        if self.commit.commits == 0 || self.tree.is_empty() || self.tree.root_slot().is_none() {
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
        // Unrelated exterior exits stay detached from `LayoutStore` (`STATE_EXITING`), so allow
        // splicing when mounted counts match and no exiting node interacts with matched/flight
        // motion. Per-region overlap and spine-collapse checks run in `plan_splice`.
        let present_count = self.tree.present_count();
        if self.commit.layout.live_count() != present_count
            || present_count.saturating_add(self.tree.exiting_count()) != self.tree.live_len()
            || (self.tree.has_exiting() && self.exiting_blocks_retained_globally())
        {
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

    /// Global fail-closed guard while `self.tree.has_exiting()` is true: ensures every exiting slot
    /// is also marked `EXITING` in `LayoutStore` and rejects active flights, pending launches, or
    /// exiting matched-geometry participants.
    #[cold]
    #[inline(never)]
    fn exiting_blocks_retained_globally(&self) -> bool {
        if !self.motion.flying.is_empty() || self.motion.launches().pending() {
            return true;
        }
        for &es in self.tree.exiting_slots_slice() {
            let Some(n) = self.tree.get_node(es) else {
                return true;
            };
            if !n.geom_flags.is_exiting()
                || !self.commit.layout.is_slot_exiting(SlotId(es as u32))
                || n.cold
                    .get()
                    .and_then(|c| c.rare.get())
                    .is_some_and(|r| r.matched.is_some())
            {
                return true;
            }
        }
        false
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
