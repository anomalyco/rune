//! The frame a window first comes on screen with, and the menu bar and display link that wait
//! for it.

use super::*;

impl Host {
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", target_os = "linux")), allow(unused_variables))]
    #[doc(hidden)] pub fn first_frame_after_create(&mut self, event_loop: &ActiveEventLoop, visible: bool, launcher: bool) {
        if let Some(w) = self.win.as_mut() {
            let gpu = self.gpu.as_ref().map(|(gpu, _)| &**gpu);
            #[cfg(target_os = "macos")]
            crate::platform::display_link::DisplayLink::update_slot(&mut w.native.pacing, &w.window);
            let size = w.window.inner_size();
            let scale = w.window.scale_factor() as f32;
            if size.width > 0 && size.height > 0 {
                w.resize_surface(gpu, size, &mut self.meter);
                self.app.rt_mut().set_viewport((w.config.width as f32 / scale, w.config.height as f32 / scale), scale);
            }
            sync_screen_origin_core(self.app.rt_mut(), &w.window);
            let focused = w.window.has_focus();
            #[cfg(target_os = "macos")]
            {
                self.pacing_config.focused = focused;
                if let Some(pacing) = &mut w.native.pacing {
                    pacing.set_focused(focused);
                }
            }
            #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            {
                self.pacing_config.focused = focused;
                w.set_frame_cap(self.pacing_config.frame_cap());
            }
            if focused {
                self.app.window_focus(true);
            }
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && self.options.transparent {
            self.sync_window_backdrop(false);
        }
        // The first frame, now, so the window comes on screen with it instead of empty for a
        // frame or two. AppKit has ordered the window in, but it reaches the screen with this
        // turn's Core Animation commit, so nothing reports it visible yet.
        #[cfg_attr(not(any(target_os = "macos", target_os = "windows", target_os = "linux")), allow(unused_mut))]
        let mut drew = false;
        #[cfg(target_os = "macos")]
        if visible && !self.closing_at_creation() && !self.life.finished() && !event_loop.exiting()
            && self.win.as_ref().is_some_and(|w| w.native.panel.is_none() && w.window.is_minimized() != Some(true))
        {
            let presents = self.meter.totals().presents;
            self.ime_waits = true;
            self.pacing_waits = self.win.as_ref().is_some_and(|w| w.native.pacing.is_none());
            // Present the launch frame inside the order-in Core Animation transaction so the
            // window arrives on screen with its first drawable instead of Metal skipping an
            // async pre-order-in present. Restored right after flushing below.
            if let Some(w) = self.win.as_mut() { w.set_launch_transaction(true); }
            let opened_with = self.app.rt().titlebar_set();
            self.redraw();
            // The view's first run may set the titlebar (`Cx::set_titlebar`, `Cx::titlebar_height`):
            // the traffic lights move and the view's inset with them. The shell would do that
            // after this turn, but while AppKit launches the app the next frame is 50,000 µs
            // away and the first one would stand on screen with the lights where `App::chrome`
            // put them. So the frame is drawn again before either reaches the screen: at once,
            // as a frame for a new size is (the frame pacing would put a plain redraw off).
            // A view that set the titlebar the window opened with (the app gave `App::titlebar`
            // the one its view sets) moved nothing: that frame is drawn once.
            if crate::platform::macos::launching() && self.app.rt_mut().take_titlebar_changed()
                && self.app.rt().titlebar_set().changes(opened_with, self.titlebar)
            {
                if let Some(w) = &self.win { sync_chrome_core(self.app.rt_mut(), w, self.chrome, self.titlebar); }
                if self.app.rt().stale() {
                    self.draw(true);
                }
            }
            self.ime_waits = false;
            self.pacing_waits = false;
            drew = self.meter.totals().presents > presents;
            if drew { crate::platform::macos::flush_launch_transaction(); }
            if let Some(w) = self.win.as_mut() {
                w.set_launch_transaction(false);
                if drew { w.arm_launch_display(); }
            }
            // The text input the first frame left out, now that the frame is on its way.
            if let Some(l) = self.win.as_ref() {
                crate::input::host_events::sync_ime(&l.window, self.app.rt_mut(), &mut self.ime, l.window.has_focus());
                static FIRST_IME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                crate::marks::mark_once(&FIRST_IME, "frame.first.ime");
            }
            self.shell(event_loop);
        }
        // Keep lightweight drag-and-drop registration (< 0.1 ms, pure in-process NSView subclass
        // and type list) synchronous right after Frame 0 flushes so early drags are never missed.
        // Defer heavier post-flush Turn-0 chores (Window-menu listing, `menus.drain()`,
        // `DisplayLink::new`, and deferred accessibility adapter creation) to the very first
        // `Host::about_to_wait_in_turn`. (`Windows::resume_hosts` still calls `bar_ready()` at
        // the end of `Resumed` after Frame 0 flushes so windowless launches also build their menu
        // bar.)
        #[cfg(target_os = "macos")]
        {
            if let Some(w) = self.win.as_mut()
                && w.native._drop.is_none()
            {
                w.native._drop = crate::platform::macos::drop::install(&w.window);
            }
            let fx = step_mac_post_frame_chores(&mut self.mac_chores, MacPostFrameEvent::Schedule);
            debug_assert!(fx.is_empty());
        }
        // Direct-GPU windows on Windows and Linux X11 already have a live, configured swapchain
        // right after `create()`: draw Frame 1 immediately instead of waiting an extra
        // `request_redraw()` event-loop turn. Wayland stays on `request_redraw()` until the
        // compositor delivers the initial `xdg_surface.configure` (protocol requires it before
        // attaching a buffer).
        #[cfg(target_os = "windows")]
        if !drew
            && visible
            && !self.closing_at_creation()
            && !self.life.finished()
            && !event_loop.exiting()
            && self.win.as_ref().is_some_and(|w| {
                matches!(w.native.mode, crate::window::win32::handover::SurfaceMode::Gpu)
                    && w.surface.is_some()
                    && w.config.width > 0
                    && w.config.height > 0
                    && w.window.is_minimized() != Some(true)
            })
        {
            let presents = self.meter.totals().presents;
            self.redraw();
            drew = self.meter.totals().presents > presents;
            if drew {
                self.shell(event_loop);
            }
        }
        #[cfg(target_os = "linux")]
        if !drew
            && visible
            && !self.wayland
            && !self.closing_at_creation()
            && !self.life.finished()
            && !event_loop.exiting()
            && self.win.as_ref().is_some_and(|w| {
                !w.native.mode.cpu_draws()
                    && w.surface.is_some()
                    && w.config.width > 0
                    && w.config.height > 0
                    && w.window.is_minimized() != Some(true)
            })
        {
            let presents = self.meter.totals().presents;
            self.redraw();
            drew = self.meter.totals().presents > presents;
            if drew {
                self.shell(event_loop);
            }
        }
        if !drew && (visible || launcher) && let Some(w) = &self.win {
            w.request_redraw();
        }
    }

    /// Steps [`MacPostFrameChores`] on the very first `Host::about_to_wait_in_turn`, reconciling
    /// live window visibility (`self.life.shown()`) and running the deferred Window-menu sync,
    /// `menus.drain()`, `DisplayLink` creation, and accessibility adapter installation once per
    /// window creation.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn run_macos_post_frame_chores(&mut self) {
        if self.life.finished() || self.win.is_none() {
            let fx = step_mac_post_frame_chores(&mut self.mac_chores, MacPostFrameEvent::Cancel);
            debug_assert!(fx.is_empty());
            return;
        }
        let effects = step_mac_post_frame_chores(&mut self.mac_chores, MacPostFrameEvent::AboutToWait);
        for effect in effects {
            let MacPostFrameEffect::RunChores = effect;
            crate::overlay::runtime_hooks::shell_presenters::native_menu_bar_ready();
            if self.life.shown()
                && let Some(w) = &self.win
            {
                crate::overlay::runtime_hooks::shell_presenters::native_menu_list_window(&w.window);
            }
            self.menus.drain();
            // The display link that waited for the first frame, or for a window not drawn here.
            if let Some(w) = self.win.as_mut()
                && w.native.pacing.is_none()
                && !w.native.mode.cpu_draws()
            {
                w.native.pacing = crate::platform::display_link::DisplayLink::new(
                    &w.window,
                    self.frame_wake.clone(),
                )
                .map(|p| self.pacing_config.apply(p));
            }
            // Install deferred macOS accessibility adapter (when no screen reader was active at
            // creation); drag-and-drop is already installed synchronously right after Frame 0.
            self.finish_macos_post_frame_setup();
        }
    }

    /// Reconciles macOS launch-display state with Metal's presented/skipped drawable counters,
    /// detaching a temporary launch `LayerHook` once the first drawable displays and triggering
    /// an immediate redraw if a pre-order-in drawable was reported skipped while already visible.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn poll_macos_launch_display(&mut self, event_loop: &ActiveEventLoop) {
        let mut redraw = false;
        if let Some(w) = self.win.as_mut() {
            let (on_screen, skipped) = w
                .native
                .present_log
                .as_ref()
                .map_or((0, 0), |log| (log.on_screen(), log.skipped()));
            if on_screen > 0 {
                let _ = w
                    .native
                    .launch_display
                    .step(crate::window::surface::LaunchDisplayEvent::DrawableDisplayed);
                if let Some(log) = &w.native.present_log {
                    log.watch_skip(false);
                }
            } else if skipped > 0 && w.native.launch_display.awaiting_display() {
                let uncovered = !w.natively_occluded();
                let effects = w
                    .native
                    .launch_display
                    .step(crate::window::surface::LaunchDisplayEvent::DrawableSkipped { uncovered });
                if let Some(log) = &w.native.present_log {
                    log.watch_skip(w.native.launch_display.watches_skip());
                }
                redraw = effects
                    .into_iter()
                    .any(|e| e == crate::window::surface::LaunchDisplayEffect::RedrawNow);
            }
        }
        self.maybe_detach_macos_launch_hook();
        if redraw {
            self.trigger_macos_launch_redraw(event_loop);
        }
    }

    /// Runs right after `window.uncovered` on macOS: if a pre-order-in drawable was already
    /// reported skipped (`skipped == true`) or no `LayerHook` confirmation is attached
    /// (`has_confirmation == false`), redraws immediately with urgent display-link admission
    /// instead of waiting for the next tick. Leaves an unskipped confirmed launch drawable
    /// awaiting Metal's `addPresentedHandler` callback without re-encoding a redundant Frame 2.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn on_macos_window_uncovered(&mut self, event_loop: &ActiveEventLoop) {
        self.on_macos_window_uncovered_internal(event_loop, false);
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn on_macos_window_uncovered_internal(&mut self, event_loop: &ActiveEventLoop, restored_drawable: bool) {
        self.poll_macos_launch_display(event_loop);
        let redraw = if let Some(w) = self.win.as_mut() {
            let effects = w
                .native
                .launch_display
                .step(crate::window::surface::LaunchDisplayEvent::Uncovered);
            if let Some(log) = &w.native.present_log {
                log.watch_skip(w.native.launch_display.watches_skip());
            }
            effects
                .into_iter()
                .any(|e| e == crate::window::surface::LaunchDisplayEffect::RedrawNow)
        } else {
            false
        };
        if redraw || restored_drawable {
            self.trigger_macos_launch_redraw(event_loop);
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn trigger_macos_launch_redraw(&mut self, event_loop: &ActiveEventLoop) {
        if self.life.finished()
            || event_loop.exiting()
            || self.gpu_loss_failed()
            || !self.life.shown()
            || !self.life.uncovered()
        {
            return;
        }
        let presents = self.meter.totals().presents;
        if let Some(w) = self.win.as_mut() {
            w.admit_urgent_frame();
        }
        self.redraw();
        // Commit the order-in and presented reveal frame to WindowServer before returning (and
        // before `shell`), so a deferred transactional resize 2–8 ms later on a two-drawable layer
        // cannot block inside `nextDrawable` waiting for an uncommitted reveal transaction.
        if self.meter.totals().presents > presents {
            crate::platform::macos::flush_present_transaction();
        }
        self.shell(event_loop);
    }

    /// Drops a temporary macOS launch / `Tx::after_presented` `LayerHook` once the window's
    /// first drawable has reached the display and no persistent consumer still needs it.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn maybe_detach_macos_launch_hook(&mut self) {
        let has_pending_after = self.after_presented.has_pending_drawable()
            || self.app.rt().has_pending_after_presented()
            || self.app.rt().wants_present_feedback()
            || self.app.rt().has_pending_present_confirmations()
            || self.has_metal_pose_lease_or_undrained();
        let Some(w) = self.win.as_mut() else { return };
        let has_persistent_log = self.present_log.is_some()
            || crate::window::surface::present_mode_implies_vsync(w.config.present_mode);
        if w.native.present.is_none() {
            return;
        }
        let displayed = w
            .native
            .present_log
            .as_ref()
            .is_some_and(|log| log.on_screen() > 0);
        if crate::window::surface::should_detach_temporary_hook(
            has_persistent_log,
            w.native.shadow.is_some(),
            has_pending_after,
            w.native.launch_display,
            displayed,
        ) {
            w.native.present = None;
            w.native.present_log = None;
        }
    }
}
