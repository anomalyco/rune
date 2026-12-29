//! Laying a flattened tree out: Taffy, then each node's place and text.
//!
//! A commit that only resized the window lays the last commit's nodes out again at the new
//! size, without running the view or flattening what it returns: with the state, scale and
//! everything else a view can read unchanged, the view would build the same tree. A view that
//! reads `Cx::window_size`, layout or the caret still runs when what it read moved. A virtual list
//! keeps its mounted rows, which lay out again like the rest; the view runs only when the list's
//! window has to move to rows it hasn't built.

use super::*;

#[doc(hidden)] pub mod measure;
#[doc(hidden)] pub mod spans;
#[doc(hidden)] pub use spans::pixel_aspects_unchanged;

#[inline]
#[doc(hidden)] pub fn reset_taffy_visits(taffy: &mut LayoutEngine) {
    taffy.reset_computed_nodes();
}

#[inline]
#[doc(hidden)] pub fn taffy_visits(taffy: &LayoutEngine) -> usize {
    taffy.total_computed_nodes()
}

/// Cached tree-wide layout scan presence bits for consecutive `CommitKind::Relayout` passes,
/// promoted only when a `Relayout` commit applies and stamped with private
/// `(commit, nodes_gen, node_count)` so any rebuild, remount, retained splice, or mid-commit
/// fallback invalidates it automatically without consulting publicly mutable `FrameStats`.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct RelayoutScanCache {
    #[doc(hidden)] pub commit: u64,
    #[doc(hidden)] pub nodes_gen: u64,
    #[doc(hidden)] pub node_count: usize,
    #[doc(hidden)] pub has_aspect_fit: bool,
    #[doc(hidden)] pub has_trailing: bool,
    #[doc(hidden)] pub has_auto_line_widgets: bool,
}

/// What tells a resize whether the last commit's tree still holds.
#[derive(Default)]
#[doc(hidden)] pub struct Reuse {
    /// The scale the last commit built its view at.
    #[doc(hidden)] pub scale: f32,
    /// The `Cx::window_size` the last commit built its view at.
    #[doc(hidden)] pub window_size: (f32, f32),
    /// Which axes of `Cx::window_size` the last committed view (or a reused memo inside it) read.
    #[doc(hidden)] pub window_size_read: cx::WindowSizeRead,
    /// Native accessibility activity as last seen by a view that read `Cx::a11y_active`.
    #[doc(hidden)] pub a11y_view: Option<bool>,
    /// A layout read moved this frame, so the view runs to see it.
    #[doc(hidden)] pub read_moved: bool,
    /// The blend mode the last commit built its view in; theme colours resolve per mode.
    #[doc(hidden)] pub srgb: Option<bool>,
    /// Authored unclamped styles of `anchored_fit` overlays clamped on the last commit, keyed by
    /// node index; empty when no overlay was clamped.
    #[doc(hidden)] pub above_fit_styles: Vec<(usize, CompactStyle)>,
    /// Root element's authored `size.height` before `apply_root_sizing` clamped it to the viewport,
    /// preserved for static web export and subsequent `Relayout` passes.
    #[doc(hidden)] pub root_authored_height: Option<Dimension>,
    /// Cached presence of `aspect_fit`, `trailing_last_line`, and auto `line_widgets` across
    /// consecutive `Relayout` commits on the same tree.
    #[doc(hidden)] pub layout_scan: Option<RelayoutScanCache>,
    /// In-flight `Relayout` scan staged in `measure_commit` and promoted by `Reuse::built`.
    pending_relayout_scan: Option<RelayoutScanCache>,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub force_full_remount_solve: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub inject_mid_pass_epoch_bump: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub layout_scan_hits: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub layout_scan_seeds: u64,
}

impl CommitState {
    /// Native accessibility activity last observed by a view that called `Cx::a11y_active`.
    #[inline]
    #[doc(hidden)] pub fn a11y_view(&self) -> Option<bool> { self.reuse.a11y_view }

    /// Root element's authored `size.height` before `apply_root_sizing` clamped it to the viewport.
    #[inline]
    #[doc(hidden)] pub fn root_authored_height(&self) -> Option<Dimension> { self.reuse.root_authored_height }
}

impl Reuse {
    /// Records what the commit just applied was built with.
    #[doc(hidden)] pub fn built(
        &mut self,
        scale: f32,
        window_size: (f32, f32),
        srgb: bool,
        above_fit_styles: Vec<(usize, CompactStyle)>,
        root_authored_height: Option<Dimension>,
        relayout_stamp: Option<(u64, u64, usize)>,
    ) {
        self.scale = scale;
        self.window_size = window_size;
        self.srgb = Some(srgb);
        self.read_moved = false;
        self.above_fit_styles = above_fit_styles;
        if root_authored_height.is_some() {
            self.root_authored_height = root_authored_height;
        }
        self.layout_scan = self.pending_relayout_scan.take().zip(relayout_stamp).and_then(
            |(s, (commit, nodes_gen, node_count))| {
                (s.commit == commit && s.node_count == node_count).then_some(RelayoutScanCache { nodes_gen, ..s })
            },
        );
    }

    /// Remaps cached clamped `anchored_fit` slot keys through compaction `table`, dropping
    /// entries whose slot was removed (`u32::MAX`) or lies out of bounds.
    #[doc(hidden)] pub fn remap_above_fit_styles(&mut self, table: &[u32]) {
        self.above_fit_styles.retain_mut(|(i, _)| {
            if let Some(&new_s) = table.get(*i) && new_s != u32::MAX { *i = new_s as usize; true } else { false }
        });
    }
}

/// Applies fixed viewport dimensions or content-sizing `auto()` + `(min, max)` bounds to the
/// root node's Taffy style. Fitted axes preserve explicit pixel lengths on the root while
/// turning `Auto` / `Percent` (e.g. `.w_full()`) into `auto()`, and apply `max_size` so
/// wrapping text wraps at `max_w` instead of laying out on one unbounded line.
#[doc(hidden)] pub fn apply_root_sizing(
    style: &mut CompactStyle,
    viewport: (f32, f32),
    sizing: crate::ContentSizing,
    limits: crate::overlay::sizing::SizeLimits,
) {
    let fit_dim = |d: Dimension| {
        if d.is_auto() || d.maybe_resolve(None).is_none() { auto() } else { d }
    };
    let width = if sizing.fits_width() { fit_dim(style.size().width) } else { length(viewport.0) };
    let height = if sizing.fits_height() { fit_dim(style.size().height) } else { length(viewport.1) };
    style.set_size(Size { width, height });
    let clamp = |fit: bool, bound: f32, cur: LengthPercentageAuto, is_min: bool| -> Option<LengthPercentageAuto> {
        (fit && bound.is_finite() && bound > 0.0).then(|| {
            let v = cur.maybe_resolve(None).map_or(bound, |c| if is_min { c.max(bound) } else { c.min(bound) });
            LengthPercentageAuto::length(v)
        })
    };
    if let Some((min_w, min_h)) = limits.0 {
        if let Some(v) = clamp(sizing.fits_width(), min_w, style.min_size().width, true) { style.set_min_width(v); }
        if let Some(v) = clamp(sizing.fits_height(), min_h, style.min_size().height, true) { style.set_min_height(v); }
    }
    if let Some((max_w, max_h)) = limits.1 {
        if let Some(v) = clamp(sizing.fits_width(), max_w, style.max_size().width, false) { style.set_max_width(v); }
        if let Some(v) = clamp(sizing.fits_height(), max_h, style.max_size().height, false) { style.set_max_height(v); }
    }
}

/// Whether a commit can lay `n` out again as it is. Layout rewrites the styles of
/// `aspect_fit` elements and fitted anchored overlays; pictures with unchanged decoded aspects
/// are checked separately via [`pixel_aspects_unchanged`].
/// Live bindings only own scene properties: moving the node retains their sources, sampled
/// values and exact fill, while `apply` leaves their scene tracks alone.
#[doc(hidden)] pub fn reusable(n: &Node) -> bool {
    n.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| {
        r.aspect_fit.is_none() && r.above.as_ref().is_none_or(|a| !a.fit)
    })
}

/// How a commit measures, decided once before it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CommitKind {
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
    /// Whether any window axis read by the last committed view changed since that view built.
    #[inline]
    #[doc(hidden)] pub fn window_size_moved(&self) -> bool {
        self.commit.window_size_read().moved(self.commit.reuse.window_size, self.cx_window_size())
    }

    /// Which way this commit measures, together with the blocking virtual list (if a scroll-only
    /// commit fell back to `Rebuild` because a wanted list was ineligible for remounting).
    fn commit_kind_with_blocker(&self, tx: &Tx) -> (CommitKind, Option<(String, commit::remount::eligibility::RemountBlocker)>) {
        if commit::retained::retained_splice_enabled() && commit::retained::retained_region_active() && self.commit.retained.has_pending_live() {
            if self.commit.state_unchanged
                && !self.commit.relayout
                && (self.commit.watch.cause & CommitWhy::VIRTUAL == 0
                    || !self.has_exterior_virtual_demand())
                && self.retained_global_blocker(tx).is_none()
            {
                return (CommitKind::Retained, None);
            }
            return (CommitKind::Rebuild, None);
        }
        let unchanged = self.commit.state_unchanged && !tx.commit.lands() && !self.commit.reuse.read_moved && self.kbd.focus_request.is_none() && self.kbd.focus_owed.is_none()
            && self.commit.reuse.scale == self.env.scale
            && !self.window_size_moved()
            && self.commit.reuse.srgb == Some(self.paint.srgb_blend())
            && !self.a11y_view_changed() && !self.tree.has_playground && !self.patch_pending() && !self.commit.panic.caught_in_frame()
            // Exiting nodes left the layout tree.
            && !self.tree.has_exiting()
            && self.commit.layout.live_count() == self.tree.present_count();
        if !unchanged { return (CommitKind::Rebuild, None); }
        if self.commit.relayout {
            // `aspect_fit` elements and clamped `anchored_fit` overlays restore their authored
            // styles before `solve`; only a picture whose decoded aspect changed needs a rebuild.
            return if pixel_aspects_unchanged(&self.tree) { (CommitKind::Relayout, None) } else { (CommitKind::Rebuild, None) };
        }
        use commit::remount::eligibility::RemountCheck;
        match self.remount_check() {
            RemountCheck::Ready => (CommitKind::Remount, None),
            RemountCheck::GlobalBlocked => (CommitKind::Rebuild, None),
            RemountCheck::ListBlocked(path, blocker) => (CommitKind::Rebuild, Some((path, blocker))),
        }
    }

    /// Whether any virtual list or `virtual_items` container outside the pending dirty
    /// `RetainedRegion`s currently wants a window update.
    fn has_exterior_virtual_demand(&self) -> bool {
        let focused = self.kbd.focus.path();
        self.commit.virtuals.iter().any(|(path, v)| {
            !self.commit.retained.path_under_pending_live(path) && self.wants_window(path, v)
        }) || self.commit.virtual_items.iter().any(|(path, c)| {
            !self.commit.retained.path_under_pending_live(path)
                && !self.tree.id_of_path(path).and_then(|id| self.tree.index_of_id(id))
                    .is_some_and(|i| self.tree.get_node(i).is_some_and(|n| n.hidden() || self.subtree_exiting(i)))
                && c.wants_window(path, focused)
        })
    }

    /// Which way this commit measures. Both shortcuts need everything the view reads to be as
    /// the last commit built it, checked here once for both.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn commit_kind(&self, tx: &Tx) -> CommitKind {
        self.commit_kind_with_blocker(tx).0
    }

    /// Scrollports whose ancestor spine currently runs a **layout-coupled** motion (`P_LIVE_W`,
    /// `P_LIVE_H`, or an active `growth` spring). Pure exterior visual `Scene` springs
    /// (`prop::FRAME`, `prop::OFFSET`, `prop::OPACITY`, colours, etc.) interpolate presentation
    /// without altering committed target layout boxes, so `LayoutBoundary` stays bit-exact while
    /// `apply` preserves their running tracks on unchanged reused nodes.
    #[cfg(any(feature = "virtual-list", test, feature = "test-helpers"))]
    fn remount_spine_motion_scrolls(&self) -> Vec<NodeId> {
        let store = self.scene.store();
        if store.active_len() == 0 && self.motion.grows.is_empty() { return Vec::new(); }
        let live_len = self.tree.live_len();
        let mut animating = Vec::new();
        let mut check_scroll_spine = |scroll_id: NodeId, scroll_idx: usize| {
            let (mut cur, mut steps) = (Some(scroll_idx), 0usize);
            while let Some(idx) = cur {
                let Some(n) = self.tree.get_node(idx) else {
                    if !animating.contains(&scroll_id) { animating.push(scroll_id); }
                    break;
                };
                let layout_coupled = store.is_animating(n.id, P_LIVE_W)
                    || store.is_animating(n.id, P_LIVE_H)
                    || self.motion.grows.get(&n.id).is_some_and(|g| g.moving());
                steps += 1;
                if layout_coupled || steps > live_len {
                    if !animating.contains(&scroll_id) { animating.push(scroll_id); }
                    break;
                }
                cur = n.parent();
            }
        };
        for v in self.commit.virtuals.values() {
            let Some(scroll_id) = self.tree.id_of_path(v.scroll_path.as_str()) else { continue };
            let Some(scroll_idx) = self.tree.slot_of_id(scroll_id) else { continue };
            check_scroll_spine(scroll_id, scroll_idx);
        }
        for path in self.commit.virtual_items.keys() {
            let Some(item_id) = self.tree.id_of_path(path.as_str()) else { continue };
            let Some(item_idx) = self.tree.slot_of_id(item_id) else { continue };
            let (mut cur, mut steps) = (self.tree.parent_of(item_idx), 0usize);
            while let Some(p) = cur {
                let Some(pn) = self.tree.get_node(p) else { break };
                if pn.scroll.is_some() { check_scroll_spine(pn.id, p); break; }
                steps += 1;
                if steps > live_len { break; }
                cur = pn.parent();
            }
        }
        animating
    }

    /// Node and virtual-list paths currently referenced by an active, armed, dragging, or
    /// collapsed caret-browsing text selection so `LayoutBoundary` only blocks when selection
    /// touches or spans the remounting scrollport.
    #[cfg(any(feature = "virtual-list", test, feature = "test-helpers"))]
    fn remount_selection_paths(&self, selection: &[layout_read::SelectedRange]) -> Vec<String> {
        fn push_unique(paths: &mut Vec<String>, p: &str) {
            if !p.is_empty() && !paths.iter().any(|existing| existing == p) {
                paths.push(p.to_owned());
            }
        }
        fn push_sel(paths: &mut Vec<String>, sel: &selectable::phase::Selection) {
            push_unique(paths, &sel.path);
            if let Some(end) = &sel.anchor_end {
                push_unique(paths, &end.list_path);
            }
            if let Some(far) = &sel.far {
                push_unique(paths, &far.path);
                if let Some(end) = &far.end {
                    push_unique(paths, &end.list_path);
                }
            }
        }
        let mut paths = Vec::new();
        for (path, _, _) in selection {
            push_unique(&mut paths, path);
        }
        match &self.edit.selectable.phase {
            selectable::phase::Phase::Empty => {}
            selectable::phase::Phase::Placed(s)
            | selectable::phase::Phase::Keyboard(s)
            | selectable::phase::Phase::Dragging { selection: s, .. } => push_sel(&mut paths, s),
            selectable::phase::Phase::Armed { selection: s, prior, .. } => {
                push_sel(&mut paths, s);
                if let Some(p) = prior {
                    push_sel(&mut paths, p);
                }
            }
        }
        paths
    }

    fn with_view_scopes<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let _blend = crate::theme::scope(self.paint.srgb_blend());
        let _bars = crate::runtime::host_hooks::scroll_bars_scope(self.host.scroll_bars.state, self.host.scroll_bars.runtime_id);
        let _companion = self.host.companion.scope(self.commit.commits.saturating_add(1));
        f(self)
    }

    fn reused_measurement<'a>(&'a mut self, app: &'a dyn ViewDriver, view_reads: bool) -> (Measurement<'a>, &'a mut TextSystem) {
        let (reads, caret_read) = (self.commit.layout_seen.reads.clone(), self.edit.caret_watch);
        let (window_size_read, window_focused_read, edr_headroom_read, network_status_read, input_source_read, shortcuts_inhibit_status_read, blur_allowed_read, system_screen_reader_read, clock_generation_read, keyboard_inset_read) = (self.commit.reuse.window_size_read, self.host.window_focused_read, self.host.edr_headroom_read, self.host.network_status_read, self.host.input_source_read, self.host.shortcuts_inhibit_status_read, self.host.blur_allowed_read, self.host.system_screen_reader_read, self.host.clock_generation_read, self.host.keyboard_inset_read);
        let shader_status_reads = if view_reads { self.host.shader_status_reads.clone() } else { Vec::new() };
        let view_wall_wake = self.host.base_view_wall_wake;
        let (mut m, text) = self.measurement(app, true);
        m.layout_reads = reads;
        m.caret_read = caret_read;
        if view_reads {
            m.window_size_read = window_size_read; m.window_focused_read = window_focused_read;
            m.edr_headroom_read = edr_headroom_read;
            m.shader_status_reads = shader_status_reads; if !m.shader_status_reads.is_empty() { m.shader_reads_epoch.set(crate::runtime::commit::measure::scratch::shader_status_reads_epoch()); }
            m.network_status_read = network_status_read; m.input_source_read = input_source_read; m.shortcuts_inhibit_status_read = shortcuts_inhibit_status_read; m.blur_allowed_read = blur_allowed_read; m.system_screen_reader_read = system_screen_reader_read;
            m.clock_generation_read = clock_generation_read; m.keyboard_inset_read = keyboard_inset_read;
            m.view_wall_wake = view_wall_wake;
        }
        (m, text)
    }

    /// Measures a commit: lays the last tree out again when only the viewport changed since it
    /// was built, remounts virtual rows alone when only their window moved, else runs the view.
    #[doc(hidden)] pub fn measure_commit(&mut self, app: &dyn ViewDriver, tx: &Tx) -> Measured {
        self.stats.reset_layout_pass();
        // Flush cold `LayoutSeen` entries before choosing `Relayout` vs `measure()` so a
        // resize-only relayout that triggers Pass 2 never hands pre-resize cold coordinates to a
        // newly-conditional layout read.
        self.commit
            .layout_seen
            .flush_cold_if_env_changed(self.viewport, self.env.scale);
        let (kind, blocker) = self.commit_kind_with_blocker(tx);
        if kind != CommitKind::Retained || !self.tree.built { self.restore_scoped_anchor_keeps(); }
        if kind == CommitKind::Rebuild && let Some((path, blocker)) = blocker {
            blocker.warn_virtual_fallback(self.commit.watch.cause, &path);
        }
        if kind == CommitKind::Relayout {
            // The view keeps what it last read; `settle_layout_reads` and the caret check run it
            // when the new layout moves them.
            let selection = self.selection_by_path();
            let prev_above_fit = self.commit.reuse.above_fit_styles.clone();
            let prev_root_height = self.commit.reuse.root_authored_height;
            let committed_text_epoch = self.commit.text_epoch;
            let has_secure_nodes = self.tree.has_secure_nodes;
            let (commit, nodes_gen_before, node_count) =
                (self.commit.commits, self.tree.nodes_gen(), self.tree.present_count());
            let (prev_scan, has_inputs, no_above_or_span_y) =
                spans::relayout_scan_and_flags(self, commit, nodes_gen_before, node_count);
            let inputs_fresh = has_inputs && !has_secure_nodes && self.tree.fresh_input_indices().is_some();
            let (mut m, text) = self.reused_measurement(app, false);
            m.no_above_or_span_y = no_above_or_span_y;
            let state_unchanged = m.state_unchanged;
            let relayout_out = m.relayout_inner(text, &prev_above_fit, prev_root_height, committed_text_epoch, has_secure_nodes, has_inputs, prev_scan, inputs_fresh.then_some(nodes_gen_before), tx);
            return match relayout_out {
                Some((measured, scan)) => {
                    // `Reuse::built` stamps the post-apply `nodes_gen` after `sync_requested_focus`
                    // and `nodes_changed()` complete.
                    self.commit.reuse.pending_relayout_scan = Some(RelayoutScanCache {
                        commit: commit.wrapping_add(1), nodes_gen: 0, node_count, ..scan
                    });
                    Measured { selection, ..measured }
                }
                None => {
                    self.commit.reuse.pending_relayout_scan = None;
                    self.commit.reuse.layout_scan = None;
                    if state_unchanged { self.commit.set_state_unchanged(true); }
                    self.refresh_layout_seen();
                    self.measure(app, tx)
                }
            };
        }
        self.commit.reuse.pending_relayout_scan = None;
        self.commit.reuse.layout_scan = None;
        #[cfg(any(feature = "virtual-list", test, feature = "test-helpers"))]
        if kind == CommitKind::Remount {
            return self.with_view_scopes(|this| {
                let selection = this.selection_by_path();
                let full_virtual_window = tx.cold.as_deref().is_some_and(|c| c.full_virtual_window);
                let can_retry = !full_virtual_window;
                let boundary_env = spans::remount_boundary_env(this, &selection, true);
                let (m, text) = this.reused_measurement(app, true);
                let mut state_unchanged = m.state_unchanged;
                let outcome = match m.remount_virtuals_pass(
                    text,
                    boundary_env,
                    full_virtual_window,
                    can_retry,
                    false,
                ) {
                    commit::remount::RemountOutcome::Retry if can_retry => {
                        if state_unchanged { this.commit.set_state_unchanged(true); }
                        let retry_env = spans::remount_boundary_env(this, &selection, false);
                        let (m, text) = this.reused_measurement(app, true);
                        state_unchanged = m.state_unchanged;
                        m.remount_virtuals_pass(text, retry_env, true, false, true)
                    }
                    other => other,
                };
                match outcome {
                    commit::remount::RemountOutcome::Measured(measured) => Measured { selection, ..measured },
                    commit::remount::RemountOutcome::Retry => {
                        if state_unchanged { this.commit.set_state_unchanged(true); }
                        this.refresh_layout_seen();
                        this.measure_retry(app, tx)
                    }
                    commit::remount::RemountOutcome::Fallback => {
                        if state_unchanged { this.commit.set_state_unchanged(true); }
                        this.refresh_layout_seen();
                        this.measure(app, tx)
                    }
                    commit::remount::RemountOutcome::FallbackBlocked(path, blocker) => {
                        blocker.warn_virtual_fallback(this.commit.watch.cause, &path);
                        if state_unchanged { this.commit.set_state_unchanged(true); }
                        this.refresh_layout_seen();
                        this.measure(app, tx)
                    }
                }
            });
        }
        if commit::retained::retained_splice_enabled() && commit::retained::retained_region_active() && kind == CommitKind::Retained {
            return self.with_view_scopes(|this| {
                let selection = this.selection_by_path();
                let ingress_order = this.commit.retained.drain_live_order();
                let prev_above_fit = this.commit.reuse.above_fit_styles.clone();
                let allow_in_place = ingress_order.len() == 1
                    && this.can_splice_retained_in_place(tx, ingress_order[0], &prev_above_fit);
                let pre_nodes_gen = this.tree.nodes_gen();
                let pre_live_layout_gen = this.frame.live_layout_gen;
                let (m, text) = this.reused_measurement(app, true);
                match m.splice_retained(text, tx, &prev_above_fit, ingress_order, allow_in_place) {
                    commit::retained::SpliceOutcome::Measured(measured) => {
                        let after_nodes_gen = this.tree.nodes_gen();
                        if allow_in_place && after_nodes_gen == pre_nodes_gen.wrapping_add(1) {
                            let live_gen = (this.frame.live_layout_gen == pre_live_layout_gen)
                                .then_some(pre_live_layout_gen);
                            this.commit.memo_reuse.on_identity_nodes_gen(pre_nodes_gen, after_nodes_gen, live_gen);
                        }
                        this.stats.layout_total_nodes = this.tree.present_count();
                        this.stats.layout_commit_kind = Some("retained");
                        if this.stats.layout_solver_visits == 0 {
                            this.stats.layout_solver_visits = this.stats.layout_nodes;
                        }
                        Measured { selection, ..measured }
                    }
                    commit::retained::SpliceOutcome::Fallback => {
                        this.commit.set_state_unchanged(false);
                        this.restore_scoped_anchor_keeps();
                        this.refresh_layout_seen();
                        this.measure(app, tx)
                    }
                }
            });
        }
        if commit::retained::retained_region_active() && self.commit.retained.has_pending_live() {
            use crate::memo::retained::RetainedFallbackReason as Reason;
            if self.commit.watch.cause & CommitWhy::RETAINED != 0 {
                let env_changed = self.commit.relayout
                    || !self.commit.retained.env_matches(self.retained_env_stamp())
                    || self.commit.reuse.scale != self.env.scale
                    || self.commit.reuse.srgb != Some(self.paint.srgb_blend())
                    || self.a11y_view_changed();
                if env_changed {
                    self.commit.retained.note_fallback(Reason::EnvironmentChanged);
                } else if self.commit.state_unchanged {
                    let reason = if self.commit.watch.cause & CommitWhy::VIRTUAL != 0
                        && self.has_exterior_virtual_demand()
                    {
                        Reason::LayoutBoundsChanged
                    } else {
                        self.retained_global_blocker(tx).unwrap_or(Reason::GlobalBlocked)
                    };
                    self.commit.retained.note_fallback(reason);
                } else if !self.commit.state_dirty && self.kbd.focus_request.is_some() {
                    // `Tx::focus` / `Tx::blur` marks `commit.dirty` when latched, clearing
                    // `state_unchanged` even during a retained-only update.
                    self.commit.retained.note_fallback(Reason::FocusOrIme);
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

fn finish_text_layout(n: &mut Node, layout: Option<TextLayout>, elided: Option<text_layout::Elision>, epoch: u64) {
    n.set_text_layout(layout);
    n.set_elided(elided);
    n.set_text_epoch(epoch);
}

/// Lays `n`'s text out again at the width it was laid out at.
#[doc(hidden)] pub fn lay_out_text_in_place(text: &mut TextSystem, n: &mut Node, tables: &types::NodeTables, geom: types::NodeGeom<'_>, scale: f32) {
    let ins = geom.inset(n);
    let w = (geom.w(n) - ins[0] - ins[2]).max(0.0);
    lay_out_text_inner(text, n, tables, geom, w, scale, false);
}

impl RuntimeCore {
    /// Re-break only moving labels, without displacing siblings or filling the
    /// shared layout cache with intermediate widths. Restore the canonical break
    /// on the final sample, including when width converged a tick before `prop::FRAME`.
    #[inline]
    #[doc(hidden)] pub fn wrap_presented_text(&mut self) -> bool {
        if self.motion.reflow_widths.is_empty() && self.motion.wrap_glides.is_empty() { return false; }
        self.wrap_presented_text_cold()
    }
    #[cold]
    #[inline(never)]
    fn wrap_presented_text_cold(&mut self) -> bool {
        let scale = self.env.scale;
        let (mut wrapped, mut inline_placed) = (false, false);
        // A selection, caret or mark needs the same line boxes as hit testing.
        // Rejoin normal live wrapping even if it appeared between commits.
        if !self.motion.wrap_glides.is_empty() {
            let mut marks = paint_state::PooledRanges::take();
            self.mark_ranges_into(marks.as_mut_vec());
            for i in self.selection_holder().into_iter()
                .chain(self.selection_ranges().into_iter().map(|r| r.0))
                .chain(marks.iter().map(|r| r.0))
            {
                if !self.tree.is_present(i) { continue; }
                let id = self.tree.node(i).id;
                if self.motion.wrap_glides.remove(&id).is_some() {
                    let width = self.tree.geom(&self.commit.layout).w(self.tree.node(i));
                    self.motion.reflow_widths.insert(id, tracks::ReflowState { width, live: false });
                    self.tree.node_mut(i).epoch = crate::runtime::paint::state::next_epoch();
                    self.paint.record_moved([id]);
                    wrapped = true;
                }
            }
        }
        let Self { motion, tree, scene, text, commit, paint, .. } = self;
        // Only the glyph origins move. The canonical lines can include
        // freshly appended words that never had a departing position.
        motion.wrap_glides.retain(|&id, glide| {
            let Some(i) = tree.slot_of_id(id).filter(|&i| tree.is_present(i)) else { return false };
            let moving = scene.store().is_animating(id, prop::FRAME);
            if moving && let Some(f) = scene.get(id, prop::FRAME) {
                let pad = tree.parent_of(i).and_then(|p| tree.get_node(p))
                    .map_or([0.0; 4], |pn| tree.geom(&commit.layout).inset(pn));
                glide.sample(f, pad);
            }
            tree.node_mut(i).epoch = crate::runtime::paint::state::next_epoch();
            paint.record_moved([id]);
            wrapped = true;
            moving
        });
        motion.reflow_widths.retain(|&id, last| {
            if motion.wrap_glides.contains_key(&id) { return true; }
            let Some(i) = tree.slot_of_id(id).filter(|&i| tree.is_present(i)) else { return false };
            if !tree.node(i).text().is_some_and(|t| t.wrap) { return false; }
            let moving = scene.store().is_animating(id, prop::FRAME);
            let frame = moving.then(|| scene.get(id, prop::FRAME)).flatten();
            let cur_local = tree.geom(&commit.layout).local_tree(tree, i);
            let w = frame.map_or(cur_local.w, |f| f.w);
            if w != last.width || (!moving && last.live) {
                {
                    let (n, tables, overrides, exiting, hidden, origins) = tree.split_node_mut(i);
                    let geom = types::NodeGeom::curr(&commit.layout, overrides, exiting, hidden, origins);
                    if !moving && n.text_spec().is_some_and(|s| s.cold.live.is_none()) {
                        text_layout::release_non_paragraph_layout(n);
                    }
                    let ins = geom.inset(n);
                    lay_out_text_inner(text, n, tables, geom, (w - ins[0] - ins[2]).max(0.0), scale, moving);
                    n.epoch = crate::runtime::paint::state::next_epoch();
                }
                paint.record_moved([id]);
                if tree.node(i).text_spec().is_some_and(text_layout::needs_inline_placement)
                    && commit.layout.mounted_node_index(id.0) == Some(i)
                {
                    if !tree.topo_is_synced() { tree.sync_topo(); }
                    tree.ensure_origins();
                    let lm = tree.split_layout_mut();
                    let saved = frame.map(|f| types::save_and_override_local(lm.local_overrides, &mut lm.nodes[i], MRect::new(cur_local.x, cur_local.y, f.w, f.h)));
                    inline::place_inline_children_live(&mut commit.layout, text, lm.nodes, lm.topo, lm.tables, lm.local_overrides, lm.root_origins.as_mut_slice(), scene, i, scale);
                    commit.layout.clear_box_written();
                    if let Some(s) = saved { types::restore_local_override(lm.local_overrides, &mut lm.nodes[i], s); }
                    inline_placed = true;
                }
                *last = tracks::ReflowState { width: w, live: moving };
                wrapped = true;
            }
            moving
        });
        if inline_placed { self.scene.present(); }
        wrapped
    }
}

/// Lays a wrapped, truncated, or line-clamped `live_text` node out at its existing content
/// width without inserting per-tick layouts or elisions into the shared commit caches.
#[doc(hidden)] pub fn lay_out_live_text_in_place(text: &mut TextSystem, n: &mut Node, tables: &types::NodeTables, geom: types::NodeGeom<'_>, scale: f32) {
    let ins = geom.inset(n);
    let w = (geom.w(n) - ins[0] - ins[2]).max(0.0);
    lay_out_text_inner(text, n, tables, geom, w, scale, true);
}

/// Lays `n`'s live text out at content width `w` without shared cache insertion.
#[doc(hidden)] pub fn lay_out_live_text(text: &mut TextSystem, n: &mut Node, tables: &types::NodeTables, geom: types::NodeGeom<'_>, w: f32, scale: f32) {
    lay_out_text_inner(text, n, tables, geom, w, scale, true);
}

/// Lays `n`'s text out at its content width `w`.
#[doc(hidden)] pub fn lay_out_text(text: &mut TextSystem, n: &mut Node, tables: &types::NodeTables, geom: types::NodeGeom<'_>, w: f32, scale: f32) {
    lay_out_text_inner(text, n, tables, geom, w, scale, false);
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static LAY_OUT_TEXT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn take_lay_out_text_calls() -> usize {
    LAY_OUT_TEXT_CALLS.with(|c| c.replace(0))
}

fn lay_out_text_inner(text: &mut TextSystem, n: &mut Node, _tables: &types::NodeTables, geom: types::NodeGeom<'_>, w: f32, scale: f32, live: bool) {
    #[cfg(any(test, feature = "test-helpers"))]
    LAY_OUT_TEXT_CALLS.with(|c| c.set(c.get() + 1));
    n.clear_tabular_layout();
    let Some(spec) = &n.text() else { return };
    if spec.positioned().is_some() {
        return finish_text_layout(n, None, None, text.text_epoch());
    }
    if spec.has_text_path() {
        let layout = text.layout_for_spec(
            &spec.as_text_input(scale, false),
            scale,
            None,
            crate::text::Alignment::Start,
        );
        return finish_text_layout(n, Some(TextLayout::Single(layout)), None, text.text_epoch());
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
    let clamped_wrap = !is_input && spec.max_lines > 0 && spec.wrap && !spec.truncate && !spec.truncate_fade;
    if !is_input && !live && spec.wrap && !spec.truncate && !spec.truncate_fade && spec.cold.text_columns.is_active() {
        let cols = spec.cold.text_columns;
        let break_w = Some(if w == 0.0 { 0.0 } else { w * scale + super::text_layout::FIT_SLACK * cols.count() as f32 });
        let col_w_px = crate::text::ColumnLayout::column_width_for(break_w, cols, scale);
        let col_w_unslacked = crate::text::ColumnLayout::column_width_for(Some(w * scale), cols, scale).unwrap_or(0.0);
        let (layout, elided) = if spec.max_lines > 0 {
            super::text_layout::layout_clamped_final(
                text,
                spec,
                spec.content_str(),
                scale,
                col_w_unslacked,
                col_w_px,
                line_alignment(spec),
                false,
            )
        } else {
            (text.layout_for_spec(&spec.as_text_input(scale, false), scale, col_w_px, line_alignment(spec)), None)
        };
        let nh = geom.h(n);
        let col_h = (cols.column_policy() == crate::text::ColumnPolicy::Sequential && nh > 0.0)
            .then(|| { let ins = geom.inset(n); (nh - ins[1] - ins[3]).max(0.0) * scale });
        let col_layout = std::rc::Rc::new(crate::text::ColumnLayout::build(layout, cols, scale, Some(w * scale), col_h));
        return finish_text_layout(n, Some(TextLayout::Columns(col_layout)), elided, text.text_epoch());
    }
    if !live && text.has_measurer() && spec.spans.is_empty() && !n.has_unmasked_secret() {
        let tw = if spec.wrap { crate::text::TextWidth::AtMost(w.max(0.0)) } else { crate::text::TextWidth::MaxContent };
        let pw = super::text_layout::plain_wrap(spec);
        if clamped_wrap {
            let content = spec.content_str();
            if let Some((custom, probe_end)) = super::text_layout::try_layout_custom_clamped_probe(text, spec, content, tw, pw, line_alignment(spec), scale) {
                let (custom, elided) = match super::text_layout::clamped_custom_with_limit(text, spec, content, w, scale, &custom, probe_end) {
                    Some((cut, e)) => (cut, Some(e)),
                    None => (custom, None),
                };
                return finish_text_layout(n, Some(TextLayout::Custom(custom)), elided, text.text_epoch());
            }
        } else {
            let mut input = spec.as_text_input_with(n.input.as_deref(), scale);
            if n.is_secure() || n.in_secure() {
                input.redacted = true;
                input.by_paragraph = false;
            }
            if let Some(TextLayout::Custom(custom)) = text.try_layout_custom(&input, tw, pw, line_alignment(spec), spec.exact_lines, scale) {
                let content = spec.display_str(n.input.as_deref());
                let (custom, elided) = super::text_layout::elide_custom_layout(text, spec, content, w, scale, custom);
                return finish_text_layout(n, Some(TextLayout::Custom(custom)), elided, text.text_epoch());
            }
        }
    }
    let wrap = spec.wrap.then_some(w * scale + super::text_layout::FIT_SLACK);
    if clamped_wrap {
        let (layout, elided) = super::text_layout::layout_clamped_final(
            text,
            spec,
            spec.content_str(),
            scale,
            w * scale,
            wrap,
            line_alignment(spec),
            live,
        );
        return finish_text_layout(n, Some(TextLayout::Single(layout)), elided, text.text_epoch());
    }
    // A by-paragraph field keeps what its last layout (still on it) shares with this one.
    let prev_layout = (!live).then(|| n.take_text_layout()).flatten();
    let Some(spec) = n.text() else { n.set_text_layout(prev_layout); return; };
    let mut layout = if live {
        text.layout_live_spec(&spec.as_text_input(scale, false), scale, wrap, line_alignment(spec))
    } else {
        let mut input = spec.as_text_input_with(n.input.as_deref(), scale);
        if n.is_secure() || n.in_secure() {
            input.redacted = true;
            input.by_paragraph = false;
        }
        match text.layout_text_owned(&input, is_input, scale, wrap, line_alignment(spec), prev_layout) {
            TextLayout::Single(l) => l,
            TextLayout::Custom(custom) => {
                let content = spec.display_str(n.input.as_deref());
                let (custom, elided) = super::text_layout::elide_custom_layout(text, spec, content, w, scale, custom);
                return finish_text_layout(n, Some(TextLayout::Custom(custom)), elided, text.text_epoch());
            }
            other @ TextLayout::Columns(_) => return finish_text_layout(n, Some(other), None, text.text_epoch()),
            TextLayout::Paragraphs(mut p) => {
                text.prepare_highlights(&mut p, &spec.cold.highlights);
                if let Some(inp) = n.input.as_deref() && !inp.edit.is_secure() {
                    text.prepare_byte(&mut p, super::text_layout::caret_index(&inp.edit, spec.display_str(Some(inp))));
                }
                return finish_text_layout(n, Some(TextLayout::Paragraphs(p)), None, text.text_epoch());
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
    finish_text_layout(n, Some(TextLayout::Single(layout)), elided, text.text_epoch());
}
