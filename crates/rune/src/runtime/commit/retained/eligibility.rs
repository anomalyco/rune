//! Subtree eligibility checks, bounds comparisons, and input-preserving node moves for
//! isolated [`RetainedRegion`](crate::RetainedRegion) splices.

use std::ops::Range;

use crate::el::ElFlags;
use crate::memo::retained::{EnvStamp, RetainedFallbackReason};

use super::*;

/// Tolerance (in logical view points) for fixed-footprint layout equality checks.
const BOUNDS_EPS: f32 = 1e-4;

#[inline]
fn close(a: f32, b: f32) -> bool {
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
fn box_layout_close(a: BoxLayout, b: BoxLayout) -> bool {
    close(a.x, b.x)
        && close(a.y, b.y)
        && close(a.w, b.w)
        && close(a.h, b.h)
        && arr_close(a.inset, b.inset)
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

pub(super) fn node_subtree_spliceable(n: &Node) -> bool {
    n.input.is_none()
        && !n.ime_cursor()
        && !n.is_secure()
        && !n.virtual_list()
        && !n.virtual_items()
        && !n.has_portal_state()
        && n.handlers.get().is_none_or(|h| h.modal.is_none())
        && n.cold.get().is_none_or(|c| {
            c.scroll.is_none()
                && c.rare.get().is_none_or(|r| {
                    r.growth.is_none()
                        && r.above.is_none()
                        && r.aspect_fit.is_none()
                        && r.matched.is_none()
                        && r.sticky.is_none()
                })
        })
}

pub(super) fn el_splice_blocker(el: &El) -> Option<RetainedFallbackReason> {
    if let Some(c) = el.cold.get() {
        if c.retained.is_some() {
            return Some(RetainedFallbackReason::NestedRetained);
        }
        if c.input.is_some() {
            return Some(RetainedFallbackReason::FocusOrIme);
        }
        if c.a11y.secure
            || c.virtual_estimate.is_some()
            || c.virtual_rows.is_some()
            || c.virtual_items.is_some()
            || c.scroll.is_some()
            || c.growth.is_some()
            || c.above.is_some()
            || c.portal.is_some()
            || c.aspect_fit > 0.0
            || c.matched.is_some()
            || c.sticky.is_some()
        {
            return Some(RetainedFallbackReason::UnsupportedSubtree);
        }
    }
    if el.flags.has(ElFlags::IME_CURSOR) {
        return Some(RetainedFallbackReason::FocusOrIme);
    }
    if el.flags.has(ElFlags::HAS_VIRTUAL)
        || el.text.as_ref().is_some_and(|t| t.redacted)
        || el.handlers.get().is_some_and(|h| h.modal.is_some())
    {
        return Some(RetainedFallbackReason::UnsupportedSubtree);
    }
    if let Some(shared) = el.memo_children() {
        if shared.has_retained {
            return Some(RetainedFallbackReason::NestedRetained);
        }
        if shared.focused_input {
            return Some(RetainedFallbackReason::FocusOrIme);
        }
        if shared.has_virtual || shared.has_portal || shared.has_overlay_target {
            return Some(RetainedFallbackReason::UnsupportedSubtree);
        }
        for child in &shared.children {
            if let Some(reason) = el_splice_blocker(child) {
                return Some(reason);
            }
        }
    }
    for child in &el.children {
        if let Some(reason) = el_splice_blocker(child) {
            return Some(reason);
        }
    }
    None
}

#[inline]
fn is_fixed_lp(d: LengthPercentage) -> bool {
    d.into_raw().tag() == CompactLength::LENGTH_TAG
}

#[inline]
fn is_auto_or_fixed_lpa(d: LengthPercentageAuto) -> bool {
    matches!(
        d.into_raw().tag(),
        CompactLength::AUTO_TAG | CompactLength::LENGTH_TAG
    )
}

#[inline]
fn matches_definite_length(d: Dimension, actual: f32) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG
        && raw.value().is_finite()
        && (raw.value() - actual).abs() < 1e-3
}

pub(super) fn has_definite_size(style: &CompactStyle) -> bool {
    use taffy::util::MaybeResolve;
    let sz = style.size();
    let is_len = |d: Dimension| !d.is_auto() && d.maybe_resolve(None, |_, _| 0.0).is_some();
    is_len(sz.width) && is_len(sz.height)
}

/// Returns whether spliced `RetainedRegion` container `nodes[idx]` is an independent fixed-size
/// layout boundary whose interior can be solved strictly via
/// [`LayoutEngine::compute_subtree_layout`] without dirtying ancestors up to root `0`.
pub(super) fn is_independent_subtree_container(
    taffy: &LayoutEngine,
    nodes: &[Node],
    idx: usize,
) -> bool {
    use taffy::style::{CoreStyle, FlexboxContainerStyle, GridContainerStyle, GridItemStyle};

    let Some(n) = nodes.get(idx) else {
        return false;
    };
    if n.virtual_list() || n.virtual_items() || n.scroll.is_some() || n.growth.is_some() {
        return false;
    }
    if node_has_external_layout_dep(n) {
        return false;
    }
    let Some(st) = taffy.mounted_style(n.id.0, n.taffy) else {
        return false;
    };
    if matches!(st.display(), Display::None | Display::Block)
        || st.aspect_ratio().is_some()
        || st.align_self().is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
        || GridItemStyle::justify_self(st)
            .is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
        || st.flex_shrink() != 0.0
        || CoreStyle::scrollbar_width(st) != 0.0
    {
        return false;
    }
    let pad = CoreStyle::padding(st);
    let border = CoreStyle::border(st);
    if !is_fixed_lp(pad.left)
        || !is_fixed_lp(pad.right)
        || !is_fixed_lp(pad.top)
        || !is_fixed_lp(pad.bottom)
        || !is_fixed_lp(border.left)
        || !is_fixed_lp(border.right)
        || !is_fixed_lp(border.top)
        || !is_fixed_lp(border.bottom)
    {
        return false;
    }
    let min_sz = st.min_size();
    let max_sz = st.max_size();
    if !is_auto_or_fixed_lpa(min_sz.width)
        || !is_auto_or_fixed_lpa(min_sz.height)
        || !is_auto_or_fixed_lpa(max_sz.width)
        || !is_auto_or_fixed_lpa(max_sz.height)
    {
        return false;
    }
    let bl = taffy.box_layout(n.taffy);
    if !matches_definite_length(st.size().width, bl.w)
        || !matches_definite_length(st.size().height, bl.h)
    {
        return false;
    }
    // Walk every ancestor up to root `0`: any baseline alignment, hidden ancestor, or non-zero
    // scrollbar gutter can couple ancestor layout to interior baselines or overflow content size.
    let mut cur = n.parent();
    while let Some(p) = cur {
        let Some(pn) = nodes.get(p) else {
            return false;
        };
        let Some(pst) = taffy.mounted_style(pn.id.0, pn.taffy) else {
            return false;
        };
        if pst.display() == Display::None
            || FlexboxContainerStyle::align_items(pst).keyword == AlignItemsKeyword::Baseline
            || GridContainerStyle::justify_items(pst).keyword == AlignItemsKeyword::Baseline
            || pst.align_self().is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
            || GridItemStyle::justify_self(pst)
                .is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
            || CoreStyle::scrollbar_width(pst) != 0.0
        {
            return false;
        }
        cur = pn.parent();
    }
    true
}

/// Marks spliced `RetainedRegion` containers and their ancestors dirty up to root `0`, used
/// when falling back to full root-down `Measurement::solve`.
pub(super) fn mark_plans_dirty_to_root(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    plans: &[SplicePlan],
    all_plans: bool,
) {
    for plan in plans {
        if all_plans || plan.dirty {
            let idx = plan.new_idx;
            taffy.mark_dirty_and_ancestors(
                nodes[idx].taffy,
                std::iter::successors(nodes[idx].parent(), |&p| nodes[p].parent())
                    .map(|p| nodes[p].taffy),
            );
        }
    }
}

impl Measurement<'_> {
    /// Attempts to solve and place only the spliced definite-size `RetainedRegion` containers via
    /// [`LayoutEngine::compute_subtree_layout`] without dirtying or traversing ancestors above
    /// them. Returns `false` on a mid-pass font-epoch bump or unexpected container box shift so
    /// the caller falls back cleanly to full root `self.solve`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_solve_retained_subtrees(
        &mut self,
        text: &mut TextSystem,
        taffy: &mut LayoutEngine,
        nodes: &mut [Node],
        plans: &[SplicePlan],
        reused: &[memo_reuse::ReusedSpan],
        scan: &UntouchedScan,
        text_epoch: u64,
    ) -> bool {
        let scale = self.env.scale;
        let any_dirty = plans.iter().any(|p| p.dirty);
        let mut total_computed = 0usize;
        for (idx, plan) in plans.iter().enumerate() {
            if !plan.dirty && (any_dirty || idx > 0) {
                continue;
            }
            let container_taffy = nodes[plan.new_idx].taffy;
            let old_bl = taffy.box_layout(container_taffy);
            let sub_room = Size {
                width: AvailableSpace::Definite(old_bl.w),
                height: AvailableSpace::Definite(old_bl.h),
            };
            {
                let _layout_time =
                    crate::frame::profile::Scope::new(crate::frame::profile::Phase::Layout);
                text_layout::compute_subtree_layout_with_trailing(
                    taffy,
                    container_taffy,
                    sub_room,
                    nodes,
                    self.tables,
                    text,
                    scale,
                    &[],
                );
            }
            total_computed += taffy.last_computed_nodes();
            let new_bl = taffy.box_layout(container_taffy);
            if text.text_epoch() != text_epoch || !box_layout_close(old_bl, new_bl) {
                return false;
            }
        }
        self.stats.layout_nodes = total_computed;

        self.node_index.rebuild(nodes.len());
        for (i, n) in nodes.iter_mut().enumerate() {
            let id = if n.id != NodeId(0) {
                debug_assert_eq!(self.path_ids.get(n.path.as_str()).copied(), Some(n.id));
                n.id
            } else {
                self.node_id(&n.path)
            };
            n.id = id;
            self.node_index.insert(id, i);
        }
        for span in reused {
            for k in 0..span.len {
                let old = &self.nodes[span.old_start + k];
                let n = &mut nodes[span.new_start + k];
                n.local = old.local;
                n.target = old.target;
                n.copy_inset_from(old);
            }
        }
        for plan in plans {
            place_spliced_subtree(taffy, nodes, self.tables, plan.new_idx, plan.new_subtree_end);
        }
        for plan in plans {
            for i in (plan.new_idx + 1)..plan.new_subtree_end {
                layout_spliced_node_text(taffy, text, nodes, self.tables, i, false, scale);
            }
        }
        for &new_idx in &scan.relayout_text {
            layout_spliced_node_text(taffy, text, nodes, self.tables, new_idx, true, scale);
        }
        if text.text_epoch() != text_epoch {
            return false;
        }
        if scan.any_kept_text && self.committing {
            text.touch_kept_layouts();
        }
        true
    }
}

/// Updates `local`, `target`, and `inset` for spliced descendants of a fixed-size container
/// `start` when no anchored overlays or `span_y_of` nodes exist in the tree.
fn place_spliced_subtree(
    taffy: &LayoutEngine,
    nodes: &mut [Node],
    tables: &mut types::NodeTables,
    start: usize,
    end: usize,
) {
    use crate::el::{Flow, Pin};

    for i in (start + 1)..end {
        let mut l = taffy.box_layout(nodes[i].taffy);
        if let Some(p) = nodes[i]
            .parent()
            .filter(|&p| nodes[p].flow() == Flow::Rtl && nodes[i].pin() == Pin::Flowing)
        {
            l.x = nodes[p].local.w - l.x - l.w;
        }
        if nodes[i].flow() == Flow::Rtl {
            l.inset.swap(0, 2);
        }
        nodes[i].local = MRect::new(l.x, l.y, l.w, l.h);
        let (px, py) = nodes[i]
            .parent()
            .map_or((0.0, 0.0), |p| (nodes[p].target[0], nodes[p].target[1]));
        let x = px + l.x;
        let y = py + l.y;
        nodes[i].target = [x, y, x + l.w, y + l.h];
        tables.set_node_inset(&mut nodes[i], l.inset);
    }
}

/// Lays out text and inline children for one node on the subtree-layout splice path, matching
/// `relayout::solve`.
fn layout_spliced_node_text(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    tables: &mut types::NodeTables,
    i: usize,
    is_reused: bool,
    scale: f32,
) {
    let Some(spec) = nodes[i].text_spec() else {
        return;
    };
    let ins = tables.node_inset(&nodes[i]);
    let w = (taffy.box_layout(nodes[i].taffy).w - ins[0] - ins[2]).max(0.0);
    let prev_text_epoch = nodes[i].text_epoch();
    let mut epoch_bumped = false;
    let has_inline = text_layout::needs_inline_placement(spec);
    let is_live = spec.cold.live.is_some();
    if is_live {
        if nodes[i].cold.get().is_some_and(|c| c.live_text_seen.is_some()) {
            relayout::lay_out_live_text_in_place(text, &mut nodes[i], tables, scale);
            nodes[i].epoch = crate::runtime::paint_keep::next_epoch();
            if has_inline {
                inline::place_inline_children(taffy, text, nodes, tables, i, scale);
            }
            return;
        }
        if is_reused {
            nodes[i].epoch = crate::runtime::paint_keep::next_epoch();
            epoch_bumped = true;
        }
    } else {
        text_layout::release_non_paragraph_layout(&mut nodes[i]);
    }
    relayout::lay_out_text(text, &mut nodes[i], tables, w, scale);
    if !epoch_bumped && nodes[i].text_epoch() != prev_text_epoch {
        nodes[i].epoch = crate::runtime::paint_keep::next_epoch();
    }
    if has_inline {
        inline::place_inline_children(taffy, text, nodes, tables, i, scale);
    }
}

/// Tracks tree-wide layout blockers and untouched text nodes discovered while moving unchanged
/// nodes during an isolated [`RetainedRegion`](crate::RetainedRegion) splice.
pub(super) struct UntouchedScan {
    text_epoch: u64,
    scale_bits: u32,
    pub(super) has_external_dep: bool,
    pub(super) any_kept_text: bool,
    pub(super) relayout_text: Vec<usize>,
}

impl UntouchedScan {
    pub(super) fn new(text_epoch: u64, scale_bits: u32) -> Self {
        Self {
            text_epoch,
            scale_bits,
            has_external_dep: false,
            any_kept_text: false,
            relayout_text: Vec::new(),
        }
    }

    #[inline]
    fn record(&mut self, n: &Node, new_idx: usize) {
        if node_has_external_layout_dep(n) {
            self.has_external_dep = true;
        }
        if let Some(spec) = n.text_spec() {
            if n.text_epoch() != self.text_epoch {
                self.has_external_dep = true;
            } else {
                let can_keep = if spec.cold.live.is_some() {
                    n.text_layout().is_some()
                } else {
                    n.text_layout().is_some()
                        && n.input.is_none()
                        && !spec.redacted
                        && !n.is_secure()
                        && spec.cold.advance_in.is_none()
                        && spec.shape().is_some_and(|(sb, _)| sb == self.scale_bits)
                };
                if can_keep {
                    self.any_kept_text = true;
                } else {
                    self.relayout_text.push(new_idx);
                }
            }
        }
    }
}

pub(super) fn repair_child_keys(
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
        if self.kbd.focus_request.is_some() || self.kbd.pending_virtual_focus.is_some() {
            return Some(RetainedFallbackReason::FocusOrIme);
        }
        if self.commit.layout.live_count() != self.tree.nodes.len() {
            return Some(RetainedFallbackReason::ExitingNodesActive);
        }
        if self.commit.reuse.read_moved {
            return Some(RetainedFallbackReason::LayoutBoundsChanged);
        }
        if self.commit.reuse.scale != self.env.scale
            || (self.commit.reuse.window_size_read
                && self.commit.reuse.window_size != self.cx_window_size())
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

