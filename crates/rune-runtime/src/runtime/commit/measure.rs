use super::*;
use crate::el::ElFlags;

#[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod virtuals;
#[cfg(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))))]
#[doc(hidden)] pub use crate::runtime::virtual_list::measure_stub as virtuals;
#[doc(hidden)] pub use virtuals::{collect_virtual_focus, collect_virtual_inputs, resize_proportion::ResizeProportions};
pub(super) mod scratch;

/// Which measurement pass a commit is on. The first pass trusts the last commit's geometry; a
/// retry measures again because a virtual window fell short; past eight retries the pass is
/// forced, mounting every row so a degenerate transcript can't loop forever.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Pass {
    First,
    Retry { n: u8 },
    Forced,
}

impl Pass {
    /// The pass number `finish_from` counts to.
    #[doc(hidden)] pub fn of(passes: usize) -> Self {
        match passes {
            0 | 1 => Self::First,
            n if n > 8 => Self::Forced,
            n => Self::Retry { n: u8::try_from(n).unwrap_or(u8::MAX) },
        }
    }

    /// The last commit's measured viewport still stands; a retry keeps the one the last pass found.
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn trusts_estimates(self) -> bool { matches!(self, Self::First) }

    /// Newly mounted rows may spread over the next frames. A retry builds what the viewport
    /// needs now, and keeps the rows a live-only check already has mounted.
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn spreads_rows(self) -> bool { matches!(self, Self::First) }

    /// A newly selected row may be revealed. A retry would only fight the estimate it is fixing.
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn reveals(self) -> bool { matches!(self, Self::First) }

    /// Every row mounts, whatever the window says.
    #[doc(hidden)] pub fn forced(self) -> bool {
        matches!(self, Self::Forced)
    }
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub enum MeasureMode<'a> {
    Full {
        app: &'a dyn ViewDriver,
        committing: bool,
        hold_windows: bool,
    },
    Light {
        app: &'a dyn ViewDriver,
        content_sizing: crate::ContentSizing,
        content_limits: crate::overlay::sizing::SizeLimits,
    },
}

struct ViewMeasured {
    #[doc(hidden)] pub layout: LayoutEngine,
    #[doc(hidden)] pub nodes: Vec<Node>,
    pending: Vec<memo_reuse::PendingFlat>,
    reused: Vec<memo_reuse::ReusedSpan>,
    above_fit_styles: Vec<(usize, CompactStyle)>,
    root_authored_height: Option<Dimension>,
    carried_non_reused: bool,
}

impl RuntimeCore {
    #[doc(hidden)] pub fn measure(&mut self, app: &dyn ViewDriver, tx: &Tx) -> Measured {
        self.measure_from(app, tx, true, 0)
    }

    #[doc(hidden)] pub fn measure_retry(&mut self, app: &dyn ViewDriver, tx: &Tx) -> Measured {
        self.measure_from(app, tx, true, 1)
    }

    /// `committing` when the result is applied, so the last commit's text layouts can go.
    #[doc(hidden)] pub fn measure_pass(&mut self, app: &dyn ViewDriver, tx: &Tx, committing: bool) -> Measured {
        self.measure_from(app, tx, committing, 0)
    }

    fn measure_from(&mut self, app: &dyn ViewDriver, tx: &Tx, committing: bool, passes: usize) -> Measured {
        if committing { self.restore_scoped_anchor_keeps(); self.commit.note_view_commit(); }
        let _blend = crate::theme::scope(self.paint.srgb_blend());
        let _bars = crate::runtime::host_hooks::scroll_bars_scope(self.host.scroll_bars.state, self.host.scroll_bars.runtime_id);
        let _companion = self.host.companion.scope(self.commit.commits.saturating_add(1));
        let _focus_keys = self.scope_focus_target_keys();
        let selection = self.selection_by_path();
        self.with_layout_fallback(committing, passes, |this| {
            let (m, text) = this.measurement(app, committing);
            Measured { selection, ..m.finish_from(text, tx, passes) }
        })
    }

    #[doc(hidden)] pub fn measurement<'a>(&'a mut self, app: &'a dyn ViewDriver, committing: bool) -> (Measurement<'a>, &'a mut TextSystem) {
        let hold_windows = self.checking_live_only();
        let summary_ok = self.commit.apply_scratch.prev_summary.matches(
            self.tree.nodes_gen(),
            self.commit.memo.present_len,
            self.tree.nodes.len(),
            self.tree.nodes.as_ptr() as usize,
        );
        self.advance_measure_nodes_gen();
        if summary_ok {
            self.commit.apply_scratch.prev_summary.advance_gen(self.tree.nodes_gen(), committing);
        } else {
            self.commit.apply_scratch.prev_summary.invalidate();
        }
        self.build_measurement(MeasureMode::Full { app, committing, hold_windows })
    }

    #[doc(hidden)] pub fn build_measurement<'a>(&'a mut self, mode: MeasureMode<'a>) -> (Measurement<'a>, &'a mut TextSystem) {
        if self.sync_live_page_url() {
            self.commit.set_state_unchanged(false);
        }
        let window_size = self.cx_window_size();
        let (
            app, committing, hold_windows, full, content_sizing, content_limits,
            viewport_metrics, caret, app_drag_pointer, layout_seen, a11y_active, state_unchanged,
        ) = match mode {
            MeasureMode::Full { app, committing, hold_windows } => (
                app, committing, hold_windows, true, self.host.content_sizing,
                (self.host.content_limits.0.map(|(w, h)| (w / self.host.zoom.k, h / self.host.zoom.k)), self.host.content_limits.1.map(|(w, h)| (w / self.host.zoom.k, h / self.host.zoom.k))),
                self.cx_viewport_metrics(),
                self.edit.caret.clone(),
                crate::app_drag::is_globally_active().then(|| self.app_drag_window_pointer()).flatten().map(|(x, y)| [x, y]),
                self.commit.layout_seen.rects.clone(),
                self.host.a11y_slot().is_some() || cfg!(target_arch = "wasm32"),
                if committing { std::mem::take(&mut self.commit.state_unchanged) } else { self.commit.state_unchanged },
            ),
            MeasureMode::Light { app, content_sizing, content_limits } => (
                app, true, false, false, content_sizing, content_limits,
                self.cx_viewport_metrics(),
                None, None, scratch::empty_layout_rects(), false, true,
            ),
        };
        let selection_active = full && !matches!(self.edit.selectable.phase, selectable::phase::Phase::Empty);
        let (next_origins, next_overrides, windowed, kept_lists) = if full { self.commit.memo_reuse.take_measure_scratch() } else { (Vec::new(), HashMap::default(), HashMap::default(), Vec::new()) };
        let mut m = measurement!(self, {
            app, viewport: self.viewport, window_size, viewport_metrics, content_sizing, content_limits,
            selection_active, eager_scroll_cull_disabled: self.commit.eager_scroll_cull.disabled(),
            prev_eager_culls: self.commit.eager_scroll_cull.viewports(), eager_scroll_culls: None,
            caret, caret_read: false, window_size_read: cx::WindowSizeRead::NONE,
            wm_state: self.host.wm_state, wm_state_read: false, window_focused_read: false,
            primary_pointer: self.host.primary_pointer, primary_pointer_read: false,
            edr_headroom_read: false, shader_status_reads: Vec::new(), shader_reads_epoch: std::cell::Cell::new(None), network_status_read: false, shortcuts_inhibit_status_read: false, blur_allowed_read: false, system_screen_reader_read: false, clock_generation_read: false, view_wall_wake: None, app_drag_pointer, app_drag_read: 0,
            layout_seen, layout_reads: Vec::new(), a11y_active,
            a11y_view: (full && committing).then_some(&mut self.commit.reuse.a11y_view), view_reads: (full && committing && self.commit.record_view_reads).then_some(&mut self.commit.view_reads),
            nodes: &mut self.tree.nodes, present_len: self.commit.memo.present_len, committing, spare_nodes: &mut self.tree.spare_nodes,
            layout: &mut self.commit.layout, spare_layout: &mut self.commit.spare_layout, node_index: &mut self.tree.node_index,
            path_ids: &mut self.tree.path_ids, tables: &mut self.tree.tables, prev_origins: &mut self.tree.root_origins, next_origins, prev_overrides: &self.tree.local_overrides, exiting_boxes: &self.tree.exiting_boxes, hidden_boxes: &self.tree.hidden_boxes, next_overrides, memo: &mut self.commit.memo,
            memo_reuse: &mut self.commit.memo_reuse,
            next_id: &mut self.tree.next_id, scrolls: &mut self.scroll.scrolls, scroll_requests: &self.scroll.requests,
            resize_proportions: &mut self.commit.resize_proportions, touch_scroll: self.pointer.touch_scroll_mut(),
            virtuals: &mut self.commit.virtuals, recent_virtuals: &mut self.commit.recent_virtuals,
            virtual_items: &mut self.commit.virtual_items, retained: &mut self.commit.retained,
            virtual_culled: &mut self.commit.virtual_culled, virtual_inputs: &mut self.commit.virtual_inputs, virtual_focus: &mut self.commit.virtual_focus,
            stats: &mut self.stats, key_diagnostics: &mut self.commit.key_diagnostics,
            portal_warnings: (full && committing).then_some(&mut self.commit.portal_warnings),
            focused: self.kbd.focus.path(), state_unchanged, pass: Pass::First, hold_windows,
            windowed, kept_lists,
            released_layouts: &mut self.commit.apply_scratch.released_layouts, departing_glides: &mut self.commit.apply_scratch.departing_glides,
            panic: &mut self.commit.panic, frozen_texts: full.then_some(&self.edit.selectable.frozen_texts),
            reflow_widths: full.then_some(&self.motion.reflow_widths), motion: full.then_some(&self.motion),
        });
        if !full {
            (m.window_key, m.window_title, m.display_features, m.caption, m.server_resize_edges, m.system_languages, m.system_hour_cycle) = (None, None, None, None, None, None, None);
            (m.pointer_locked, m.keyboard_cues, m.caption_dark) = (false, false, false);
            (m.titlebar_inset, m.defaults) = (0.0, cx::ViewDefaults::default());
        }
        if !committing { m.arm_probe_rollback(); }
        (m, &mut self.text)
    }
}

impl Measurement<'_> {
    #[doc(hidden)] pub fn node_id(&mut self, path: &str) -> NodeId {
        if let Some(&id) = self.path_ids.get(path) { return id; }
        let id = NodeId(*self.next_id);
        *self.next_id += 1;
        self.path_ids.insert(types::NodePath::from(path), id);
        id
    }

    /// Builds a fresh `CxCore` initialized from this measurement's window and system facts.
    #[doc(hidden)] pub fn fresh_cx(&self) -> cx::CxCore {
        let (shader_status_reads, shader_epoch) = scratch::take_shader_status_reads();
        if self.shader_reads_epoch.get().is_none() { self.shader_reads_epoch.set(shader_epoch); }
        cx::CxCore {
            env: self.env,
            window_key: self.window_key.clone(),
            current_url: self.current_url.clone(),
            current_url_gen: self.current_url_gen.clone(),
            a11y_active: self.a11y_active,
            a11y_read: Default::default(),
            titlebar_inset: self.titlebar_inset,
            chrome: self.chrome,
            maximized: self.maximized,
            full_screen: self.full_screen,
            has_native_menubar: self.has_native_menubar,
            app_menu_title: self.app_menu_title.clone(),
            keep_awake: self.keep_awake,
            system_chrome: self.system_chrome.clone(),
            window_backdrop: self.window_backdrop,
            window_backdrop_supported: self.window_backdrop_supported,
            renderer_kind: self.renderer_kind,
            render_tier: self.render_tier,
            gpu_adapter_info: self.gpu_adapter_info.clone(),
            caption_color: None,
            titlebar: Default::default(),
            system_accent: self.system_accent,
            system_contrast: self.system_contrast,
            system_increased_contrast: self.system_increased_contrast,
            system_text_scale: self.system_text_scale,
            large_content_viewer_enabled: self.large_content_viewer_enabled,
            system_reduced_transparency: self.system_reduced_transparency,
            system_bold_text: self.system_bold_text,
            system_button_shapes: self.system_button_shapes,
            system_differentiate_without_color: self.system_differentiate_without_color,
            system_invert_colors: self.system_invert_colors,
            system_scroll_bars: self.system_scroll_bars,
            system_languages: self.system_languages.clone(),
            system_hour_cycle: self.system_hour_cycle,
            system_reduced_motion: self.system_reduced_motion,
            double_click_interval: self.double_click_interval,
            pointer_locked: self.pointer_locked, window_focused: self.window_focused, window_focused_read: std::cell::Cell::new(false),
            pointer_mode: self.pointer_mode,
            reduced_motion: self.system_reduced_motion,
            time_scale: self.time_scale,
            zoom: 1.0,
            defaults: Default::default(),
            window_size: self.window_size,
            viewport_metrics: self.viewport_metrics,
            window_size_read: std::cell::Cell::new(cx::WindowSizeRead::NONE),
            caret: self.caret.clone(),
            caret_read: std::cell::Cell::new(false),
            wm_state: self.wm_state,
            wm_state_read: std::cell::Cell::new(false),
            primary_pointer: self.primary_pointer,
            primary_pointer_read: std::cell::Cell::new(false),
            app_drag_pointer: self.app_drag_pointer,
            app_drag_read: std::cell::Cell::new(0),
            safe_area: self.safe_area,
            keyboard_inset: self.keyboard_inset,
            keyboard_inset_target: self.keyboard_inset_target,
            keyboard_inset_read: scratch::acquire_keyboard_inset_read(),
            popup_fallback_open: self.popup_fallback_open.clone(),
            keymap: self.keymap.clone(),
            edr_headroom: self.edr_headroom.clone(),
            edr_headroom_read: std::cell::Cell::new(false),
            shader_statuses: self.shader_statuses.clone(),
            shader_status_reads: std::cell::RefCell::new(shader_status_reads),
            network_status: self.network_status.clone(), network_status_read: std::cell::Cell::new(false), shortcuts_inhibit_status: self.shortcuts_inhibit_status.clone(), shortcuts_inhibit_status_read: std::cell::Cell::new(false), blur_allowed: self.blur_allowed.clone(), blur_allowed_read: std::cell::Cell::new(false), system_screen_reader: self.system_screen_reader.clone(), system_screen_reader_read: std::cell::Cell::new(false),
            clock_generation: self.clock_generation.clone(), clock_generation_read: std::cell::Cell::new(false),
            wall_now_ns: self.wall_now_ns.clone(),
            wall_wake: std::cell::Cell::new(None),
            display_features: self.display_features.clone(),
            layout: self.layout_seen.clone(),
            layout_reads: Default::default(),
            provided: None,
        }
    }

    /// Checks the view's keys, expands retained regions, and builds the virtual windows,
    /// index-built rows included.
    #[doc(hidden)] pub fn build_tree(
        &mut self,
        mut root: El,
        cx: &mut cx::CxCore,
        tx: &Tx,
        force_all: bool,
        keep_windows: bool,
        portal_marks: (u64, u64),
    ) -> El {
        // Two siblings with one key would share a layout node, which Taffy panics on. Rename the
        // later ones so every build, debug or release, lays out; --tree still lists them.
        self.key_diagnostics.begin_commit();
        let duplicates = crate::input::key_diagnostics::repair(&mut root);
        self.key_diagnostics.record_duplicates(duplicates);
        self.expand_retained(&mut root, cx, true);
        // Index-built rows build here, so memos inside them share the view's cache. A window that
        // fits its content lays its root out at its natural height, which nothing bounds.
        let bound_w = if self.content_sizing.fits_width() { f32::INFINITY } else { self.viewport.0 };
        let bound = if self.content_sizing.fits_height() { f32::INFINITY } else { self.viewport.1 };
        self.window_tree(&mut root, "", 0, None, tx, force_all, (bound_w, bound), false, false, false, false, false, None, false, keep_windows, false);
        // Expand any retained regions mounted inside virtual rows or eager virtualized lists (`O(1)` no-op otherwise).
        self.expand_retained(&mut root, cx, false);
        portal::relocate_portals(self, &mut root, cx, tx, force_all, (bound_w, bound), keep_windows, portal_marks);
        root
    }

    /// The app's view, or with the playground attached, the view it composes (the bar, or the
    /// playground around its stage).
    fn root_view(&self, cx: cx::CxCore) -> (El, cx::CxCore) {
        let cues = self.keyboard_cues;
        let menubar = self.has_native_menubar;
        let (root, cx) = input::focus::access_keys::with_keyboard_cues(cues, || {
            input::focus::access_keys::with_native_menubar(menubar, || self.app.view(cx, self.viewport))
        });
        self.wrap_root_chrome(root, cx)
    }

    fn wrap_root_chrome(&self, root: El, cx: cx::CxCore) -> (El, cx::CxCore) {
        // Caption buttons (and Rune's Linux GPU system headerbar) wrap the view's root.
        if let Some(caption) = &self.caption {
            let symbol = cx.caption_color.unwrap_or(if self.caption_dark { Color::WHITE } else { Color::BLACK });
            let caption = caption.with_view_titlebar(cx.titlebar);
            return (crate::titlebar::frame(root, &caption, self.window_title, self.caption_dark, symbol, (self.env.scale, self.zoom), self.content_sizing.fits_height()), cx);
        }
        if let Some(sides) = self.server_resize_edges {
            return (crate::titlebar::resize_edges_frame(root, sides, self.zoom, self.content_sizing.fits_height()), cx);
        }
        (root, cx)
    }

    /// Cleans up partial virtual remount state after a row builder panicked during remount.
    #[doc(hidden)] pub fn note_remount_panic(
        &mut self,
        emptied: crate::memo::MemoCache,
        element_context: Option<&str>,
        payload: Box<dyn std::any::Any + Send>,
    ) {
        *self.memo = emptied;
        self.memo_reuse.clear_parked(Some(&mut *self.layout)); *self.memo_reuse = memo_reuse::MemoReuseCache::default();
        self.abandon_build_staging();
        let location = panic_recovery::take_captured_location(self.panic.enabled() && self.panic.capture_location());
        let context = panic_recovery::format_panic_context(self.window_key.as_deref(), element_context);
        self.panic.note_view_panic(panic_recovery::panic_message(&*payload), location, context, self.clock);
    }

    /// Drops what a pass staged for memo-kept windows and culled rows before it measures again:
    /// the kept lists, the culled row paths, the offscreen focused fields and the picked windows,
    /// and any staged `virtual_items` window a retry would otherwise commit into its tree.
    #[doc(hidden)] pub fn abandon_build_staging(&mut self) {
        self.kept_lists.clear(); self.parked_scroll_seed = None;
        self.virtual_culled.clear();
        self.virtual_inputs.clear(); *self.virtual_focus = None;
        self.windowed.clear(); self.windowed_pass = false;
        self.virtual_items.clear_staged();
        self.retained.clear_staged();
    }

    fn enter_memo(&self, cache: crate::memo::MemoCache, cx: &cx::CxCore) -> crate::memo::Guard {
        crate::memo::enter(
            cache, self.env, self.system_accent, self.system_reduced_motion,
            self.system_reduced_transparency, self.system_increased_contrast, self.languages_gen,
            crate::theme::blends_srgb(), self.memo_chrome_bits(), self.window_size,
            self.viewport_metrics, self.window_focused, self.a11y_active, cx.caret.clone(), cx.layout.clone(),
        )
    }

    fn lend_built(&mut self, text: &mut TextSystem, tx: &Tx, force_all: bool, keep_windows: bool, make: impl FnOnce(&Self) -> (El, cx::CxCore)) -> (El, cx::CxCore) {
        crate::text::lend(&mut *text, || {
            let marks = (crate::el::portal::portal_gen(), crate::el::portal::overlay_target_gen());
            let (root, mut cx) = make(&*self);
            let root = self.build_tree(root, &mut cx, tx, force_all, keep_windows, marks);
            (root, cx)
        })
    }

    fn build_root(&mut self, text: &mut TextSystem, cx: cx::CxCore, tx: &Tx, force_all: bool, keep_windows: bool) -> (El, cx::CxCore) {
        self.with_view_reads(|this| this.with_layout_fallback_build(|this| this.lend_built(text, tx, force_all, keep_windows, |this| this.with_committed_layout_fallback(|| this.root_view(cx)))))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_recoverable(
        &mut self,
        memo: crate::memo::Guard,
        fallback_cache: crate::memo::MemoCache,
        text: &mut TextSystem,
        tx: &Tx,
        force_all: bool,
        keep_windows: bool,
        fresh_cx: impl Fn(&Self) -> cx::CxCore,
        run: impl FnOnce(&mut Self, &mut TextSystem) -> (El, cx::CxCore),
    ) -> (El, cx::CxCore, crate::memo::Guard) {
        let loc_guard = panic_recovery::LocationScopeGuard::enter(
            self.panic.enabled() && self.panic.capture_location(),
        );
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut *self, &mut *text))) {
            Ok((root, cx)) => {
                drop(loc_guard);
                if self.committing { self.panic.note_healthy_build(self.clock); }
                (root, cx, memo)
            }
            Err(payload) => {
                let location = panic_recovery::take_captured_location(self.panic.enabled() && self.panic.capture_location());
                drop(loc_guard);
                drop(memo);
                if self.committing { self.memo_reuse.clear_parked(Some(&mut *self.layout)); *self.memo_reuse = memo_reuse::MemoReuseCache::default(); }
                self.abandon_build_staging();
                let (msg, ctx) = (panic_recovery::panic_message(&*payload), panic_recovery::format_panic_context(self.window_key.as_deref(), None));
                let report = if self.committing {
                    self.panic.note_view_panic(msg, location, ctx, self.clock)
                } else {
                    panic_recovery::PanicReport::with_meta(panic_recovery::PanicPhase::View, msg, 1, false, self.clock, location, ctx)
                };
                self.build_fallback_view(&report, text, tx, force_all, keep_windows, fallback_cache, fresh_cx)
            }
        }
    }

    fn recycle_pass(&mut self, mut taffy: LayoutEngine, mut nodes: Vec<Node>, pending: Vec<memo_reuse::PendingFlat>, mut reused: Vec<memo_reuse::ReusedSpan>) {
        flatten::plain_reuse::restore_moved_and_undo(self.nodes, &mut nodes, self.prev_overrides, &self.next_overrides, self.exiting_boxes, self.hidden_boxes, &reused, self.departing_glides, &mut self.memo_reuse.defer_patch_undo, &mut taffy);
        nodes.clear(); self.next_origins.clear(); self.next_overrides.clear();
        *self.spare_nodes = nodes;
        reused.clear(); self.parked_scroll_seed = None; self.memo_reuse.parked.rollback_spliced(self.committing.then_some(&mut taffy));
        self.memo_reuse.pending_scratch = pending;
        self.memo_reuse.reused_scratch = reused;
        self.return_layout(taffy);
    }

    /// Builds the app's custom panic fallback view (falling back to Rune's built-in recovery
    /// UI if none is set or if the custom fallback itself panics).
    #[allow(clippy::too_many_arguments)]
    fn build_fallback_view(
        &mut self,
        report: &panic_recovery::PanicReport,
        text: &mut TextSystem,
        tx: &Tx,
        force_all: bool,
        keep_windows: bool,
        emptied: crate::memo::MemoCache,
        fresh_cx: impl Fn(&Self) -> cx::CxCore,
    ) -> (El, cx::CxCore, crate::memo::Guard) {
        self.clear_view_reads(); let fallback_emptied = emptied.emptied();
        let mut cx = fresh_cx(self);
        let mut memo = self.enter_memo(emptied, &cx);
        if self.app.has_panic_fallback() {
            let _scope = panic_recovery::RecoveryScopeGuard::enter();
            let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.lend_built(&mut *text, tx, force_all, keep_windows, |this| {
                    let (root, cx) = this.app.panic_fallback(report, cx, this.viewport).expect("has_panic_fallback guarantees Some");
                    this.wrap_root_chrome(root, cx)
                })
            }));
            if let Ok((root, cx)) = built {
                return (root, cx, memo);
            }
            drop(memo);
            if self.committing { self.memo_reuse.clear_parked(Some(&mut *self.layout)); *self.memo_reuse = memo_reuse::MemoReuseCache::default(); }
            self.abandon_build_staging();
            cx = fresh_cx(self);
            memo = self.enter_memo(fallback_emptied, &cx);
        }
        let (root, cx) = self.lend_built(&mut *text, tx, force_all, keep_windows, |this| {
            this.wrap_root_chrome(panic_recovery::default_fallback_view(report, this.env), cx)
        });
        (root, cx, memo)
    }

    /// What a memo scope hashes of the window's controls and state (`Cx::titlebar_inset`,
    /// `Cx::chrome_insets`, `Cx::full_screen_top_inset`, `Cx::is_maximized`,
    /// `Cx::is_full_screen`, `Cx::window_backdrop`), so memos that read them rebuild when they
    /// change.
    #[doc(hidden)] pub fn chrome_bits(&self) -> [u32; 6] {
        let [leading, trailing, height, top] = self.chrome.bits();
        let flags = u32::from(self.maximized)
            | (u32::from(self.full_screen) << 1)
            | (u32::from(self.pointer_locked) << 2)
            | (u32::from(self.window_backdrop.to_u8()) << 3)
            | (u32::from(self.renderer_kind.to_u8()) << 6)
            | (u32::from(self.window_backdrop_supported) << 25)
            | (u32::from(self.pointer_mode.to_u8()) << 26)
            | (u32::from(self.has_native_menubar) << 31);
        [self.titlebar_inset.to_bits(), leading, trailing, height, top, flags]
    }

    /// Combines [`Self::chrome_bits`] with the 17-bit [`crate::WindowManagerState`] encoding
    /// in bits `8..=24` of word 5 so `memo` closures rebuild on decoration mode, tiled edges,
    /// or window action changes without overlapping backdrop flags or growing the key.
    #[doc(hidden)] pub fn memo_chrome_bits(&self) -> [u32; 6] {
        let mut bits = self.chrome_bits();
        bits[5] |= self.wm_state.bits() << 8;
        bits
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn finish(self, text: &mut TextSystem, tx: &Tx) -> Measured { self.finish_from(text, tx, 0) }

    #[doc(hidden)] pub fn finish_from(mut self, text: &mut TextSystem, tx: &Tx, mut passes: usize) -> Measured {
        let had_memo_cull_overlap = flatten::plain_reuse::DeferTextPatchGuard::has_memo_cull_overlap(&self);
        let ViewMeasured { layout, nodes, pending: memo_pending, reused: memo_reused, above_fit_styles, root_authored_height, carried_non_reused } = {
            let mut guard = measurement::ProbeRollbackGuard::new(&mut self);
            let vm = loop {
                passes += 1; guard.m.pass = Pass::of(passes); let forced = guard.m.pass.forced();
                guard.m.abandon_build_staging();
                // Degenerate zero-height runs fall back to a full measurement instead of
                // an unbounded retry loop. Normal transcripts need one pass.
                let vm = guard.m.measure_view(text, tx, forced, had_memo_cull_overlap);
                if !guard.m.measure_virtuals(&vm.nodes, &vm.layout, tx.commit.pins_bottom(), Some(tx)) || forced { break vm; }
                guard.m.recycle_pass(vm.layout, vm.nodes, vm.pending, vm.reused);
            };
            guard.disarm(); vm
        };
        if self.committing {
            self.stats.layout_commit_kind = Some("rebuild");
        }
        self.recycle_windowed_scratch();
        // Exiting virtual subtrees still use their origin and measured extent while
        // fading. Runtime prunes this metadata with the retained scene nodes.
        Measured {
            kind: relayout::CommitKind::Rebuild,
            layout,
            owns_layout: self.committing,
            nodes, root_origins: self.next_origins, local_overrides: self.next_overrides,
            reduced_motion: self.reduced_motion,
            time_scale: self.time_scale,
            zoom: self.zoom,
            defaults: self.defaults.clone(),
            titlebar: self.titlebar,
            caret_read: self.caret_read,
            window_size_read: Some(self.window_size_read),
            wm_state_read: Some(self.wm_state_read), window_focused_read: Some(self.window_focused_read),
            primary_pointer_read: Some(self.primary_pointer_read),
            edr_headroom_read: Some(self.edr_headroom_read),
            shader_status_reads: Some(self.shader_status_reads), shader_reads_epoch: self.shader_reads_epoch.get(),
            network_status_read: Some(self.network_status_read), shortcuts_inhibit_status_read: Some(self.shortcuts_inhibit_status_read), blur_allowed_read: Some(self.blur_allowed_read), system_screen_reader_read: Some(self.system_screen_reader_read),
            clock_generation_read: Some(self.clock_generation_read), keyboard_inset_read: Some(self.keyboard_inset_read),
            view_wall_wake: Some(self.view_wall_wake),
            app_drag_read: Some(commit::AppDragCommitRead { mask: self.app_drag_read, drag: crate::app_drag::global_id().map(|id| (id, self.app_drag_pointer)) }),
            layout_reads: self.layout_reads,
            memo_flattened: Some(memo_pending),
            memo_reused,
            selection: Vec::new(),
            above_fit_styles,
            root_authored_height,
            carried_non_reused,
            retained_rebuilt: 0,
            retained_region_reads: Vec::new(),
            eager_scroll_culls: self.eager_scroll_culls.take(),
            virtual_splice_rollback: self.splice_undo.take().map(Box::new), in_place_retained: None,
            #[cfg(debug_assertions)]
            retained_snapshots: Vec::new(),
        }
    }

    fn measure_view(&mut self, text: &mut TextSystem, tx: &Tx, force_all: bool, had_memo_cull_overlap: bool) -> ViewMeasured {
        let scale = self.env.scale;
        let fresh_cx = |this: &Self| this.fresh_cx();
        let mut keep_windows = true;
        loop {
            if self.committing {
                // Drain queued retained invalidations before `view()` reads state so concurrent
                // worker invalidations arriving mid-build survive for the next frame.
                self.retained.clear_pending();
            }
            self.recycle_shader_reads_scratch(); let cx = fresh_cx(self);
            let recover = self.panic.enabled();
            let emptied = (cfg!(feature = "hot") || recover).then(|| if self.committing { self.memo.emptied() } else { crate::memo::MemoCache::default() });
            let view_time = crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::View);
            let boundaries = self.enter_boundaries(true);
            let (mut root, cx, memo) = if let Some(report) = self.panic.report().cloned() {
                // Already in panic recovery: render the fallback UI instead of calling `view`.
                let cache = if self.committing { std::mem::take(self.memo) } else { crate::memo::MemoCache::default() };
                self.build_fallback_view(&report, text, tx, force_all, keep_windows, cache, fresh_cx)
            } else {
                let cache = if self.committing { std::mem::take(self.memo) } else { crate::memo::MemoCache::default() };
                let memo = self.enter_memo(cache, &cx);
                // The view and the rows it builds measure text with the window's own text system.
                // Index-built rows run the app's closures in `build_tree`, so panics there recover
                // the same way as panics in `view`.
                #[cfg(not(feature = "hot"))]
                let built = if recover {
                    self.run_recoverable(memo, emptied.unwrap(), text, tx, force_all, keep_windows, fresh_cx, |this, text| {
                        this.build_root(text, cx, tx, force_all, keep_windows)
                    })
                } else {
                    let (root, cx) = self.build_root(text, cx, tx, force_all, keep_windows);
                    (root, cx, memo)
                };
                #[cfg(feature = "hot")]
                let built = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.build_root(&mut *text, cx, tx, force_all, keep_windows))) {
                    Ok((root, cx)) => {
                        if recover && self.committing { self.panic.note_healthy_build(self.clock); }
                        (root, cx, memo)
                    }
                    Err(_) => {
                        eprintln!("rune-hot: view panicked; rendering the original view");
                        // The failed build's memo scope, cache and context writes go; the startup
                        // view builds from scratch against the retained state.
                        drop(memo);
                        if self.committing { self.memo_reuse.clear_parked(Some(&mut *self.layout)); *self.memo_reuse = memo_reuse::MemoReuseCache::default(); }
                        self.clear_view_reads(); self.abandon_build_staging();
                        let emptied = emptied.unwrap();
                        let fallback_emptied = emptied.emptied();
                        let cx = fresh_cx(self);
                        let memo = self.enter_memo(emptied, &cx);
                        let build_orig = |this: &mut Self, cx: cx::CxCore| {
                            let marks = (crate::el::portal::portal_gen(), crate::el::portal::overlay_target_gen());
                            let (root, mut cx) = crate::runtime::tooling_hooks::hot_original_only(|| this.root_view(cx));
                            let root = crate::runtime::tooling_hooks::hot_original_only(|| this.build_tree(root, &mut cx, tx, force_all, keep_windows, marks));
                            (root, cx)
                        };
                        if recover {
                            self.run_recoverable(memo, fallback_emptied, text, tx, force_all, keep_windows, fresh_cx, |this, text| {
                                crate::text::lend(&mut *text, || build_orig(this, cx))
                            })
                        } else {
                            let (root, cx) = build_orig(self, cx);
                            (root, cx, memo)
                        }
                    }
                };
                built
            };
            // Both paths finish the memo here, after the rows are built.
            let (memo, replayed) = memo.finish();
            boundaries.finish(self.panic);
            drop(view_time);
            self.restore_memo(memo);
            if let Some(read) = &mut self.a11y_view
                && (read.is_some() || cx.a11y_read.get() || replayed.a11y_active)
            {
                **read = Some(cx.a11y_active);
            }
            self.reduced_motion = cx.reduced_motion;
            self.time_scale = cx.time_scale;
            self.zoom = cx.zoom;
            self.defaults = cx.defaults;
            // Derive from `replayed.keyboard_shift` (rolled back by `panic_boundary` on unwind) so
            // a panicked subtree cannot leak a stale `cx.defaults.keyboard_shift` over `Auto`.
            self.defaults.keyboard_shift = replayed.keyboard_shift.unwrap_or(crate::KeyboardShift::Auto);
            self.titlebar = cx.titlebar;
            // Reads made by memos this build reused count as made again.
            self.caret_read = cx.caret_read.get() || replayed.caret;
            self.window_size_read = cx.window_size_read.get().merge(replayed.window_size);
            self.wm_state_read = cx.wm_state_read.get();
            self.window_focused_read = cx.window_focused_read.get() || replayed.window_focused;
            self.primary_pointer_read = cx.primary_pointer_read.get();
            self.edr_headroom_read = cx.edr_headroom_read.get() || replayed.edr_headroom;
            let mut shader_reads = cx.shader_status_reads.into_inner();
            for hash in replayed.shader_statuses { cx::shader_status::note_shader_read(&mut shader_reads, hash); }
            self.shader_status_reads = shader_reads;
            self.network_status_read = cx.network_status_read.get() || replayed.network_status; self.shortcuts_inhibit_status_read = cx.shortcuts_inhibit_status_read.get() || replayed.shortcuts_inhibit_status; self.blur_allowed_read = cx.blur_allowed_read.get() || replayed.blur_allowed; self.system_screen_reader_read = cx.system_screen_reader_read.get() || replayed.system_screen_reader;
            self.clock_generation_read = cx.clock_generation_read.get() || replayed.clock_generation; self.keyboard_inset_read = cx.keyboard_inset_read.get() || replayed.keyboard_inset;
            self.view_wall_wake = match (cx.wall_wake.get(), replayed.wall_wake) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            self.app_drag_read = cx.app_drag_read.get();
            self.layout_reads = cx.layout_reads.take();
            for read in replayed.layout { layout_read::note_read_at(&mut self.layout_reads, &read.key, read.same, read.at); }

            let mut taffy = self.take_or_alloc_layout();
            taffy.begin_commit();
            let mut nodes = std::mem::take(self.spare_nodes);
            nodes.clear();
            types::reserve_quarter_octave(&mut nodes, self.nodes.len().max(32));
            // Root constraints are part of the retained style, not a dirty write after flattening.
            // A window that fits its content lays the root out at its natural height.
            let root_authored_height = Some(root.style.size().height);
            relayout::apply_root_sizing(&mut root.style, self.viewport, self.content_sizing, self.content_limits);
            let (mut pending, reused, root_id, missed_virtual_memo) = {
                let mut pending = std::mem::take(&mut self.memo_reuse.pending_scratch);
                pending.clear();
                let mut reused = std::mem::take(&mut self.memo_reuse.reused_scratch);
                reused.clear();
                let mut path_buf = std::mem::take(&mut self.memo_reuse.path_scratch);
                path_buf.clear();
                self.memo_reuse.parked.begin_flatten();
                let defer_patch = flatten::plain_reuse::DeferTextPatchGuard::for_measurement(self, had_memo_cull_overlap);
                let mut memo_ctx = memo_reuse::MemoFlattenCtx {
                    old_nodes: &mut *self.nodes,
                    old_present_len: self.memo.present_len,
                    old_node_index: &*self.node_index,
                    old_cursor: 0,
                    committing: self.committing,
                    committed: &self.memo_reuse.flattened,
                    committed_lists: &self.memo_reuse.flattened_lists,
                    committed_siblings: Some(&self.memo_reuse.flattened_siblings),
                    parked: self.committing.then_some((&self.memo_reuse.parked, self.text_epoch)),
                    retained: Some(&*self.retained),
                    pending,
                    reused,
                    path_ids: &mut *self.path_ids,
                    next_id: &mut *self.next_id,
                    tables: &mut *self.tables, prev_overrides: Some(self.prev_overrides), hidden_boxes: self.hidden_boxes,
                    foreground: self.defaults.foreground,
                    live_clock: Some((self.live_clock, self.clock)),
                    lands: tx.commit.lands(),
                    missed_virtual_memo: false,
                    frozen_texts: self.frozen_texts,
                    frozen_applied: 0,
                };
                let (root_id, _) = flatten::flatten_with_buf(
                    root,
                    flatten::Place::root(),
                    &mut flatten::FlattenTarget { path_buf: &mut path_buf, taffy: &mut taffy, nodes: &mut nodes, scale, memo_ctx: &mut memo_ctx },
                );
                let (pending, reused, missed) = (memo_ctx.pending, memo_ctx.reused, memo_ctx.missed_virtual_memo);
                path_buf.clear();
                self.memo_reuse.path_scratch = path_buf; defer_patch.finish(&mut self.memo_reuse.defer_patch_undo);
                (pending, reused, root_id, missed)
            };
            if missed_virtual_memo && keep_windows {
                // A memo placeholder that `keeps_windows` left unexpanded wasn't reused during
                // flattening (e.g. inherited flatten state, pixel aspect or Taffy reuse changed),
                // so its virtual lists stayed empty. Restore moved nodes and expand once.
                taffy.finish_flatten();
                pending.clear();
                self.recycle_pass(taffy, nodes, pending, reused);
                self.abandon_build_staging();
                keep_windows = false;
                continue;
            }
            // Rows of a list kept with its memo came from the last commit's nodes: mark which mount
            // quietly, as `populate_virtual_children` marks a list's rows.
            for (path, quiet) in self.kept_lists.drain(..) {
                let old_idx = self.path_ids.get(path.as_str()).and_then(|id| self.node_index.get(id)).copied();
                let list = old_idx
                    .filter(|&i| nodes.get(i).is_some_and(|n| n.path == path))
                    .or_else(|| {
                        let oi = old_idx?;
                        reused.iter().find_map(|s| {
                            (oi >= s.old_start && oi < s.old_start + s.len)
                                .then(|| s.new_start + (oi - s.old_start))
                        }).filter(|&i| nodes.get(i).is_some_and(|n| n.path == path))
                    })
                    .or_else(|| nodes.iter().position(|n| n.path == path));
                let Some(list) = list else { continue };
                for (n, quiet) in nodes[list + 1..].iter_mut().take_while(|n| n.parent() >= Some(list)).filter(|n| n.parent() == Some(list)).zip(quiet) {
                    n.set_virtual_mount(quiet);
                }
            }
            if self.committing {
                memo_reuse::stage_unmounted_for_park(self.memo_reuse, self.memo, self.nodes, self.tables, &mut taffy, text, &pending, self.virtuals, self.text_epoch, self.commits);
                release_kept_layouts(self.nodes, &mut nodes, &taffy, text, &reused, self.released_layouts);
            }
            taffy.finish_flatten();
            let (taffy, nodes, above_fit_styles, carried_non_reused) = self.solve(text, taffy, root_id, nodes, &reused);
            break ViewMeasured { layout: taffy, nodes, pending, reused, above_fit_styles, root_authored_height, carried_non_reused };
        }
    }
}

/// A virtual list's window, picked before its element is expanded (`Measurement::window`).
#[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub struct Window {
    /// The list's keys are the ones it had.
    #[doc(hidden)] pub same: bool,
    /// Children renamed for a duplicate key: their index and new key.
    #[doc(hidden)] pub renamed: Vec<(usize, String)>,
    #[doc(hidden)] pub pad_start: f32,
    #[doc(hidden)] pub pad_end: f32,
    #[doc(hidden)] pub horizontal: bool,
    #[doc(hidden)] pub grid_columns: Option<(usize, f32)>,
}

/// Owned result of completed measurement. Scene mutation consumes this once; retries never
/// return it. Keeping this separate from El makes unmeasured views invalid commit inputs.
#[doc(hidden)] pub struct Measured {
    #[doc(hidden)] pub kind: relayout::CommitKind,
    #[doc(hidden)] pub layout: LayoutEngine,
    /// Whether `layout` was moved out of `CommitState::layout` and must be restored on discard.
    #[doc(hidden)] pub owns_layout: bool,
    #[doc(hidden)] pub nodes: Vec<Node>, #[doc(hidden)] pub root_origins: Vec<[f32; 2]>, #[doc(hidden)] pub local_overrides: HashMap<NodeId, MRect>,
    #[doc(hidden)] pub reduced_motion: bool,
    #[doc(hidden)] pub time_scale: f32,
    #[doc(hidden)] pub zoom: f32,
    #[doc(hidden)] pub defaults: cx::ViewDefaults,
    #[doc(hidden)] pub titlebar: crate::titlebar::TitlebarSet,
    #[doc(hidden)] pub caret_read: bool,
    #[doc(hidden)] pub window_size_read: Option<cx::WindowSizeRead>,
    #[doc(hidden)] pub wm_state_read: Option<bool>, #[doc(hidden)] pub window_focused_read: Option<bool>,
    #[doc(hidden)] pub primary_pointer_read: Option<bool>, #[doc(hidden)] pub edr_headroom_read: Option<bool>,
    #[doc(hidden)] pub shader_status_reads: Option<Vec<u64>>, pub(super) shader_reads_epoch: Option<scratch::ScratchEpoch>,
    #[doc(hidden)] pub network_status_read: Option<bool>, #[doc(hidden)] pub shortcuts_inhibit_status_read: Option<bool>, #[doc(hidden)] pub blur_allowed_read: Option<bool>, #[doc(hidden)] pub system_screen_reader_read: Option<bool>,
    #[doc(hidden)] pub clock_generation_read: Option<bool>, #[doc(hidden)] pub keyboard_inset_read: Option<bool>, #[doc(hidden)] pub view_wall_wake: Option<Option<i128>>,
    #[doc(hidden)] pub app_drag_read: Option<AppDragCommitRead>,
    #[doc(hidden)] pub layout_reads: layout_read::LayoutReads,
    #[doc(hidden)] pub memo_flattened: Option<Vec<memo_reuse::PendingFlat>>,
    #[doc(hidden)] pub memo_reused: Vec<memo_reuse::ReusedSpan>,
    /// The selection as the measure began, before reused `memo` subtrees left the last
    /// commit's nodes.
    #[doc(hidden)] pub selection: Vec<layout_read::SelectedRange>,
    /// Authored styles of `anchored_fit` overlays whose max-size `fit_anchored` clamped in this
    /// pass, so a later `Relayout` restores them before re-fitting at the new viewport.
    #[doc(hidden)] pub above_fit_styles: Vec<(usize, CompactStyle)>,
    /// Root element's authored `size.height` before `apply_root_sizing` clamped it (`Some` on rebuild).
    #[doc(hidden)] pub root_authored_height: Option<Dimension>,
    #[doc(hidden)] pub carried_non_reused: bool,
    /// Dirty [`RetainedRegion`](crate::RetainedRegion) builders executed when `kind == CommitKind::Retained`.
    #[doc(hidden)] pub retained_rebuilt: u64,
    #[doc(hidden)] pub retained_region_reads: Vec<(u64, crate::memo::RetainedRegionReads)>,
    #[doc(hidden)] pub eager_scroll_culls: Option<Vec<eager_scroll_cull::EagerCullViewport>>,
    #[doc(hidden)] pub virtual_splice_rollback: Option<Box<retained::VirtualSpliceCheckpoint>>, #[doc(hidden)] pub in_place_retained: Option<retained::InPlaceRetainedPatch>,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub retained_snapshots: Vec<(u64, Vec<String>)>,
}
