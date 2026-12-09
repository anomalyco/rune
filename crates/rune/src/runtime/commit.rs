//! View-to-scene commit orchestration (`Runtime::commit`, `Measurement`, `Measured`).
use super::*;

/// The window and system facts every [`Measurement`] reads the same way in a commit pass and in
/// a text-prepare pass: one list, so a field added to one can't drift from the other.
macro_rules! measurement {
    ($core:expr, { $($rest:tt)* }) => {
        Measurement {
            env: $core.env,
            window_key: $core.host.window_key.clone(),
            system_reduced_motion: $core.host.system_reduced_motion,
            pointer_locked: $core.pointer_locked(),
            pointer_mode: $core.pointer_mode(),
            // The window's controls are in its points; the view's are over the zoom.
            titlebar_inset: $core.host.titlebar_inset / $core.host.zoom.k,
            chrome: $core.host.titlebar.insets.zoomed($core.host.zoom.k),
            safe_area: $core.safe_area(),
            keyboard_inset: $core.keyboard_inset(), keyboard_cues: $core.kbd.access_keys.show_cues(),
            popup_fallback_open: $core.host.popup_fallback_open.clone(),
            keymap: $core.kbd.keymap.cx_cell(),
            edr_headroom: $core.host.edr_headroom.clone(),
            display_features: $core.host.display_features.clone(),
            maximized: $core.host.maximized,
            full_screen: $core.host.full_screen,
            keep_awake: $core.host.keep_awake,
            window_backdrop: $core.host.window_backdrop,
            window_backdrop_supported: $core.host.window_backdrop_supported,
            renderer_kind: $core.host.renderer_kind,
            caption: $core.host.titlebar.caption,
            caption_dark: $core.caption_dark(),
            server_resize_edges: $core.host.titlebar.server_resize_edges,
            system_accent: $core.host.system_accent,
            system_contrast: $core.host.system_contrast,
            system_increased_contrast: $core.host.system_increased_contrast,
            system_text_scale: $core.host.system_text_scale,
            system_reduced_transparency: $core.host.system_reduced_transparency,
            system_scroll_bars: $core.host.scroll_bars.state,
            system_languages: $core.host.system_languages.clone(),
            languages_gen: $core.host.languages_gen,
            text_epoch: $core.text.text_epoch(),
            reduced_motion: $core.reduced_motion,
            time_scale: $core.time_scale,
            zoom: $core.host.zoom.k,
            defaults: $core.commit.defaults.clone(),
            titlebar: $core.titlebar_set(),
            commits: $core.commit.commits,
            clock: $core.clock, live_clock: &$core.frame.live_clock,
            $($rest)*
        }
    };
}
#[cfg(not(target_arch = "wasm32"))]
mod prepare;
pub(super) mod apply;
pub(super) mod apply_scratch;
mod device;
pub(super) mod flatten;
pub(in crate::runtime) mod inline;
#[cfg(debug_assertions)]
pub(super) mod layout_diagnostics;
pub(super) mod measure;
pub(crate) mod memo_reuse;
pub(super) mod parked_virtuals;
pub(crate) mod path;
pub(in crate::runtime) mod portal;
pub(super) mod prune;
#[cfg(test)]
mod prune_tests;
pub(super) mod live_size;
pub(super) mod relayout;
pub(super) mod remount;
pub(super) mod retained;
pub(super) mod text_layout;
pub(super) mod watch;
pub(super) mod why;

/// Drag-read state captured during a view build (`Cx::is_app_dragging` / `Cx::active_app_drag`).
#[derive(Clone, Copy, Debug)]
pub(super) struct AppDragCommitRead {
    pub(super) mask: u8,
    pub(super) drag: Option<(crate::AppDragId, Option<[f32; 2]>)>,
}

/// Whether the next commit lands running motion, and whether it also re-pins scrolled-up
/// `stick_bottom` viewports.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::runtime) enum PendingSettle {
    #[default]
    None,
    /// Window uncover, unhide or restore: land motion without re-pinning scrolled-up viewports.
    KeepScroll,
    /// Explicit `Runtime::settle_all`: land motion and pin stick-to-bottom viewports.
    PinBottom,
}

/// The tree nodes whose nearest focusable ancestor-or-self draws a custom focus ring, cached
/// for [`RuntimeCore::forced_default_ring`]: rebuilt when the tree's nodes change (commit,
/// compaction or replacement), so a paint answers in O(1) per painted control instead of
/// scanning every node for each of them.
#[derive(Default)]
pub(in crate::runtime) struct RingOwners {
    /// Commit, node generation, count and buffer: what the table's indices describe. A paint
    /// frame bumps neither, so a 120 Hz scroll or animation never rebuilds it.
    pub(in crate::runtime) stamp: Option<(u64, u64, usize, usize)>,
    pub(in crate::runtime) owners: Vec<bool>,
}

/// One commit's per-node report: what the last frame sent, and the emptied map the next frame
/// fills. The pair swaps between frames, so a frame reuses the previous frame's allocations.
#[derive(Default)]
pub(in crate::runtime) struct Fired<V> {
    last: HashMap<NodeId, V>,
    spare: HashMap<NodeId, V>,
}

impl<V> Fired<V> {
    #[inline]
    pub(in crate::runtime) fn is_empty(&self) -> bool {
        self.last.is_empty()
    }

    /// The map the last frame filled, and an empty map to fill now.
    #[inline]
    pub(in crate::runtime) fn take(&mut self) -> (HashMap<NodeId, V>, HashMap<NodeId, V>) {
        let last = std::mem::take(&mut self.last);
        let mut next = std::mem::take(&mut self.spare);
        next.reserve(last.len());
        (last, next)
    }

    /// Keeps `fired` as what was sent, and `last`, emptied, for the next frame to fill.
    #[inline]
    pub(in crate::runtime) fn set(&mut self, fired: HashMap<NodeId, V>, mut last: HashMap<NodeId, V>) {
        self.last = fired;
        last.clear();
        self.spare = last;
    }

    #[inline]
    fn rest(&mut self) {
        crate::runtime::rest::shrink_map(&mut self.last, 32);
        crate::runtime::rest::shrink_map(&mut self.spare, 32);
    }
}

/// View commit, Taffy layout, memoization, virtual list windows and layout/visibility callback
/// tracking owned by [`RuntimeCore`]. Ordered hot-first under `#[repr(C)]` so per-frame flags
/// (`dirty`, `relayout`, `settle`) sit directly adjacent to [`FrameState`]'s `queue`/`live`.
#[repr(C)]
pub(crate) struct CommitState {
    pub(crate) dirty: bool,
    pub(in crate::runtime) relayout: bool,
    /// Every viewport change since the last commit came from the window's own resize
    /// animation (`step_viewport`), not the user or the system.
    viewport_stepped: bool,
    settle: PendingSettle,
    /// True when the commit in flight is for scroll/layout only (`self.state` wasn't mutated).
    state_unchanged: bool,
    /// Why this frame committed, as [`commit_why::CommitWhy`] bits, until the frame log takes them.
    commit_why: u16,
    /// Commit kind applied on this frame, drained by the trace writer (`"animate"`, `"unprompted"`, etc.).
    last_commit_kind: Option<&'static str>,
    pub(crate) commits: u64,
    /// Commits whose cause was not purely `CommitWhy::VIRTUAL` (the initial commit counts).
    pub(crate) non_virtual_commits: u64,
    commit_gen: u64,
    /// The [`crate::text::TextSystem::text_epoch`] that laid out the committed tree.
    pub(in crate::runtime) text_epoch: u64,
    /// The memo pass the current commit's first view build was. Memos none of its builds used
    /// go once it applies.
    memo_since: u64,
    /// The clock at the last commit.
    #[cfg(debug_assertions)]
    last_commit_clock: f64,
    /// The last view's `Cx::foreground` and `Cx::focus_ring`, for rows built after it and the
    /// rings painted until the next.
    pub(crate) defaults: cx::ViewDefaults,
    reuse: relayout::Reuse,
    pub(in crate::runtime) layout: LayoutEngine,
    layout_gauge: procwatch::Lease,
    pub(in crate::runtime) memo: crate::memo::MemoCache,
    apply_scratch: apply_scratch::ApplyScratch,
    pub(in crate::runtime) watch: crate::tooling::perf_warn::Watch,
    /// Opt-in tooling checks. None keeps release commits free of key traversal/allocation.
    key_warnings: Option<Vec<String>>,
    /// Bounded missing/duplicate/cyclic `OverlayTarget` diagnostics from the last commit.
    portal_warnings: portal::PortalWarnings,
    pub(crate) virtuals: HashMap<String, crate::el::virtual_list::VirtualList>,
    pub(crate) recent_virtuals: parked_virtuals::RecentVirtuals,
    pub(crate) virtual_items: virtual_items::VirtualItemsState,
    pub(in crate::runtime) retained: crate::memo::retained::RetainedRegistry,
    virtual_culled: HashSet<String>,
    /// Fresh view accessors for focused text fields omitted by virtualization.
    pub(in crate::runtime) virtual_inputs: HashMap<String, Box<InputSpec>>,
    /// Whether an index-built list still fills its overscan, and for how many frames.
    pub(in crate::runtime) virtual_fill: virtual_fill::Fill,
    pub(in crate::runtime) resize_proportions: measure::ResizeProportions,
    /// Keys the last view read with `Cx::layout` or `Cx::layout_size`, and what each resolved to.
    pub(in crate::runtime) layout_seen: layout_read::LayoutSeen,
    /// What the first commit's view read (`layout_seed`): the next launch's first view starts from it.
    pub(in crate::runtime) layout_first: Option<crate::LayoutSeed>,
    /// (Rect, display scale bits) last sent to each element's `El::on_layout`.
    layout_fired: Fired<([f32; 4], u32)>,
    /// (Rect, display scale bits) last sent to each element's `El::on_screen_layout`.
    screen_fired: Fired<([f32; 4], u32)>,
    /// (Drawn rect, laid-out rect, display scale bits) last sent to each element's `El::on_drawn_layout`.
    drawn_fired: Fired<([f32; 4], [f32; 4], u32)>,
    /// Whether each element with `El::on_visible` was last on screen.
    visible_fired: Fired<visible::VisibleState>,
    /// Owners of custom focus rings for [`RuntimeCore::forced_default_ring`], rebuilt per commit.
    pub(in crate::runtime) ring_owners: std::cell::RefCell<RingOwners>,
    /// Live (non-exiting, non-unmounted) elements whose `El::on_mount` has already fired.
    mounted_seen: HashSet<NodeId>,
    mounted_seen_spare: HashSet<NodeId>,
    /// Commit generation at which `mounted_seen` was last completely synchronized.
    mounted_gen: u64,
    /// Whether layout feedback may still cause a commit (see `layout_read`).
    feedback: layout_read::Feedback,
    /// Opt-in per-window panic recovery state (`App::recover_panics`).
    pub(crate) panic: panic_recovery::PanicRecovery,
}

impl CommitState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    pub(in crate::runtime) fn new() -> Self {
        static LAYOUT_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.layout");
        Self {
            layout: LayoutEngine::new(),
            layout_gauge: procwatch::Lease::empty(&LAYOUT_GAUGE),
            memo: Default::default(),
            memo_since: 0,
            apply_scratch: Default::default(),
            commits: 0,
            non_virtual_commits: 0,
            commit_gen: 0,
            text_epoch: 0,
            dirty: true,
            relayout: false,
            viewport_stepped: false,
            settle: PendingSettle::None,
            state_unchanged: false,
            reuse: Default::default(),
            commit_why: 0,
            last_commit_kind: None,
            watch: Default::default(),
            key_warnings: None,
            portal_warnings: Default::default(),
            defaults: Default::default(),
            virtuals: HashMap::default(), recent_virtuals: Default::default(),
            virtual_items: virtual_items::VirtualItemsState::default(),
            retained: crate::memo::retained::RetainedRegistry::default(),
            virtual_culled: HashSet::default(),
            virtual_inputs: HashMap::default(),
            virtual_fill: virtual_fill::Fill::default(),
            resize_proportions: measure::ResizeProportions::default(),
            layout_seen: Default::default(),
            layout_first: None,
            layout_fired: Fired::default(),
            screen_fired: Fired::default(),
            drawn_fired: Fired::default(),
            visible_fired: Fired::default(),
            ring_owners: std::cell::RefCell::default(),
            mounted_seen: HashSet::default(),
            mounted_seen_spare: HashSet::default(),
            mounted_gen: 0,
            feedback: Default::default(),
            panic: Default::default(),
            #[cfg(debug_assertions)]
            last_commit_clock: f64::NEG_INFINITY,
        }
    }

    #[inline]
    pub(in crate::runtime) fn is_viewport_stepped(&self) -> bool {
        self.viewport_stepped
    }

    #[inline]
    pub(in crate::runtime) fn set_viewport_stepped(&mut self, stepped: bool) {
        self.viewport_stepped = stepped;
    }

    #[inline]
    pub(in crate::runtime) fn is_settling(&self) -> bool {
        self.settle != PendingSettle::None
    }

    #[inline]
    pub(in crate::runtime) fn pending_settle(&self) -> PendingSettle {
        self.settle
    }

    #[inline]
    pub(in crate::runtime) fn request_settle(&mut self) {
        self.settle = PendingSettle::PinBottom;
    }

    #[inline]
    pub(in crate::runtime) fn request_reveal_settle(&mut self) {
        if self.settle == PendingSettle::None {
            self.settle = PendingSettle::KeepScroll;
        }
    }

    #[inline]
    pub(in crate::runtime) fn clear_settle(&mut self) {
        self.settle = PendingSettle::None;
    }

    #[inline]
    pub(in crate::runtime) fn set_state_unchanged(&mut self, unchanged: bool) {
        self.state_unchanged = unchanged;
    }

    #[inline]
    pub(crate) fn take_commit_why(&mut self) -> u16 {
        std::mem::take(&mut self.commit_why)
    }

    #[inline]
    pub(crate) fn clear_commit_why(&mut self) {
        self.commit_why = 0;
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn commit_why(&self) -> u16 {
        self.commit_why
    }

    #[inline]
    pub(in crate::runtime) fn commit_gen(&self) -> u64 {
        self.commit_gen
    }
    pub(in crate::runtime) fn note_commit_kind(&mut self, kind: &'static str) {
        self.last_commit_kind = Some(kind);
    }
    pub(crate) fn take_commit_kind(&mut self) -> Option<&'static str> {
        self.last_commit_kind.take()
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn set_commit_gen(&mut self, generation: u64) {
        self.commit_gen = generation;
    }

    #[inline]
    pub(in crate::runtime) fn note_revealed(&mut self) {
        self.apply_scratch.has_revealed = true;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::runtime) fn trim_unused(&mut self) {
        self.memo.trim_unused();
        self.retained.trim_unused();
        self.shrink_tables();
        self.sync_layout_gauge();
    }

    pub(in crate::runtime) fn rest(&mut self) {
        self.memo.rest();
        self.retained.rest();
        self.recent_virtuals.clear();
        self.shrink_tables();
        self.sync_layout_gauge();
    }

    /// Syncs `rune.runtime.layout` (exact on `trim_unused`/`rest`, commit-sampled otherwise).
    #[inline]
    pub(in crate::runtime) fn sync_layout_gauge(&mut self) {
        if procwatch::gauges_enabled() { self.layout_gauge.set(self.layout.storage_stats().total_retained_bytes); }
    }

    fn shrink_tables(&mut self) {
        use crate::runtime::rest::{shrink_map, shrink_set};
        self.apply_scratch.rest();
        // Asked through `Deref` first: rects shared with the last view's memo are copied only to
        // shrink them, never to find out whether they need it.
        if self.layout_seen.rects.capacity() > (self.layout_seen.rects.len().saturating_mul(2)).max(32) { shrink_map(&mut self.layout_seen.rects, 32); }
        let reads_cap = (self.layout_seen.reads.len().saturating_mul(2)).max(32);
        if self.layout_seen.reads.capacity() > reads_cap { self.layout_seen.reads.shrink_to(reads_cap); }
        self.layout_fired.rest();
        self.screen_fired.rest();
        self.drawn_fired.rest();
        self.visible_fired.rest();
        *self.ring_owners.get_mut() = RingOwners::default();
        shrink_set(&mut self.mounted_seen, 64);
        shrink_set(&mut self.mounted_seen_spare, 64);
        shrink_map(&mut self.virtuals, 16);
        self.virtual_items.rest();
        self.resize_proportions.rest();
        shrink_set(&mut self.virtual_culled, 16);
        shrink_map(&mut self.virtual_inputs, 16);
        self.portal_warnings.rest();
        let fit_cap = (self.reuse.above_fit_styles.len().saturating_mul(2)).max(16);
        if self.reuse.above_fit_styles.capacity() > fit_cap {
            self.reuse.above_fit_styles.shrink_to(fit_cap);
        }
    }

    #[cfg(debug_assertions)]
    #[inline]
    pub(in crate::runtime) fn last_commit_clock(&self) -> f64 {
        self.last_commit_clock
    }

    #[inline]
    pub(in crate::runtime) fn set_read_moved(&mut self, moved: bool) {
        self.reuse.read_moved = moved;
    }

    #[inline]
    pub(in crate::runtime) fn window_size_read(&self) -> bool {
        self.reuse.window_size_read
    }

    #[inline]
    pub(in crate::runtime) fn set_window_size_read(&mut self, read: bool) {
        self.reuse.window_size_read = read;
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn set_reuse_scale(&mut self, scale: f32) {
        self.reuse.scale = scale;
    }

    #[inline] pub(crate) fn clear_memo(&mut self) { self.memo.clear(); self.recent_virtuals.clear(); for v in self.virtuals.values_mut() { v.clear_heights_stamp(); } }
    #[inline] pub(in crate::runtime) fn memo_counts(&self) -> (u64, u64) { (self.memo.hits, self.memo.misses) }
    #[inline] pub(crate) fn memo_has_pixels(&self) -> bool { self.memo.has_pixels() }
    #[inline] pub(crate) fn evict_memo_prefix(&mut self, prefix: &str) { self.memo.evict_prefix(prefix); }
    #[cfg(test)] #[inline] pub(in crate::runtime) fn memo_builds(&self) -> usize { self.memo.builds }
    #[cfg(test)] #[inline] pub(crate) fn memo_len(&self) -> usize { self.memo.len() }
    #[cfg(test)] #[inline] pub(crate) fn memo_live_len(&self) -> usize { self.memo.live_len() }

    #[inline]
    pub(crate) fn enable_key_warnings(&mut self) {
        self.key_warnings = Some(Vec::new());
    }

    #[inline]
    pub(crate) fn key_warnings(&self) -> Option<&[String]> {
        self.key_warnings.as_deref()
    }

    #[inline]
    pub(crate) fn portal_warnings(&self) -> &[String] {
        self.portal_warnings.warnings()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn portal_relocation_scans(&self) -> u64 {
        self.portal_warnings.scans()
    }

    #[inline]
    pub(in crate::runtime) fn push_key_warning(&mut self, msg: impl FnOnce() -> String) {
        if let Some(warnings) = self.key_warnings.as_mut() {
            warnings.push(msg());
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn virtuals(&self) -> &HashMap<String, crate::el::virtual_list::VirtualList> {
        &self.virtuals
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn virtual_culled(&self) -> &HashSet<String> {
        &self.virtual_culled
    }

    #[inline]
    pub(in crate::runtime) fn layout_fired_empty(&self, screen: bool) -> bool {
        if screen { self.screen_fired.is_empty() } else { self.layout_fired.is_empty() }
    }

    /// What `on_layout` (or `on_screen_layout`) was last sent, and an empty map to fill with
    /// what it's sent now.
    #[inline]
    pub(in crate::runtime) fn take_layout_fired(&mut self, screen: bool) -> (HashMap<NodeId, ([f32; 4], u32)>, HashMap<NodeId, ([f32; 4], u32)>) {
        if screen { self.screen_fired.take() } else { self.layout_fired.take() }
    }

    /// Keeps `fired` as what was sent, and `last`, emptied, for the next frame to fill.
    #[inline]
    pub(in crate::runtime) fn set_layout_fired(&mut self, screen: bool, fired: HashMap<NodeId, ([f32; 4], u32)>, last: HashMap<NodeId, ([f32; 4], u32)>) {
        if screen { self.screen_fired.set(fired, last) } else { self.layout_fired.set(fired, last) }
    }

    #[inline]
    pub(in crate::runtime) fn drawn_fired_empty(&self) -> bool {
        self.drawn_fired.is_empty()
    }

    /// What `on_drawn_layout` was last sent, and an empty map to fill with what it's sent now.
    #[inline]
    pub(in crate::runtime) fn take_drawn_fired(&mut self) -> (HashMap<NodeId, ([f32; 4], [f32; 4], u32)>, HashMap<NodeId, ([f32; 4], [f32; 4], u32)>) {
        self.drawn_fired.take()
    }

    /// Keeps `fired` as what was sent, and `last`, emptied, for the next frame to fill.
    #[inline]
    pub(in crate::runtime) fn set_drawn_fired(&mut self, fired: HashMap<NodeId, ([f32; 4], [f32; 4], u32)>, last: HashMap<NodeId, ([f32; 4], [f32; 4], u32)>) {
        self.drawn_fired.set(fired, last)
    }

    #[inline]
    pub(in crate::runtime) fn visible_fired_empty(&self) -> bool {
        self.visible_fired.is_empty()
    }

    /// Whether each `on_visible` element was last on screen, and an empty map to fill now.
    #[inline]
    pub(in crate::runtime) fn take_visible_fired(&mut self) -> (HashMap<NodeId, visible::VisibleState>, HashMap<NodeId, visible::VisibleState>) {
        self.visible_fired.take()
    }

    /// Keeps `seen` as what was last on screen, and `last`, emptied, for the next frame to fill.
    #[inline]
    pub(in crate::runtime) fn set_visible_fired(&mut self, seen: HashMap<NodeId, visible::VisibleState>, last: HashMap<NodeId, visible::VisibleState>) {
        self.visible_fired.set(seen, last)
    }

    #[inline]
    pub(in crate::runtime) fn mounted_seen_empty(&self) -> bool {
        self.mounted_seen.is_empty()
    }

    #[inline]
    pub(in crate::runtime) fn is_mount_seen(&self, id: NodeId) -> bool {
        self.mounted_seen.contains(&id)
    }

    #[inline]
    pub(in crate::runtime) fn take_mounted_seen(&mut self) -> (HashSet<NodeId>, HashSet<NodeId>) {
        let prev = std::mem::take(&mut self.mounted_seen);
        let mut next = std::mem::take(&mut self.mounted_seen_spare);
        next.clear();
        next.reserve(prev.len());
        (prev, next)
    }

    #[inline]
    pub(in crate::runtime) fn set_mounted_seen(&mut self, seen: HashSet<NodeId>, mut prev: HashSet<NodeId>) {
        self.mounted_seen = seen;
        prev.clear();
        self.mounted_seen_spare = prev;
    }

    #[inline]
    pub(in crate::runtime) fn mounted_gen(&self) -> u64 {
        self.mounted_gen
    }

    #[inline]
    pub(in crate::runtime) fn set_mounted_gen(&mut self, generation: u64) {
        self.mounted_gen = generation;
    }

    #[inline]
    pub(in crate::runtime) fn feedback_open(&self) -> bool {
        self.feedback.open()
    }

    #[inline]
    pub(in crate::runtime) fn step_feedback(&mut self, event: layout_read::FeedbackEvent) {
        self.feedback = self.feedback.step(event);
    }

    /// Restores any nodes moved out of `old_nodes` and recycles `measured`'s buffers before a
    /// commit pass re-measures.
    pub(in crate::runtime) fn discard_measured(
        &mut self,
        old_nodes: &mut [Node],
        spare_nodes: &mut Vec<Node>,
        mut measured: Measured,
        retained_reason: crate::memo::retained::RetainedFallbackReason,
    ) {
        memo_reuse::restore_moved_nodes(old_nodes, &mut measured.nodes, &measured.memo_reused, &measured.taken_paths);
        measured.nodes.clear();
        *spare_nodes = measured.nodes;
        if let Some(mut pending) = measured.memo_flattened {
            pending.clear();
            self.memo.pending_scratch = pending;
        }
        measured.memo_reused.clear();
        self.memo.reused_scratch = measured.memo_reused;
        measured.taken_paths.clear();
        self.memo.taken_paths_scratch = measured.taken_paths;
        self.recent_virtuals.rollback_probes(&mut self.virtuals);
        self.virtual_items.clear_staged();
        self.retained.clear_staged();
        if measured.kind == relayout::CommitKind::Retained {
            self.retained.note_fallback(retained_reason);
        }
        self.layout = measured.layout;
    }
}

/// Measurement capabilities: text/layout caches and virtual geometry only. In particular this
/// type has no Scene, growth tracks, reveal tracks, draw instances, or mutable app state.
pub(super) struct Measurement<'a> {
    pub(super) app: &'a dyn ViewDriver,
    pub(super) a11y_active: bool,
    pub(super) a11y_view: Option<&'a mut Option<bool>>,
    pub(super) env: Env,
    pub(super) window_key: Option<Rc<str>>,
    pub(super) viewport: (f32, f32),
    pub(super) window_size: (f32, f32),
    pub(super) viewport_metrics: cx::viewport::ViewportMetrics,
    pub(super) content_sizing: crate::ContentSizing,
    pub(super) content_limits: crate::overlay::sizing::SizeLimits,
    pub(super) system_reduced_motion: bool,
    pub(super) pointer_locked: bool,
    pub(super) pointer_mode: crate::PointerMode,
    pub(super) titlebar_inset: f32,
    pub(super) chrome: crate::ChromeInsets,
    pub(super) safe_area: [f32; 4],
    pub(super) keyboard_inset: f32,
    pub(super) popup_fallback_open: Rc<std::cell::Cell<bool>>,
    pub(super) keymap: Rc<input::keymap::KeymapCxCell>,
    pub(super) edr_headroom: Rc<std::cell::Cell<crate::EdrHeadroom>>,
    pub(super) display_features: Option<Rc<[crate::DisplayFeature]>>,
    pub(super) maximized: bool,
    pub(super) full_screen: bool,
    pub(super) keep_awake: bool,
    pub(super) window_backdrop: crate::WindowBackdrop,
    pub(super) window_backdrop_supported: u8,
    pub(super) renderer_kind: crate::RendererKind,
    /// Caption buttons drawn over the view's root.
    pub(super) caption: Option<crate::titlebar::Caption>,
    /// Resolved dark/light polarity for default own-frame caption button symbols.
    pub(super) caption_dark: bool,
    /// Interior resize bands drawn over the view's root for Wayland `DecorationMode::Server`.
    pub(super) server_resize_edges: Option<crate::titlebar::linux::Sides>,
    pub(super) system_accent: crate::SystemAccent,
    pub(super) system_contrast: Option<crate::SystemContrast>,
    pub(super) system_increased_contrast: bool,
    pub(super) system_text_scale: f32,
    pub(super) system_reduced_transparency: bool,
    pub(super) system_scroll_bars: crate::platform::scroll_bars::SystemScrollBars,
    pub(super) system_languages: Option<Rc<[String]>>,
    pub(super) languages_gen: u64,
    pub(super) text_epoch: u64,
    pub(super) reduced_motion: bool,
    pub(super) time_scale: f32,
    /// The window's zoom, then the one the view asked for (`Cx::zoom`) once it returns.
    pub(super) zoom: f32,
    /// `Cx::foreground` and `Cx::focus_ring`: the last view's, then this one's once it returns.
    pub(super) defaults: cx::ViewDefaults,
    /// `Cx::set_titlebar` and `Cx::titlebar_height`, as the view sets them.
    pub(super) titlebar: crate::titlebar::TitlebarSet,
    pub(super) commits: u64,
    /// The last commit's nodes. A pass that commits drops the text layouts of the ones it keeps.
    pub(super) nodes: &'a mut [Node],
    pub(super) committing: bool,
    pub(super) spare_nodes: &'a mut Vec<Node>,
    pub(super) layout: &'a mut LayoutEngine,
    pub(super) node_index: &'a mut NodeIndex,
    pub(super) path_ids: &'a mut HashMap<types::NodePath, NodeId>,
    pub(super) memo: &'a mut crate::memo::MemoCache,
    pub(super) next_id: &'a mut u64,
    pub(super) scrolls: &'a mut HashMap<NodeId, ScrollState>,
    pub(super) scroll_requests: &'a scroll::requests::Requests,
    pub(super) resize_proportions: &'a mut measure::ResizeProportions,
    pub(super) touch_scroll: &'a mut Option<scroll_touch::TouchScroll>,
    pub(super) virtuals: &'a mut HashMap<String, crate::el::virtual_list::VirtualList>,
    pub(super) recent_virtuals: &'a mut parked_virtuals::RecentVirtuals,
    pub(super) virtual_items: &'a mut virtual_items::VirtualItemsState,
    pub(super) retained: &'a mut crate::memo::retained::RetainedRegistry,
    pub(super) virtual_culled: &'a mut HashSet<String>,
    pub(super) virtual_inputs: &'a mut HashMap<String, Box<InputSpec>>,
    pub(super) stats: &'a mut FrameStats,
    pub(super) key_warnings: &'a mut Option<Vec<String>>,
    pub(super) portal_warnings: Option<&'a mut portal::PortalWarnings>,
    /// The focused element's path, so an index-built row holding it is still built.
    pub(super) focused: Option<&'a str>,
    /// True when `self.state` was not mutated since the previous commit.
    pub(super) state_unchanged: bool,
    /// Which pass this is: the first, a retry after estimates left part of a viewport blank, or
    /// the forced full measurement that ends a runaway retry.
    pub(super) pass: measure::Pass,
    /// This commit is a live-only check's: virtual lists keep the rows they mount now.
    pub(super) hold_windows: bool,
    /// Windows picked for lists in a memo that `keeps_windows` then expanded, by list path.
    pub(super) windowed: HashMap<String, super::measure::Window>,
    /// Lists kept with their memo this pass, and which of their mounted rows mount quietly.
    pub(super) kept_lists: Vec<(String, Vec<bool>)>,
    pub(super) caret: Option<(String, [f32; 4])>,
    pub(super) caret_read: bool,
    pub(super) window_size_read: bool,
    pub(super) wm_state: crate::WindowManagerState,
    pub(super) wm_state_read: bool,
    pub(super) primary_pointer: cx::PrimaryPointer,
    pub(super) primary_pointer_read: bool,
    pub(super) edr_headroom_read: bool,
    pub(super) app_drag_pointer: Option<[f32; 2]>,
    pub(super) app_drag_read: u8,
    pub(super) layout_seen: layout_read::LayoutRects,
    pub(super) layout_reads: layout_read::LayoutReads,
    pub(super) released_layouts: &'a mut Vec<Option<(NodeId, crate::text::LayoutId)>>,
    pub(super) panic: &'a mut panic_recovery::PanicRecovery,
    pub(super) keyboard_cues: bool, pub(super) clock: f64, pub(super) live_clock: &'a Arc<()>,
}

/// Owned result of completed measurement. Scene mutation consumes this once; retries never
/// return it. Keeping this separate from El makes unmeasured views invalid commit inputs.
pub(super) struct Measured {
    pub(super) kind: relayout::CommitKind,
    pub(super) layout: LayoutEngine,
    pub(super) nodes: Vec<Node>,
    pub(super) reduced_motion: bool,
    pub(super) time_scale: f32,
    pub(super) zoom: f32,
    pub(super) defaults: cx::ViewDefaults,
    pub(super) titlebar: crate::titlebar::TitlebarSet,
    pub(super) caret_read: bool,
    pub(super) window_size_read: Option<bool>,
    pub(super) wm_state_read: Option<bool>,
    pub(super) primary_pointer_read: Option<bool>,
    pub(super) edr_headroom_read: Option<bool>,
    pub(super) app_drag_read: Option<AppDragCommitRead>,
    pub(super) layout_reads: layout_read::LayoutReads,
    pub(super) memo_flattened: Option<Vec<memo_reuse::PendingFlat>>,
    pub(super) memo_reused: Vec<memo_reuse::ReusedSpan>,
    pub(super) taken_paths: Vec<(u32, u32)>,
    /// The selection as the measure began, before reused `memo` subtrees left the last
    /// commit's nodes.
    pub(super) selection: Vec<layout_read::SelectedRange>,
    /// Authored styles of `anchored_fit` overlays whose max-size `fit_anchored` clamped in this
    /// pass, so a later `Relayout` restores them before re-fitting at the new viewport.
    pub(super) above_fit_styles: Vec<(usize, CompactStyle)>,
    /// Dirty [`RetainedRegion`](crate::RetainedRegion) builders executed when `kind == CommitKind::Retained`.
    pub(super) retained_rebuilt: u64,
    #[cfg(debug_assertions)]
    pub(super) retained_snapshots: Vec<(u64, Vec<String>)>,
}

impl RuntimeCore {
    pub(super) fn commit(&mut self, app: &mut dyn AppDriver, tx: &Tx) {
        let _commit_time = crate::frame::profile::Scope::new(crate::frame::profile::Phase::Commit);
        let _first_view = crate::tooling::perf_warn::launch::FirstView::start(self.commit.commits == 0);
        let budget = crate::tooling::perf_warn::budget::Commit::start();
        self.apply_playground(app);
        let _history = crate::memo::snapshot::enter();
        let global_commit = COMMITS.get() + 1;
        COMMITS.set(global_commit);
        self.host.companion.note_commit(global_commit);
        #[cfg(debug_assertions)]
        { self.commit.last_commit_clock = self.clock; }
        self.commit.memo_since = self.commit.memo.next_pass();
        if let Some(cold) = tx.cold().filter(|c| !c.scroll_releases.is_empty()) {
            self.release_stick_bottoms(&cold.scroll_releases);
        }
        for r in self.scroll.requests.reveals() {
            if r.at_end && let Some(&id) = self.tree.path_ids.get(r.viewport.as_str())
                && let Some(scroll) = self.scroll.scrolls.get_mut(&id)
            {
                scroll.pin();
            }
        }
        self.note_drawn_rows();
        self.capture_resize_proportions(tx);
        self.commit.apply_scratch.released_layouts.clear();
        self.prepare_keymap_cx();
        let mut measured = self.measure_commit(app, tx);
        // A new zoom lays the view out again at the scale and size it gives, in this commit.
        if self.apply_zoom(measured.zoom) {
            self.discard_measured_for(measured, crate::memo::retained::RetainedFallbackReason::EnvironmentChanged);
            measured = self.measure_commit(app, tx);
        }
        self.kbd.focus_before_commit = self.kbd.focus.owned();
        // Settle layout reads first so a field that mounts once a rect is known is in `nodes`.
        measured = self.settle_layout_reads(app, measured, tx);
        for _ in 0..4 {
            if !self.sync_requested_focus(app, &mut measured.nodes, measured.defaults.no_focus_rescue) { break; }
            self.discard_measured_for(measured, crate::memo::retained::RetainedFallbackReason::FocusOrIme);
            measured = self.measure(app, tx);
            measured = self.settle_layout_reads(app, measured, tx);
            if self.kbd.focus_request.is_none() { break; }
        }
        if measured.caret_read && self.caret_moved(Some(&measured.nodes)) {
            self.discard_measured_for(measured, crate::memo::retained::RetainedFallbackReason::FocusOrIme);
            measured = self.measure(app, tx);
            measured = self.settle_layout_reads(app, measured, tx);
        }
        self.finish_resize_proportions();
        let mut focus_follow_up = self.apply(app, measured, tx) | self.sync_keymap_after_commit();
        for _ in 0..2 {
            if !focus_follow_up { break; }
            let follow_tx = Tx { commit: Commit::Instant, ..Tx::default() };
            self.prepare_keymap_cx();
            let mut next_measured = self.measure_commit(app, &follow_tx);
            next_measured = self.settle_layout_reads(app, next_measured, &follow_tx);
            for _ in 0..4 {
                if !self.sync_requested_focus(app, &mut next_measured.nodes, next_measured.defaults.no_focus_rescue) { break; }
                self.discard_measured_for(next_measured, crate::memo::retained::RetainedFallbackReason::FocusOrIme);
                next_measured = self.measure(app, &follow_tx);
                next_measured = self.settle_layout_reads(app, next_measured, &follow_tx);
                if self.kbd.focus_request.is_none() { break; }
            }
            focus_follow_up = self.apply(app, next_measured, &follow_tx) | self.sync_keymap_after_commit();
        }
        self.resolve_caret_follow();
        self.scene.keep_flights(false);
        self.commit.memo.keep_since(self.commit.memo_since);
        if self.commit.commits <= 1 || self.commit.commits.is_multiple_of(16) { self.sync_arena_gauges(); }
        self.track_focused_rows();
        #[cfg(debug_assertions)]
        if COMMITS.get() % 16 == 1 { self.a11y_warn_nameless(); }
        self.prune_text_selection();
        self.flush_pending_panic_hook(app);
        budget.end(self.commit.watch.cause);
    }

    /// A frame's commit for `why` (`CommitWhy` bits).
    pub(in crate::runtime) fn commit_for(&mut self, app: &mut dyn AppDriver, tx: &Tx, why: u16) {
        self.commit.begin_watch(why);
        self.commit(app, tx);
        self.commit.end_watch();
    }

    /// Remounts virtual windows after a scroll request moved a viewport, without re-running
    /// `view` when nothing the view reads has changed since the last commit.
    pub(in crate::runtime) fn commit_virtual_scroll(&mut self, app: &mut dyn AppDriver, tx: &Tx) {
        self.commit.set_state_unchanged(!self.commit.dirty && !self.commit.relayout && self.commit.commits > 0);
        if self.settled && !tx.commit.lands() {
            let settled_tx = Tx { commit: tx.commit.merge(Commit::SettleKeepScroll), ..Tx::default() };
            self.commit_for(app, &settled_tx, CommitWhy::VIRTUAL);
        } else {
            self.commit_for(app, tx, CommitWhy::VIRTUAL);
        }
    }

    /// Restores any nodes moved out of `self.nodes` and recycles `measured`'s buffers before a
    /// commit pass re-measures.
    #[inline]
    pub(super) fn discard_measured(&mut self, measured: Measured) {
        self.discard_measured_for(measured, crate::memo::retained::RetainedFallbackReason::GlobalBlocked);
    }

    #[inline]
    pub(super) fn discard_measured_for(&mut self, measured: Measured, reason: crate::memo::retained::RetainedFallbackReason) {
        let was_retained = measured.kind == relayout::CommitKind::Retained;
        self.tree.nodes_changed();
        self.commit.discard_measured(&mut self.tree.nodes, &mut self.tree.spare_nodes, measured, reason);
        if was_retained {
            self.tree.node_index.rebuild(self.tree.nodes.len());
            for (i, n) in self.tree.nodes.iter().enumerate() {
                self.tree.node_index.insert(n.id, i);
            }
        }
    }
}

/// A horizontal scroll viewport's content without a width of its own, or one filling the
/// viewport (`w_full`), takes its natural one, unwrapped, and at least the viewport's (CSS
/// `width: max-content; min-width: 100%`). Any other width stays as set, narrower than the
/// viewport too. The content never shrinks. The viewport lays it out as a row, where taffy
/// measures a max-content main size unwrapped (a column measures its height wrapped at the
/// viewport's width). With vertical scrolling too it keeps its natural height instead of
/// stretching to the viewport's.
pub(super) fn unwrapped_width(style: &mut CompactStyle, vertical: bool) {
    let w = style.size().width;
    if w.is_auto() || w == Dimension::percent(1.0) {
        style.set_width(Dimension::max_content());
        if style.flex_basis() == Dimension::ZERO { style.set_flex_basis(auto()); }
        if style.min_size().width.is_auto() { style.set_min_width(percent(1.0)); }
    }
    style.set_flex_shrink(0.0);
    if vertical && style.align_self().is_none() { style.set_align_self(Some(AlignSelf::FLEX_START)); }
}
