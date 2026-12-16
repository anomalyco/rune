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
    pub(in crate::window) fn set_outer_frame(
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

        #[cfg(target_os = "macos")]
        self.revoke_metal_pose_lease();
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
    pub(in crate::window) fn zoom(&mut self) {
        #[cfg(target_os = "macos")]
        self.revoke_metal_pose_lease();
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
}
