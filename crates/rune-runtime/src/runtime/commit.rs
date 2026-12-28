//! View-to-scene commit orchestration (`Runtime::commit`, `Measurement`, `Measured`).
use super::*;

/// The window and system facts every [`Measurement`] reads the same way in a commit pass and in
/// a text-prepare pass: one list, so a field added to one can't drift from the other.
macro_rules! measurement {
    ($core:expr, { $($rest:tt)* }) => {
        Measurement {
            env: $core.env,
            window_key: $core.host.window_key.clone(),
            window_title: $core.host.window_title.current(),
            current_url: $core.host.current_url.clone(),
            current_url_gen: $core.host.current_url_gen.clone(),
            system_reduced_motion: $core.host.system_reduced_motion,
            natural_scrolling: $core.host.natural_scrolling,
            double_click_interval: $core.double_click_interval,
            pointer_locked: $core.pointer_locked(),
            window_focused: $core.host.window_focused == Some(true),
            pointer_mode: $core.pointer_mode(),
            // The window's controls are in its points; the view's are over the zoom.
            titlebar_inset: $core.host.titlebar_inset / $core.host.zoom.k,
            chrome: $core.host.titlebar.insets.zoomed($core.host.zoom.k),
            safe_area: $core.safe_area(),
            keyboard_inset: $core.keyboard_inset(), keyboard_inset_target: $core.keyboard_inset_target(), keyboard_inset_read: false, keyboard_cues: $core.kbd.access_keys.show_cues(),
            popup_fallback_open: $core.host.popup_fallback_open.clone(),
            keymap: $core.kbd.keymap.cx_cell(),
            edr_headroom: $core.host.edr_headroom.clone(),
            shader_statuses: $core.host.shader_statuses.clone(),
            network_status: $core.host.network_status.clone(), input_source: $core.host.input_source.clone(), input_source_gen: $core.host.input_source_gen.clone(), shortcuts_inhibit_status: $core.host.shortcuts_inhibit_status.clone(), blur_allowed: $core.host.blur_allowed.clone(), system_screen_reader: $core.host.system_screen_reader_cell.clone(),
            clock_generation: {
                $core.host.wall_now_ns.set($core.frame.wall_now_ns($core.clock));
                $core.host.clock_generation.clone()
            },
            wall_now_ns: $core.host.wall_now_ns.clone(),
            display_features: $core.host.display_features.clone(),
            maximized: $core.host.maximized,
            full_screen: $core.host.full_screen,
            has_native_menubar: $core.host.has_native_menubar,
            app_menu_title: $core.host.app_menu_title.clone(),
            keep_awake: $core.host.keep_awake,
            system_chrome: $core.host.system_chrome_cell.clone(),
            window_backdrop: $core.host.window_backdrop,
            window_backdrop_supported: $core.host.window_backdrop_supported,
            native_view_under_supported: $core.host.native_view_under_supported,
            renderer_kind: $core.host.renderer_kind,
            render_tier: $core.host.render_tier,
            gpu_adapter_info: $core.host.gpu_adapter_info.clone(),
            caption: $core.host.titlebar.caption,
            caption_dark: $core.caption_dark(),
            server_resize_edges: $core.host.titlebar.server_resize_edges,
            system_accent: $core.host.system_accent,
            system_contrast: $core.host.system_contrast,
            system_increased_contrast: $core.host.system_increased_contrast,
            system_text_scale: $core.host.system_text_scale,
            large_content_viewer_enabled: $core.host.large_content_viewer_enabled,
            system_reduced_transparency: $core.host.system_reduced_transparency,
            system_bold_text: $core.host.system_bold_text,
            system_button_shapes: $core.host.system_button_shapes,
            system_differentiate_without_color: $core.host.system_differentiate_without_color,
            system_invert_colors: $core.host.system_invert_colors,
            system_scroll_bars: $core.host.scroll_bars.state,
            system_languages: $core.host.system_languages.clone(),
            system_hour_cycle: $core.host.system_hour_cycle,
            languages_gen: $core.host.languages_gen,
            text_epoch: $core.text.text_epoch(),
            reduced_motion: $core.reduced_motion,
            time_scale: $core.time_scale,
            zoom: $core.host.zoom.k,
            defaults: $core.commit.defaults.clone(),
            titlebar: $core.titlebar_set(),
            commits: $core.commit.commits,
            clock: $core.clock, live_clock: &$core.frame.live_clock, splice_undo: None, windowed_pass: false, parked_scroll_seed: None, no_above_or_span_y: false, rehydrated_layout: false,
            $($rest)*
        }
    };
}
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod prepare;
#[doc(hidden)] pub mod apply;
#[doc(hidden)] pub mod apply_scratch;
#[doc(hidden)] pub mod compact;
#[doc(hidden)] pub mod device;
#[cfg(any(feature = "eager-scroll-cull", test, feature = "test-helpers"))]
#[doc(hidden)] pub mod eager_scroll_cull;
#[cfg(not(any(feature = "eager-scroll-cull", test, feature = "test-helpers")))]
#[path = "commit/eager_scroll_cull/stub.rs"]
#[doc(hidden)] pub mod eager_scroll_cull;
#[doc(hidden)] pub mod fired;
#[doc(hidden)] pub use fired::ArmedUnmount;
#[doc(hidden)] pub mod measurement;
#[doc(hidden)] pub mod flatten;
#[doc(hidden)] pub mod inline;
#[cfg(debug_assertions)]
#[doc(hidden)] pub mod layout_diagnostics;
#[doc(hidden)] pub mod measure;
#[doc(hidden)] pub mod memo_reuse;
#[cfg(any(feature = "virtual-list", test, feature = "test-helpers"))]
#[doc(hidden)] pub mod parked_virtuals;
#[cfg(not(any(feature = "virtual-list", test, feature = "test-helpers")))]
#[path = "commit/parked_virtuals/stub.rs"]
#[doc(hidden)] pub mod parked_virtuals;
#[doc(hidden)] pub mod path;
#[doc(hidden)] pub mod portal;
#[doc(hidden)] pub mod prune;
#[doc(hidden)] pub mod live_size;
#[doc(hidden)] pub mod relayout;
#[cfg(any(feature = "virtual-list", test, feature = "test-helpers"))]
#[doc(hidden)] pub mod remount;
#[cfg(not(any(feature = "virtual-list", test, feature = "test-helpers")))]
#[path = "commit/remount/stub.rs"]
#[doc(hidden)] pub mod remount;
#[doc(hidden)] pub mod retained;
#[doc(hidden)] pub mod text_layout;
#[doc(hidden)] pub mod watch;
#[doc(hidden)] pub mod why;

#[doc(hidden)] pub use measurement::{AppDragCommitRead, PendingSettle, RingOwners};

/// View commit, Taffy layout, memoization, virtual list windows and layout/visibility callback
/// tracking owned by [`RuntimeCore`]. Ordered hot-first under `#[repr(C)]` so per-frame flags
/// (`dirty`, `relayout`, `settle`) sit directly adjacent to [`FrameState`]'s `queue`/`live`.
#[repr(C)]
#[doc(hidden)] pub struct CommitState {
    #[doc(hidden)] pub dirty: bool,
    #[doc(hidden)] pub relayout: bool,
    /// Every viewport change since the last commit came from the window's own resize
    /// animation (`step_viewport`), not the user or the system.
    viewport_stepped: bool,
    #[doc(hidden)] pub settle: PendingSettle,
    /// True when the commit in flight is for scroll/layout only (`self.state` wasn't mutated).
    state_unchanged: bool,
    #[doc(hidden)] pub state_dirty: bool,
    /// Why this frame committed, as [`commit_why::CommitWhy`] bits, until the frame log takes them.
    commit_why: u16,
    /// Accumulated [`CommitWhy`] bits since the last desktop accessibility sync. Kept separate from
    /// `commit_why` so `frame-profile` drains never erase the cause before `a11y_turn`.
    a11y_commit_why: u16,
    #[doc(hidden)] pub row_source_untrusted: bool,
    /// Commit kind applied on this frame, drained by the trace writer (`"animate"`, `"unprompted"`, etc.).
    last_commit_kind: Option<&'static str>,
    #[doc(hidden)] pub commits: u64,
    /// Commits whose cause was not purely `CommitWhy::VIRTUAL` (the initial commit counts).
    #[doc(hidden)] pub non_virtual_commits: u64,
    /// Committing measure passes that ran the app's root `view()`.
    view_commits: u64,
    #[doc(hidden)] pub commit_gen: u64,
    /// The [`crate::text::TextSystem::text_epoch`] that laid out the committed tree.
    #[doc(hidden)] pub text_epoch: u64,
    /// The `text_epoch` for which `follow_font_families` last requested a frame.
    #[doc(hidden)] pub asked_text_epoch: u64,
    /// The memo pass the current commit's first view build was. Memos none of its builds used
    /// go once it applies.
    memo_since: u64,
    /// The clock at the last commit.
    #[cfg(debug_assertions)]
    last_commit_clock: f64,
    /// The last view's `Cx::foreground` and `Cx::focus_ring`, for rows built after it and the
    /// rings painted until the next.
    #[doc(hidden)] pub defaults: cx::ViewDefaults,
    #[doc(hidden)] pub reuse: relayout::Reuse,
    #[doc(hidden)] pub layout: LayoutEngine,
    #[doc(hidden)] pub eager_scroll_cull: eager_scroll_cull::EagerScrollCullState,
    gauges: parked_virtuals::CommitGauges,
    #[doc(hidden)] pub memo: crate::memo::MemoCache,
    #[doc(hidden)] pub memo_reuse: memo_reuse::MemoReuseCache,
    #[doc(hidden)] pub a11y_reused: memo_reuse::A11yDeltaTracker,
    #[doc(hidden)] pub apply_scratch: apply_scratch::ApplyScratch,
    #[doc(hidden)] pub watch: crate::runtime::tooling_hooks::CommitWatch,
    /// Per-runtime sibling key diagnostics (duplicate keys, opt-in `--tree` warnings, strict mode).
    #[doc(hidden)] pub key_diagnostics: crate::input::key_diagnostics::KeyDiagnostics,
    /// Bounded missing/duplicate/cyclic `OverlayTarget` diagnostics from the last commit.
    #[doc(hidden)] pub portal_warnings: portal::PortalWarnings,
    #[doc(hidden)] pub virtuals: HashMap<String, crate::el::virtual_list::VirtualList>,
    #[doc(hidden)] pub recent_virtuals: parked_virtuals::RecentVirtuals,
    #[doc(hidden)] pub virtual_items: virtual_items::VirtualItemsState,
    #[doc(hidden)] pub retained: crate::memo::retained::RetainedRegistry,
    #[doc(hidden)] pub virtual_culled: HashSet<String>,
    /// Fresh view accessors for focused text fields omitted by virtualization.
    #[doc(hidden)] pub virtual_inputs: HashMap<String, Box<InputSpec>>,
    /// Fresh view handlers for a focused non-input control omitted by virtualization.
    #[doc(hidden)] pub virtual_focus: Option<Box<crate::runtime::input::focus::virtual_focus::VirtualFocus>>,
    /// Pre-commit snapshot of `virtual_focus` for focus-loss callbacks; cleared before `commit` returns.
    #[doc(hidden)] pub prev_virtual_focus: Option<Box<crate::runtime::input::focus::virtual_focus::VirtualFocus>>,
    /// Whether an index-built list still fills its overscan, and for how many frames.
    #[doc(hidden)] pub virtual_fill: virtual_fill::Fill,
    #[doc(hidden)] pub resize_proportions: measure::ResizeProportions,
    /// Keys the last view read with `Cx::layout` or `Cx::layout_size`, and what each resolved to.
    #[doc(hidden)] pub layout_seen: layout_read::LayoutSeen,
    /// What the first commit's view read (`layout_seed`): the next launch's first view starts from it.
    #[doc(hidden)] pub layout_first: Option<crate::LayoutSeed>,
    /// (Rect, display scale bits) last sent to each element's `El::on_layout`.
    layout_fired: Fired<([f32; 4], u32)>,
    /// (Rect, display scale bits) last sent to each element's `El::on_screen_layout`.
    screen_fired: Fired<([f32; 4], u32)>,
    /// (Drawn rect, laid-out rect, display scale bits) last sent to each element's `El::on_drawn_layout`.
    drawn_fired: Fired<([f32; 4], [f32; 4], u32)>,
    /// Whether each element with `El::on_visible` was last on screen.
    visible_fired: Fired<visible::VisibleState>,
    /// Latest `(path, on_visible)` for each element last reported on screen, so removing it (or
    /// starting its exit) still delivers `false`.
    pub(crate) visible_on: HashMap<NodeId, (types::NodePath, crate::el::WindowFocusFn)>,
    /// Owners of custom focus rings for [`RuntimeCore::forced_default_ring`], rebuilt per commit.
    #[doc(hidden)] pub ring_owners: std::cell::RefCell<RingOwners>,
    /// Live (non-exiting, non-unmounted) elements whose `El::on_mount` has already fired.
    mounted_seen: HashSet<NodeId>,
    mounted_seen_spare: HashSet<NodeId>,
    /// Live (non-exiting, non-unmounted) elements armed with an `El::on_unmount` handler.
    unmount_armed: Fired<ArmedUnmount>,
    /// FIFO queue of triggered `El::on_unmount` callbacks awaiting delivery in `deliver_mounts`.
    pending_unmounts: Vec<ArmedUnmount>,
    /// Commit generation at which `mounted_seen` and `unmount_armed` were last synchronized.
    mounted_gen: u64,
    /// Whether layout feedback may still cause a commit (see `layout_read`).
    feedback: layout_read::Feedback,
    /// Opt-in per-window panic recovery state (`App::recover_panics`).
    #[doc(hidden)] pub panic: panic_recovery::PanicRecovery,
    /// When true, each committing root `view()` records its `Tracked` / `Selector` reads into
    /// `view_reads` so shared-state web islands skip unrelated mutations automatically.
    #[doc(hidden)] pub record_view_reads: bool,
    /// `Tracked` / `Selector` reads recorded during the last committing root `view()` rebuild.
    #[doc(hidden)] pub view_reads: Option<crate::memo::Reads>,
    /// Reusable scratch layout engine for non-committing `Measurement` passes (`content_height`,
    /// `measure_content`), cleared when returned and dropped on trim, rest, hide, or pressure.
    #[doc(hidden)] pub spare_layout: Option<LayoutEngine>,
    /// Reusable scratch `TreeState` for non-committing `Measurement` passes; dropped on trim, rest, or pressure.
    #[doc(hidden)] pub spare_tree: Option<Box<types::TreeState>>,
    /// Reusable per-commit slot delta lists for in-place commit passes.
    #[doc(hidden)] pub delta_scratch: types::CommitDelta,
    /// Reusable per-commit rollback undo journal for in-place commit passes.
    #[doc(hidden)] pub undo_scratch: types::CommitUndo,
}

impl CommitState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            layout: LayoutEngine::new(),
            eager_scroll_cull: eager_scroll_cull::EagerScrollCullState::default(),
            gauges: parked_virtuals::CommitGauges::new(),
            memo: Default::default(),
            memo_reuse: Default::default(),
            a11y_reused: Default::default(),
            memo_since: 0,
            apply_scratch: Default::default(),
            commits: 0,
            non_virtual_commits: 0,
            view_commits: 0,
            commit_gen: 0,
            text_epoch: 0,
            asked_text_epoch: 0,
            dirty: true,
            relayout: false,
            viewport_stepped: false,
            settle: PendingSettle::None,
            state_unchanged: false, state_dirty: false,
            reuse: Default::default(),
            commit_why: 0,
            a11y_commit_why: 0, row_source_untrusted: false,
            last_commit_kind: None,
            watch: Default::default(),
            key_diagnostics: Default::default(),
            portal_warnings: Default::default(),
            defaults: Default::default(),
            virtuals: HashMap::default(), recent_virtuals: Default::default(),
            virtual_items: virtual_items::VirtualItemsState::default(),
            retained: crate::memo::retained::RetainedRegistry::default(),
            virtual_culled: HashSet::default(),
            virtual_inputs: HashMap::default(),
            virtual_focus: None,
            prev_virtual_focus: None,
            virtual_fill: virtual_fill::Fill::default(),
            resize_proportions: measure::ResizeProportions::default(),
            layout_seen: Default::default(),
            layout_first: None,
            layout_fired: Fired::default(),
            screen_fired: Fired::default(),
            drawn_fired: Fired::default(),
            visible_fired: Fired::default(),
            visible_on: HashMap::default(),
            ring_owners: std::cell::RefCell::default(),
            mounted_seen: HashSet::default(),
            mounted_seen_spare: HashSet::default(),
            unmount_armed: Fired::default(),
            pending_unmounts: Vec::new(),
            mounted_gen: 0,
            feedback: Default::default(),
            panic: Default::default(),
            record_view_reads: false,
            view_reads: None,
            spare_layout: None,
            spare_tree: None,
            delta_scratch: types::CommitDelta::default(),
            undo_scratch: types::CommitUndo::default(),
            #[cfg(debug_assertions)]
            last_commit_clock: f64::NEG_INFINITY,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn is_viewport_stepped(&self) -> bool {
        self.viewport_stepped
    }

    #[inline]
    #[doc(hidden)] pub fn set_viewport_stepped(&mut self, stepped: bool) {
        self.viewport_stepped = stepped;
    }

    #[inline]
    #[doc(hidden)] pub fn is_settling(&self) -> bool {
        self.settle != PendingSettle::None
    }

    #[inline]
    #[doc(hidden)] pub fn pending_settle(&self) -> PendingSettle {
        self.settle
    }

    #[inline]
    #[doc(hidden)] pub fn request_settle(&mut self) {
        self.settle = PendingSettle::PinBottom;
    }

    #[inline]
    #[doc(hidden)] pub fn request_reveal_settle(&mut self) {
        if self.settle == PendingSettle::None {
            self.settle = PendingSettle::KeepScroll;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear_settle(&mut self) { self.settle = PendingSettle::None; self.state_dirty = false; self.row_source_untrusted = false; }
    #[inline]
    #[doc(hidden)] pub fn note_state_mutated(&mut self) { self.state_dirty = true; self.row_source_untrusted = true; }
    #[inline]
    #[doc(hidden)] pub fn note_retained_state_mutated(&mut self) { self.row_source_untrusted = true; }

    #[inline]
    #[doc(hidden)] pub fn set_state_unchanged(&mut self, unchanged: bool) {
        self.state_unchanged = unchanged;
    }

    #[inline]
    #[doc(hidden)] pub fn commit_gen(&self) -> u64 {
        self.commit_gen
    }
    #[doc(hidden)] pub fn note_commit_kind(&mut self, kind: &'static str) {
        self.last_commit_kind = Some(kind);
    }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] #[doc(hidden)] pub fn take_commit_kind(&mut self) -> Option<&'static str> {
        self.last_commit_kind.take()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn set_commit_gen(&mut self, generation: u64) {
        self.commit_gen = generation;
    }

    #[inline]
    #[doc(hidden)] pub fn note_revealed(&mut self) {
        self.apply_scratch.has_revealed = true;
        self.apply_scratch.prev_summary.invalidate();
    }

    #[doc(hidden)] pub fn trim_unused(&mut self, now_s: f64, tree: &mut types::TreeState, scene: &mut rune_motion::Scene) {
        self.flush_dead_built_ids(tree, scene);
        let expired = self.memo.trim_unused(now_s);
        self.memo_reuse.trim_unused(now_s, &self.memo, expired, Some(&mut self.layout), Some(tree), Some(scene));
        self.retained.trim_unused();
        self.recent_virtuals.trim_unused(now_s);
        self.layout_seen.trim_unused(now_s);
        self.layout.trim_in_place(false);
        self.panic.trim_boundaries(Some(now_s));
        self.shrink_tables();
        self.sync_layout_gauge();
    }

    /// Immediately flushes cold memos, parked subtrees, and parked `recent_virtuals` tables
    /// after closing a heavy view (`Tx::request_cold_trim`), keeping all currently mounted memos,
    /// virtual lists, and layout state intact.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn trim_after_view_close(&mut self, tree: &mut types::TreeState, scene: &mut rune_motion::Scene) {
        self.flush_dead_built_ids(tree, scene);
        let flushed = self.memo.flush_cold_after_view_close();
        self.memo_reuse.rest(&self.memo, flushed, Some(&mut self.layout), Some(tree), Some(scene));
        self.retained.trim_unused();
        self.recent_virtuals.clear();
        self.layout_seen.flush_cold();
        self.layout.trim_in_place(false);
        self.panic.trim_boundaries(None);
        self.shrink_tables();
        self.sync_layout_gauge();
    }

    #[doc(hidden)] pub fn rest(&mut self, tree: &mut types::TreeState, scene: &mut rune_motion::Scene) {
        self.flush_dead_built_ids(tree, scene);
        let flushed = self.memo.rest();
        self.memo_reuse.rest(&self.memo, flushed, Some(&mut self.layout), Some(tree), Some(scene));
        self.a11y_reused.rest();
        self.retained.rest();
        self.recent_virtuals.clear();
        for v in self.virtuals.values_mut() {
            v.rest();
        }
        self.layout_seen.flush_cold();
        self.layout.trim_in_place(true);
        self.panic.trim_boundaries(None);
        self.shrink_tables();
        self.sync_layout_gauge();
    }

    /// Estimated retained CPU heap bytes across Taffy layout storage, apply scratch, and
    /// layout-read tables.
    #[inline]
    fn layout_estimated_bytes(&self) -> usize {
        self.layout
            .storage_stats()
            .total_retained_bytes
            .saturating_add(self.spare_layout.as_ref().map_or(0, |s| s.storage_stats().total_retained_bytes))
            .saturating_add(self.spare_tree.as_deref().map_or(0, |t| size_of::<types::TreeState>().saturating_add(t.retained_bytes_with_memo(None))))
            .saturating_add(self.delta_scratch.heap_bytes())
            .saturating_add(self.undo_scratch.heap_bytes())
            .saturating_add(self.apply_scratch.estimated_bytes())
            .saturating_add(self.layout_seen.estimated_bytes())
            .saturating_add(self.a11y_reused.heap_bytes())
            .saturating_add(self.eager_scroll_cull.estimated_bytes())
    }

    /// Estimated retained CPU heap bytes across layout arenas and mounted/parked virtual lists.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn layout_and_virtuals_bytes(&self) -> usize {
        self.layout_estimated_bytes().saturating_add(
            parked_virtuals::virtuals_estimated_bytes(
                &self.virtuals,
                &self.recent_virtuals,
                &self.virtual_culled,
                &self.virtual_inputs,
            ),
        )
    }

    /// Syncs `rune.runtime.layout` and `rune.runtime.virtuals` (exact on `trim_unused`/`rest`, commit-sampled otherwise).
    #[inline]
    #[doc(hidden)] pub fn sync_layout_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauges.set_layout(self.layout_estimated_bytes());
        }
        self.sync_virtuals_gauge();
    }

    /// Syncs `rune.runtime.virtuals` across mounted and parked virtual-list tables.
    #[inline]
    #[doc(hidden)] pub fn sync_virtuals_gauge(&mut self) {
        if procwatch::gauges_enabled() { self.gauges.set_virtuals(parked_virtuals::virtuals_estimated_bytes(&self.virtuals, &self.recent_virtuals, &self.virtual_culled, &self.virtual_inputs)); }
    }

    /// Syncs `rune.runtime.scene` from `rune_motion::Scene::estimated_bytes`.
    #[inline]
    #[doc(hidden)] pub fn sync_scene_gauge(&mut self, scene: &Scene) {
        if procwatch::gauges_enabled() { self.gauges.set_scene(scene.estimated_bytes()); }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn virtuals_gauge_bytes(&self) -> usize { self.gauges.virtuals_bytes() }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn scene_gauge_bytes(&self) -> usize { self.gauges.scene_bytes() }

    fn shrink_tables(&mut self) {
        use crate::runtime::rest::{shrink_map, shrink_set, shrink_vec};
        self.spare_layout = None;
        self.spare_tree = None;
        self.delta_scratch.trim();
        self.undo_scratch.trim();
        self.apply_scratch.rest();
        self.eager_scroll_cull.shrink();
        self.layout_seen.shrink_tables();
        self.layout_fired.rest();
        self.screen_fired.rest();
        self.drawn_fired.rest();
        self.visible_fired.rest();
        shrink_map(&mut self.visible_on, 16);
        *self.ring_owners.get_mut() = RingOwners::default();
        shrink_set(&mut self.mounted_seen, 64);
        shrink_set(&mut self.mounted_seen_spare, 64);
        self.unmount_armed.rest();
        shrink_vec(&mut self.pending_unmounts, 16);
        shrink_map(&mut self.virtuals, 16);
        self.virtual_items.rest();
        self.resize_proportions.rest();
        shrink_set(&mut self.virtual_culled, 16);
        shrink_map(&mut self.virtual_inputs, 16);
        self.prev_virtual_focus = None;
        self.key_diagnostics.rest();
        self.portal_warnings.rest();
        let fit_cap = (self.reuse.above_fit_styles.len().saturating_mul(2)).max(16);
        if self.reuse.above_fit_styles.capacity() > fit_cap {
            self.reuse.above_fit_styles.shrink_to(fit_cap);
        }
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn last_commit_clock(&self) -> f64 {
        self.last_commit_clock
    }

    #[inline]
    #[doc(hidden)] pub fn set_read_moved(&mut self, moved: bool) {
        self.reuse.read_moved = moved;
    }

    #[inline]
    #[doc(hidden)] pub fn window_size_read(&self) -> cx::WindowSizeRead {
        self.reuse.window_size_read.merge(self.retained.window_size_read())
    }

    #[inline]
    #[doc(hidden)] pub fn set_window_size_read(&mut self, read: cx::WindowSizeRead) {
        self.reuse.window_size_read = read;
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn set_reuse_scale(&mut self, scale: f32) {
        self.reuse.scale = scale;
    }

    #[inline]
    fn flush_dead_built_ids(&mut self, tree: &mut types::TreeState, scene: &mut rune_motion::Scene) {
        if !self.memo.dead_built_ids().is_empty() {
            self.memo_reuse.evict_built_ids(self.memo.dead_built_ids(), Some(&mut self.layout), Some(tree), Some(scene));
            self.memo.clear_dead_built_ids();
        }
    }
    #[inline]
    fn keep_memo_since(&mut self, since: u64, now_s: f64, tree: &mut types::TreeState, scene: &mut rune_motion::Scene) {
        self.flush_dead_built_ids(tree, scene);
        self.recent_virtuals.flush_dropped_rows(&self.virtuals, &mut self.memo);
        if self.memo.keep_since(since, now_s) { self.memo_reuse.prune_against(&self.memo, Some(&mut self.layout), Some(tree), Some(scene)); }
        self.memo_reuse.sync_tables_gauge();
    }
    #[inline]
    #[doc(hidden)] pub fn clear_memo(&mut self, tree: &mut types::TreeState, scene: &mut rune_motion::Scene) {
        self.memo.clear();
        self.memo_reuse.clear(Some(&mut self.layout), Some(tree), Some(scene));
        self.recent_virtuals.clear();
        self.layout_seen.flush_cold();
        for v in self.virtuals.values_mut() {
            v.clear_heights_stamp();
        }
        self.sync_layout_gauge();
    }
    #[inline] #[doc(hidden)] pub fn memo_counts(&self) -> (u64, u64) { (self.memo.hits, self.memo.misses) }
    #[inline] #[doc(hidden)] pub fn memo_has_pixels(&self) -> bool { self.memo.has_pixels() || self.memo_reuse.has_pixels() }
    #[inline] #[doc(hidden)] pub fn evict_memo_prefix(&mut self, prefix: &str, tree: &mut types::TreeState, scene: &mut rune_motion::Scene) {
        self.flush_dead_built_ids(tree, scene);
        if self.memo.evict_prefix(prefix) { self.memo_reuse.prune_after_prefix_evict(&self.memo, Some(&mut self.layout), Some(tree), Some(scene)); }
    }
    #[cfg(any(test, feature = "test-helpers"))] #[inline] #[doc(hidden)] pub fn memo_builds(&self) -> usize { self.memo.builds }
    #[cfg(any(test, feature = "test-helpers"))] #[inline] #[doc(hidden)] pub fn memo_len(&self) -> usize { self.memo.len() }
    #[cfg(any(test, feature = "test-helpers"))] #[inline] #[doc(hidden)] pub fn memo_live_len(&self) -> usize { self.memo.live_len() }

    #[inline] #[doc(hidden)] pub fn enable_key_warnings(&mut self) { self.key_diagnostics.enable_warnings(); }
    #[inline] #[doc(hidden)] pub fn key_warnings(&self) -> Option<&[String]> { self.key_diagnostics.warnings() }
    #[inline] #[doc(hidden)] pub fn duplicate_keys(&self) -> &[crate::input::key_diagnostics::DuplicateKey] { self.key_diagnostics.duplicate_keys() }
    #[inline] #[doc(hidden)] pub fn take_duplicate_keys(&mut self) -> Vec<crate::input::key_diagnostics::DuplicateKey> { self.key_diagnostics.take_duplicate_keys() }
    #[inline] #[doc(hidden)] pub fn set_strict_keys(&mut self, strict: Option<bool>) { self.key_diagnostics.set_strict(strict); }
    #[inline] #[doc(hidden)] pub fn is_strict_keys(&self) -> bool { self.key_diagnostics.is_strict() }
    #[inline] #[doc(hidden)] pub fn portal_warnings(&self) -> &[String] { self.portal_warnings.warnings() }
    #[cfg(any(test, feature = "test-helpers"))] #[inline] #[doc(hidden)] pub fn portal_relocation_scans(&self) -> u64 { self.portal_warnings.scans() }
    #[inline] #[doc(hidden)] pub fn push_key_warning(&mut self, msg: impl FnOnce() -> String) { self.key_diagnostics.push_warning(msg); }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn virtuals(&self) -> &HashMap<String, crate::el::virtual_list::VirtualList> {
        &self.virtuals
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn virtual_culled(&self) -> &HashSet<String> {
        &self.virtual_culled
    }

    #[inline]
    #[doc(hidden)] pub fn feedback_open(&self) -> bool {
        self.feedback.open()
    }

    #[inline]
    #[doc(hidden)] pub fn step_feedback(&mut self, event: layout_read::FeedbackEvent) {
        self.feedback = self.feedback.step(event);
    }
}

#[doc(hidden)] pub use measure::Measured;
#[doc(hidden)] pub use measurement::{Measurement, ParkedScrollSeed};
use fired::Fired;

impl RuntimeCore {
    #[doc(hidden)] pub fn commit(&mut self, app: &mut dyn AppDriver, tx: &Tx) {
        struct StagedDropsGuard<'a>(&'a mut RuntimeCore);
        impl Drop for StagedDropsGuard<'_> {
            #[inline]
            fn drop(&mut self) { self.0.commit.recent_virtuals.clear_staged_drops(); self.0.kbd.pending_nav_key = false; }
        }
        let mut guard = StagedDropsGuard(self);
        guard.0.commit_inner(app, tx);
    }

    fn commit_inner(&mut self, app: &mut dyn AppDriver, tx: &Tx) {
        let _commit_time = crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Commit);
        let _first_view = crate::runtime::tooling_hooks::FirstView::start(self.commit.commits == 0);
        let budget = crate::runtime::tooling_hooks::BudgetCommit::start();
        self.apply_playground(app);
        let _history = crate::memo::snapshot::enter();
        let global_commit = COMMITS.get() + 1;
        COMMITS.set(global_commit);
        self.host.companion.note_commit(global_commit);
        #[cfg(debug_assertions)]
        { self.commit.last_commit_clock = self.clock; }
        self.commit.memo_since = self.commit.memo.next_pass();
        self.commit.recent_virtuals.clear_staged_drops();
        if let Some(cold) = tx.cold().filter(|c| !c.scroll_releases.is_empty()) {
            self.release_stick_bottoms(&cold.scroll_releases);
        }
        for r in self.scroll.requests.reveals() {
            if r.at_end && let Some(&id) = self.tree.path_ids.get(r.viewport.as_str())
                && self.scroll.requests.glide_reveal_viewport() != Some(id) && let Some(scroll) = self.scroll.scrolls.get_mut(&id)
            {
                scroll.pin();
            }
        }
        self.track_focused_rows();
        self.commit.prev_virtual_focus = self.commit.virtual_focus.clone();
        self.note_drawn_rows();
        self.capture_resize_proportions(tx); self.capture_reflow_caret(tx);
        self.commit.apply_scratch.released_layouts.clear(); self.commit.apply_scratch.departing_glides.clear();
        self.edit.selectable.unfroze_dirty = false;
        self.prepare_keymap_cx();
        let mut measured = self.measure_commit(app, tx);
        // A new zoom lays the view out again at the scale and size it gives, in this commit.
        // Mark the commit as a relayout so layout springs snap immediately to the new
        // `window / zoom` space (matching a window resize), without affecting commits where
        // zoom did not change.
        let zoom_tx;
        let tx = if self.apply_zoom(measured.zoom) {
            self.discard_measured_for(measured, crate::memo::retained::RetainedFallbackReason::EnvironmentChanged);
            let mut ztx = tx.clone();
            ztx.relayout = true;
            zoom_tx = ztx;
            measured = self.measure_commit(app, &zoom_tx);
            &zoom_tx
        } else {
            tx
        };
        match (self.kbd.focus.path(), self.kbd.focus_before_commit.as_mut()) {
            (Some(path), Some(buf)) => {
                if buf.as_str() != path {
                    buf.clear();
                    buf.push_str(path);
                }
            }
            (Some(path), None) => self.kbd.focus_before_commit = Some(path.to_owned()),
            (None, _) => self.kbd.focus_before_commit = None,
        }
        // Settle layout reads first so a field that mounts once a rect is known is in `nodes`.
        measured = self.settle_reads_and_focus(app, measured, tx);
        let caret_changed = if measured.caret_read {
            if measured.owns_layout { std::mem::swap(&mut self.commit.layout, &mut measured.layout); }
            let r = self.caret_moved_in_tree();
            if measured.owns_layout { std::mem::swap(&mut self.commit.layout, &mut measured.layout); }
            r
        } else {
            false
        };
        if caret_changed {
            self.discard_measured_for(measured, crate::memo::retained::RetainedFallbackReason::FocusOrIme);
            measured = self.measure(app, tx);
            measured = self.settle_layout_reads(app, measured, tx);
        }
        self.finish_resize_proportions();
        let mut focus_follow_up = self.apply(app, measured, tx) | self.sync_keymap_after_commit();
        let mut pruned = false;
        for _ in 0..2 {
            if !focus_follow_up {
                self.prune_text_selection();
                pruned = true;
                if !self.take_unfroze_dirty() { break; }
            }
            let follow_tx = if focus_follow_up {
                Tx { commit: Commit::Instant, preserve_scroll_slack: true, ..Tx::default() }
            } else {
                Tx { preserve_scroll_slack: true, ..Tx::default() }
            };
            self.edit.selectable.unfroze_dirty = false;
            self.prepare_keymap_cx();
            self.track_focused_rows();
            self.commit.prev_virtual_focus = self.commit.virtual_focus.clone();
            let next_measured = self.measure_commit(app, &follow_tx);
            let next_measured = self.settle_reads_and_focus(app, next_measured, &follow_tx);
            focus_follow_up = self.apply(app, next_measured, &follow_tx) | self.sync_keymap_after_commit();
            pruned = false;
        }
        self.resolve_caret_follow();
        self.scene.keep_flights(false);
        let cold_now_s = self.memo_cold_clock();
        self.commit.keep_memo_since(self.commit.memo_since, cold_now_s, &mut self.tree, &mut self.scene);
        self.commit.recent_virtuals.stamp_pending(cold_now_s);
        self.commit.layout_seen.stamp_pending_cold(cold_now_s);
        self.compact_layout_and_tree(compact::CompactMode::TrimAfterCommit);
        self.track_focused_rows();
        if self.commit.commits <= 1 || self.commit.commits.is_multiple_of(16) {
            self.sync_arena_gauges();
            self.commit.sync_scene_gauge(&self.scene);
            if self.commit.commits > 1 { crate::el::pool::trim_pool_to_live_hint(self.tree.live_len()); }
        }
        #[cfg(debug_assertions)]
        if COMMITS.get() % 16 == 1 { self.a11y_warn_nameless(); }
        if !pruned { self.prune_text_selection(); }
        self.commit.prev_virtual_focus = None;
        self.flush_pending_panic_hook(app);
        budget.end(self.commit.watch.cause, self.window_key());
    }

    /// Settles `measured`'s layout reads, then re-measures (up to 4 times) while a requested
    /// focus moves into a node the last pass hadn't mounted or a focus callback mutates state
    /// or redirects focus.
    fn settle_reads_and_focus(&mut self, app: &mut dyn AppDriver, measured: Measured, tx: &Tx) -> Measured {
        let mut measured = self.settle_layout_reads(app, measured, tx);
        for pass in 0..4 {
            if measured.owns_layout { std::mem::swap(&mut self.commit.layout, &mut measured.layout); }
            let changed = self.sync_requested_focus(app, &measured.undo, &measured.delta, measured.defaults.no_focus_rescue, pass > 0);
            if measured.owns_layout { std::mem::swap(&mut self.commit.layout, &mut measured.layout); }
            if !changed {
                if self.kbd.focus_request.is_some() {
                    continue;
                }
                break;
            }
            self.discard_measured_for(measured, crate::memo::retained::RetainedFallbackReason::FocusOrIme);
            if self.commit.virtual_focus.is_some() {
                self.commit.prev_virtual_focus = self.commit.virtual_focus.clone();
            }
            measured = self.measure(app, tx);
            measured = self.settle_layout_reads(app, measured, tx);
        }
        measured
    }

    /// A frame's commit for `why` (`CommitWhy` bits).
    #[doc(hidden)] pub fn commit_for(&mut self, app: &mut dyn AppDriver, tx: &Tx, why: u16) {
        self.carry_interaction(); self.commit.begin_watch(why);
        self.commit(app, tx);
        self.commit.end_watch();
    }

    /// Remounts virtual windows after a scroll request moved a viewport, without re-running
    /// `view` when nothing the view reads has changed since the last commit.
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn commit_virtual_scroll_impl(&mut self, app: &mut dyn AppDriver, tx: &Tx) {
        self.commit.set_state_unchanged(!self.commit.dirty && !self.commit.state_dirty && !self.commit.relayout && self.commit.commits > 0);
        if self.settled && !tx.commit.lands() {
            let settled_tx = Tx { commit: tx.commit.merge(Commit::SettleKeepScroll), ..Tx::default() };
            self.commit_for(app, &settled_tx, CommitWhy::VIRTUAL);
        } else if tx.preserve_scroll_slack {
            self.commit_for(app, tx, CommitWhy::VIRTUAL);
        } else {
            let mut virtual_tx = tx.clone();
            virtual_tx.preserve_scroll_slack = true;
            self.commit_for(app, &virtual_tx, CommitWhy::VIRTUAL);
        }
    }

    /// Bumps `tree.nodes_gen` for an in-place measurement or retry restore while keeping
    /// `a11y_reused`, `paint.keep`, and `prev_summary` chained across the logically unchanged
    /// `tree` storage.
    #[inline]
    #[doc(hidden)] pub fn advance_measure_nodes_gen(&mut self) {
        let before_gen = self.tree.nodes_gen();
        self.tree.nodes_changed();
        let after_gen = self.tree.nodes_gen(); self.tree.on_identity_nodes_gen(before_gen, after_gen);
        self.commit.a11y_reused.on_identity_gen(before_gen, after_gen);
        crate::runtime::hooks::paint::on_identity_nodes_gen(&mut self.paint, before_gen, after_gen);
        if self.commit.apply_scratch.prev_summary.matches(
            before_gen, self.tree.present_count(), self.tree.live_len(), self.tree.slot_cap(), self.tree.storage_ptr(),
        ) {
            self.commit.advance_summary_gen(after_gen, false);
        }
    }
}
