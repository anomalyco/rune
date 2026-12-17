//! Frame presentation, `xdg_surface.ack_configure`, `xdg_popup.reposition`, and legacy integer
//! `set_buffer_scale` transitions for [`super::controller::DisplayPopups`].

#![forbid(unsafe_code)]

use rune_wayland::Proxy;

use super::super::positioner::{
    FRACTIONAL_SCALE_DENOMINATOR, ParentGeometry, XDG_SHELL_V3, XdgPositionerParams,
    buffer_scale_for_factor, compute_popup_buffer_layout, requires_viewport_scale,
};
use super::controller::DisplayPopups;
use super::types::{
    PopupProxies, WirePopupKey, WirePopupPhase, WireScaleState, apply_wire_scale_state,
    build_positioner, cancel_frame_callback, reposition_parent_geometry, request_frame_callback,
};
use crate::platform::wayland::foreign_connection_is_dead;
use crate::popup::{PopupFallbackReason, PopupPlacement, PresentOutcome};
use crate::runtime::RuntimeCore;

impl DisplayPopups {
    /// Acknowledges `xdg_surface.configure(serial)`, applies `set_window_geometry` and buffer /
    /// viewport scale atomically right before presenting the rendered `RuntimeCore` buffer, and
    /// transitions the wire phase to [`WirePopupPhase::Mapped`] only after commit succeeds.
    #[doc(hidden)] pub fn commit_configured(
        &mut self,
        key: WirePopupKey,
        serial: u32,
        width: f32,
        height: f32,
        scale_factor: f32,
        rt: &mut RuntimeCore,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        self.present_inner(key, Some(serial), width, height, scale_factor, rt)
    }

    /// Presents an updated frame for an already-mapped popup without sending `ack_configure`.
    #[doc(hidden)] pub fn present_frame(
        &mut self,
        key: WirePopupKey,
        width: f32,
        height: f32,
        scale_factor: f32,
        rt: &mut RuntimeCore,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        self.present_inner(key, None, width, height, scale_factor, rt)
    }

    fn present_inner(
        &mut self,
        key: WirePopupKey,
        configure_serial: Option<u32>,
        width: f32,
        height: f32,
        scale_factor: f32,
        rt: &mut RuntimeCore,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        if self.is_dead() {
            return Err(PopupFallbackReason::BackendError);
        }
        let Some(staged) = self.state.staged.get_mut(&key) else {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        };
        match (configure_serial, staged.phase) {
            (_, WirePopupPhase::Done) => return Err(PopupFallbackReason::ParentPopupNotMapped),
            (None, WirePopupPhase::PendingConfigure | WirePopupPhase::Configured { .. }) => {
                return Err(PopupFallbackReason::ParentPopupNotMapped);
            }
            _ => {}
        }
        // Gate subsequent commits on `wl_surface.frame` so hidden/occluded popups do not stall
        // in Mesa's 1 s FIFO acquire wait when `wp_fifo_v1` is absent.
        if !staged.frame_state.ready() {
            return Ok(PresentOutcome::DeferredForFrameCallback);
        }
        let Some(proxies) = self.popups.get_mut(&key) else {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        };
        let PopupProxies {
            gpu_surface,
            viewport,
            xdg_surface,
            wl_surface,
            ..
        } = proxies;
        let Some(surface) = gpu_surface.as_mut() else {
            return Err(PopupFallbackReason::NoSurfaceRenderer);
        };
        // `wp_fractional_scale_v1` stays the sole authority once reported for this surface.
        let pref_120 = staged.scale_state.preferred_fractional_120();
        let eff_scale = pref_120.map_or(scale_factor, |s| {
            (f64::from(s) / f64::from(FRACTIONAL_SCALE_DENOMINATOR)) as f32
        });
        let layout = compute_popup_buffer_layout(
            width,
            height,
            eff_scale,
            pref_120,
            viewport.is_some(),
            wl_surface.version(),
            surface.max_texture_dim(),
            staged.shadow_insets,
        )?;
        let (queue, qh, backend) = (&self.queue, self.queue.handle(), self.conn.backend());
        let (scale_state, frame_state) = (&mut staged.scale_state, &mut staged.frame_state);
        let frame_callbacks = &mut self.state.frame_callbacks;
        let mut requested_cb = None;
        let res = surface.configure_and_present(layout, rt, &mut || {
            if let Some(serial) = configure_serial {
                xdg_surface.ack_configure(serial);
                xdg_surface.set_window_geometry(
                    layout.shadow_insets,
                    layout.shadow_insets,
                    layout.logical_width,
                    layout.logical_height,
                );
            }
            apply_wire_scale_state(wl_surface, viewport.as_ref(), scale_state, layout);
            requested_cb = request_frame_callback(
                key,
                wl_surface,
                &qh,
                &backend,
                frame_state,
                frame_callbacks,
            );
            queue.flush().ok();
        });
        match res {
            Ok(PresentOutcome::Presented) => {
                staged.phase = WirePopupPhase::Mapped {
                    width: layout.logical_width,
                    height: layout.logical_height,
                };
                if self.queue.flush().is_err() && foreign_connection_is_dead(&self.conn) {
                    self.dead = true;
                    return Err(PopupFallbackReason::BackendError);
                }
                Ok(PresentOutcome::Presented)
            }
            Ok(d @ (PresentOutcome::Deferred | PresentOutcome::DeferredForFrameCallback)) => Ok(d),
            Err(reason) => {
                if let Some(cb_id) = requested_cb {
                    let dead = foreign_connection_is_dead(&self.conn);
                    if dead {
                        self.dead = true;
                    }
                    cancel_frame_callback(key, cb_id, dead, &backend, frame_state, frame_callbacks);
                }
                Err(reason)
            }
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn ack_configure(
        &mut self,
        key: WirePopupKey,
        serial: u32,
        width: f32,
        height: f32,
    ) {
        if self.is_dead() {
            return;
        }
        if let Some(proxies) = self.popups.get(&key) {
            proxies.xdg_surface.ack_configure(serial);
            let w = (width.round().clamp(1.0, i32::MAX as f32)) as i32;
            let h = (height.round().clamp(1.0, i32::MAX as f32)) as i32;
            let bleed = self.state.staged.get(&key).map_or(0, |s| s.shadow_insets);
            proxies
                .xdg_surface
                .set_window_geometry(bleed, bleed, w, h);
            if let Some(staged) = self.state.staged.get_mut(&key)
                && staged.phase != WirePopupPhase::Done
            {
                staged.phase = WirePopupPhase::Mapped {
                    width: w,
                    height: h,
                };
            }
            self.queue.flush().ok();
        }
    }

    #[doc(hidden)] pub fn reposition(
        &mut self,
        key: WirePopupKey,
        placement: &PopupPlacement,
        scale_factor: f32,
        token: u32,
        root_window_geometry: Option<ParentGeometry>,
    ) -> Result<(), PopupFallbackReason> {
        if self.is_dead() {
            return Err(PopupFallbackReason::BackendError);
        }
        if self
            .state
            .staged
            .get(&key)
            .is_some_and(|s| s.phase == WirePopupPhase::Done)
        {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        }
        let proxies = self
            .popups
            .get(&key)
            .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
        let version = proxies.xdg_popup.version();
        if version < XDG_SHELL_V3 {
            return Err(PopupFallbackReason::RepositionUnsupported);
        }
        let parent_geometry =
            reposition_parent_geometry(key, &self.state.staged, root_window_geometry);
        let params =
            XdgPositionerParams::from_placement(placement, scale_factor, version, parent_geometry)
                .ok_or(PopupFallbackReason::InvalidPlacement)?;
        let positioner = build_positioner(&self.wm_base, &self.queue.handle(), &params);
        proxies.xdg_popup.reposition(&positioner, token);
        positioner.destroy();
        if let Some(staged) = self.state.staged.get_mut(&key) {
            staged.parent_geometry = parent_geometry;
            staged.requested_width = params.width;
            staged.requested_height = params.height;
        }
        if self.queue.flush().is_err() && foreign_connection_is_dead(&self.conn) {
            self.dead = true;
            return Err(PopupFallbackReason::BackendError);
        }
        Ok(())
    }

    #[doc(hidden)] pub fn set_buffer_scale(
        &mut self,
        key: WirePopupKey,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason> {
        if self.is_dead() {
            return Err(PopupFallbackReason::BackendError);
        }
        let Some(proxies) = self.popups.get(&key) else {
            return Ok(());
        };
        if proxies.viewport.is_some() {
            return Ok(());
        }
        if requires_viewport_scale(scale_factor) {
            return Err(PopupFallbackReason::UnsupportedFractionalScale);
        }
        let scale = buffer_scale_for_factor(scale_factor);
        if scale > 1 && proxies.wl_surface.version() < 3 {
            return Err(PopupFallbackReason::UnsupportedFractionalScale);
        }
        if proxies.wl_surface.version() >= 3
            && let Some(staged) = self.state.staged.get_mut(&key)
            && let WireScaleState::Integer { sent_buffer_scale } = &mut staged.scale_state
            && *sent_buffer_scale != Some(scale)
        {
            proxies.wl_surface.set_buffer_scale(scale);
            *sent_buffer_scale = Some(scale);
            self.queue.flush().ok();
        }
        Ok(())
    }
}
