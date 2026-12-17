//! [`Measurement`]: what a view build and its layout pass may read and write, borrowed from
//! [`RuntimeCore`] for one measure pass.
use super::*;

/// Measurement capabilities: text/layout caches and virtual geometry only. In particular this
/// type has no Scene, growth tracks, reveal tracks, draw instances, or mutable app state.
pub(in crate::runtime) struct Measurement<'a> {
    pub(in crate::runtime) app: &'a dyn ViewDriver,
    pub(in crate::runtime) a11y_active: bool,
    pub(in crate::runtime) selection_active: bool,
    pub(in crate::runtime) eager_scroll_cull_disabled: bool,
    pub(in crate::runtime) prev_eager_culls: &'a [eager_scroll_cull::EagerCullViewport],
    pub(in crate::runtime) eager_scroll_culls: Option<Vec<eager_scroll_cull::EagerCullViewport>>,
    pub(in crate::runtime) a11y_view: Option<&'a mut Option<bool>>,
    pub(in crate::runtime) view_reads: Option<&'a mut Option<crate::memo::Reads>>,
    pub(in crate::runtime) env: Env,
    pub(in crate::runtime) window_key: Option<Rc<str>>,
    pub(in crate::runtime) window_title: Option<&'a str>,
    pub(in crate::runtime) current_url: Option<Rc<str>>,
    pub(in crate::runtime) viewport: (f32, f32),
    pub(in crate::runtime) window_size: (f32, f32),
    pub(in crate::runtime) viewport_metrics: cx::viewport::ViewportMetrics,
    pub(in crate::runtime) content_sizing: crate::ContentSizing,
    pub(in crate::runtime) content_limits: crate::overlay::sizing::SizeLimits,
    pub(in crate::runtime) system_reduced_motion: bool,
    pub(in crate::runtime) double_click_interval: f64,
    pub(in crate::runtime) pointer_locked: bool,
    pub(in crate::runtime) window_focused: bool,
    pub(in crate::runtime) pointer_mode: crate::PointerMode,
    pub(in crate::runtime) titlebar_inset: f32,
    pub(in crate::runtime) chrome: crate::ChromeInsets,
    pub(in crate::runtime) safe_area: [f32; 4],
    pub(in crate::runtime) keyboard_inset: f32,
    pub(in crate::runtime) keyboard_inset_target: f32,
    pub(in crate::runtime) keyboard_inset_read: Rc<std::cell::Cell<bool>>,
    pub(in crate::runtime) popup_fallback_open: Rc<std::cell::Cell<bool>>,
    pub(in crate::runtime) keymap: Rc<input::keymap::KeymapCxCell>,
    pub(in crate::runtime) edr_headroom: Rc<std::cell::Cell<crate::EdrHeadroom>>,
    pub(in crate::runtime) shader_statuses: cx::shader_status::ShaderStatusCell,
    pub(in crate::runtime) network_status: Rc<std::cell::Cell<crate::NetworkStatus>>,
    pub(in crate::runtime) shortcuts_inhibit_status: Rc<std::cell::Cell<crate::ShortcutsInhibitStatus>>,
    pub(in crate::runtime) clock_generation: Rc<std::cell::Cell<u64>>,
    pub(in crate::runtime) wall_now_ns: Rc<std::cell::Cell<i128>>,
    pub(in crate::runtime) display_features: Option<Rc<[crate::DisplayFeature]>>,
    pub(in crate::runtime) maximized: bool,
    pub(in crate::runtime) full_screen: bool,
    pub(in crate::runtime) has_native_menubar: bool,
    pub(in crate::runtime) app_menu_title: Option<Rc<str>>,
    pub(in crate::runtime) keep_awake: bool,
    pub(in crate::runtime) system_chrome: Rc<std::cell::Cell<crate::SystemChrome>>,
    pub(in crate::runtime) window_backdrop: crate::WindowBackdrop,
    pub(in crate::runtime) window_backdrop_supported: u8,
    pub(in crate::runtime) renderer_kind: crate::RendererKind,
    pub(in crate::runtime) render_tier: Option<crate::RenderTier>,
    pub(in crate::runtime) gpu_adapter_info: Option<std::sync::Arc<rune_core::AdapterInfo>>,
    /// Caption buttons drawn over the view's root.
    pub(in crate::runtime) caption: Option<crate::titlebar::Caption>,
    /// Resolved dark/light polarity for default own-frame caption button symbols.
    pub(in crate::runtime) caption_dark: bool,
    /// Interior resize bands drawn over the view's root for Wayland `DecorationMode::Server`.
    pub(in crate::runtime) server_resize_edges: Option<crate::titlebar::linux::Sides>,
    pub(in crate::runtime) system_accent: crate::SystemAccent,
    pub(in crate::runtime) system_contrast: Option<crate::SystemContrast>,
    pub(in crate::runtime) system_increased_contrast: bool,
    pub(in crate::runtime) system_text_scale: f32,
    pub(in crate::runtime) large_content_viewer_enabled: bool,
    pub(in crate::runtime) system_reduced_transparency: bool,
    pub(in crate::runtime) system_bold_text: bool,
    pub(in crate::runtime) system_button_shapes: bool,
    pub(in crate::runtime) system_differentiate_without_color: bool,
    pub(in crate::runtime) system_invert_colors: bool,
    pub(in crate::runtime) system_scroll_bars: crate::platform::scroll_bars::SystemScrollBars,
    pub(in crate::runtime) system_languages: Option<Rc<[String]>>,
    pub(in crate::runtime) system_hour_cycle: Option<crate::HourCycle>,
    pub(in crate::runtime) languages_gen: u64,
    pub(in crate::runtime) text_epoch: u64,
    pub(in crate::runtime) reduced_motion: bool,
    pub(in crate::runtime) time_scale: f32,
    /// The window's zoom, then the one the view asked for (`Cx::zoom`) once it returns.
    pub(in crate::runtime) zoom: f32,
    /// `Cx::foreground` and `Cx::focus_ring`: the last view's, then this one's once it returns.
    pub(in crate::runtime) defaults: cx::ViewDefaults,
    /// `Cx::set_titlebar` and `Cx::titlebar_height`, as the view sets them.
    pub(in crate::runtime) titlebar: crate::titlebar::TitlebarSet,
    pub(in crate::runtime) commits: u64,
    /// The last commit's nodes. A pass that commits drops the text layouts of the ones it keeps.
    pub(in crate::runtime) nodes: &'a mut [Node],
    pub(in crate::runtime) committing: bool,
    pub(in crate::runtime) spare_nodes: &'a mut Vec<Node>,
    pub(in crate::runtime) layout: &'a mut LayoutEngine,
    pub(in crate::runtime) node_index: &'a mut NodeIndex,
    pub(in crate::runtime) path_ids: &'a mut HashMap<types::NodePath, NodeId>,
    pub(in crate::runtime) tables: &'a mut types::NodeTables,
    pub(in crate::runtime) memo: &'a mut crate::memo::MemoCache,
    pub(in crate::runtime) memo_reuse: &'a mut memo_reuse::MemoReuseCache,
    pub(in crate::runtime) next_id: &'a mut u64,
    pub(in crate::runtime) scrolls: &'a mut HashMap<NodeId, ScrollState>,
    pub(in crate::runtime) scroll_requests: &'a scroll::requests::Requests,
    pub(in crate::runtime) resize_proportions: &'a mut measure::ResizeProportions,
    pub(in crate::runtime) touch_scroll: &'a mut Option<scroll_touch::TouchScroll>,
    pub(in crate::runtime) virtuals: &'a mut HashMap<String, crate::el::virtual_list::VirtualList>,
    pub(in crate::runtime) recent_virtuals: &'a mut parked_virtuals::RecentVirtuals,
    pub(in crate::runtime) virtual_items: &'a mut virtual_items::VirtualItemsState,
    pub(in crate::runtime) retained: &'a mut crate::memo::retained::RetainedRegistry,
    pub(in crate::runtime) virtual_culled: &'a mut HashSet<String>,
    pub(in crate::runtime) virtual_inputs: &'a mut HashMap<String, Box<InputSpec>>,
    pub(in crate::runtime) stats: &'a mut FrameStats,
    pub(in crate::runtime) key_diagnostics: &'a mut crate::input::key_diagnostics::KeyDiagnostics,
    pub(in crate::runtime) portal_warnings: Option<&'a mut portal::PortalWarnings>,
    /// The focused element's path, so an index-built row holding it is still built.
    pub(in crate::runtime) focused: Option<&'a str>,
    /// True when `self.state` was not mutated since the previous commit.
    pub(in crate::runtime) state_unchanged: bool,
    /// Which pass this is: the first, a retry after estimates left part of a viewport blank, or
    /// the forced full measurement that ends a runaway retry.
    pub(in crate::runtime) pass: measure::Pass,
    /// This commit is a live-only check's: virtual lists keep the rows they mount now.
    #[cfg_attr(not(any(feature = "virtual-list", test)), allow(dead_code))]
    pub(in crate::runtime) hold_windows: bool,
    /// Windows picked for lists in a memo that `keeps_windows` then expanded, by list path.
    pub(in crate::runtime) windowed: HashMap<String, measure::Window>,
    /// Lists kept with their memo this pass, and which of their mounted rows mount quietly.
    pub(in crate::runtime) kept_lists: Vec<(String, Vec<bool>)>,
    /// Active `RetainedRegion` splice rollback journal (`None` outside virtual splices).
    pub(in crate::runtime::commit) splice_undo: Option<retained::VirtualSpliceCheckpoint>,
    /// True once `window_tree_axis` visits a subtree containing a virtual list this pass.
    pub(in crate::runtime::commit) windowed_pass: bool,
    pub(in crate::runtime) caret: Option<(String, [f32; 4])>,
    pub(in crate::runtime) caret_read: bool,
    pub(in crate::runtime) window_size_read: cx::WindowSizeRead,
    pub(in crate::runtime) wm_state: crate::WindowManagerState,
    pub(in crate::runtime) wm_state_read: bool,
    pub(in crate::runtime) window_focused_read: bool,
    pub(in crate::runtime) primary_pointer: cx::PrimaryPointer,
    pub(in crate::runtime) primary_pointer_read: bool,
    pub(in crate::runtime) edr_headroom_read: bool,
    pub(in crate::runtime) shader_status_reads: Vec<u64>,
    pub(in crate::runtime) network_status_read: bool,
    pub(in crate::runtime) shortcuts_inhibit_status_read: bool,
    pub(in crate::runtime) clock_generation_read: bool,
    pub(in crate::runtime) view_wall_wake: Option<i128>,
    pub(in crate::runtime) app_drag_pointer: Option<[f32; 2]>,
    pub(in crate::runtime) app_drag_read: u8,
    /// `Rc`-shared snapshot of the last commit's read layout rects, anchor placements, and
    /// selection boxes (cloning bumps reference counts only; `MeasureMode::Light` reuses a
    /// thread-local empty snapshot with zero heap allocations).
    pub(in crate::runtime) layout_seen: layout_read::LayoutRects,
    pub(in crate::runtime) layout_reads: layout_read::LayoutReads,
    pub(in crate::runtime) released_layouts: &'a mut Vec<Option<(NodeId, apply_scratch::ReleasedLayoutId)>>,
    pub(in crate::runtime) departing_glides: &'a mut crate::runtime::motion::tracks::DepartingGlides,
    pub(in crate::runtime) panic: &'a mut panic_recovery::PanicRecovery,
    pub(in crate::runtime) frozen_texts: Option<&'a selectable::freeze::FrozenMap>,
    pub(in crate::runtime) reflow_widths: Option<&'a HashMap<NodeId, tracks::ReflowState>>,
    pub(in crate::runtime) motion: Option<&'a tracks::MotionState>,
    pub(in crate::runtime) keyboard_cues: bool,
    pub(in crate::runtime) clock: f64,
    pub(in crate::runtime) live_clock: &'a Arc<()>,
}

impl Measurement<'_> {
    /// Runs `f` inside a memo/tracked read-recording scope when root `view_reads` recording is
    /// enabled for this committing pass, storing the captured reads into `CommitState::view_reads`.
    #[inline]
    pub(super) fn with_view_reads<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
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
    pub(super) fn clear_view_reads(&mut self) {
        if let Some(slot) = self.view_reads.as_deref_mut() {
            *slot = None;
        }
    }

    /// Restores `memo` from an ended scope and evicts any runtime reuse spans whose `Built::id`
    /// was superseded during that scope.
    #[inline]
    pub(super) fn restore_memo(&mut self, mut memo: crate::memo::MemoCache) {
        if !memo.dead_built_ids().is_empty() {
            self.memo_reuse.evict_built_ids(memo.dead_built_ids());
            memo.clear_dead_built_ids();
        }
        *self.memo = memo;
    }
}
