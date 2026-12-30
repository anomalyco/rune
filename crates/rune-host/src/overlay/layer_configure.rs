//! Non-blocking initial-configure lifecycle for Wayland `zwlr_layer_shell_v1` overlays.
//!
//! `LayerSurface::new` commits (bufferless) and flushes without waiting for the compositor's
//! first `configure`. While configuring, the overlay owns the `LayerSurface` here with no
//! `wgpu::Surface`, stays live for winit's `wake_on_wayland_read`, draws nothing, and ignores
//! no other host's frames or timers. When `configure` lands on a normal event-loop turn, the
//! overlay attaches its GPU surface at the configured size and scale and draws immediately;
//! `closed`, bound-output removal, a dead display connection, or hiding/recreating ends the
//! wait cleanly.

use super::*;
#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
use crate::machine::Effects;
#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
use crate::platform::layer_shell_machine::scale::SurfaceScale;

/// Where a Wayland layer-shell overlay sits between initial bufferless commit and its first
/// compositor `configure`.
#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Phase {
    /// No Wayland layer surface is waiting for its initial `configure`.
    #[default]
    Idle,
    /// A `LayerSurface` has sent its initial bufferless commit and is waiting for its first
    /// `zwlr_layer_surface_v1.configure`. `scale` starts from the target monitor's scale and
    /// updates if `wp_fractional_scale_v1.preferred_scale` or `wl_surface.preferred_buffer_scale`
    /// arrives before `configure`.
    Configuring { scale: SurfaceScale },
}

#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Event {
    /// A new unconfigured `LayerSurface` was created and committed with initial monitor `scale`.
    Started { scale: SurfaceScale },
    /// `wp_fractional_scale_v1.preferred_scale` or `wl_surface.preferred_buffer_scale` arrived
    /// before the initial `configure`.
    Scale(SurfaceScale),
    /// The initial `zwlr_layer_surface_v1.configure` arrived (with optional scale from the same
    /// dispatch).
    Configured { width: u32, height: u32, scale: Option<SurfaceScale> },
    /// The compositor sent `closed` on a live output or the display connection failed fatally
    /// before the initial `configure`.
    Closed,
    /// The surface's `wl_output` went away (`wl_registry.global_remove`) before the initial
    /// `configure`: hide without failing the overlay.
    OutputGone,
    /// The overlay hid, changed target display, released its surface, closed, or entered terminal
    /// GPU loss before the initial `configure`.
    Cancel,
}

#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// Create the GPU surface for the now-configured `LayerSurface` at `(width, height)`
    /// (0 on a side keeps the requested size) and backing `scale`, then finish ready/reveal.
    Attach { width: u32, height: u32, scale: SurfaceScale },
    /// Drop the unconfigured `LayerSurface` and report it closed/unavailable.
    FailClosed,
    /// Drop the unconfigured `LayerSurface` and hide without recording a failure.
    OutputGone,
    /// Drop the unconfigured `LayerSurface` quietly (hidden, recreated, or released).
    DropLayer,
}

/// Outcome of attempting to start a Wayland layer surface before its initial `configure`.
#[cfg_attr(
    not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum StartLayer {
    /// Surface created and waiting for its initial `configure`.
    Started,
    /// Targeted display is already gone: make no fallback surface and report no failure.
    OutputGone,
    /// Compositor lacks layer-shell or display connection failed: fall back to XWayland/toplevel.
    Fallback,
    /// Role-specific surface (such as `WaylandSurface::SessionLock`) failed and must not fall
    /// back to XWayland, a toplevel, or an ordinary window.
    Failed(&'static str),
}

#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub fn step(phase: &mut Phase, event: Event) -> Effects<Effect> {
    match (*phase, event) {
        (Phase::Idle, Event::Started { scale }) => {
            *phase = Phase::Configuring { scale: scale.normalized() };
            Effects::none()
        }
        (Phase::Configuring { .. }, Event::Started { scale }) => {
            *phase = Phase::Configuring { scale: scale.normalized() };
            Effects::one(Effect::DropLayer)
        }
        (Phase::Configuring { .. }, Event::Scale(scale)) => {
            *phase = Phase::Configuring { scale: scale.normalized() };
            Effects::none()
        }
        (Phase::Idle, Event::Scale(_)) => Effects::none(),
        (Phase::Configuring { scale: initial }, Event::Configured { width, height, scale }) => {
            let final_scale = scale.unwrap_or(initial).normalized();
            *phase = Phase::Idle;
            Effects::one(Effect::Attach { width, height, scale: final_scale })
        }
        (Phase::Idle, Event::Configured { .. }) => Effects::none(),
        (Phase::Configuring { .. }, Event::Closed) => {
            *phase = Phase::Idle;
            Effects::one(Effect::FailClosed)
        }
        (Phase::Idle, Event::Closed) => Effects::none(),
        (Phase::Configuring { .. }, Event::OutputGone) => {
            *phase = Phase::Idle;
            Effects::one(Effect::OutputGone)
        }
        (Phase::Idle, Event::OutputGone) => Effects::none(),
        (Phase::Configuring { .. }, Event::Cancel) => {
            *phase = Phase::Idle;
            Effects::one(Effect::DropLayer)
        }
        (Phase::Idle, Event::Cancel) => Effects::none(),
    }
}

/// Owned subsystem state inside [`OverlayCore`] for a Wayland layer surface awaiting its first
/// compositor `configure`.
#[derive(Default)]
#[doc(hidden)] pub struct PendingLayer {
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)] pub phase: Phase,
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub layer: Option<crate::platform::layer_shell::LayerSurface>,
}

impl PendingLayer {
    #[doc(hidden)] pub fn is_pending(&self) -> bool {
        #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            !matches!(self.phase, Phase::Idle)
        }
        #[cfg(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
        {
            false
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn layer(&self) -> Option<&crate::platform::layer_shell::LayerSurface> {
        self.layer.as_ref()
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn layer_mut(&mut self) -> Option<&mut crate::platform::layer_shell::LayerSurface> {
        self.layer.as_mut()
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn is_live(&self) -> bool {
        self.layer.as_ref().is_some_and(crate::platform::layer_shell::LayerSurface::is_live)
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn has_pending_events(&self) -> bool {
        self.layer.as_ref().is_some_and(crate::platform::layer_shell::LayerSurface::has_pending_events)
    }
}

impl OverlayCore {
    #[doc(hidden)] pub fn has_pending_layer(&self) -> bool {
        self.pending_layer.is_pending()
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn has_live_pending_layer(&self) -> bool {
        self.pending_layer.is_live()
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn has_pending_layer_events(&self) -> bool {
        self.pending_layer.has_pending_events()
    }

    /// Cancels and drops any Wayland layer surface waiting for its initial `configure`. Returns
    /// `true` when a pending layer surface was destroyed.
    #[doc(hidden)] pub fn cancel_pending_layer(&mut self) -> bool {
        #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            let effects = step(&mut self.pending_layer.phase, Event::Cancel);
            let dropped = effects.into_iter().any(|effect| effect == Effect::DropLayer);
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            let had_layer = self.pending_layer.layer.take().is_some();
            #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            let had_layer = false;
            dropped || had_layer
        }
        #[cfg(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
        {
            false
        }
    }

    /// Updates placement and commits on a Wayland layer surface that is still awaiting its first
    /// `configure`.
    #[doc(hidden)] pub fn resize_pending_layer(&mut self) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(layer) = self.pending_layer.layer_mut() {
            layer.place(self.at);
            layer.commit();
        }
    }

    /// Creates and commits a Wayland layer surface without blocking for its initial `configure`.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn start_layer(&mut self, event_loop: &ActiveEventLoop, showing: bool, rt: &RuntimeCore) -> StartLayer {
        use winit::platform::wayland::MonitorHandleExtWayland;
        use winit::raw_window_handle::HasDisplayHandle;

        let Ok(display) = event_loop.display_handle() else { return StartLayer::Fallback };
        let display = display.as_raw();
        // Resolve explicit targets against connected monitors, and `DisplayTarget::UnderPointer`
        // from Rune's tracked pointer output -> focused window output -> primary -> compositor default.
        // If a specific display was targeted and is already gone, make no surface on another output.
        let monitors: Vec<_> = event_loop.available_monitors().collect();
        let output_ids: Vec<u32> = monitors.iter().map(|m| m.native_id()).collect();
        let primary_id = event_loop
            .primary_monitor()
            .and_then(|p| monitors.iter().find(|m| crate::overlay::options::same_monitor(m, &p)).map(|m| m.native_id()));
        let display_key = crate::platform::wayland::pointer::display_key(display);
        let under_pointer = crate::platform::wayland::pointer::resolve_under_pointer_output(
            display_key,
            &output_ids,
            primary_id,
        );
        let output = match super::lifetime::resolve_wayland_output(
            &self.options.display,
            |id| monitors.iter().find(|m| id.matches_monitor(m)).map(|m| m.native_id()),
            |id| output_ids.contains(&id),
            under_pointer,
        ) {
            super::lifetime::WaylandOutputTarget::Any => None,
            super::lifetime::WaylandOutputTarget::Output(id) => Some(id),
            super::lifetime::WaylandOutputTarget::Gone => return StartLayer::OutputGone,
        };
        let monitor = monitor(event_loop, &self.options.display);
        let output_area = monitor.as_ref().map(|m| super::placement::monitor_logical_area(event_loop, m));
        let pointer_anchor = crate::platform::wayland::pointer::pointer_position_for_output(
            display_key,
            output.or_else(|| monitor.as_ref().map(|m| m.native_id())),
        );
        let secure_focus = rt.has_secure_focus();
        let drop_key = Self::layer_drop_sync_key(rt);
        let drop_interest = Self::layer_drop_interest(rt);
        let hold_keys = showing && self.key_hold.is_held();
        let mut layer = if self.wayland_surface == crate::WaylandSurface::SessionLock {
            let Some(lock_output) = output.or(primary_id).or_else(|| output_ids.first().copied()) else {
                return StartLayer::OutputGone;
            };
            match crate::platform::layer_shell::LayerSurface::new_session_lock(
                display,
                self.name,
                self.interactive,
                &self.options,
                lock_output,
            ) {
                Ok(layer) => layer,
                Err(crate::platform::layer_shell::NewError::OutputGone) => return StartLayer::OutputGone,
                Err(crate::platform::layer_shell::NewError::DuplicateOutput) => {
                    return StartLayer::Failed("output already has a session lock surface");
                }
                Err(crate::platform::layer_shell::NewError::NoActiveLock) => {
                    return StartLayer::Failed("no active session lock");
                }
                Err(crate::platform::layer_shell::NewError::Unavailable) => {
                    return StartLayer::Failed("session lock surface is unavailable");
                }
            }
        } else {
            match crate::platform::layer_shell::LayerSurface::new_anchored(
                display,
                self.name,
                self.at,
                self.interactive,
                &self.options,
                self.pointer_edge,
                self.wayland_layer,
                output,
                hold_keys,
                output_area,
                pointer_anchor,
                drop_interest,
            ) {
                Ok(layer) => layer,
                Err(crate::platform::layer_shell::NewError::OutputGone) => return StartLayer::OutputGone,
                Err(crate::platform::layer_shell::NewError::DuplicateOutput)
                | Err(crate::platform::layer_shell::NewError::NoActiveLock)
                | Err(crate::platform::layer_shell::NewError::Unavailable) => return StartLayer::Fallback,
            }
        };
        let scale = SurfaceScale::from_monitor(
            monitor.as_ref().map_or(1.0, |m| m.scale_factor()),
            layer.uses_fractional_scale(),
        );
        if let Some(ns) = &self.outside_namespace {
            layer.configure_outside_with(
                ns.clone(),
                showing.then(|| self.outside_area.clone()).flatten(),
                self.outside_all_outputs,
                self.outside_layer,
                self.outside_hole_frame,
            );
        }
        layer.set_drop_interest(drop_interest);
        layer.set_secure_focus(secure_focus);
        // Clone the waker out first: an `if let` scrutinee's guard lives through its body, which
        // would hold `shared.wake` across `watch_exclusive_keys`.
        let wake = crate::sync::lock_unpoisoned(&self.shared.wake).clone();
        if let Some(wake) = wake {
            layer.watch_exclusive_keys(wake, hold_keys);
        }
        self.wayland_globals = Some(layer.globals_handle());
        let mut caps = crate::OverlayCapabilities::placed(
            OverlaySupport::Unsupported,
            if layer.supports_keys() { OverlaySupport::Supported } else { OverlaySupport::Unsupported },
            OverlaySupport::Unsupported,
        );
        caps.idle_inhibit = if layer.supports_idle_inhibit() {
            OverlaySupport::Supported
        } else {
            OverlaySupport::Unsupported
        };
        caps.shortcuts_inhibit = if layer.supports_shortcuts_inhibit() {
            OverlaySupport::Supported
        } else {
            OverlaySupport::Unsupported
        };
        caps.outside = if self.outside_namespace.is_some() && layer.supports_outside() {
            OverlaySupport::Supported
        } else {
            OverlaySupport::Unsupported
        };
        crate::sync::lock_unpoisoned(&self.shared.native).1 = caps;
        let effects = step(&mut self.pending_layer.phase, Event::Started { scale });
        if effects.into_iter().any(|effect| effect == Effect::DropLayer) {
            self.pending_layer.layer = None;
        }
        self.pending_layer.layer = Some(layer);
        self.layer_drop_sync = Some(drop_key);
        StartLayer::Started
    }

    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)] pub fn start_layer(&mut self, _event_loop: &ActiveEventLoop, _showing: bool, _rt: &RuntimeCore) -> StartLayer {
        StartLayer::Fallback
    }

    /// Dispatches queued Wayland events for a pending layer surface without reading the socket.
    /// Attaches the GPU surface once the initial `configure` arrives, or tears down cleanly on
    /// compositor `closed`, bound-output removal, or fatal display error.
    #[doc(hidden)] pub fn poll_pending_layer(&mut self, app: &mut dyn OverlayApp) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.sync_layer_drop_interest(app.rt());
            let Some(layer) = self.pending_layer.layer_mut() else { return };
            let changes = layer.dispatch();
            if let Some(kind) = changes.closed {
                let reason = layer.close_reason().map(str::to_owned);
                let event = match kind {
                    crate::platform::layer_shell_machine::readiness::CloseKind::Closed => Event::Closed,
                    crate::platform::layer_shell_machine::readiness::CloseKind::OutputGone => Event::OutputGone,
                };
                let effects = step(&mut self.pending_layer.phase, event);
                self.pending_layer.layer = None;
                for effect in effects {
                    match effect {
                        Effect::FailClosed => self.layer_closed(app, reason.as_deref()),
                        Effect::OutputGone => self.layer_output_gone(app),
                        Effect::Attach { .. } | Effect::DropLayer => {}
                    }
                }
                return;
            }
            if !layer.is_configured() {
                if let Some(scale) = changes.scale {
                    let _ = step(&mut self.pending_layer.phase, Event::Scale(scale));
                }
                return;
            }
            let (width, height) = changes.size.unwrap_or((0, 0));
            let effects = step(
                &mut self.pending_layer.phase,
                Event::Configured { width, height, scale: changes.scale },
            );
            let Some(Effect::Attach { width, height, scale }) = effects.into_iter().next() else {
                self.pending_layer.layer = None;
                return;
            };
            let Some(mut layer) = self.pending_layer.layer.take() else { return };
            if width > 0 { self.at.size.0 = width as f32; }
            if height > 0 { self.at.size.1 = height as f32; }
            layer.apply_scale_and_size(self.at.size, scale);
            match self.attach(app, Backing::Layer(Box::new(layer)), scale.as_f32()) {
                Some(live) => {
                    self.surface.made(live);
                    self.sync_raw_handles();
                    crate::sync::lock_unpoisoned(&self.shared.failure).take();
                    self.sync_window_backdrop(app.rt_mut(), false);
                    let showing = self.presence.shown();
                    self.ready(app, showing);
                    if self.presence.shown() && self.surface.live().is_some() {
                        self.resume_live(app);
                        self.settle_before_reveal(app.rt_mut());
                        for input in changes.input {
                            if self.surface.live().is_none() { break; }
                            self.surface_input(app, input);
                        }
                        self.sync_layer_secure_focus(app.rt());
                        self.dirty = true;
                        self.idle &= !(app.rt().animating || app.compositor_animating());
                    }
                    self.sync_layer_drop_interest(app.rt());
                }
                None => {
                    let has_failure = crate::sync::lock_unpoisoned(&self.shared.failure).is_some();
                    self.hide(app);
                    if !has_failure {
                        self.fail(app, "the platform could not create its window or surface".into());
                    } else {
                        self.set_availability_notify(app, Availability::Unavailable);
                    }
                }
            }
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let _ = app;
    }

    /// Applies a live `zwlr_layer_surface_v1.configure` size while preserving newer unflushed
    /// client-requested staged axes (unless answering a pending `Fit*` `request_size_configure`),
    /// keeping `staged.scale_and_size` consistent and skipping rescales for stale configures.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn apply_live_layer_configure(
        &mut self,
        configured: (u32, u32),
        incoming_scale: Option<SurfaceScale>,
        fallback_scale: f32,
        runtime_viewport: (f32, f32),
    ) {
        let was_pending_fit = self.wayland_resize.is_pending();
        let (staged_size, current_scale) = match self.surface.live().map(|l| &l.backing) {
            Some(Backing::Layer(layer)) => (layer.staged.placement.map(|g| g.size), Some(layer.current_scale())),
            _ => (None, None),
        };
        let effective = super::sizing::filter_stale_configure_size(configured, staged_size, was_pending_fit);
        let layer_scale = incoming_scale.or(current_scale).unwrap_or_else(|| {
            SurfaceScale::from_monitor(f64::from(fallback_scale), false)
        });
        let live_px = self.surface.live().map(|l| (l.config.width, l.config.height));
        let max_dim = crate::window::max_surface_dim(self.gpu.as_deref());
        let Some(resolved) = super::sizing::apply_wayland_configure_with_scale(
            &mut self.wayland_resize,
            effective,
            self.at.size,
            runtime_viewport,
            live_px,
            layer_scale,
            max_dim,
        ) else {
            return;
        };
        if !was_pending_fit && staged_size.is_some() && effective == (0, 0) && !resolved.needs_rescale {
            return;
        }
        let size_changed = resolved.size != self.at.size;
        self.at.size = resolved.size;
        let restage = resolved.needs_rescale || self.has_staged_live_layer();
        if let Some(live) = self.surface.live_mut() {
            if resolved.needs_rescale { live.scale = 0.0; }
            if restage && let Backing::Layer(layer) = &mut live.backing {
                layer.place(self.at);
                if size_changed && let Some((_, scale)) = layer.staged.scale_and_size {
                    layer.stage_scale_and_size(self.at.size, scale);
                }
            }
        }
        self.dirty = true;
        self.release_frame_hold();
    }
}
