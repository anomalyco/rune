//! Text laid out ahead (`Tx::prepare_text`): a view the app names, measured as the window would
//! measure it, into the window's layout cache, without mounting anything. Its nodes, layout tree,
//! ids and memo are the pass's own and go when it ends, so nothing draws, hits, animates or is
//! announced, and no handler or live value sees it. What it shaped stays in the cache until a view
//! shows it (then it is found, not shaped) or the cache lets it go: past [`PREPARE_BYTES`] of
//! prepared layouts the oldest go first, and all of them at the window's next rest. One request is
//! held at a time, the latest; it runs in the window's next idle turn after its first frame, and
//! none while input waits.

use super::*;

/// The most prepared layouts no view holds may take in the layout cache, by the cache's own count
/// (`LAYOUT_PER_BYTE`): about one transcript screen.
#[doc(hidden)] pub const PREPARE_BYTES: usize = 1 << 20;

struct PrepareView<'a, S: 'static> {
    state: &'a S,
    view: fn(&S, &mut Cx<S>) -> El,
}

impl<S: 'static> ViewDriver for PrepareView<'_, S> {
    fn states_ref(&self) -> crate::states::StatesRef<'_> {
        crate::states::StatesRef::one(handler_state_ref(self.state))
    }

    fn view(&self, cx: cx::CxCore, _viewport: (f32, f32)) -> (El, cx::CxCore) {
        let mut cx = Cx { core: cx, _s: PhantomData };
        let root = crate::runtime::playground::call(self.view, self.state, &mut cx);
        (root, cx.core)
    }

    fn has_panic_fallback(&self) -> bool { false }

    fn panic_fallback(&self, _: &panic_recovery::PanicReport, _: cx::CxCore, _: (f32, f32)) -> Option<(El, cx::CxCore)> { None }
}

struct PrepareErasedView<'a, S: 'static, F> {
    state: &'a S,
    view: F,
}

impl<S: 'static, F: Fn(crate::states::StateRef<'_>, &mut Cx<()>) -> El> ViewDriver
    for PrepareErasedView<'_, S, F>
{
    fn states_ref(&self) -> crate::states::StatesRef<'_> {
        crate::states::StatesRef::one(handler_state_ref(self.state))
    }

    fn view(&self, cx: cx::CxCore, _viewport: (f32, f32)) -> (El, cx::CxCore) {
        let mut cx = Cx { core: cx, _s: PhantomData };
        let root = (self.view)(crate::states::StateRef::new(self.states_ref()), &mut cx);
        (root, cx.core)
    }

    fn has_panic_fallback(&self) -> bool { false }

    fn panic_fallback(&self, _: &panic_recovery::PanicReport, _: cx::CxCore, _: (f32, f32)) -> Option<(El, cx::CxCore)> { None }
}

impl<S: 'static> Runtime<S> {
    /// Whether an idle turn has a view to prepare for this window.
    #[doc(hidden)] pub fn text_idle_owed(&self) -> bool {
        Tx::prepare_owed::<S>()
    }

    /// One idle turn's text work: the view asked to be prepared, if any; true while more is owed.
    #[doc(hidden)] pub fn text_idle_turn(&mut self) -> bool {
        if let Some((req, size)) = Tx::take_prepared::<S>() {
            let size = size.unwrap_or(self.viewport);
            match req {
                crate::el::PreparedRequest::Typed(view) => { self.prepare_text(view, size); }
                crate::el::PreparedRequest::Erased(view) => { self.prepare_text_erased(view, size); }
            }
        }
        self.text_idle_owed()
    }

    /// Measures `view` at `size` (points) with this window's text system and scratch everything
    /// else, then drops it. Returns the layouts it added.
    #[doc(hidden)] pub fn prepare_text(&mut self, view: fn(&S, &mut Cx<S>) -> El, size: (f32, f32)) -> usize {
        self.with_scoped_driver(|core, app| {
            let prepare = PrepareView { state: &*app.state, view };
            core.prepare_text_with(&prepare, size)
        })
    }

    /// Measures an erased `view` at `size` (points) with this window's text system and scratch
    /// everything else, then drops it. Returns the layouts it added.
    #[doc(hidden)] pub fn prepare_text_erased(
        &mut self,
        view: impl Fn(crate::states::StateRef<'_>, &mut Cx<()>) -> El,
        size: (f32, f32),
    ) -> usize {
        self.with_scoped_driver(|core, app| {
            let prepare = PrepareErasedView { state: &*app.state, view };
            core.prepare_text_with(&prepare, size)
        })
    }
}

impl RuntimeCore {
    #[doc(hidden)] pub fn prepare_text_with(&mut self, app: &dyn ViewDriver, size: (f32, f32)) -> usize {
        let _warm = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::TextWarm);
        let before = self.text.layout_keys();
        let (mut nodes, mut spare_nodes, mut layout, mut spare_layout) = (Vec::new(), Vec::new(), LayoutEngine::new(), None);
        let (mut node_index, mut path_ids, mut tables, mut memo) = (NodeIndex::default(), HashMap::default(), types::NodeTables::default(), crate::memo::MemoCache::default());
        let (prev_overrides, exiting_boxes) = (HashMap::default(), HashMap::default());
        let mut memo_reuse = memo_reuse::MemoReuseCache::default();
        let (mut next_id, mut scrolls, mut virtuals) = (0u64, HashMap::default(), HashMap::default());
        let mut recent_virtuals = parked_virtuals::RecentVirtuals::default();
        let mut virtual_items = virtual_items::VirtualItemsState::default();
        let mut retained = crate::memo::retained::RetainedRegistry::default();
        let scroll_requests = scroll::requests::Requests::default();
        let mut resize_proportions = measure::ResizeProportions::default();
        let mut touch_scroll = None;
        let (mut virtual_culled, mut virtual_inputs, mut virtual_focus, mut stats, mut key_diagnostics) = (HashSet::default(), HashMap::default(), None, FrameStats::default(), crate::input::key_diagnostics::KeyDiagnostics::non_strict());
        let mut released_layouts = Vec::new();
        let mut departing_glides = crate::runtime::motion::tracks::DepartingGlides::default();
        let mut panic = panic_recovery::PanicRecovery::default();
        panic.set_enabled(self.commit.panic.enabled());
        let m = measurement!(self, {
            app,
            a11y_active: false,
            selection_active: false,
            eager_scroll_cull_disabled: false,
            prev_eager_culls: &[],
            eager_scroll_culls: None,
            a11y_view: None,
            view_reads: None,
            viewport: size,
            window_size: size,
            viewport_metrics: self.host.viewport_state.resolve(size, self.host.zoom.k, self.keyboard_inset(), self.host.visual_viewport_y),
            content_sizing: crate::ContentSizing::Fixed,
            content_limits: (None, None),
            caret: None,
            caret_read: false,
            window_size_read: cx::WindowSizeRead::NONE,
            wm_state: self.host.wm_state,
            wm_state_read: false,
            window_focused_read: false,
            primary_pointer: self.host.primary_pointer,
            primary_pointer_read: false,
            edr_headroom_read: false,
            shader_status_reads: Vec::new(), shader_reads_epoch: std::cell::Cell::new(None),
            network_status_read: false,
            shortcuts_inhibit_status_read: false,
            blur_allowed_read: false,
            system_screen_reader_read: false,
            clock_generation_read: false,
            view_wall_wake: None,
            app_drag_pointer: None,
            app_drag_read: 0,
            // The rects the window last laid out, as its next frame reads them, so a view that
            // measures against them (a header fitting its title) measures here too.
            layout_seen: self.commit.layout_seen.rects.clone(),
            layout_reads: Vec::new(),
            nodes: &mut nodes,
            present_len: 0,
            committing: false,
            spare_nodes: &mut spare_nodes,
            layout: &mut layout,
            spare_layout: &mut spare_layout,
            node_index: &mut node_index,
            path_ids: &mut path_ids,
            tables: &mut tables,
            prev_origins: &mut [],
            next_origins: Vec::new(),
            prev_overrides: &prev_overrides,
            exiting_boxes: &exiting_boxes,
            hidden_boxes: &[],
            next_overrides: HashMap::default(),
            memo: &mut memo,
            memo_reuse: &mut memo_reuse,
            next_id: &mut next_id,
            scrolls: &mut scrolls,
            scroll_requests: &scroll_requests,
            resize_proportions: &mut resize_proportions,
            touch_scroll: &mut touch_scroll,
            virtuals: &mut virtuals,
            recent_virtuals: &mut recent_virtuals,
            virtual_items: &mut virtual_items,
            retained: &mut retained,
            virtual_culled: &mut virtual_culled,
            virtual_inputs: &mut virtual_inputs,
            virtual_focus: &mut virtual_focus,
            stats: &mut stats,
            key_diagnostics: &mut key_diagnostics,
            portal_warnings: None,
            focused: None,
            state_unchanged: false,
            pass: measure::Pass::First,
            hold_windows: false,
            windowed: HashMap::default(),
            kept_lists: Vec::new(),
            released_layouts: &mut released_layouts,
            departing_glides: &mut departing_glides,
            panic: &mut panic,
            frozen_texts: None,
            reflow_widths: None,
            motion: None,
        });
        drop(m.finish(&mut self.text, &Tx::default()));
        self.text.keep_prepared(&before, PREPARE_BYTES)
    }
}
