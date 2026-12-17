//! An overlay's XWayland backing, for a Wayland compositor without layer-shell.

use super::*;

impl OverlayCore {
    /// The compositor has no layer-shell (GNOME): an overlay that takes no input shows on
    /// XWayland when there is one, and so does one that takes the pointer when its host opted
    /// in (`OverlayOptions::xwayland_input`).
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)] pub fn xwayland(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop) -> Option<Live> {
        let input = self.options.input.resolved(self.interactive);
        if !xwayland_allowed(input, self.options.keys, self.options.xwayland_input) { return None; }
        let wake = crate::sync::lock_unpoisoned(&self.shared.wake).clone();
        let surface = crate::platform::x11::xwayland::XwaylandSurface::new(
            self.name,
            self.at,
            &self.options,
            self.pointer_edge,
            self.effective_sizing_mode(),
            input,
            wake,
            Some(event_loop),
        )?;
        let scale = surface.scale();
        // Size the GPU surface, layout viewport, hit regions and pointer bounds to the X11
        // window's actual logical dimensions (`size / scale`), which on fractional Wayland
        // scales (e.g. GNOME at 125%) differ from winit's integer `wl_output` scale.
        let prev_size = self.at.size;
        self.at.size = surface.logical_size();
        let unsupported = OverlaySupport::Unsupported;
        crate::sync::lock_unpoisoned(&self.shared.native).1 = crate::OverlayCapabilities::placed(unsupported, unsupported, unsupported);
        let live = self.attach(app, Backing::Xwayland(Box::new(surface)), scale);
        if live.is_none() {
            self.at.size = prev_size;
        }
        live
    }

    #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    #[doc(hidden)] pub fn xwayland(&mut self, _app: &mut dyn OverlayApp, _event_loop: &ActiveEventLoop) -> Option<Live> {
        None
    }

    /// Updates `self.at.size` to the XWayland window's actual logical dimensions (`actual`) and
    /// returns whether the configured GPU swapchain, layout viewport, or live scale differs and
    /// needs `rescale`.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
    #[doc(hidden)] pub fn sync_xwayland_size(
        &mut self,
        configured_px: (u32, u32),
        viewport: (f32, f32),
        live_scale: f32,
        actual: (f32, f32),
        scale: f32,
        max_dim: u32,
    ) -> bool {
        self.at.size = actual;
        xwayland_needs_rescale(configured_px, viewport, live_scale, actual, scale, max_dim)
    }

    /// Re-places a live XWayland surface, syncs `self.at.size` to the X11 window's actual
    /// logical dimensions, and rescales the GPU surface and layout viewport if anything changed.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)] pub fn place_xwayland(&mut self, app: &mut dyn OverlayApp, event_loop: Option<&ActiveEventLoop>) {
        let mode = self.effective_sizing_mode();
        let Some((actual, scale, configured_px, live_scale)) = (match self.surface.live_mut() {
            Some(Live { backing: Backing::Xwayland(surface), config, scale: live_scale, .. }) => {
                surface.place(self.at, &self.options, self.pointer_edge, mode, event_loop);
                Some((surface.logical_size(), surface.scale(), (config.width, config.height), *live_scale))
            }
            _ => None,
        }) else {
            return;
        };
        let Some(gpu) = self.gpu.clone() else {
            self.at.size = actual;
            return;
        };
        let max_dim = crate::window::max_surface_dim(Some(&gpu));
        let viewport = app.rt().window_viewport();
        if self.sync_xwayland_size(configured_px, viewport, live_scale, actual, scale, max_dim) {
            if let Some(live) = self.surface.live_mut() {
                live.scale = 0.0;
            }
            self.rescale(app, &gpu, scale);
        }
    }
}

/// Whether a live XWayland overlay's configured swapchain, layout viewport, or live scale differs
/// from the X11 window's actual logical size `actual` at `scale`.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn xwayland_needs_rescale(
    configured_px: (u32, u32),
    viewport: (f32, f32),
    live_scale: f32,
    actual: (f32, f32),
    scale: f32,
    max_dim: u32,
) -> bool {
    let want_px = super::surface::overlay_rescale_size(actual, scale, max_dim);
    configured_px != want_px
        || viewport != actual
        || (live_scale - scale).abs() >= f32::EPSILON
}

/// Whether an overlay may show on XWayland: one that takes no input always may; one that takes
/// the pointer only by its host's opt-in; one that asks for keys never does.
#[cfg_attr(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")), allow(dead_code))]
#[doc(hidden)] pub fn xwayland_allowed(input: OverlayInput, keys: KeyPolicy, opted_in: bool) -> bool {
    !keys.takes_keys() && (input == OverlayInput::None || opted_in)
}

/// Visibility and input state of an `XwaylandSurface`.
///
/// A surface starts `Hidden` (unmapped, `NO_EVENT`, empty input shape) so a prewarmed overlay
/// never captures clicks before its first `show()`. Showing transitions it to `Shown`, draining
/// any stray events, applying the pending input policy, mapping the window above siblings, and
/// starting the socket watch when input is enabled.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SurfaceState {
    Hidden { input: OverlayInput, can_watch: bool },
    Shown { input: OverlayInput, can_watch: bool, watching: bool },
}

#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SurfaceEvent {
    Show,
    SetInput(OverlayInput),
}

#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SurfaceEffect {
    Drain,
    ApplyInput(OverlayInput),
    MapAbove,
    StartWatch,
}

#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
impl SurfaceState {
    #[doc(hidden)] pub fn new(input: OverlayInput, has_wake: bool) -> Self {
        Self::Hidden { input, can_watch: input != OverlayInput::None && has_wake }
    }

    #[doc(hidden)] pub fn shown(self) -> bool {
        matches!(self, Self::Shown { .. })
    }

    /// The input policy currently active on the X11 window (`None` while hidden).
    #[doc(hidden)] pub fn active_input(self) -> OverlayInput {
        match self {
            Self::Hidden { .. } => OverlayInput::None,
            Self::Shown { input, .. } => input,
        }
    }

    /// Whether hit regions should be pushed to the X11 input shape now.
    #[doc(hidden)] pub fn accepts_regions(self) -> bool {
        matches!(self, Self::Shown { input: OverlayInput::Regions, .. })
    }
}

#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn step(state: &mut SurfaceState, event: SurfaceEvent) -> crate::machine::Effects<SurfaceEffect> {
    use crate::machine::Effects;
    match (*state, event) {
        (SurfaceState::Hidden { input, can_watch }, SurfaceEvent::Show) => {
            let watching = can_watch && input != OverlayInput::None;
            *state = SurfaceState::Shown { input, can_watch, watching };
            let mut effects = Effects::one(SurfaceEffect::Drain);
            if input != OverlayInput::None { effects.push(SurfaceEffect::ApplyInput(input)); }
            effects.push(SurfaceEffect::MapAbove);
            if watching { effects.push(SurfaceEffect::StartWatch); }
            effects
        }
        (SurfaceState::Shown { .. }, SurfaceEvent::Show) => Effects::none(),
        (SurfaceState::Hidden { can_watch, .. }, SurfaceEvent::SetInput(next)) => {
            let next = if can_watch { next } else { OverlayInput::None };
            *state = SurfaceState::Hidden { input: next, can_watch };
            Effects::none()
        }
        (SurfaceState::Shown { input, can_watch, watching }, SurfaceEvent::SetInput(next)) => {
            let next = if can_watch { next } else { OverlayInput::None };
            if next == input { return Effects::none(); }
            let start_watch = !watching && can_watch && next != OverlayInput::None;
            *state = SurfaceState::Shown { input: next, can_watch, watching: watching || start_watch };
            if start_watch {
                Effects::two(SurfaceEffect::ApplyInput(next), SurfaceEffect::StartWatch)
            } else {
                Effects::one(SurfaceEffect::ApplyInput(next))
            }
        }
    }
}
