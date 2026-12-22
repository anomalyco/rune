//! Content-fit window sizing and [`RuntimeCore`] host-request bridges for [`super::HostState`].

use crate::runtime::*;

use super::FitHold;

/// Monotonic last-call-wins whole-app hide/unhide slot stored on [`HostState`].
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct AppHideSlot {
    pending: Option<(std::num::NonZeroU64, crate::AppHideRequest)>,
    last_order: u64,
}

impl HostState {
    #[inline]
    #[doc(hidden)] pub fn window_origin(&self) -> (f32, f32) {
        self.window_origin
    }

    /// Updates the cached global screen origin; returns true when it changed.
    #[inline]
    #[doc(hidden)] pub fn set_window_origin(&mut self, origin: (f32, f32)) -> bool {
        if !origin.0.is_finite() || !origin.1.is_finite() || self.window_origin == origin { return false; }
        self.window_origin = origin;
        true
    }
}

impl HostState {
    /// Asks the window for the content's new height, on this commit's spring. The first
    /// commit, a viewport change and `Tx::instant` jump.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn fit_window(
        &mut self,
        size: (f32, f32),
        viewport: (f32, f32),
        scale: f32,
        reduced_motion: bool,
        headless: bool,
        tx: &Tx,
        first: bool,
    ) {
        // An overlay resizes through its host in window points at `window_scale`, matching
        // `measure_content` and `OverlayCore::canvas_size` under `Cx::zoom`.
        if self.native_overlay {
            let w = if self.content_sizing.fits_width() { self.content_height_from(size.0) } else { self.zoom.window.0 };
            let h = if self.content_sizing.fits_height() { self.content_height_from(size.1) } else { self.zoom.window.1 };
            let next = (w, h);
            if next == self.zoom.window { return; }
            self.overlay_fit = Some(next);
            return;
        }
        if !self.content_sizing.fits_height() { return; }
        let height = size.1.ceil_to(scale).max(1.0);
        let center = self.fit.take_center_on_first_fit();
        if !self.fit.ask(height, viewport.1) { return; }
        let jump = first || tx.commit.snaps() || tx.relayout || reduced_motion;
        // Only a macOS window and headless runs move the frame on a spring.
        if !jump && self.window_resting && (cfg!(target_os = "macos") || headless) { self.fit.hold = FitHold::Asked; }
        let request = crate::window::frame::FrameRequest {
            origin: None,
            size: Some((viewport.0, height)), animate: !jump,
            spring: (!jump).then(|| tx.motion.map_or(crate::tok::motion::DEFAULT, MotionSource::spring)),
            center,
            resize_drag: None,
            automatic: true,
        };
        self.window_frame = Some(self.window_frame.unwrap_or_default().merge(request));
    }

    #[inline]
    #[doc(hidden)] pub fn content_height_from(&self, view_height: f32) -> f32 {
        (view_height * self.zoom.k).ceil_to(self.zoom.window_scale).max(1.0)
    }

    #[inline]
    #[doc(hidden)] pub fn set_fit_height(&mut self, on: bool) {
        self.content_sizing = if on { crate::ContentSizing::FitHeight } else { crate::ContentSizing::Fixed };
    }

    #[inline]
    #[doc(hidden)] pub fn set_color_scheme(&mut self, scheme: crate::ColorScheme) {
        self.color_scheme = scheme;
    }

    #[inline]
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios"), allow(dead_code))]
    #[doc(hidden)] pub fn set_theme_override(&mut self, scheme: Option<crate::ColorScheme>) {
        self.theme_override = scheme;
    }

    #[inline]
    #[doc(hidden)] pub fn set_resize_anchor(&mut self, anchor: crate::ResizeAnchor) {
        self.resize_anchor = anchor;
    }

    /// Latches a whole-app hide/unhide request when `order` is strictly newer than any request
    /// already latched or consumed.
    #[inline]
    #[doc(hidden)] pub fn latch_app_hide(&mut self, order: std::num::NonZeroU64, req: crate::AppHideRequest) {
        if order.get() > self.app_hide.last_order {
            self.app_hide.last_order = order.get();
            self.app_hide.pending = Some((order, req));
        }
    }

    /// Whether a whole-app hide/unhide request is currently latched.
    #[inline]
    #[doc(hidden)] pub fn has_app_hide_request(&self) -> bool { self.app_hide.pending.is_some() }

    /// Takes and clears the latched whole-app hide/unhide request with its monotonic call order.
    #[inline]
    #[doc(hidden)] pub fn take_app_hide_ordered(&mut self) -> Option<(std::num::NonZeroU64, crate::AppHideRequest)> {
        self.app_hide.pending.take()
    }

    /// Takes and clears the latched whole-app hide/unhide request.
    #[inline]
    #[doc(hidden)] pub fn take_app_hide_request(&mut self) -> Option<crate::AppHideRequest> {
        self.app_hide.pending.take().map(|(_, req)| req)
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub const fn fit_height(&self) -> bool {
        matches!(self.content_sizing, crate::ContentSizing::FitHeight)
    }

    /// Someone resized a window that fits its content (not a page's band) to `height`: it
    /// goes back to the content's height.
    #[inline]
    #[doc(hidden)] pub fn fit_resized(&mut self, height: f32, current_height: f32) -> bool {
        self.content_sizing.fits_height() && !self.native_overlay && self.page.is_none() && self.window_resting && self.fit.resized(height, current_height)
    }

    /// Whether this frame holds its motion for the window (see [`FitHold`]).
    #[inline]
    #[doc(hidden)] pub fn fit_frame_holds(&mut self) -> bool {
        self.fit.frame_holds()
    }
}

impl RuntimeCore {
    /// Asks the window for the content's new height, on this commit's spring. The first
    /// commit, a viewport change and `Tx::instant` jump.
    #[inline]
    #[doc(hidden)] pub fn fit_window(&mut self, size: (f32, f32), tx: &Tx, first: bool) {
        self.host.fit_window(size, self.viewport, self.env.scale, self.reduced_motion, self.wall_start.is_none(), tx, first);
    }

    /// Grid-aligned vertical offset (in view points) placing a `fit_content_height` root against
    /// the window's anchored vertical edge (`pins_bottom` or `centers_y`) while the viewport
    /// height differs from the root's fitted target height. Zero at rest, under top anchors, in
    /// web page mode, or for native overlays.
    #[inline]
    #[doc(hidden)] pub fn fit_anchor_offset_for(&self, root_h: f32, anchor: crate::ResizeAnchor) -> f32 {
        if !self.host.content_sizing.fits_height() || self.host.native_overlay || self.host.page.is_some() {
            return 0.0;
        }
        let frac = anchor.vertical_fraction();
        if frac == 0.0 {
            return 0.0;
        }
        let scale = self.env.scale.max(1e-3);
        let fitted = root_h.ceil_to(scale).max(1.0);
        let raw = (self.viewport.1 - fitted) * frac;
        if raw == 0.0 {
            return 0.0;
        }
        let snapped = (raw * scale).round() / scale;
        if snapped == 0.0 { 0.0 } else { snapped }
    }

    /// Current fitted-window vertical anchor offset for the committed root.
    #[inline]
    #[doc(hidden)] pub fn fit_anchor_offset(&self) -> f32 {
        let Some(root) = self.tree.root_slot().map(|r| self.tree.node(r)) else { return 0.0 };
        self.fit_anchor_offset_for(self.node_h(root), self.host.resize_anchor)
    }

    /// The root's natural height at the current width, in window points (the view's times its
    /// zoom), measured without committing, so a window that fits its content can open at that
    /// height.
    #[doc(hidden)] pub fn content_height(&mut self, app: &dyn ViewDriver) -> f32 {
        let measured = self.measure_pass(app, &Tx::default(), false);
        let height = measured.probe_tree.as_deref().and_then(|t| t.root_slot().map(|r| measured.geom(t).h(t.node(r)))).unwrap_or(self.viewport.1);
        self.discard_measured(measured);
        self.host.content_height_from(height)
    }

    /// The root's natural `(width, height)` in window points (view points times `Cx::zoom`),
    /// measured without committing or firing `apply`, `on_layout`, `on_ready`, `poll`, or timers.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn measure_content(&mut self, app: &dyn ViewDriver) -> (f32, f32) {
        let measured = self.measure_pass(app, &Tx::default(), false);
        let zoom = measured.zoom;
        let size = measured.probe_tree.as_deref().and_then(|t| t.root_slot().map(|r| measured.geom(t).size(t.node(r)))).unwrap_or(self.viewport);
        self.discard_measured(measured);
        (size.0 * zoom, size.1 * zoom)
    }

    /// The last committed root element's target `(width, height)` in window points from Taffy
    /// layout (not interpolated spring rects).
    #[cfg(all(any(test, feature = "test-helpers"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn committed_content_size(&self) -> Option<(f32, f32)> {
        let root = self.tree.node(self.tree.root_slot()?);
        let (w, h) = self.node_size(root);
        Some((w * self.host.zoom.k, h * self.host.zoom.k))
    }

    /// Someone resized a window that fits its content (not a page's band) to `height`: it
    /// goes back to the content's height.
    #[inline]
    #[doc(hidden)] pub fn fit_resized(&mut self, height: f32) -> bool {
        self.host.fit_resized(height, self.viewport.1)
    }

    /// Whether this frame holds its motion for the window (see [`FitHold`]).
    #[inline]
    #[doc(hidden)] pub fn fit_frame_holds(&mut self) -> bool {
        self.host.fit_frame_holds()
    }

    /// Takes a pending user-initiated close request (`Tx::request_user_close`).
    #[inline]
    #[doc(hidden)] pub fn take_user_close_request(&mut self) -> bool {
        std::mem::take(&mut self.host.user_close_request)
    }

    /// Takes a latched `Tx::request_urgent_frame` request for the host.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_urgent_frame(&mut self) -> bool {
        std::mem::take(&mut self.host.urgent_frame)
    }

    /// Takes a latched `Tx::hold_frame` request for the host.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_hold_frame(&mut self) -> Option<std::time::Duration> {
        self.host.hold_frame.take()
    }

    /// Whether a user-initiated close request is pending for the host.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn has_user_close_request(&self) -> bool {
        self.host.user_close_request
    }
}
