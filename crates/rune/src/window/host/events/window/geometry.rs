//! Window geometry: a move, a resize and a scale change, and the surface and viewport they set.

use super::*;

/// Clears a speculative surface-occluded cover and its retry backoff once a non-minimized window
/// receives a non-zero resize, so the first restored frame draws immediately without waiting out
/// `OCCLUDED_RETRY`. Leaves explicit OS/compositor covers (`Cover::System`, `Cover::Windows`)
/// untouched.
pub(in crate::window) fn clear_surface_cover_on_resize(
    life: &mut crate::window::state::Life,
    backoff: &mut crate::window::surface::Backoff,
    size: (u32, u32),
    minimized: bool,
) -> bool {
    if size.0 > 0 && size.1 > 0 && !minimized && life.covered_by(Cover::Surface) {
        life.cover(Cover::Surface, false);
        let _ = backoff.step(crate::window::surface::BackoffEvent::Uncovered);
        true
    } else {
        false
    }
}

impl Host {
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    pub(super) fn on_moved(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "macos")]
        let pending_latency = self.stage_display_frame_latency();
        #[cfg(target_os = "macos")]
        let mut resized = false;
        let Some(l) = self.win.as_mut() else { return };
        let gpu = self.gpu.as_ref().map(|(gpu, _)| &**gpu);
        let app = &mut *self.app;
        let scale = l.window.scale_factor() as f32;
        let (chrome, titlebar) = (self.chrome, self.titlebar);
        let record_reopen = |reopen: &mut crate::window::state::ReopenState, w: &Win, fit_height: bool| {
            if self.life.shown() {
                reopen.record_live(
                    w.live_state(self.wayland),
                    crate::window::state::reopen::use_physical_size(self.wayland),
                    self.placement.is_none() && !self.wayland,
                    !fit_height,
                );
            }
        };
        record_reopen(&mut self.reopen, l, app.rt().host.fit_height());
        let scale_changed = (scale - app.rt().window_scale()).abs() > f32::EPSILON;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if !self.wayland && !scale_changed && chrome::sync_wm_state_core(app.rt_mut(), l) {
            if l.native.own_frame {
                chrome::sync_chrome_without_wm_query(app.rt_mut(), l, chrome, titlebar);
            }
            l.request_redraw();
        }
        // winit queues `ScaleFactorChanged` in `kCFRunLoopDefaultMode`, which waits
        // until a window drag ends; resize the surface and draw synchronously inside the
        // current Core Animation transaction when a drag crosses displays so the new
        // `contentsScale` and new-scale drawable land together with no flash.
        if scale_changed {
            l.damage.reset();
            let size = l.window.inner_size();
            if size.width > 0 && size.height > 0 {
                let (did_resize, (target_w, target_h)) = l.resize_or_stage_surface(gpu, size, !self.wayland, &mut self.meter);
                #[cfg(target_os = "macos")]
                { resized = did_resize; }
                #[cfg(not(target_os = "macos"))]
                let _did_resize = did_resize;
                #[cfg(target_os = "macos")]
                if let Some(surface) = &l.surface {
                    crate::platform::macos::sync_contents_scale(surface, scale);
                } else if let Some(cpu) = l.native.mode.cpu() {
                    cpu.frames.set_scale(f64::from(scale));
                }
                let rt = app.rt_mut();
                rt.set_viewport((target_w as f32 / scale, target_h as f32 / scale), scale);
                sync_chrome_core(rt, l, chrome, titlebar);
                #[cfg(target_os = "macos")]
                {
                    self.draw(true);
                    if let Some(l) = self.win.as_mut() && !crate::platform::macos::in_live_resize(&l.window) {
                        l.set_live_resize(false);
                    }
                    self.shell(event_loop);
                }
                #[cfg(not(target_os = "macos"))]
                l.request_redraw();
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(next) = pending_latency && !resized {
            self.apply_frame_latency(next);
        }
        #[cfg(target_os = "windows")]
        {
            self.sync_subpixel_order();
            if self.sync_windows_input_pane_inset()
                && let Some(l) = self.win.as_ref()
            {
                l.request_redraw();
            }
        }
        self.note_edr_screen_change();
    }

    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(unused_variables))]
    pub(super) fn on_resized(&mut self, event_loop: &ActiveEventLoop, size: winit::dpi::PhysicalSize<u32>) {
        let Some(l) = self.win.as_mut() else { return };
                let app = &mut *self.app;
        let scale = l.window.scale_factor() as f32;
        let (chrome, titlebar) = (self.chrome, self.titlebar);
        sync_chrome_core(app.rt_mut(), l, chrome, titlebar);
        let recorded_minimized = if self.life.shown() {
            #[cfg(x11)]
            let known_inner = (!self.wayland).then_some(size);
            #[cfg(not(x11))]
            let known_inner = None;
            let live = l.live_state_with_inner(self.wayland, known_inner);
            let live_minimized = live.minimized;
            self.reopen.record_live(
                live,
                crate::window::state::reopen::use_physical_size(self.wayland),
                self.placement.is_none() && !self.wayland,
                !app.rt().host.fit_height(),
            );
            Some(live_minimized)
        } else {
            None
        };
        #[cfg(target_os = "windows")]
        let maximize_changed = {
            let maximized = l.is_maximized();
            let changed = maximized != l.native.last_maximized;
            l.native.last_maximized = maximized;
            changed
        };
        let minimized = if cfg!(target_os = "macos") {
            false
        } else {
            recorded_minimized.unwrap_or_else(|| l.minimized())
        };
        clear_surface_cover_on_resize(&mut self.life, &mut l.backoff, (size.width, size.height), minimized);
        let was_live = app.rt().live_visible();
        let now_live = self.life.uncovered() && size.width > 0 && size.height > 0 && !minimized;
        app.set_live_visible(now_live);
        // Restored where no occlusion event says so (Windows): as uncovering does, the
        // first frame paints the settled state of what changed meanwhile.
        let restored = !was_live && app.rt().live_visible();
        if restored {
            l.damage.reset();
            #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            l.arm_frame_cap_urgent();
            app.rt_mut().settle_reveal();
        }
        if size.width == 0 || size.height == 0 {
            self.secure_input.set(false);
            #[cfg(x11)]
            l.clear_pending_surface_resize();
            l.stop_pacing();
            l.presented = None;
            app.rt_mut().cancel_timer_frame();
            self.idle = true;
            self.reset_frame_hold();
            #[cfg(target_os = "windows")]
            self.on_resize_sync_event(crate::window::win32::resize_sync::Event::Hide);
            #[cfg(target_os = "windows")]
            {
                self.cancel_direct_manipulation();
                self.reset_windows_input_pane_inset();
            }
            return;
        }
        #[cfg(target_os = "windows")]
        if let Some(dm) = l.native.direct_manipulation.as_ref() {
            dm.resize(size.width, size.height);
        }
        let origin_moved = sync_screen_origin_core(app.rt_mut(), &l.window);
        #[cfg(target_os = "windows")]
        let kb_inset_changed = self.sync_windows_input_pane_inset();
        #[cfg(not(target_os = "windows"))]
        let kb_inset_changed = false;
        #[cfg(target_os = "windows")]
        if maximize_changed {
            self.sync_window_backdrop(true);
        }
        #[cfg(target_os = "windows")]
        if self.try_handle_drag_resize(size, scale, event_loop) {
            return;
        }
        let Some(l) = self.win.as_mut() else { return };
        let gpu = self.gpu.as_ref().map(|(gpu, _)| &**gpu);
        let app = &mut *self.app;
        // A frame Rune moved itself has its drawable and viewport already. On X11, defer
        // `Surface::configure` until `WindowFrame::acquire` so queued `ConfigureNotify` events
        // coalesce to one swapchain recreation per presented frame.
        let (resized, (target_w, target_h)) = l.resize_or_stage_surface(gpu, size, !self.wayland, &mut self.meter);
        #[cfg(target_os = "macos")]
        if (scale - app.rt().window_scale()).abs() > f32::EPSILON {
            if let Some(surface) = &l.surface {
                crate::platform::macos::sync_contents_scale(surface, scale);
            } else if let Some(cpu) = l.native.mode.cpu() {
                cpu.frames.set_scale(f64::from(scale));
            }
        }
        let viewport = (target_w as f32 / scale, target_h as f32 / scale);
        if !resized && viewport == app.rt().window_viewport() && scale == app.rt().window_scale() {
            if restored || origin_moved || kb_inset_changed || app.rt().stale() || self.frame_hold.is_holding() {
                l.request_redraw();
                let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if self.wayland && self.options.transparent {
                self.sync_window_backdrop(false);
            }
            return;
        }
        let asked = FrameMove::take_jump(&mut self.frame_move, viewport);
        if asked { app.rt_mut().step_viewport(viewport, scale) } else { app.rt_mut().set_viewport(viewport, scale) }
        // The user is dragging the edge. AppKit commits the new size when this returns,
        // and a frame drawn later would leave the old one stretched to it until then.
        #[cfg(target_os = "macos")]
        if crate::platform::macos::in_live_resize(&l.window) {
            if FrameMove::take_moving(&mut self.frame_move).is_some() { l.present_with_transaction(false); }
            self.draw(true);
            self.shell(event_loop);
            return;
        }
        // Windows sizes the window in its own loop and shows the new size at once: the
        // swap chain just took it, so a frame drawn later would leave the old pixels
        // stretched over it until then.
        #[cfg(target_os = "windows")]
        if crate::platform::win32::in_size_move(&l.window) {
            self.draw(true);
            self.shell(event_loop);
            return;
        }
        l.request_redraw();
        let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && self.options.transparent {
            self.sync_window_backdrop(false);
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    pub(super) fn on_scale_factor_changed(&mut self, event_loop: &ActiveEventLoop, scale_factor: f64) {
        #[cfg(target_os = "linux")]
        if !self.wayland {
            crate::platform::text_scale::refresh_x11_dpi();
            if self.app.rt_mut().set_system_text_scale(crate::platform::text_scale::cached())
                && let Some(l) = &self.win
            {
                l.request_redraw();
            }
        }
        #[cfg(target_os = "macos")]
        let pending_latency = self.stage_display_frame_latency();
        #[cfg(target_os = "macos")]
        let mut surface_resized = false;
        let Some(l) = self.win.as_mut() else { return };
        let gpu = self.gpu.as_ref().map(|(gpu, _)| &**gpu);
        let app = &mut *self.app;
        let (chrome, titlebar) = (self.chrome, self.titlebar);
        l.damage.reset();
        #[cfg(target_os = "macos")]
        if let Some(shadow) = &l.native.shadow { shadow.redraw(); }
        let scale = scale_factor as f32;
        let size = l.window.inner_size();
        // Still the old scale's size for a normal window: Windows resizes it after this
        // event. A maximised or full-screen window is not resized by winit and already
        // carries the new monitor's size from the preceding `Resized`.
        #[cfg(target_os = "windows")]
        let size = {
            let (width, height) = crate::window::frame::scale_change_size(
                (size.width, size.height),
                f64::from(app.rt().window_scale()),
                scale_factor,
                l.is_maximized(),
                l.is_full_screen(),
            );
            winit::dpi::PhysicalSize::new(width, height)
        };
        if size.width > 0 && size.height > 0 {
            let (resized, (target_w, target_h)) = l.resize_or_stage_surface(gpu, size, !self.wayland, &mut self.meter);
            #[cfg(target_os = "macos")]
            { surface_resized = resized; }
            #[cfg(target_os = "macos")]
            if let Some(surface) = &l.surface {
                crate::platform::macos::sync_contents_scale(surface, scale);
            } else if let Some(cpu) = l.native.mode.cpu() {
                cpu.frames.set_scale(f64::from(scale));
            }
            let viewport = (target_w as f32 / scale, target_h as f32 / scale);
            let rt = app.rt_mut();
            if resized || viewport != rt.window_viewport() || scale != rt.window_scale() {
                rt.set_viewport(viewport, scale);
                sync_chrome_core(rt, l, chrome, titlebar);
                #[cfg(target_os = "macos")]
                {
                    self.draw(true);
                    if let Some(l) = self.win.as_mut() && !crate::platform::macos::in_live_resize(&l.window) {
                        l.set_live_resize(false);
                    }
                    self.shell(event_loop);
                }
                #[cfg(not(target_os = "macos"))]
                {
                    #[cfg(any(target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
                    l.arm_frame_cap_urgent();
                    l.request_redraw();
                    let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
                }
            } else if self.frame_hold.is_holding() {
                l.request_redraw();
                let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if self.wayland && self.options.transparent {
                self.sync_window_backdrop(false);
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(next) = pending_latency && !surface_resized {
            self.apply_frame_latency(next);
        }
        #[cfg(any(target_os = "windows", all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
        self.sync_subpixel_order();
        #[cfg(target_os = "windows")]
        if self.sync_windows_input_pane_inset()
            && let Some(l) = self.win.as_ref()
        {
            l.request_redraw();
        }
        self.note_edr_screen_change();
    }
}
