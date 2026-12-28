//! Atomic outer-frame placement (`WindowHandle::set_outer_frame`) and window zoom
//! (`WindowHandle::zoom`) on `Host`.

use winit::event_loop::ActiveEventLoop;

use super::Host;
#[cfg(not(target_os = "macos"))]
use super::super::stepping::FrameMove;
#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
use crate::window::chrome;
#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
use crate::window::handle::outer_to_inner_logical_size;
use crate::window::handle::sanitize_outer_frame;
#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
use crate::window::is_wayland;

impl Host {
    /// Applies `WindowHandle::set_outer_frame` atomically in logical desktop points.
    #[doc(hidden)] pub fn set_outer_frame(
        &mut self,
        #[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(unused_variables))]
        event_loop: &ActiveEventLoop,
        position: (f64, f64),
        size: (f32, f32),
    ) {
        let Some((position, size)) = sanitize_outer_frame(position, size) else { return };
        self.placement = None;
        self.options.position = None;
        self.options.physical_size = None;
        self.args.size = None;
        self.centered = false;
        self.app.rt_mut().host.fit.set_center_on_first_fit(false);
        self.app.rt_mut().host.window_frame = None;
        self.logical_position = Some(position);
        self.reopen.clear_position();
        self.reopen.clear_size();
        self.supersede_frame_move();
        self.frame_move = None;
        self.revoke_stall_present();

        let (min, max) = self.options.size_limits(self.geometry.min_size);
        let Some(w) = &self.win else {
            self.geometry.size = crate::window::frame::clamp_size(size, min, max);
            return;
        };

        #[cfg(target_os = "macos")]
        {
            if let Some(content) = crate::platform::macos::set_outer_frame(&w.window, position, size) {
                self.geometry.size = content;
            }
            let resized = !self.gpu_loss_failed() && self.sync_surface_size();
            self.sync_origin();
            self.placement_watch.mark_dirty();
            if resized && self.life.shown()
                && let Some(w) = &self.win
            {
                w.request_redraw();
            }
        }

        #[cfg(target_os = "windows")]
        {
            if let Some(plan) = crate::platform::win32::set_outer_frame(&w.window, position, size) {
                if let Some(content) = plan.content_size {
                    self.geometry.size = content;
                    if plan.resized {
                        self.frame_move = Some(FrameMove::jumped(content));
                    }
                }
                if plan.moved || plan.resized {
                    self.sync_origin();
                    self.placement_watch.mark_dirty();
                }
            }
        }

        #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
        {
            let wayland = is_wayland(event_loop);
            if !wayland {
                w.unmaximize();
            }
            let outer = w.window.outer_size();
            let inner = w.window.inner_size();
            let scale = w.window.scale_factor();
            let target_inner = outer_to_inner_logical_size(
                size,
                (outer.width, outer.height),
                (inner.width, inner.height),
                scale,
                min,
                max,
            );
            self.geometry.size = target_inner;
            self.frame_move = Some(FrameMove::jumped(target_inner));
            let applied = chrome::request_inner_size(&w.window, target_inner);
            if let Some(applied) = applied && !self.gpu_loss_failed() {
                self.apply_immediate_resize(applied, true);
            }
            if !wayland && let Some(w) = &self.win {
                w.window.set_outer_position(winit::dpi::Position::Logical(
                    winit::dpi::LogicalPosition::new(position.0, position.1),
                ));
            }
            self.sync_origin();
            self.placement_watch.mark_dirty();
        }
    }

    /// Applies `WindowHandle::zoom` to a shown native window.
    #[doc(hidden)] pub fn zoom(&mut self) {
        self.revoke_stall_present();
        let Some(w) = self.shown_win() else { return };
        if !w.zoom() {
            return;
        }
        self.supersede_frame_move();
        self.frame_move = None;
        #[cfg(target_os = "windows")]
        if let Some(w) = self.shown_win() {
            crate::platform::win32::apply_window_styles(&w.window, &self.windows_window);
            self.reapply_win32_opacity();
        }
        #[cfg(target_os = "macos")]
        if let Some(w) = self.shown_win() {
            let maximized = w.is_maximized();
            self.app.rt_mut().set_maximized(maximized);
        }
        self.sync_origin();
        self.placement_watch.mark_dirty();
    }

    /// Dispatches a queued `WakeEvent::Window` through [`WindowHandle`]'s visibility fence so
    /// stale queued `Show`/`Hide` events cannot overwrite a newer synchronous `place_in_parent`
    /// or `hide_now`.
    #[doc(hidden)] pub fn handle_window_wake(
        &mut self,
        event_loop: &ActiveEventLoop,
        request: crate::app::WindowRequest,
    ) {
        use crate::window::handle::transient::VisibilityAction;
        match self.native_handle.decide_visibility(&request) {
            VisibilityAction::Skip => {}
            VisibilityAction::PlacedShow => {
                let _ = self.native_handle.take_placed_frame_dirty();
                self.sync_placed_in_parent(event_loop);
            }
            VisibilityAction::Show => {
                if self.native_handle.take_placed_frame_dirty() {
                    self.sync_placed_in_parent_frame();
                }
                self.show(event_loop);
            }
            VisibilityAction::Open => {
                if self.native_handle.take_placed_frame_dirty() {
                    self.sync_placed_in_parent_frame();
                }
                self.window_request(event_loop, request);
            }
            VisibilityAction::Hide => self.hide(event_loop),
            VisibilityAction::Close => self.close_programmatic(event_loop),
        }
    }

    /// Syncs stored host geometry, surface size, and origin after a synchronous
    /// `WindowHandle::place_in_parent(Some(_))` moved or resized the native window.
    fn sync_placed_in_parent_frame(&mut self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.placement = None;
            self.options.position = None;
            self.options.physical_size = None;
            self.args.size = None;
            self.centered = false;
            self.app.rt_mut().host.fit.set_center_on_first_fit(false);
            self.app.rt_mut().host.window_frame = None;
            self.reopen.clear_position();
            self.reopen.clear_size();
            self.supersede_frame_move();
            self.frame_move = None;
            self.revoke_stall_present();
            if let Some(w) = &self.win {
                if let Some((outer, _, _)) = crate::platform::macos::window_geometry(&w.window) {
                    self.logical_position = Some((f64::from(outer[0]), f64::from(outer[1])));
                }
                if let Some(content) =
                    crate::platform::macos::transient::current_content_size(&w.window)
                {
                    self.geometry.size = content;
                }
            }
            let resized = self.win.is_some() && !self.gpu_loss_failed() && self.sync_surface_size();
            self.sync_origin();
            self.placement_watch.mark_dirty();
            resized
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Completes host-side show bookkeeping after a synchronous `place_in_parent(Some(_))`
    /// without taking keyboard focus (even for launcher panels).
    fn sync_placed_in_parent(&mut self, event_loop: &ActiveEventLoop) {
        let resized = self.sync_placed_in_parent_frame();
        let already_shown =
            self.life.shown() && self.win.as_ref().is_some_and(|w| w.is_visible_native());
        if already_shown {
            if resized && let Some(w) = &self.win {
                w.request_redraw();
            }
            return;
        }
        if let Some(t) = self.gpu_telemetry.as_deref_mut() {
            t.invalidate_gpu_meta();
        }
        self.reveal(event_loop, crate::window::state::Reveal::Show, None);
        #[cfg(target_os = "macos")]
        if self.native_handle.is_concealed()
            && let Some(w) = &self.win
        {
            let _ = crate::platform::macos::set_alpha(&w.window, 0.0);
        }
    }
}
