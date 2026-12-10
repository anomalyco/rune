//! Laying a flattened tree out: Taffy, then each node's place and text.
//!
//! A commit that only resized the window lays the last commit's nodes out again at the new
//! size, without running the view or flattening what it returns: with the state, scale and
//! everything else a view can read unchanged, the view would build the same tree. A view that
//! reads `Cx::window_size`, layout or the caret still runs when what it read moved. A virtual list
//! keeps its mounted rows, which lay out again like the rest; the view runs only when the list's
//! window has to move to rows it hasn't built.

use super::*;

mod spans;
pub(super) use spans::pixel_aspects_unchanged;
use spans::build_relayout_spans;

#[cfg(not(feature = "baseline-taffy"))]
#[inline]
pub(super) fn reset_taffy_visits(taffy: &mut LayoutEngine) {
    taffy.reset_computed_nodes();
}

#[cfg(feature = "baseline-taffy")]
#[inline]
pub(super) fn reset_taffy_visits(_taffy: &mut LayoutEngine) {}

#[cfg(not(feature = "baseline-taffy"))]
#[inline]
pub(super) fn taffy_visits(taffy: &LayoutEngine) -> usize {
    taffy.total_computed_nodes()
}

#[cfg(feature = "baseline-taffy")]
#[inline]
pub(super) fn taffy_visits(taffy: &LayoutEngine) -> usize {
    taffy.last_computed_nodes()
}

/// What tells a resize whether the last commit's tree still holds.
#[derive(Default)]
pub(in crate::runtime) struct Reuse {
    /// The scale the last commit built its view at.
    pub(in crate::runtime) scale: f32,
    /// The `Cx::window_size` the last commit built its view at.
    pub(in crate::runtime) window_size: (f32, f32),
    /// Whether the last committed view (or a reused memo inside it) read `Cx::window_size`.
    pub(in crate::runtime) window_size_read: bool,
    /// Native accessibility activity as last seen by a view that read `Cx::a11y_active`.
    pub(crate) a11y_view: Option<bool>,
    /// A layout read moved this frame, so the view runs to see it.
    pub(in crate::runtime) read_moved: bool,
    /// The blend mode the last commit built its view in; theme colours resolve per mode.
    pub(in crate::runtime) srgb: Option<bool>,
    /// Authored unclamped styles of `anchored_fit` overlays clamped on the last commit, keyed by
    /// node index; empty when no overlay was clamped.
    pub(in crate::runtime) above_fit_styles: Vec<(usize, CompactStyle)>,
    #[cfg(test)]
    pub(in crate::runtime) force_full_remount_solve: bool,
    #[cfg(test)]
    pub(in crate::runtime) inject_mid_pass_epoch_bump: bool,
}

impl CommitState {
    /// Native accessibility activity last observed by a view that called `Cx::a11y_active`.
    #[inline]
    pub(crate) fn a11y_view(&self) -> Option<bool> { self.reuse.a11y_view }
}

impl Reuse {
    /// Records what the commit just applied was built with.
    pub(in crate::runtime) fn built(&mut self, scale: f32, window_size: (f32, f32), srgb: bool, above_fit_styles: Vec<(usize, CompactStyle)>) {
        self.scale = scale;
        self.window_size = window_size;
        self.srgb = Some(srgb);
        self.read_moved = false;
        self.above_fit_styles = above_fit_styles;
    }
}

/// Applies fixed viewport dimensions or content-sizing `auto()` + `(min, max)` bounds to the
/// root node's Taffy style. Fitted axes preserve explicit pixel lengths on the root while
/// turning `Auto` / `Percent` (e.g. `.w_full()`) into `auto()`, and apply `max_size` so
/// wrapping text wraps at `max_w` instead of laying out on one unbounded line.
pub(in crate::runtime) fn apply_root_sizing(
    style: &mut CompactStyle,
    viewport: (f32, f32),
    sizing: crate::ContentSizing,
    limits: crate::overlay::sizing::SizeLimits,
) {
    use taffy::util::MaybeResolve;
    let fit_dim = |d: Dimension| {
        if d.is_auto() || d.maybe_resolve(None, |_, _| 0.0).is_none() { auto() } else { d }
    };
    let width = if sizing.fits_width() { fit_dim(style.size().width) } else { length(viewport.0) };
    let height = if sizing.fits_height() { fit_dim(style.size().height) } else { length(viewport.1) };
    style.set_size(Size { width, height });
    if let Some((min_w, min_h)) = limits.0 {
        if sizing.fits_width() && min_w.is_finite() && min_w > 0.0 {
            let v = style.min_size().width.maybe_resolve(None, |_, _| 0.0).map_or(min_w, |c| c.max(min_w));
            style.set_min_width(LengthPercentageAuto::length(v));
        }
        if sizing.fits_height() && min_h.is_finite() && min_h > 0.0 {
            let v = style.min_size().height.maybe_resolve(None, |_, _| 0.0).map_or(min_h, |c| c.max(min_h));
            style.set_min_height(LengthPercentageAuto::length(v));
        }
    }
    if let Some((max_w, max_h)) = limits.1 {
        if sizing.fits_width() && max_w.is_finite() && max_w > 0.0 {
            let v = style.max_size().width.maybe_resolve(None, |_, _| 0.0).map_or(max_w, |c| c.min(max_w));
            style.set_max_width(LengthPercentageAuto::length(v));
        }
        if sizing.fits_height() && max_h.is_finite() && max_h > 0.0 {
            let v = style.max_size().height.maybe_resolve(None, |_, _| 0.0).map_or(max_h, |c| c.min(max_h));
            style.set_max_height(LengthPercentageAuto::length(v));
        }
    }
}

/// Whether a commit can lay `n` out again as it is. Layout rewrites the styles of
/// `aspect_fit` elements and fitted anchored overlays; pictures with unchanged decoded aspects
/// are checked separately via [`pixel_aspects_unchanged`].
/// Live bindings only own scene properties: moving the node retains their sources, sampled
/// values and exact fill, while `apply` leaves their scene tracks alone.
pub(in crate::runtime) fn reusable(n: &Node) -> bool {
    n.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| {
        r.aspect_fit.is_none() && r.above.as_ref().is_none_or(|a| !a.fit)
    })
}

/// How a commit measures, decided once before it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum CommitKind {
    /// Run the view and flatten what it returns.
    Rebuild,
    /// Only the window resized: lay the last commit's nodes out again at the new size.
    Relayout,
    /// Only virtual windows moved: keep mounted subtrees and build the rows that enter.
    Remount,
    /// Only fixed-footprint `RetainedRegion` subtrees were invalidated: splice them without calling `view`.
    Retained,
}

impl RuntimeCore {
    /// Which way this commit measures, together with the blocking virtual list (if a scroll-only
    /// commit fell back to `Rebuild` because a wanted list was ineligible for remounting).
    fn commit_kind_with_blocker(&self, tx: &Tx) -> (CommitKind, Option<(String, commit::remount::eligibility::RemountBlocker)>) {
        if self.commit.retained.has_pending_live() {
            if self.commit.state_unchanged
                && !self.commit.relayout
                && self.commit.watch.cause & CommitWhy::VIRTUAL == 0
                && self.retained_global_blocker(tx).is_none()
            {
                return (CommitKind::Retained, None);
            }
            return (CommitKind::Rebuild, None);
        }
        let unchanged = self.commit.state_unchanged && !tx.commit.lands() && !self.commit.reuse.read_moved
            && self.commit.reuse.scale == self.env.scale
            && !(self.commit.reuse.window_size_read && self.commit.reuse.window_size != self.cx_window_size())
            && self.commit.reuse.srgb == Some(self.paint.srgb_blend())
            && !self.a11y_view_changed() && !self.tree.has_playground && !self.patch_pending() && !self.commit.panic.caught_in_frame()
            // Exiting nodes left the layout tree.
            && self.commit.layout.live_count() == self.tree.nodes.len();
        if !unchanged { return (CommitKind::Rebuild, None); }
        if self.commit.relayout {
            // `aspect_fit` elements and clamped `anchored_fit` overlays restore their authored
            // styles before `solve`; only a picture whose decoded aspect changed needs a rebuild.
            return if pixel_aspects_unchanged(&self.tree) { (CommitKind::Relayout, None) } else { (CommitKind::Rebuild, None) };
        }
        match self.remount_check() {
            commit::remount::eligibility::RemountCheck::Ready => (CommitKind::Remount, None),
            commit::remount::eligibility::RemountCheck::GlobalBlocked => (CommitKind::Rebuild, None),
            commit::remount::eligibility::RemountCheck::ListBlocked(path, blocker) => (CommitKind::Rebuild, Some((path, blocker))),
        }
    }

    /// Which way this commit measures. Both shortcuts need everything the view reads to be as
    /// the last commit built it, checked here once for both.
    #[cfg(test)]
    pub(in crate::runtime) fn commit_kind(&self, tx: &Tx) -> CommitKind {
        self.commit_kind_with_blocker(tx).0
    }

    fn remount_has_spine_motion(&self) -> bool {
        if self.scene.store().active_len() == 0 {
            return false;
        }
        if self.commit.virtuals.len() != 1 {
            return true;
        }
        let Some(v) = self.commit.virtuals.values().next() else {
            return false;
        };
        let Some(&scroll_id) = self.tree.path_ids.get(v.scroll_path.as_str()) else {
            return true;
        };
        let Some(&scroll_idx) = self.tree.node_index.get(&scroll_id) else {
            return true;
        };
        let mut cur = Some(scroll_idx);
        let mut steps = 0usize;
        while let Some(idx) = cur {
            let Some(n) = self.tree.nodes.get(idx) else {
                return true;
            };
            if self.scene.store().is_node_animating(n.id) {
                return true;
            }
            steps += 1;
            if steps > self.tree.nodes.len() {
                return true;
            }
            cur = n.parent();
        }
        false
    }

    /// Measures a commit: lays the last tree out again when only the viewport changed since it
    /// was built, remounts virtual rows alone when only their window moved, else runs the view.
    pub(in crate::runtime) fn measure_commit(&mut self, app: &dyn ViewDriver, tx: &Tx) -> Measured {
        self.stats.reset_layout_pass();
        let (kind, blocker) = self.commit_kind_with_blocker(tx);
        #[cfg(debug_assertions)]
        if kind == CommitKind::Rebuild
            && self.commit.watch.cause == CommitWhy::VIRTUAL
            && let Some((path, blocker)) = blocker
            && let Some(reason) = blocker.warning()
        {
            crate::tooling::perf_warn::virtual_remount_fallback(&path, reason);
        }
        #[cfg(not(debug_assertions))]
        let _ = blocker;
        if kind == CommitKind::Relayout {
            // The view keeps what it last read; `settle_layout_reads` and the caret check run it
            // when the new layout moves them.
            let reads = self.commit.layout_seen.reads.clone();
            let caret_read = self.edit.caret_watch;
            let selection = self.selection_by_path();
            let prev_above_fit = self.commit.reuse.above_fit_styles.clone();
            let (mut m, text) = self.measurement(app, true);
            m.layout_reads = reads;
            m.caret_read = caret_read;
            return match m.relayout(text, &prev_above_fit, tx) {
                Some(measured) => Measured { selection, ..measured },
                None => {
                    self.refresh_layout_seen();
                    self.measure(app, tx)
                }
            };
        }
        if kind == CommitKind::Remount {
            let _blend = crate::theme::scope(self.paint.srgb_blend());
            let _bars = crate::platform::scroll_bars::scope(self.host.scroll_bars.state, self.host.scroll_bars.runtime_id);
            let _companion = self.host.companion.scope(self.commit.commits.saturating_add(1));
            let reads = self.commit.layout_seen.reads.clone();
            let caret_read = self.edit.caret_watch;
            let window_size_read = self.commit.reuse.window_size_read;
            let edr_headroom_read = self.host.edr_headroom_read;
            let selection = self.selection_by_path();
            let boundary_env = commit::remount::RemountBoundaryEnv {
                has_active_selection: !selection.is_empty(),
                has_focus_or_ime_pending: self.kbd.focus_request.is_some()
                    || self.edit.caret_follow
                    || self.edit.caret_follow_check.is_some()
                    || self.edit.app_ime_owner.is_some(),
                has_active_flights: !self.motion.flying.is_empty()
                    || self.motion.launches().pending(),
                has_above_fit_styles: !self.commit.reuse.above_fit_styles.is_empty(),
                has_spine_motion: self.remount_has_spine_motion(),
                #[cfg(test)]
                force_full_solve: self.commit.reuse.force_full_remount_solve,
                #[cfg(test)]
                inject_mid_pass_epoch_bump: std::mem::replace(
                    &mut self.commit.reuse.inject_mid_pass_epoch_bump,
                    false,
                ),
            };
            let (mut m, text) = self.measurement(app, true);
            m.layout_reads = reads;
            m.caret_read = caret_read;
            m.window_size_read = window_size_read;
            m.edr_headroom_read = edr_headroom_read;
            return match m.remount_virtuals(text, boundary_env) {
                commit::remount::RemountOutcome::Measured(measured) => Measured { selection, ..measured },
                commit::remount::RemountOutcome::Retry => {
                    self.refresh_layout_seen();
                    self.measure_retry(app, tx)
                }
                commit::remount::RemountOutcome::Fallback => {
                    self.refresh_layout_seen();
                    self.measure(app, tx)
                }
            };
        }
        if kind == CommitKind::Retained {
            let _blend = crate::theme::scope(self.paint.srgb_blend());
            let _bars = crate::platform::scroll_bars::scope(self.host.scroll_bars.state, self.host.scroll_bars.runtime_id);
            let _companion = self.host.companion.scope(self.commit.commits.saturating_add(1));
            let reads = self.commit.layout_seen.reads.clone();
            let caret_read = self.edit.caret_watch;
            let window_size_read = self.commit.reuse.window_size_read;
            let edr_headroom_read = self.host.edr_headroom_read;
            let selection = self.selection_by_path();
            let (mut m, text) = self.measurement(app, true);
            m.layout_reads = reads;
            m.caret_read = caret_read;
            m.window_size_read = window_size_read;
            m.edr_headroom_read = edr_headroom_read;
            return match m.splice_retained(text, tx) {
                commit::retained::SpliceOutcome::Measured(measured) => {
                    self.stats.layout_total_nodes = measured.nodes.len();
                    self.stats.layout_commit_kind = Some("retained");
                    if self.stats.layout_solver_visits == 0 {
                        self.stats.layout_solver_visits = self.stats.layout_nodes;
                    }
                    Measured { selection, ..measured }
                }
                commit::retained::SpliceOutcome::Fallback => {
                    self.commit.set_state_unchanged(false);
                    self.refresh_layout_seen();
                    self.measure(app, tx)
                }
            };
        }
        if self.commit.retained.has_pending_live() {
            if self.commit.watch.cause & CommitWhy::RETAINED != 0 {
                let env_changed = self.commit.relayout
                    || !self.commit.retained.env_matches(self.retained_env_stamp())
                    || self.commit.reuse.scale != self.env.scale
                    || self.commit.reuse.srgb != Some(self.paint.srgb_blend())
                    || self.a11y_view_changed();
                if env_changed {
                    self.commit.retained.note_fallback(crate::memo::retained::RetainedFallbackReason::EnvironmentChanged);
                } else if self.commit.state_unchanged {
                    let reason = if self.commit.watch.cause & CommitWhy::VIRTUAL != 0 {
                        crate::memo::retained::RetainedFallbackReason::LayoutBoundsChanged
                    } else {
                        self.retained_global_blocker(tx)
                            .unwrap_or(crate::memo::retained::RetainedFallbackReason::GlobalBlocked)
                    };
                    self.commit.retained.note_fallback(reason);
                }
            }
            self.commit.set_state_unchanged(false);
        }
        // A full view rebuild resets any stalled virtual_items fill so fresh app state can fill.
        self.commit.virtual_items.reset_fill();
        // A first commit has no layout to refresh from: its view is given the last launch's
        // rects when the app kept them (`layout_seed`).
        if !self.seed_layout_reads() { self.refresh_layout_seen(); }
        self.measure(app, tx)
    }
}

impl Measurement<'_> {
    /// Lays the last commit's nodes out again at the viewport, in its layout tree. None when a
    /// virtual list's window has to move, which only the view can build.
    fn relayout(mut self, text: &mut TextSystem, prev_above_fit: &[(usize, CompactStyle)], tx: &Tx) -> Option<Measured> {
        self.anchor_virtuals();
        let len = self.nodes.len();
        let mut taffy = std::mem::replace(self.layout, LayoutEngine::with_capacity(0));
        let mut nodes = std::mem::take(self.spare_nodes);
        nodes.clear();
        nodes.reserve(len);
        for slot in self.nodes.iter_mut() {
            if slot.input.is_some() || slot.is_secure() || slot.text().is_some_and(|t| t.by_paragraph(false)) {
                // The new nodes lay their text out again; the cache then holds the only reference.
                // A by-paragraph field's goes with it, to re-break its paragraphs from.
                let kept = slot.take_text_layout().filter(|l| matches!(l, TextLayout::Paragraphs(_)));
                let mut copy = slot.clone();
                copy.set_text_layout(kept);
                copy.epoch = crate::runtime::paint_keep::next_epoch();
                copy.clear_commit_marks();
                copy.set_elided(None);
                copy.set_virtual_mount(false);
                copy.clear_run_layout();
                copy.clear_tabular_layout();
                nodes.push(copy);
            } else {
                let mut n = Node::take_moved(slot);
                n.set_virtual_mount(false);
                nodes.push(n);
            }
        }
        self.mark_quiet_rows(&mut nodes);
        let mut reused = std::mem::take(&mut self.memo.reused_scratch);
        let mut split = std::mem::take(&mut self.memo.split_scratch);
        build_relayout_spans(self.nodes, &nodes, self.virtuals, self.path_ids, self.node_index, &mut split, &mut reused);
        self.memo.split_scratch = split;
        let root = nodes[0].taffy;
        let mut style = taffy.style(root).clone();
        apply_root_sizing(&mut style, self.viewport, self.content_sizing, self.content_limits);
        taffy.set_style_and_mark_ancestors(root, style, std::iter::empty());
        // Restore authored unclamped styles on fitted anchored overlays and room styles on
        // `aspect_fit` elements so `solve` re-fits both against the new viewport.
        for (i, orig) in prev_above_fit {
            if let Some(n) = nodes.get(*i) {
                taffy.set_style_and_mark_ancestors(
                    n.taffy,
                    orig.clone(),
                    std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                );
            }
        }
        for i in 0..nodes.len() {
            if let Some(fit) = nodes[i].cold.get().and_then(|c| c.aspect_fit.as_deref()) {
                let parent_row = nodes[i].parent().is_some_and(|p| {
                    matches!(taffy.style(nodes[p].taffy).flex_direction(), FlexDirection::Row | FlexDirection::RowReverse)
                });
                taffy.set_style_and_mark_ancestors(
                    nodes[i].taffy,
                    fit_room(&fit.1, parent_row),
                    std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                );
            }
        }
        // As flattening does: secure leaves don't keep a measurement, and text leaves shaped at
        // an older font/fallback epoch must re-measure in the new fonts.
        text.sync_external_fonts();
        let text_epoch = text.text_epoch();
        for n in nodes.iter().filter(|n| {
            n.text().is_some_and(|t| t.redacted || n.text_epoch() != text_epoch)
        }) {
            taffy.mark_dirty_and_ancestors(
                n.taffy,
                std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
            );
        }
        let (layout, mut nodes, above_fit_styles) = self.solve(text, taffy, root, nodes, &reused);
        if self.measure_virtuals(&nodes, false, Some(tx)) || self.windows_move(&nodes) {
            memo_reuse::restore_moved_nodes(self.nodes, &mut nodes, &reused);
            reused.clear();
            self.memo.reused_scratch = reused;
            nodes.clear();
            *self.spare_nodes = nodes;
            *self.layout = layout;
            return None;
        }
        // The mounted rows are the ones shown, so none was culled.
        self.virtual_culled.clear();
        if self.committing {
            self.stats.layout_commit_kind = Some("relayout");
        }
        Some(Measured {
            kind: CommitKind::Relayout,
            layout,
            nodes,
            reduced_motion: self.reduced_motion,
            time_scale: self.time_scale,
            zoom: self.zoom,
            defaults: self.defaults.clone(),
            titlebar: self.titlebar,
            caret_read: self.caret_read,
            window_size_read: None,
            wm_state_read: None,
            primary_pointer_read: None,
            edr_headroom_read: None,
            app_drag_read: None,
            layout_reads: self.layout_reads,
            memo_flattened: None,
            memo_reused: reused,
            selection: Vec::new(),
            above_fit_styles,
            retained_rebuilt: 0,
            #[cfg(debug_assertions)]
            retained_snapshots: Vec::new(),
        })
    }

    /// Anchors each virtual list's reader to the first row in view, as a commit's window pass
    /// does, so rows above it that rewrap leave it in place.
    pub(super) fn anchor_virtuals(&mut self) {
        for v in self.virtuals.values_mut() {
            let scroll = self.path_ids.get(v.scroll_path.as_str()).and_then(|id| self.scrolls.get(id));
            let sticky = || self.nodes.iter().find(|n| n.path == v.scroll_path).and_then(|n| n.scroll).is_some_and(|s| s.stick_bottom);
            let held = if v.horizontal { false } else { scroll.map_or_else(sticky, |s| s.pinned()) };
            let raw = if v.horizontal { scroll.map_or(0.0, |s| s.x.offset) } else { scroll.map_or(0.0, |s| s.offset) };
            let (offset, pinned) = v.locate(raw, held);
            v.anchor = if pinned || v.passed() || v.no_anchor { None } else { v.first_visible(offset.min(v.max_offset()), |_| true) };
        }
    }

    /// Marks which nodes mount quietly, as `populate_virtual_children` marks a virtual list's rows.
    fn mark_quiet_rows(&mut self, nodes: &mut [Node]) {
        if self.virtuals.is_empty() {
            return;
        }
        for (path, v) in self.virtuals.iter_mut() {
            let Some(&list) = self.path_ids.get(path.as_str()).and_then(|id| self.node_index.get(id)) else { continue };
            for n in nodes.iter_mut().skip(list + 1).take_while(|n| n.parent() >= Some(list)).filter(|n| n.parent() == Some(list)) {
                let q = n.key.as_deref().and_then(|k| v.index_of(k)).is_some_and(|row| v.mounts_quietly(row, self.commits));
                n.set_virtual_mount(q);
            }
        }
    }

    /// Whether a virtual list's viewport came near the edge of its mounted rows, or its rows grew
    /// a viewport past the overscan; the view then mounts the window again.
    pub(super) fn windows_move(&self, nodes: &[Node]) -> bool {
        let is_hidden_at = |path: &str, keep: fn(&Node) -> bool| {
            self.path_ids
                .get(path)
                .and_then(|id| self.node_index.get(id))
                .copied()
                .filter(|&i| nodes.get(i).is_some_and(|n| n.path == path && keep(n)))
                .or_else(|| nodes.iter().position(|n| n.path == path && keep(n)))
                .is_some_and(|i| nodes[i].hidden)
        };
        self.virtuals.iter().any(|(path, v)| {
            if is_hidden_at(path, Node::virtual_list) || is_hidden_at(&v.scroll_path, |_| true) {
                return false;
            }
            self.path_ids.get(v.scroll_path.as_str()).and_then(|id| self.scrolls.get(id)).is_some_and(|s| {
                let (offset, pinned) = if v.horizontal { v.at(s.x.offset, false) } else { v.at(s.offset, s.pinned()) };
                v.needs_window(offset, pinned) || v.spare(offset, pinned) > v.viewport
            })
        }) || self.virtual_items.iter().any(|(path, c)| {
            !is_hidden_at(path, Node::virtual_items) && c.wants_window(path, self.focused)
        })
    }

    /// Lays `nodes` out from `root_id` at the viewport, places them, and lays out their text.
    pub(in crate::runtime) fn solve(&mut self, text: &mut TextSystem, mut taffy: LayoutEngine, root_id: SlotId, mut nodes: Vec<Node>, reused: &[memo_reuse::ReusedSpan]) -> (LayoutEngine, Vec<Node>, Vec<(usize, CompactStyle)>) {
        reset_taffy_visits(&mut taffy);
        let mut placed_nodes = 0usize;
        let mut text_visited_nodes = 0usize;
        let scale = self.env.scale;
        let room = Size {
            width: if self.content_sizing.fits_width() { AvailableSpace::MaxContent } else { AvailableSpace::Definite(self.viewport.0) },
            height: if self.content_sizing.fits_height() { AvailableSpace::MaxContent } else { AvailableSpace::Definite(self.viewport.1) },
        };
        text.sync_external_fonts();
        let mut text_epoch = text.text_epoch();
        for span in reused {
            for i in span.new_start..span.new_start + span.len {
                if nodes[i].text().is_some() && nodes[i].text_epoch() != text_epoch {
                    taffy.mark_dirty_and_ancestors(
                        nodes[i].taffy,
                        std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                    );
                }
            }
        }
        let orig_root_style = self.content_sizing.fits_width().then(|| taffy.style(root_id).clone());
        let mut above_fit_styles = Vec::new();
        let mut any_kept = false;
        for attempt in 0..2 {
            let mut trailing_sizes = inline::measure_trailing_children_mut(&mut taffy, &mut nodes, text, scale);
            {
                let _layout_time = crate::frame::profile::Scope::new(crate::frame::profile::Phase::Layout);
                text_layout::compute_layout_with_trailing_mut(&mut taffy, root_id, room, &mut nodes, text, scale, &trailing_sizes);
                // If synchronous fallback registration (e.g. a prewarmed CJK/script cache hit)
                // advanced `text_epoch` mid-pass, earlier text leaves and reused memos were
                // measured in the old fonts; re-dirty text leaves and re-measure in the new fonts.
                for _ in 0..2 {
                    let now_epoch = text.text_epoch();
                    if now_epoch == text_epoch { break; }
                    text_epoch = now_epoch;
                    for n in nodes.iter().filter(|n| n.text().is_some()) {
                        taffy.mark_dirty_and_ancestors(
                            n.taffy,
                            std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                        );
                    }
                    trailing_sizes = inline::measure_trailing_children_mut(&mut taffy, &mut nodes, text, scale);
                    text_layout::compute_layout_with_trailing_mut(&mut taffy, root_id, room, &mut nodes, text, scale, &trailing_sizes);
                }
                if self.content_sizing.fits_width()
                    && let Some((max_w, _)) = self.content_limits.1
                    && max_w.is_finite()
                    && max_w > 0.0
                    && taffy.box_layout(root_id).size().width >= max_w - 0.5
                {
                    let mut style = taffy.style(root_id).clone();
                    style.set_width(length(max_w));
                    taffy.set_style_and_mark_ancestors(root_id, style, std::iter::empty());
                    let wrapped_room = Size { width: AvailableSpace::Definite(max_w), ..room };
                    text_layout::compute_layout_with_trailing_mut(&mut taffy, root_id, wrapped_room, &mut nodes, text, scale, &trailing_sizes);
                }
                // `aspect_fit` elements laid out filling their room; fix each at the largest box
                // at its ratio inside it and lay out again, so siblings and alignment follow.
                let mut refit = false;
                for n in &nodes {
                    if let Some(fit) = &n.aspect_fit {
                        let style = fitted(fit.0, &fit.1, taffy.box_layout(n.taffy).size());
                        taffy.set_style_and_mark_ancestors(
                            n.taffy,
                            style,
                            std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                        );
                        refit = true;
                    }
                }
                if refit {
                    text_layout::compute_layout_with_trailing_mut(&mut taffy, root_id, room, &mut nodes, text, scale, &trailing_sizes);
                }
            }
            self.stats.layout_nodes = nodes.len();
            #[cfg(debug_assertions)]
            layout_diagnostics::collapsed_scrolls(&taffy, &nodes);

            self.place(&taffy, &mut nodes);
            placed_nodes = placed_nodes.saturating_add(nodes.len());
            above_fit_styles.clear();
            if self.fit_anchored(&mut taffy, &nodes, &mut above_fit_styles) {
                text_layout::compute_layout_with_trailing_mut(&mut taffy, root_id, room, &mut nodes, text, scale, &trailing_sizes);
                self.place(&taffy, &mut nodes);
                placed_nodes = placed_nodes.saturating_add(nodes.len());
            }
            debug_assert!(reused.windows(2).all(|w| w[0].new_start + w[0].len <= w[1].new_start));
            let mut span_idx = 0usize;
            for i in 0..nodes.len() {
                let Some(spec) = nodes[i].text_spec() else { continue };
                text_visited_nodes = text_visited_nodes.saturating_add(1);
                let w = (taffy.box_layout(nodes[i].taffy).w - nodes[i].inset[0] - nodes[i].inset[2]).max(0.0);
                let prev_text_epoch = nodes[i].text_epoch();
                let epoch_stale = prev_text_epoch != text.text_epoch();
                let mut epoch_bumped = false;
                while span_idx < reused.len() && reused[span_idx].new_start + reused[span_idx].len <= i { span_idx += 1; }
                let reused_old = reused.get(span_idx)
                    .filter(|s| i >= s.new_start && i < s.new_start + s.len)
                    .and_then(|s| self.nodes.get(s.old_start + (i - s.new_start)));
                let has_inline = text_layout::needs_inline_placement(spec);
                let is_live = spec.cold.live.is_some();
                let kept_valid = attempt == 0 && reused_old.is_some_and(|old| if is_live {
                    text_layout::can_keep_live_text_layout(&nodes[i], spec, old, w, epoch_stale)
                } else {
                    text_layout::can_keep_reused_text_layout(&nodes[i], spec, old, w, scale, epoch_stale)
                });
                if kept_valid {
                    any_kept = true;
                    if has_inline { inline::place_inline_children(&mut taffy, text, &mut nodes, i, scale); }
                    continue;
                }
                if is_live {
                    if nodes[i].cold.get().is_some_and(|c| c.live_text_seen.is_some()) {
                        lay_out_text_inner(text, &mut nodes[i], w, scale, true);
                        nodes[i].epoch = crate::runtime::paint_keep::next_epoch();
                        if has_inline { inline::place_inline_children(&mut taffy, text, &mut nodes, i, scale); }
                        continue;
                    }
                    if reused_old.is_some() { nodes[i].epoch = crate::runtime::paint_keep::next_epoch(); epoch_bumped = true; }
                } else {
                    text_layout::release_non_paragraph_layout(&mut nodes[i]);
                }
                lay_out_text(text, &mut nodes[i], w, scale);
                if !epoch_bumped && nodes[i].text_epoch() != prev_text_epoch { nodes[i].epoch = crate::runtime::paint_keep::next_epoch(); }
                if has_inline { inline::place_inline_children(&mut taffy, text, &mut nodes, i, scale); }
            }
            if text.text_epoch() == text_epoch || attempt == 1 { break; }
            // A fixed-size text leaf (unmeasured by Taffy) registered a synchronous fallback
            // during text layout; restore authored fit styles and re-solve once in the new epoch.
            text_epoch = text.text_epoch();
            if let Some(orig) = &orig_root_style {
                taffy.set_style_and_mark_ancestors(root_id, orig.clone(), std::iter::empty());
            }
            for (i, orig) in above_fit_styles.drain(..) {
                if let Some(n) = nodes.get(i) {
                    taffy.set_style_and_mark_ancestors(
                        n.taffy,
                        orig,
                        std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                    );
                }
            }
            for i in 0..nodes.len() {
                if let Some(fit) = nodes[i].cold.get().and_then(|c| c.aspect_fit.as_deref()) {
                    let parent_row = nodes[i].parent().is_some_and(|p| {
                        matches!(taffy.style(nodes[p].taffy).flex_direction(), FlexDirection::Row | FlexDirection::RowReverse)
                    });
                    taffy.set_style_and_mark_ancestors(
                        nodes[i].taffy,
                        fit_room(&fit.1, parent_row),
                        std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                    );
                }
                if nodes[i].text().is_some() {
                    taffy.mark_dirty_and_ancestors(
                        nodes[i].taffy,
                        std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
                    );
                }
            }
        }

        if any_kept && self.committing {
            text.touch_kept_layouts();
        }
        if self.committing {
            self.stats.layout_total_nodes = nodes.len();
            self.stats.layout_solver_visits = self.stats.layout_solver_visits.saturating_add(taffy_visits(&taffy));
            self.stats.layout_placed_nodes = self.stats.layout_placed_nodes.saturating_add(placed_nodes);
            self.stats.layout_text_visited_nodes = self.stats.layout_text_visited_nodes.saturating_add(text_visited_nodes);
        }
        (taffy, nodes, above_fit_styles)
    }
}

/// Lays `n`'s text out again at the width it was laid out at.
pub(in crate::runtime) fn lay_out_text_in_place(text: &mut TextSystem, n: &mut Node, scale: f32) {
    let w = (n.local.w - n.inset[0] - n.inset[2]).max(0.0);
    lay_out_text_inner(text, n, w, scale, false);
}

/// Lays a wrapped, truncated, or line-clamped `live_text` node out at its existing content
/// width without inserting per-tick layouts or elisions into the shared commit caches.
pub(in crate::runtime) fn lay_out_live_text_in_place(text: &mut TextSystem, n: &mut Node, scale: f32) {
    let w = (n.local.w - n.inset[0] - n.inset[2]).max(0.0);
    lay_out_text_inner(text, n, w, scale, true);
}

/// Lays `n`'s live text out at content width `w` without shared cache insertion.
pub(super) fn lay_out_live_text(text: &mut TextSystem, n: &mut Node, w: f32, scale: f32) {
    lay_out_text_inner(text, n, w, scale, true);
}

/// Lays `n`'s text out at its content width `w`.
pub(in crate::runtime) fn lay_out_text(text: &mut TextSystem, n: &mut Node, w: f32, scale: f32) {
    lay_out_text_inner(text, n, w, scale, false);
}

#[cfg(test)]
thread_local! {
    static LAY_OUT_TEXT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_lay_out_text_calls() -> usize {
    LAY_OUT_TEXT_CALLS.with(|c| c.replace(0))
}

fn lay_out_text_inner(text: &mut TextSystem, n: &mut Node, w: f32, scale: f32, live: bool) {
    #[cfg(test)]
    LAY_OUT_TEXT_CALLS.with(|c| c.set(c.get() + 1));
    n.clear_tabular_layout();
    let Some(spec) = &n.text() else { return };
    if spec.positioned().is_some() {
        n.set_text_layout(None);
        n.set_elided(None);
        n.set_text_epoch(text.text_epoch());
        return;
    }
    // A cell of a run draws from the run's layout (and keeps it cached) instead of its own.
    let run = spec.cold.advance_in.as_ref().map(|(run, at)| (text.run_layout(run, spec.style, scale), *at));
    if let Some((r, _)) = run.filter(|(r, at)| r.x(*at).is_some()) {
        n.set_text_layout(Some(TextLayout::Single(r.layout.clone())));
        n.cold_mut().rare_mut().run_layout = Some(r);
        n.set_text_epoch(text.text_epoch());
        return;
    }
    let is_input = n.input.is_some();
    if !is_input && !live && spec.wrap && !spec.truncate && !spec.truncate_fade && spec.cold.text_columns.is_active() {
        let cols = spec.cold.text_columns;
        let break_w = Some(if w == 0.0 { 0.0 } else { w * scale + super::text_layout::FIT_SLACK * cols.count() as f32 });
        let col_w_px = crate::text::ColumnLayout::column_width_for(break_w, cols, scale);
        let mut layout = text.layout_for_spec(&spec.as_text_input(scale, false), scale, col_w_px, line_alignment(spec));
        let mut elided = None;
        let col_w_unslacked = crate::text::ColumnLayout::column_width_for(Some(w * scale), cols, scale).unwrap_or(0.0);
        if let Some((cut, e)) = clamped(text, spec, spec.content_str(), scale, col_w_unslacked, &layout) {
            (layout, elided) = (cut, Some(e));
        }
        let col_h = (cols.column_policy() == crate::text::ColumnPolicy::Sequential && n.local.h > 0.0)
            .then(|| (n.local.h - n.inset[1] - n.inset[3]).max(0.0) * scale);
        let col_layout = std::rc::Rc::new(crate::text::ColumnLayout::build(
            layout,
            cols,
            scale,
            Some(w * scale),
            col_h,
        ));
        n.set_text_layout(Some(TextLayout::Columns(col_layout)));
        n.set_elided(elided);
        n.set_text_epoch(text.text_epoch());
        return;
    }
    if !live && text.has_measurer() {
        let input = spec.as_text_input_with(n.input.as_deref(), scale);
        let tw = if spec.wrap { crate::text::TextWidth::AtMost(w.max(0.0)) } else { crate::text::TextWidth::MaxContent };
        let pw = super::text_layout::plain_wrap(spec);
        if let Some(custom) = text.try_layout_custom(&input, tw, pw, line_alignment(spec), spec.exact_lines, scale) {
            n.set_text_layout(Some(custom));
            n.set_elided(None);
            n.set_text_epoch(text.text_epoch());
            return;
        }
    }
    let wrap = spec.wrap.then_some(w * scale + super::text_layout::FIT_SLACK);
    // A by-paragraph field keeps what its last layout (still on it) shares with this one.
    let mut layout = if live {
        text.layout_live_spec(&spec.as_text_input(scale, false), scale, wrap, line_alignment(spec))
    } else {
        match text.layout_text(&spec.as_text_input_with(n.input.as_deref(), scale), is_input, scale, wrap, line_alignment(spec), n.text_layout()) {
            TextLayout::Single(l) => l,
            TextLayout::Columns(c) => {
                n.set_text_layout(Some(TextLayout::Columns(c)));
                n.set_elided(None);
                n.set_text_epoch(text.text_epoch());
                return;
            }
            TextLayout::Custom(c) => {
                n.set_text_layout(Some(TextLayout::Custom(c)));
                n.set_elided(None);
                n.set_text_epoch(text.text_epoch());
                return;
            }
            TextLayout::Paragraphs(mut p) => {
                text.prepare_highlights(&mut p, &spec.cold.highlights);
                n.set_text_layout(Some(TextLayout::Paragraphs(p)));
                n.set_elided(None);
                n.set_text_epoch(text.text_epoch());
                return;
            }
        }
    };
    let mut elided = None;
    let trunc_w = layout.get(0).map_or(layout.full_width(), |l| l.metrics().indent + l.metrics().advance);
    let content = spec.display_str(n.input.as_deref());
    if spec.truncate && trunc_w > w * scale + 0.5 {
        if let Some((cut, e)) = truncated(text, spec, content, scale, w * scale) {
            (layout, elided) = (cut, Some(e));
        }
    } else if let Some((cut, e)) = clamped(text, spec, content, scale, w * scale, &layout) {
        (layout, elided) = (cut, Some(e));
    }
    n.set_text_layout(Some(TextLayout::Single(layout)));
    n.set_elided(elided);
    n.set_text_epoch(text.text_epoch());
}
