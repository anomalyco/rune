//! Subtree eligibility checks, bounds comparisons, and input-preserving node moves for
//! isolated [`RetainedRegion`](crate::RetainedRegion) splices.

use std::cell::RefCell;
use std::ops::Range;
use std::sync::Weak;

use crate::el::ElFlags;
use crate::memo::retained::{EnvStamp, RetainedFallbackReason};

use super::solve::UntouchedScan;
use super::*;

/// Tolerance (in logical view points) for fixed-footprint layout equality checks.
const BOUNDS_EPS: f32 = 1e-4;

#[inline]
pub(super) fn close(a: f32, b: f32) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= BOUNDS_EPS
}

#[inline]
pub(super) fn rect_close(a: MRect, b: MRect) -> bool {
    close(a.x, b.x) && close(a.y, b.y) && close(a.w, b.w) && close(a.h, b.h)
}

#[inline]
pub(super) fn arr_close(a: [f32; 4], b: [f32; 4]) -> bool {
    close(a[0], b[0]) && close(a[1], b[1]) && close(a[2], b[2]) && close(a[3], b[3])
}

#[inline]
pub(super) fn node_has_external_layout_dep(n: &Node) -> bool {
    n.cold
        .get()
        .and_then(|c| c.rare.get())
        .is_some_and(|r| r.above.is_some() || r.span_y_of.is_some() || r.aspect_fit.is_some())
}

#[inline]
pub(super) fn path_eq_or_under(path: &str, ancestor: &str) -> bool {
    path == ancestor
        || path
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether `nodes[idx]` has an enclosing `.scroll()` viewport strictly inside `container_idx`.
pub(super) fn has_interior_scrollport(nodes: &[Node], container_idx: usize, idx: usize) -> bool {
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

/// Identity of the sole currently focused, non-secure, non-composing `TextInput` permitted to
/// survive an isolated `RetainedRegion` splice when its path and `TextEdit` model remain identical.
#[derive(Clone)]
pub(super) struct ExpectedFocusedInput {
    pub(super) path: String,
    pub(super) history: Weak<crate::edit::History>,
}

#[derive(Default)]
struct SpliceFocusState {
    by_region: HashMap<String, Option<ExpectedFocusedInput>>,
    active_region: Option<String>,
}

thread_local! {
    static SPLICE_FOCUS: RefCell<SpliceFocusState> = RefCell::new(SpliceFocusState::default());
}

pub(super) fn begin_splice_focus_plan() {
    SPLICE_FOCUS.with(|cell| {
        let mut st = cell.borrow_mut();
        st.by_region.clear();
        st.active_region = None;
    });
}

pub(super) fn record_splice_focus_plan(
    region_path: &str,
    expected: Option<ExpectedFocusedInput>,
) {
    SPLICE_FOCUS.with(|cell| {
        cell.borrow_mut()
            .by_region
            .insert(region_path.to_owned(), expected);
    });
}

fn set_active_splice_region(region_path: &str) {
    SPLICE_FOCUS.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.by_region.contains_key(region_path) {
            st.active_region = Some(region_path.to_owned());
        }
    });
}

fn take_active_splice_focus() -> Option<(String, Option<ExpectedFocusedInput>)> {
    SPLICE_FOCUS.with(|cell| {
        let mut st = cell.borrow_mut();
        let path = st.active_region.take()?;
        let expected = st.by_region.get(path.as_str()).cloned().flatten();
        Some((path, expected))
    })
}

fn matches_expected_focused_input(n: &Node) -> bool {
    let Some(inp) = n.input.as_deref() else {
        return false;
    };
    SPLICE_FOCUS.with(|cell| {
        cell.borrow().by_region.values().any(|exp| {
            exp.as_ref().is_some_and(|e| {
                n.path.as_str() == e.path && inp.edit.matches_history(&e.history)
            })
        })
    })
}

pub(super) fn node_base_spliceable(n: &Node) -> bool {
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

pub(super) fn node_input_eligible(n: &Node) -> bool {
    !n.is_secure()
        && !n.in_secure()
        && !n.focus.disabled
        && !n.focus.opt_out
        && !n.inert()
        && !n.hidden()
        && n.input.as_deref().is_some_and(|inp| {
            inp.edit.focused && !inp.edit.is_secure() && !inp.edit.is_composing()
        })
}

pub(super) fn node_subtree_spliceable(n: &Node) -> bool {
    if !node_base_spliceable(n) {
        return false;
    }
    if n.input.is_some() {
        return node_input_eligible(n) && matches_expected_focused_input(n);
    }
    true
}

pub(super) fn el_splice_blocker(el: &El) -> Option<RetainedFallbackReason> {
    let active = take_active_splice_focus();
    let (mut path_buf, expected) = match active {
        Some((region_path, exp)) => (region_path, exp),
        None => (String::new(), None),
    };
    let mut matched_expected = false;
    if let Some(reason) = el_splice_blocker_inner(
        el,
        0,
        false,
        false,
        &mut path_buf,
        expected.as_ref(),
        &mut matched_expected,
    ) {
        return Some(reason);
    }
    if expected.is_some() && !matched_expected {
        return Some(RetainedFallbackReason::FocusOrIme);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn el_splice_blocker_inner(
    el: &El,
    child_idx: usize,
    has_interior_scroll: bool,
    ancestor_input_blocked: bool,
    path_buf: &mut String,
    expected: Option<&ExpectedFocusedInput>,
    matched_expected: &mut bool,
) -> Option<RetainedFallbackReason> {
    let prev_len = path_buf.len();
    if expected.is_some() {
        super::super::path::push_segment(path_buf, el.key.as_deref(), child_idx);
    }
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
                let Some(exp) = expected else {
                    return Some(RetainedFallbackReason::FocusOrIme);
                };
                if self_input_blocked
                    || c.focus.opt_out
                    || !inp.edit.focused
                    || inp.edit.is_secure()
                    || inp.edit.is_composing()
                    || *matched_expected
                    || path_buf.as_str() != exp.path
                    || !inp.edit.matches_history(&exp.history)
                {
                    return Some(RetainedFallbackReason::FocusOrIme);
                }
                *matched_expected = true;
            }
            if c.a11y.secure
                || c.above.is_some()
                || c.portal.is_some()
                || c.aspect_fit > 0.0
                || c.matched.is_some()
            {
                return Some(RetainedFallbackReason::UnsupportedSubtree);
            }
            if (c.virtual_estimate.is_some() || c.virtual_rows.is_some()) && !has_interior_scroll {
                return Some(RetainedFallbackReason::UnsupportedSubtree);
            }
            if expected.is_some() && (c.virtual_estimate.is_some() || c.virtual_rows.is_some() || c.virtual_items.is_some()) {
                return Some(RetainedFallbackReason::FocusOrIme);
            }
            own_scroll = c.scroll.is_some();
        }
        if el.flags.has(ElFlags::IME_CURSOR) {
            return Some(RetainedFallbackReason::FocusOrIme);
        }
        if el.text.as_ref().is_some_and(|t| t.redacted)
            || el.handlers.get().is_some_and(|h| h.modal.is_some())
        {
            return Some(RetainedFallbackReason::UnsupportedSubtree);
        }
        let child_scroll = has_interior_scroll || own_scroll;
        let mut shared_len = 0usize;
        if let Some(shared) = el.memo_children() {
            if shared.has_retained {
                return Some(RetainedFallbackReason::NestedRetained);
            }
            if shared.focused_input && expected.is_none() {
                return Some(RetainedFallbackReason::FocusOrIme);
            }
            if shared.has_portal || shared.has_overlay_target {
                return Some(RetainedFallbackReason::UnsupportedSubtree);
            }
            shared_len = shared.children.len();
            for (idx, child) in shared.children.iter().enumerate() {
                if let Some(reason) = el_splice_blocker_inner(
                    child,
                    idx,
                    child_scroll,
                    self_input_blocked,
                    path_buf,
                    expected,
                    matched_expected,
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
                expected,
                matched_expected,
            ) {
                return Some(reason);
            }
        }
        None
    })();
    path_buf.truncate(prev_len);
    result
}

pub(super) fn repair_child_keys(
    child: &mut El,
    parent_path: &str,
    key_diagnostics: &mut crate::input::key_diagnostics::KeyDiagnostics,
) {
    set_active_splice_region(parent_path);
    if crate::input::key_diagnostics::clean(child) {
        return;
    }
    let duplicates = crate::input::key_diagnostics::repair_at(child, parent_path);
    key_diagnostics.record_duplicates(duplicates);
}

/// Moves `range` out of `old_nodes` into `nodes`, cloning only `input.is_some()` slots so
/// `sync_requested_focus`, IME composition, and `apply` keep access to the prior commit's
/// `old.input` (matching `memo_reuse::reuse_flattened_slice`).
pub(super) fn move_slice_preserving_inputs(
    old_nodes: &mut [Node],
    range: Range<usize>,
    nodes: &mut Vec<Node>,
    old_to_new: &mut [u32],
    taffy: &mut LayoutEngine,
    reused: &mut Vec<memo_reuse::ReusedSpan>,
    scan: &mut UntouchedScan,
) {
    if range.is_empty() {
        return;
    }
    let start = range.start;
    let len = range.len();
    let new_start = nodes.len();
    let mut has_input = false;
    for (k, old_idx) in range.enumerate() {
        let new_idx = new_start + k;
        old_to_new[old_idx] = new_idx as u32;
        let slot = &mut old_nodes[old_idx];
        taffy.reuse_slot(slot.taffy, new_idx as u32);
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
            copy.epoch = crate::runtime::paint_keep::next_epoch();
            copy.clear_commit_marks();
            copy.set_scale_track(false);
            copy.set_group_fade(false);
            copy.set_virtual_mount(false);
            copy.set_parent(old_parent.map(|p| old_to_new[p] as usize));
            copy.target = [0.0; 4];
            copy.local = MRect::ZERO;
            copy.clear_inset();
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
            moved.target = [0.0; 4];
            moved.local = MRect::ZERO;
            moved.clear_inset();
            moved
        };
        scan.record(&n, new_idx);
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
    pub(in crate::runtime) fn retained_env_stamp(&self) -> EnvStamp {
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
    pub(in crate::runtime) fn retained_global_blocker(&self, tx: &Tx) -> Option<RetainedFallbackReason> {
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
        if !self.tree.aspect_snap.is_empty()
            || !relayout::pixel_aspects_unchanged(&self.tree)
            || !self.commit.reuse.above_fit_styles.is_empty()
            || self.commit.retained.has_non_reusable_global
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
    pub(crate) fn verify_retained_regions(&mut self, app: &dyn ViewDriver) -> Vec<String> {
        #[cfg(not(debug_assertions))]
        {
            let _ = app;
            Vec::new()
        }
        #[cfg(debug_assertions)]
        {
            if self.commit.retained.mounted.is_empty() {
                return Vec::new();
            }
            let entries: Vec<_> = self
                .commit
                .retained
                .mounted
                .values()
                .filter(|e| {
                    e.hub
                        .upgrade()
                        .is_some_and(|h| h.generation_matches(e.generation))
                })
                .map(|e| (e.path.clone(), e.provided.clone(), e.builder.clone(), e.snapshot.clone()))
                .collect();
            if entries.is_empty() {
                return Vec::new();
            }
            let _blend = crate::theme::scope(self.paint.srgb_blend());
            let _bars = crate::platform::scroll_bars::scope(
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
                            builder(state, sub_cx)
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
            warnings.sort_unstable();
            warnings
        }
    }
}
