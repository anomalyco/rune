//! [`Measurement`]: what a view build and its layout pass may read and write, borrowed from
//! [`RuntimeCore`] for one measure pass.
use super::*;

/// Drag-read state captured during a view build (`Cx::is_app_dragging` / `Cx::active_app_drag`).
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct AppDragCommitRead {
    #[doc(hidden)] pub mask: u8,
    #[doc(hidden)] pub drag: Option<(crate::AppDragId, Option<[f32; 2]>)>,
}

/// Whether the next commit lands running motion, and whether it also re-pins scrolled-up
/// `stick_bottom` viewports.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum PendingSettle {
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
#[doc(hidden)] pub struct RingOwners {
    /// Commit, node generation, count and buffer: what the table's indices describe. A paint
    /// frame bumps neither, so a 120 Hz scroll or animation never rebuilds it.
    #[doc(hidden)] pub stamp: Option<(u64, u64, usize, usize)>,
    #[doc(hidden)] pub owners: Vec<bool>,
}

/// Measurement-local anchored scroll target recorded by a single admitted parked virtual-list
/// probe this pass, consulted read-only by Pass-1 `measure_virtuals` before `apply` inserts
/// `ScrollState` and `scroll_to_offsets` lands the jump (never mutating live `scrolls`).
#[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub struct ParkedScrollSeed {
    #[doc(hidden)] pub scroll_path: Box<str>,
    #[doc(hidden)] pub list_path: Box<str>,
    #[doc(hidden)] pub raw_to: f64,
    #[doc(hidden)] pub top: f64,
}

/// Backing [`types::TreeState`] operated on by a [`Measurement`] pass: borrowed directly from
/// [`RuntimeCore::tree`] for committing passes (mutated in place with [`types::CommitUndo`]),
/// or an isolated reusable scratch tree for non-committing probes.
#[doc(hidden)] pub enum MeasureTree<'a> {
    Borrowed(&'a mut types::TreeState),
    Owned(Box<types::TreeState>),
}

impl MeasureTree<'_> {
    /// Unwraps the owned scratch tree for non-committing probes, returning `None` when borrowed.
    #[inline]
    #[doc(hidden)] pub fn into_owned(self) -> Option<Box<types::TreeState>> {
        match self {
            Self::Borrowed(_) => None,
            Self::Owned(tree) => Some(tree),
        }
    }
}

impl std::ops::Deref for MeasureTree<'_> {
    type Target = types::TreeState;

    #[inline]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(tree) => tree,
            Self::Owned(tree) => tree,
        }
    }
}

impl std::ops::DerefMut for MeasureTree<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Borrowed(tree) => tree,
            Self::Owned(tree) => tree,
        }
    }
}

/// Which `LayoutEngine` commit phase an in-flight [`Measured`] result still holds open so
/// [`CommitState::discard_measured`] can abort it cleanly if the pass is rejected before `apply`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum LayoutCommitPhase {
    #[default]
    None,
    Full,
    Partial,
}

/// Measurement capabilities: text/layout caches and virtual geometry only. In particular this
/// type has no Scene, growth tracks, reveal tracks, draw instances, or mutable app state.
#[doc(hidden)] pub struct Measurement<'a> {
    #[doc(hidden)] pub app: &'a dyn ViewDriver,
    #[doc(hidden)] pub a11y_active: bool,
    #[doc(hidden)] pub selection_active: bool,
    #[doc(hidden)] pub eager_scroll_cull_disabled: bool,
    #[doc(hidden)] pub prev_eager_culls: &'a [eager_scroll_cull::EagerCullViewport],
    #[doc(hidden)] pub eager_scroll_culls: Option<Vec<eager_scroll_cull::EagerCullViewport>>,
    /// True on `Relayout` passes whose validated `prev_summary` proves `nodes` contains no `above`
    /// overlay or `span_y_of` node, letting deferred-span placement skip `Box<NodeExtra>` reads.
    #[doc(hidden)] pub no_above_or_span_y: bool,
    #[doc(hidden)] pub a11y_view: Option<&'a mut Option<bool>>,
    #[doc(hidden)] pub view_reads: Option<&'a mut Option<crate::memo::Reads>>,
    #[doc(hidden)] pub env: Env,
    #[doc(hidden)] pub window_key: Option<Rc<str>>,
    #[doc(hidden)] pub window_title: Option<&'a str>,
    #[doc(hidden)] pub current_url: Option<Rc<str>>,
    #[doc(hidden)] pub current_url_gen: Rc<std::cell::Cell<u64>>,
    #[doc(hidden)] pub viewport: (f32, f32),
    #[doc(hidden)] pub window_size: (f32, f32),
    #[doc(hidden)] pub viewport_metrics: cx::viewport::ViewportMetrics,
    #[doc(hidden)] pub content_sizing: crate::ContentSizing,
    #[doc(hidden)] pub content_limits: crate::overlay::sizing::SizeLimits,
    #[doc(hidden)] pub system_reduced_motion: bool,
    #[doc(hidden)] pub natural_scrolling: Option<bool>,
    #[doc(hidden)] pub double_click_interval: f64,
    #[doc(hidden)] pub pointer_locked: bool,
    #[doc(hidden)] pub window_focused: bool,
    #[doc(hidden)] pub pointer_mode: crate::PointerMode,
    #[doc(hidden)] pub titlebar_inset: f32,
    #[doc(hidden)] pub chrome: crate::ChromeInsets,
    #[doc(hidden)] pub safe_area: [f32; 4],
    #[doc(hidden)] pub keyboard_inset: f32,
    #[doc(hidden)] pub keyboard_inset_target: f32,
    #[doc(hidden)] pub keyboard_inset_read: bool,
    #[doc(hidden)] pub popup_fallback_open: Rc<std::cell::Cell<bool>>,
    #[doc(hidden)] pub keymap: Rc<input::keymap::KeymapCxCell>,
    #[doc(hidden)] pub edr_headroom: Rc<std::cell::Cell<crate::EdrHeadroom>>,
    #[doc(hidden)] pub shader_statuses: cx::shader_status::ShaderStatusCell,
    #[doc(hidden)] pub network_status: Rc<std::cell::Cell<crate::NetworkStatus>>,
    #[doc(hidden)] pub input_source: Rc<crate::InputSource>,
    #[doc(hidden)] pub input_source_gen: Rc<std::cell::Cell<u64>>,
    #[doc(hidden)] pub shortcuts_inhibit_status: Rc<std::cell::Cell<crate::ShortcutsInhibitStatus>>,
    #[doc(hidden)] pub blur_allowed: Rc<std::cell::Cell<bool>>,
    #[doc(hidden)] pub system_screen_reader: Rc<std::cell::Cell<bool>>,
    #[doc(hidden)] pub clock_generation: Rc<std::cell::Cell<u64>>,
    #[doc(hidden)] pub wall_now_ns: Rc<std::cell::Cell<i128>>,
    #[doc(hidden)] pub display_features: Option<Rc<[crate::DisplayFeature]>>,
    #[doc(hidden)] pub maximized: bool,
    #[doc(hidden)] pub full_screen: bool,
    #[doc(hidden)] pub has_native_menubar: bool,
    #[doc(hidden)] pub app_menu_title: Option<Rc<str>>,
    #[doc(hidden)] pub keep_awake: bool,
    #[doc(hidden)] pub system_chrome: Rc<std::cell::Cell<crate::SystemChrome>>,
    #[doc(hidden)] pub window_backdrop: crate::WindowBackdrop,
    #[doc(hidden)] pub window_backdrop_supported: u8,
    #[doc(hidden)] pub native_view_under_supported: bool,
    #[doc(hidden)] pub renderer_kind: crate::RendererKind,
    #[doc(hidden)] pub render_tier: Option<crate::RenderTier>,
    #[doc(hidden)] pub gpu_adapter_info: Option<std::sync::Arc<rune_core::AdapterInfo>>,
    /// Caption buttons drawn over the view's root.
    #[doc(hidden)] pub caption: Option<crate::titlebar::Caption>,
    /// Resolved dark/light polarity for default own-frame caption button symbols.
    #[doc(hidden)] pub caption_dark: bool,
    /// Interior resize bands drawn over the view's root for Wayland `DecorationMode::Server`.
    #[doc(hidden)] pub server_resize_edges: Option<crate::titlebar::linux::Sides>,
    #[doc(hidden)] pub system_accent: crate::SystemAccent,
    #[doc(hidden)] pub system_contrast: Option<crate::SystemContrast>,
    #[doc(hidden)] pub system_increased_contrast: bool,
    #[doc(hidden)] pub system_text_scale: f32,
    #[doc(hidden)] pub large_content_viewer_enabled: bool,
    #[doc(hidden)] pub system_reduced_transparency: bool,
    #[doc(hidden)] pub system_bold_text: bool,
    #[doc(hidden)] pub system_button_shapes: bool,
    #[doc(hidden)] pub system_differentiate_without_color: bool,
    #[doc(hidden)] pub system_invert_colors: bool,
    #[doc(hidden)] pub system_scroll_bars: crate::platform::scroll_bars::SystemScrollBars,
    #[doc(hidden)] pub system_languages: Option<Rc<[String]>>,
    #[doc(hidden)] pub system_hour_cycle: Option<crate::HourCycle>,
    #[doc(hidden)] pub languages_gen: u64,
    #[doc(hidden)] pub text_epoch: u64,
    #[doc(hidden)] pub reduced_motion: bool,
    #[doc(hidden)] pub time_scale: f32,
    /// The window's zoom, then the one the view asked for (`Cx::zoom`) once it returns.
    #[doc(hidden)] pub zoom: f32,
    /// `Cx::foreground` and `Cx::focus_ring`: the last view's, then this one's once it returns.
    #[doc(hidden)] pub defaults: cx::ViewDefaults,
    /// `Cx::set_titlebar` and `Cx::titlebar_height`, as the view sets them.
    #[doc(hidden)] pub titlebar: crate::titlebar::TitlebarSet,
    #[doc(hidden)] pub commits: u64,
    /// The tree measured in place (`Borrowed` for committing passes, `Owned` for probes).
    #[doc(hidden)] pub tree: MeasureTree<'a>,
    #[doc(hidden)] pub delta: types::CommitDelta,
    #[doc(hidden)] pub undo: types::CommitUndo,
    #[doc(hidden)] pub committing: bool,
    /// True when `take_or_alloc_layout` rehydrated an empty `LayoutEngine` (after `release_hidden`)
    /// to match `self.tree`'s existing stable slots; aborts restore an empty `LayoutEngine`.
    #[doc(hidden)] pub rehydrated_layout: bool,
    #[doc(hidden)] pub layout: &'a mut LayoutEngine,
    #[doc(hidden)] pub spare_layout: &'a mut Option<LayoutEngine>,
    #[doc(hidden)] pub memo: &'a mut crate::memo::MemoCache,
    #[doc(hidden)] pub memo_reuse: &'a mut memo_reuse::MemoReuseCache,
    #[doc(hidden)] pub scrolls: &'a mut HashMap<NodeId, ScrollState>,
    #[doc(hidden)] pub scroll_requests: &'a scroll::requests::Requests,
    #[doc(hidden)] pub resize_proportions: &'a mut measure::ResizeProportions,
    #[doc(hidden)] pub touch_scroll: &'a mut Option<scroll_touch::TouchScroll>,
    #[doc(hidden)] pub virtuals: &'a mut HashMap<String, crate::el::virtual_list::VirtualList>,
    #[doc(hidden)] pub recent_virtuals: &'a mut parked_virtuals::RecentVirtuals,
    #[doc(hidden)] pub virtual_items: &'a mut virtual_items::VirtualItemsState,
    #[doc(hidden)] pub retained: &'a mut crate::memo::retained::RetainedRegistry,
    #[doc(hidden)] pub virtual_culled: &'a mut HashSet<String>,
    #[doc(hidden)] pub virtual_inputs: &'a mut HashMap<String, Box<InputSpec>>,
    #[doc(hidden)] pub virtual_focus: &'a mut Option<Box<crate::runtime::input::focus::virtual_focus::VirtualFocus>>,
    #[doc(hidden)] pub stats: &'a mut FrameStats,
    #[doc(hidden)] pub key_diagnostics: &'a mut crate::input::key_diagnostics::KeyDiagnostics,
    #[doc(hidden)] pub portal_warnings: Option<&'a mut portal::PortalWarnings>,
    /// The focused element's path, so an index-built row holding it is still built.
    #[doc(hidden)] pub focused: Option<&'a str>,
    /// True when `self.state` was not mutated since the previous commit.
    #[doc(hidden)] pub state_unchanged: bool,
    /// Which pass this is: the first, a retry after estimates left part of a viewport blank, or
    /// the forced full measurement that ends a runaway retry.
    #[doc(hidden)] pub pass: measure::Pass,
    /// This commit is a live-only check's: virtual lists keep the rows they mount now.
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub hold_windows: bool,
    /// True while `virtual_fill` is waiting out `IDLE_FILL_DELAY` before hydrating an offscreen
    /// overscan tail beyond the immediate `0.5` vp band.
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub idle_fill_waiting: bool,
    /// Windows picked for lists in a memo that `keeps_windows` then expanded, by list path.
    #[doc(hidden)] pub windowed: HashMap<String, measure::Window>,
    /// Lists kept with their memo this pass, and which of their mounted rows mount quietly.
    #[doc(hidden)] pub kept_lists: Vec<(String, Vec<bool>)>,
    /// Read-only Pass-1 scroll coverage seed from at most one parked anchored probe this pass.
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub parked_scroll_seed: Option<Box<ParkedScrollSeed>>,
    /// Active rollback journal for `RetainedRegion` splices and non-committing probes.
    #[doc(hidden)] pub splice_undo: Option<retained::VirtualSpliceCheckpoint>,
    /// True once `window_tree_axis` visits a subtree containing a virtual list this pass.
    #[doc(hidden)] pub windowed_pass: bool,
    #[doc(hidden)] pub caret: Option<(String, [f32; 4])>,
    #[doc(hidden)] pub caret_read: bool,
    #[doc(hidden)] pub window_size_read: cx::WindowSizeRead,
    #[doc(hidden)] pub wm_state: crate::WindowManagerState,
    #[doc(hidden)] pub wm_state_read: bool,
    #[doc(hidden)] pub window_focused_read: bool,
    #[doc(hidden)] pub primary_pointer: cx::PrimaryPointer,
    #[doc(hidden)] pub primary_pointer_read: bool,
    #[doc(hidden)] pub edr_headroom_read: bool,
    #[doc(hidden)] pub shader_status_reads: Vec<u64>,
    pub(super) shader_reads_epoch: std::cell::Cell<Option<measure::scratch::ScratchEpoch>>,
    #[doc(hidden)] pub network_status_read: bool,
    #[doc(hidden)] pub input_source_read: bool,
    #[doc(hidden)] pub shortcuts_inhibit_status_read: bool,
    #[doc(hidden)] pub blur_allowed_read: bool,
    #[doc(hidden)] pub system_screen_reader_read: bool,
    #[doc(hidden)] pub clock_generation_read: bool,
    #[doc(hidden)] pub view_wall_wake: Option<i128>,
    #[doc(hidden)] pub app_drag_pointer: Option<[f32; 2]>,
    #[doc(hidden)] pub app_drag_read: u8,
    /// `Rc`-shared snapshot of the last commit's read layout rects, anchor placements, and
    /// selection boxes (cloning bumps reference counts only; `MeasureMode::Light` reuses a
    /// thread-local empty snapshot with zero heap allocations).
    #[doc(hidden)] pub layout_seen: layout_read::LayoutRects,
    #[doc(hidden)] pub layout_reads: layout_read::LayoutReads,
    #[doc(hidden)] pub released_layouts: &'a mut Vec<(usize, NodeId, apply_scratch::ReleasedLayoutId)>,
    #[doc(hidden)] pub departing_glides: &'a mut crate::runtime::motion::tracks::DepartingGlides,
    #[doc(hidden)] pub panic: &'a mut panic_recovery::PanicRecovery,
    #[doc(hidden)] pub frozen_texts: Option<&'a selectable::freeze::FrozenMap>,
    #[doc(hidden)] pub reflow_widths: Option<&'a HashMap<NodeId, tracks::ReflowState>>,
    #[doc(hidden)] pub motion: Option<&'a tracks::MotionState>,
    #[doc(hidden)] pub keyboard_cues: bool,
    #[doc(hidden)] pub clock: f64,
    #[doc(hidden)] pub live_clock: &'a Arc<()>,
}

impl Measurement<'_> {
    /// Runs `f` inside a memo/tracked read-recording scope when root `view_reads` recording is
    /// enabled for this committing pass, storing the captured reads into `CommitState::view_reads`.
    #[inline]
    #[doc(hidden)] pub fn with_view_reads<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if self.view_reads.is_some() {
            let (out, reads) = crate::memo::recording(|| f(self));
            if let Some(slot) = self.view_reads.as_deref_mut() {
                *slot = Some(reads);
            }
            out
        } else {
            f(self)
        }
    }

    /// Clears recorded root `view_reads` (used when falling back to a panic recovery view so
    /// subsequent updates never skip recovery rebuilds).
    #[inline]
    #[doc(hidden)] pub fn clear_view_reads(&mut self) {
        if let Some(slot) = self.view_reads.as_deref_mut() {
            *slot = None;
        }
    }

    /// Restores `memo` from an ended scope and evicts any runtime reuse spans whose `Built::id`
    /// was superseded during that scope.
    #[inline]
    #[doc(hidden)] pub fn restore_memo(&mut self, mut memo: crate::memo::MemoCache) {
        if !self.committing {
            return;
        }
        if !memo.dead_built_ids().is_empty() {
            self.memo_reuse.evict_built_ids(memo.dead_built_ids(), Some(&mut *self.layout), Some(&mut *self.tree), None);
            memo.clear_dead_built_ids();
        }
        *self.memo = memo;
    }

    /// Moves the live layout engine out for committing passes, or reuses (clearing and reserving)
    /// `spare_layout` for non-committing passes so repeated `content_height` / `measure_content`
    /// probes avoid allocating a fresh `LayoutEngine` on every call.
    #[inline]
    pub(super) fn take_or_alloc_layout(&mut self) -> LayoutEngine {
        if self.committing {
            let mut taffy = std::mem::replace(self.layout, LayoutEngine::with_capacity(0));
            if taffy.slot_len() == 0 && !self.tree.is_empty() {
                self.rehydrate_layout_from_tree(&mut taffy);
            }
            return taffy;
        }
        let cap = self.tree.slot_cap().max(32);
        match self.spare_layout.take() {
            Some(mut spare) => {
                spare.clear();
                spare.reserve(cap);
                spare
            }
            None => LayoutEngine::with_capacity(cap),
        }
    }

    #[cold]
    #[inline(never)]
    fn rehydrate_layout_from_tree(&mut self, taffy: &mut LayoutEngine) {
        debug_assert_eq!(self.tree.parked_count(), 0);
        let slot_cap = self.tree.slot_cap();
        let tree = &*self.tree;
        taffy.rehydrate_slots(slot_cap, |s| {
            if !tree.is_alive(s) {
                rune_layout::RehydrateSlot::Free
            } else {
                let n = tree.node(s);
                debug_assert_eq!(n.taffy, SlotId(s as u32));
                if n.geom_flags.is_exiting() {
                    rune_layout::RehydrateSlot::Exiting(n.id.0)
                } else {
                    rune_layout::RehydrateSlot::Mounted(n.id.0)
                }
            }
        });
        self.rehydrated_layout = true;
    }

    /// Removes unvisited slots staged by `taffy.stage_unvisited_retire()` (detaching any exiting
    /// direct children first so `debug_verify_topo` sees no dead parent), marks `topo` synced,
    /// and applies quiet-mount flags for memo-kept virtual lists.
    pub(super) fn retire_unvisited_and_kept(&mut self, taffy: &LayoutEngine) {
        for &slot in taffy.staged_retire_slots() {
            let s = slot.0 as usize;
            if !self.tree.is_present(s) {
                continue;
            }
            if self.tree.has_exiting() {
                let mut cur = self.tree.first_child(s);
                while let Some(c) = cur {
                    let next = self.tree.next_sibling(c);
                    if self.tree.is_exiting(c) {
                        self.tree.detach_slot(c, &mut self.undo, &mut self.delta);
                        self.tree.record_node_mutation(c, &mut self.undo, None);
                        self.tree.node_mut(c).set_parent(None);
                    }
                    cur = next;
                }
            }
            self.tree.remove_slot(s, &mut self.undo, &mut self.delta);
        }
        self.tree.mark_topo_synced();
        let mut kept_children = rune_core::SmallVec::<types::NodeSlot, 16>::new();
        for (path, quiet) in self.kept_lists.drain(..) {
            let Some(list) = self.tree.index_of_path(&path).or_else(|| self.tree.find_present_slot(|n| n.path == path)) else {
                continue;
            };
            kept_children.clear();
            for c in self.tree.children(list) {
                if self.tree.is_present(c) {
                    kept_children.push(c);
                }
            }
            for (c, q) in kept_children.iter().copied().zip(quiet) {
                if self.tree.node(c).virtual_mount() != q {
                    self.tree.record_node_mutation(c, &mut self.undo, Some(&mut self.delta));
                    self.tree.node_mut(c).set_virtual_mount(q);
                }
            }
        }
    }

    /// Returns a layout engine taken by [`Self::take_or_alloc_layout`] after an aborted retry pass,
    /// clearing it before stashing in `spare_layout` so no stale styles or slots stay retained.
    #[inline]
    pub(super) fn return_layout(&mut self, mut taffy: LayoutEngine) {
        if self.committing {
            *self.layout = taffy;
        } else {
            taffy.clear();
            *self.spare_layout = Some(taffy);
        }
    }
}

impl Measurement<'_> {
    /// Returns transient virtual-windowing staging buffers to `MemoReuseCache`.
    #[inline]
    pub(crate) fn recycle_windowed_scratch(&mut self) {
        self.memo_reuse.recycle_windowed(
            std::mem::take(&mut self.windowed),
            std::mem::take(&mut self.kept_lists),
        );
    }

    /// Returns `shader_status_reads` using its recorded checkout epoch and clears the epoch.
    #[inline]
    pub(crate) fn recycle_shader_reads_scratch(&mut self) {
        if let Some(ep) = self.shader_reads_epoch.take() {
            measure::scratch::recycle_shader_status_reads(
                std::mem::take(&mut self.shader_status_reads),
                ep,
            );
        }
    }

    /// Returns all per-measurement scratch buffers before returning from an aborted pass.
    #[inline]
    pub(crate) fn recycle_all_scratch(&mut self) {
        self.recycle_windowed_scratch();
        self.recycle_shader_reads_scratch();
    }

    /// Restores non-committing probe mutations when measurement unwinds before returning `Measured`.
    #[cold]
    #[inline(never)]
    pub(super) fn rollback_probe_on_unwind(&mut self) {
        self.recycle_all_scratch();
        self.memo_reuse.parked.rollback_spliced(None, None);
        self.memo_reuse.sync_tables_gauge();
        self.parked_scroll_seed = None;
        if let Some(mut cp) = self.splice_undo.take() {
            if let Some(diag) = cp.take_probe_key_diagnostics() {
                *self.key_diagnostics = diag;
            }
            cp.rollback_measurement(self);
        }
        self.recent_virtuals.rollback_probes(self.virtuals);
        self.virtual_items.clear_staged();
        self.retained.clear_staged();
        self.tree.clear_keep_cap();
        self.delta.clear();
        self.undo.clear();
    }
}

/// RAII guard restoring non-committing probe mutations if `Measurement::finish_from` unwinds
/// before returning `Measured` to `RuntimeCore::discard_measured`.
pub(super) struct ProbeRollbackGuard<'a, 'b> {
    pub(super) m: &'a mut Measurement<'b>,
    defused: bool,
}

impl<'a, 'b> ProbeRollbackGuard<'a, 'b> {
    #[inline]
    pub(super) fn new(m: &'a mut Measurement<'b>) -> Self {
        let defused = m.committing;
        Self { m, defused }
    }

    #[inline]
    pub(super) fn disarm(mut self) {
        self.defused = true;
    }
}

impl Drop for ProbeRollbackGuard<'_, '_> {
    #[inline]
    fn drop(&mut self) {
        if !self.defused && !self.m.committing {
            self.m.rollback_probe_on_unwind();
        }
    }
}

/// Restores pre-pass single-line layouts recorded in `departing_glides` before an aborted
/// commit pass is discarded, then empties the map.
#[inline]
pub(crate) fn restore_departing_glides(
    tree: &mut types::TreeState,
    glides: &mut crate::runtime::motion::tracks::DepartingGlides,
) {
    if glides.is_empty() {
        return;
    }
    for (id, (layout, _, _)) in glides.drain() {
        if let Some(s) = tree.slot_of_id(id)
            && let Some(n) = tree.get_node_mut(s)
        {
            n.set_text_layout(Some(crate::text::TextLayout::Single(layout)));
            n.set_elided(None);
        }
    }
}

/// Clears `ComputeSize` caches retained by `LayoutStore::abort_full_commit` on deferred-offscreen
/// nodes woken during a discarded full commit (and their cached ancestors, so the row root stays
/// uncached and no `AlreadyEmpty` barrier is left behind).
#[cold]
#[inline(never)]
fn clear_restored_deferred_caches(
    tree: &types::TreeState,
    slots: &[types::NodeSlot],
    layout: &mut LayoutEngine,
) {
    for &s in slots {
        let Some(n) = tree.get_node(s) else { continue };
        if !n.deferred_offscreen() {
            continue;
        }
        let mut cur = Some(s);
        while let Some(cs) = cur {
            let Some(cn) = tree.get_node(cs) else { break };
            if layout.has_cached_layout(cn.taffy) {
                layout.clear_slot_cache(cn.taffy);
            } else if cs != s {
                break;
            }
            cur = cn.parent();
        }
    }
}

impl CommitState {
    /// Rolls back tentative in-place commit mutations on `tree` (or returns a non-committing
    /// probe's scratch tree) and recycles `measured`'s buffers before a commit pass re-measures.
    #[doc(hidden)] pub fn discard_measured(
        &mut self,
        tree: &mut types::TreeState,
        scrolls: &mut HashMap<NodeId, ScrollState>,
        touch_scroll: &mut Option<scroll_touch::TouchScroll>,
        mut measured: Measured,
        retained_reason: crate::memo::retained::RetainedFallbackReason,
    ) {
        anchor::layout::incremental::invalidate_place_clean_stamp(tree);
        if measured.owns_layout {
            match measured.commit_phase {
                LayoutCommitPhase::Full => measured.layout.abort_full_commit(),
                LayoutCommitPhase::Partial => measured.layout.abort_partial_commit(),
                LayoutCommitPhase::None => {
                    if measured.kind == relayout::CommitKind::Relayout {
                        relayout::spans::clear_relayout_aborted_text(tree, &measured.layout);
                    }
                    measured.layout.restore_and_clear_prev_boxes();
                }
            }
            let mut restored_deferred = Vec::new();
            if matches!(measured.commit_phase, LayoutCommitPhase::Full) && measured.undo.saved_valid {
                for &(s, ref prev) in &measured.undo.updated_nodes {
                    if prev.deferred_offscreen() {
                        restored_deferred.push(s);
                    }
                }
            }
            tree.rollback_undo(&mut measured.undo);
            if !restored_deferred.is_empty() {
                clear_restored_deferred_caches(tree, &restored_deferred, &mut measured.layout);
            }
            crate::runtime::commit::flatten::plain_reuse::restore_deferred_text_undo(
                tree,
                &mut self.memo_reuse.defer_patch_undo,
                &mut measured.layout,
            );
            restore_departing_glides(tree, &mut self.apply_scratch.departing_glides);
        } else if let Some(mut pt) = measured.probe_tree.take() {
            pt.clear_keep_cap();
            self.spare_tree = Some(pt);
        }
        measured.delta.clear();
        self.delta_scratch = measured.delta;
        measured.undo.clear();
        self.undo_scratch = measured.undo;
        if let (Some(reads), Some(ep)) = (measured.shader_status_reads, measured.shader_reads_epoch) {
            measure::scratch::recycle_shader_status_reads(reads, ep);
        }
        if let Some(mut pending) = measured.memo_flattened {
            pending.clear();
            self.memo_reuse.pending_scratch = pending;
        }
        self.memo_reuse.parked.rollback_spliced(measured.owns_layout.then_some(&mut measured.layout), measured.owns_layout.then_some(&*tree));
        self.memo_reuse.sync_tables_gauge();
        if let Some(mut checkpoint) = measured.virtual_splice_rollback.take() {
            if let Some(diag) = checkpoint.take_probe_key_diagnostics() {
                self.key_diagnostics = diag;
            }
            checkpoint.rollback(
                &mut self.virtuals,
                &mut self.recent_virtuals,
                &mut self.virtual_items,
                scrolls,
                touch_scroll,
                &mut self.resize_proportions,
                &mut self.virtual_inputs,
                &mut self.virtual_focus,
                &mut self.virtual_culled,
            );
        }
        self.recent_virtuals.rollback_probes(&mut self.virtuals);
        self.virtual_items.clear_staged();
        self.retained.clear_staged();
        if measured.kind == relayout::CommitKind::Retained {
            self.retained.note_fallback(retained_reason);
        }
        if measured.owns_layout {
            self.layout = if measured.rehydrated_layout {
                LayoutEngine::with_capacity(0)
            } else {
                measured.layout
            };
        } else {
            measured.layout.clear();
            self.spare_layout = Some(measured.layout);
        }
    }
}

impl RuntimeCore {
    /// Rolls back tentative in-place mutations on `self.tree` and recycles `measured`'s buffers
    /// before a commit pass re-measures or a non-committing probe returns.
    #[inline]
    #[doc(hidden)] pub fn discard_measured(&mut self, measured: Measured) {
        self.discard_measured_for(measured, crate::memo::retained::RetainedFallbackReason::GlobalBlocked);
    }

    #[inline]
    #[doc(hidden)] pub fn discard_measured_for(&mut self, measured: Measured, reason: crate::memo::retained::RetainedFallbackReason) {
        self.commit.discard_measured(
            &mut self.tree,
            &mut self.scroll.scrolls,
            self.pointer.touch_scroll_mut(),
            measured,
            reason,
        );
        self.advance_measure_nodes_gen();
        self.tree.node_index.clear_solve_meta();
    }
}
