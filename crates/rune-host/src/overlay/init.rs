//! Core state initialization, availability reporting, and outside-press delivery for
//! [`OverlayCore`].

use super::*;

impl OverlayCore {
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn new(
        rt: &mut RuntimeCore,
        shared: Arc<SharedCore>,
        name: &'static str,
        at: Placement,
        interactive: bool,
        options: OverlayOptions,
        pointer_edge: crate::PointerEdgePolicy,
        on_created: Option<Box<dyn FnMut(crate::OverlayCreated)>>,
        macos_level: Option<isize>,
        macos_color_space: crate::MacColorSpace,
        window_backdrop: crate::WindowBackdrop,
        animate_reveal: bool,
        suspend_during_file_dialog: bool,
        release_after: Option<Duration>,
    ) -> Self {
        {
            let q = crate::sync::lock_unpoisoned(&shared.requests);
            if q.inhibit_idle.is_none() {
                shared
                    .inhibit_idle
                    .store(options.inhibit_idle, Ordering::Release);
            }
            if q.inhibit_shortcuts.is_none() {
                shared
                    .inhibit_shortcuts
                    .store(options.inhibit_shortcuts, Ordering::Release);
            }
            if q.suspend_during_file_dialog.is_none() {
                shared
                    .suspend_during_file_dialog
                    .store(suspend_during_file_dialog, Ordering::Release);
            }
        }
        shared.init_pointer_edge(pointer_edge);
        shared.init_pointer_insets(options.pointer_insets);
        let meter = crate::frame::surface_stats::SurfaceMeter::new(name, shared.stats.clone());
        crate::input::host_events::refresh_accessibility_preferences(rt);
        let accent_dark = crate::platform::accent::initial_dark(None);
        crate::platform::accent::watch_for(accent_dark);
        rt.set_system_accent(crate::platform::accent::current_for(accent_dark));
        crate::platform::scroll_bars::watch();
        rt.set_system_scroll_bars_state(crate::platform::scroll_bars::current());
        rt.wall_start = Some(crate::time::now());
        rt.host.native_overlay = true;
        rt.set_subtree_capture_hosted(true);
        rt.host.nonactivating_overlay = !options.keys.takes_keys();
        rt.set_os_drag(rune_transfer::drag_out::supported_overlay());
        rt.set_pointer_lock_supported(false);
        rt.host.surface_stats = Some(meter.shared());
        OverlayCore {
            on_created,
            pending_input: None,
            presence: Presence::default(),
            animate_reveal,
            options,
            pointer_edge,
            last_reported_placement: None,
            canvas_size: at.size,
            name,
            at,
            origin: None,
            interactive,
            macos_level,
            macos_color_space,
            window_backdrop,
            #[cfg(target_os = "windows")]
            backdrop_tracker: Default::default(),
            shared,
            clipboard: Default::default(),
            frame_capture: Default::default(),
            subtree_readbacks: Default::default(),
            popup: Default::default(),
            file_dialog: Default::default(),
            suspend_during_file_dialog,
            dialog_suspend: file_dialog::DialogSuspend::Idle,
            dialogs_active: false,
            surface: Default::default(),
            release: Release::new(release_after),
            cursor: None,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            drop_target: Default::default(),
            #[cfg(target_os = "macos")]
            panel: None,
            #[cfg(target_os = "windows")]
            native: None,
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            x11: None,
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            x11_drag_window: None,
            files: Default::default(),
            #[cfg(all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            ))]
            wayland_globals: None,
            #[cfg(all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            ))]
            owned_display: None,
            #[cfg(all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            ))]
            layer_drop_sync: None,
            mods: Default::default(),
            control_click: false,
            ime: Default::default(),
            renderer: None,
            gpu: None,
            gpu_pool: Rc::default(),
            rest: Default::default(),
            rest_after: crate::window::rest::REST_AFTER,
            retire: Default::default(),
            dark: true,
            dirty: true,
            idle: true,
            runtime_idle: false,
            quiet: Default::default(),
            turn_frame: Default::default(),
            clock: FrameClock::new(crate::time::now()),
            #[cfg(target_os = "macos")]
            occlusion_read: false,
            #[cfg(target_os = "macos")]
            prime: crate::window::Prime::Steady,
            backoff: Default::default(),
            hidden_pace: Default::default(),
            app_woken: None,
            a11y_woken: None,
            a11y_focused: None,
            #[cfg(any(test, feature = "test-hooks"))]
            a11y_test_log: None,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            frame_wake: None,
            #[cfg(target_os = "windows")]
            slot_wake: None,
            meter,
            frame_reports: crate::frame::encoded::FrameReports::new(None, Some(name)),
            refollow_away: None,
            #[cfg(not(target_os = "macos"))]
            pinned_monitor: None,
            last_pointer: None,
            position_owner: input::PositionOwner::Managed,
            pointer_owner: pointer_inject::PointerOwnership::Idle,
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            layer_pointer_telemetry: None,
            prewarm_effects: crate::PrewarmEffects::NONE,
            prewarm_shaders: Vec::new(),
            terminal_loss: crate::render::loss_latch::TerminalLoss::new(
                crate::GpuLossPolicy::Recover,
                None,
            )
            .lost_reason("its GPU device was lost"),
            frame_latency: None,
            wide_color: false,
            wide_color_blend: crate::WideColorBlend::Linear,
            wide_color_depth: crate::WideColorDepth::Float16,
            vsync: true,
            present_mode: None,
            retain_large_damage: false,
            layer_cache_budget: None,
            keyboard_dispatch: crate::KeyboardDispatch::Batched,
            pointer_dispatch: crate::PointerDispatch::Batched,
            frame_hold: Default::default(),
            on_materials: None,
            requested_renderer: crate::RendererKind::Gpu,
            #[cfg(target_os = "windows")]
            cpu_layered_failed: false,
            compositor_override_logged: false,
            #[cfg(target_os = "windows")]
            cpu: None,
            last_work_area: None,
            pending_scale: None,
            pending_layer: layer_configure::PendingLayer::default(),
            wayland_resize: sizing::WaylandResize::Ready,
            staged_layer_deadline: None,
            sizing: sizing::SizingConfig::default(),
            wayland_layer: wayland_layer::WaylandLayerConfig::default(),
            key_hold: keys::KeyHold::default(),
            after_hidden: after_hidden::AfterHiddenState::default(),
            after_presented: crate::frame::after_presented::AfterPresentedTracker::default(),
            after_committed: committed::AfterCommittedState::default(),
            activation_tokens: requests::ActivationTokens::default(),
            outside_namespace: None,
            outside_all_outputs: false,
            outside_layer: None,
            outside_hole_frame: crate::OutsideHoleFrame::Catcher,
            wayland_surface: crate::WaylandSurface::Layer,
            outside_area: None,
            closed: false,
            #[cfg(any(test, feature = "test-hooks"))]
            layer_frame_pending: false,
            #[cfg(any(test, feature = "test-hooks"))]
            test_presented_once: false,
            #[cfg(any(test, feature = "test-hooks"))]
            test_present_mode: None,
            #[cfg(any(test, feature = "test-hooks"))]
            test_layer_can_present: None,
            #[cfg(any(test, feature = "test-hooks"))]
            test_layer_staged: false,
            #[cfg(any(test, feature = "test-hooks"))]
            test_layer_staged_scale_only: false,
            #[cfg(any(test, feature = "test-hooks"))]
            test_window_backing: false,
            #[cfg(any(test, feature = "test-hooks"))]
            test_window_drag_fail: false,
            #[cfg(any(test, feature = "test-hooks"))]
            test_window_drags: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            test_activation_source: None,
        }
    }

    #[doc(hidden)] pub fn availability_code(a: Availability) -> u8 {
        match a {
            Availability::Unknown => 0,
            Availability::Available => 1,
            Availability::Unavailable => 2,
        }
    }

    /// Silent availability store (used on `Drop` so dropping never invokes user callbacks).
    #[doc(hidden)] pub fn set_availability(&self, a: Availability) {
        self.shared
            .availability
            .store(Self::availability_code(a), Ordering::Release);
    }

    /// Synchronizes `self.outside_area` to the live or pending Wayland layer surface while shown.
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)] pub fn sync_layer_outside(&mut self) {
        if self.outside_namespace.is_none() {
            return;
        }
        let area = self
            .presence
            .shown()
            .then(|| self.outside_area.clone())
            .flatten();
        if let Some(layer) = self.active_layer_mut() {
            layer.set_outside(area);
            let supported = layer.supports_outside();
            crate::sync::lock_unpoisoned(&self.shared.native).1.outside = if supported {
                OverlaySupport::Supported
            } else {
                OverlaySupport::Unsupported
            };
        }
    }

    /// Delivers a caught outside press to `OverlaySpec::outside`'s callback.
    #[cfg_attr(
        not(any(
            test, feature = "test-hooks",
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn deliver_outside_press(
        &mut self,
        app: &mut dyn OverlayApp,
        button: crate::PointerButton,
    ) {
        self.deliver_outside_press_detail(
            app,
            crate::OutsidePress { button, position: (0.0, 0.0), display: None },
        );
    }

    #[cfg_attr(
        not(any(
            test, feature = "test-hooks",
            all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))
        )),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn deliver_outside_press_detail(
        &mut self,
        app: &mut dyn OverlayApp,
        press: crate::OutsidePress,
    ) {
        if !app.notify_outside_press_detail(press) {
            return;
        }
        let close = matches!(
            app.rt_mut().shell_request.take(),
            Some(crate::el::Shell::Close)
        );
        self.clipboard.flush_core(app.rt_mut());
        self.open_popup(app);
        self.open_file_dialog(app);
        app.rt_mut().schedule_pending_wakes();
        self.take_window_requests(app.rt_mut());
        if close {
            self.hide(app);
            return;
        }
        self.dirty = true;
        self.release_frame_hold();
    }

    /// Delivers [`OverlaySpec::on_placement`] when `(origin, size)` changed, skipping plain
    /// same-size `FollowPointer` pointer moves so they remain zero-rebuild.
    #[doc(hidden)] pub fn report_placement(
        &mut self,
        app: &mut dyn OverlayApp,
        origin: (f32, f32),
        size: (f32, f32),
        pointer: Option<(f32, f32)>,
    ) {
        if !app.has_on_placement() {
            return;
        }
        let key = (origin, size);
        if let Some((_, prev_size)) = self.last_reported_placement {
            if self.last_reported_placement == Some(key) {
                return;
            }
            if matches!(self.options.placement, Some(crate::OverlayPlacement::FollowPointer { .. }))
                && prev_size == size
            {
                self.last_reported_placement = Some(key);
                return;
            }
        }
        self.last_reported_placement = Some(key);
        let ptr = if self.options.placement.is_some_and(|p| p.pointer_offset().is_some()) {
            pointer.filter(|(x, y)| x.is_finite() && y.is_finite())
        } else {
            None
        };
        if app.notify_placement(crate::ResolvedPlacement { origin, size, pointer: ptr }) {
            self.dirty = true;
        }
    }

    /// Flushes any pending resolved placement notification before stepping a visible frame.
    #[doc(hidden)] pub fn flush_placement(&mut self, app: &mut dyn OverlayApp) {
        if !app.has_on_placement() || !self.presence.shown() {
            return;
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
        if let Some((origin, ptr)) = self.active_layer().and_then(|l| l.resolved_placement()) {
            self.report_placement(app, origin, self.at.size, ptr);
        }
    }
}
