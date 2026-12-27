//! An overlay's lifetime: making its native window and GPU surface, showing, hiding and
//! fading it, and giving its GPU back while hidden.

use super::*;
use crate::window::DriverBridge;

#[path = "lifetime/hide.rs"]
#[doc(hidden)] pub mod hide;
#[path = "park.rs"]
mod park;

/// Result of preparing a native surface for an overlay.
#[allow(clippy::large_enum_variant, reason = "built and matched once when an overlay's surface is made; boxing would only add an allocation")]
#[doc(hidden)] pub enum PrepareOutcome {
    /// A live native window and GPU surface were created.
    Live(Live),
    /// The targeted display is already gone: make no surface and report no failure.
    OutputGone,
    /// The platform could not create a window or surface.
    Failed,
}

/// Resolution of `OverlayOptions::display` for Wayland layer-shell creation.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WaylandOutputTarget {
    /// No specific output targeted; let the compositor choose.
    Any,
    /// Bind this `wl_output` global name.
    Output(u32),
    /// A specific display was targeted, and it is no longer connected.
    Gone,
}

/// Resolves a Wayland display target against the currently connected monitors. A targeted display
/// (`DisplayTarget::Id` or `DisplayTarget::Native(NativeDisplayId::Wayland(_))`) that is no longer
/// connected returns `WaylandOutputTarget::Gone` instead of falling back to `Any`.
/// `DisplayTarget::UnderPointer` uses `under_pointer` (tracked pointer output -> focused window
/// output -> primary) when connected, else `Any`.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub fn resolve_wayland_output(
    target: &DisplayTarget,
    find_id: impl FnOnce(&crate::DisplayId) -> Option<u32>,
    has_wayland_id: impl Fn(u32) -> bool,
    under_pointer: Option<u32>,
) -> WaylandOutputTarget {
    match target {
        DisplayTarget::Id(id) => match find_id(id) {
            Some(native) => WaylandOutputTarget::Output(native),
            None => WaylandOutputTarget::Gone,
        },
        DisplayTarget::Native(crate::NativeDisplayId::Wayland(id)) => {
            if has_wayland_id(*id) {
                WaylandOutputTarget::Output(*id)
            } else {
                WaylandOutputTarget::Gone
            }
        }
        DisplayTarget::UnderPointer => match under_pointer {
            Some(id) if has_wayland_id(id) => WaylandOutputTarget::Output(id),
            _ => WaylandOutputTarget::Any,
        },
        DisplayTarget::Primary | DisplayTarget::Native(_) => WaylandOutputTarget::Any,
    }
}

impl OverlayCore {
    /// An overlay that fits its content (`OverlaySpec::fit_content_height`) about to
    /// show: when its state, input or width changed since its last commit, or it has none,
    /// measures its content at its width and takes that height, so the first frame shown
    /// draws at it. It measures without committing: the first visible frame builds as any
    /// show's does, so the show settles or, with `animate_reveal`, plays what the state
    /// started, and that frame's commit keeps its own bookkeeping.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn fit_for_show(&mut self, app: &mut dyn OverlayApp) {
        self.fit_for_show_in(app, None);
    }

    /// Refreshes OS appearance and accessibility preferences before showing an overlay that was
    /// hidden (or had no native handle yet) and so missed redraws or `WM_SETTINGCHANGE` broadcasts.
    #[doc(hidden)] pub fn refresh_preferences_for_show(&mut self, rt: &mut RuntimeCore) {
        let was_dirty = rt.stale();
        let dark = crate::platform::preferences::reread_dark().unwrap_or(self.dark);
        self.dark = dark;
        rt.set_system_dark(dark);
        let _ = Self::take_a11y_woken(self.a11y_woken.as_deref());
        crate::input::host_events::refresh_accessibility_preferences(rt);
        if !was_dirty && rt.stale() {
            self.dirty = true;
        }
        self.accent_changed(rt, crate::platform::accent::reread_for(dark));
        self.scroll_bars_changed(rt, crate::platform::scroll_bars::reread());
    }

    #[doc(hidden)] pub fn show_fading(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop, fade: Duration) {
        if self.poll_terminal_gpu_loss(app) { return; }
        if self.presence.shown() {
            #[cfg(target_os = "macos")]
            self.rejoin_shown_panel(app);
            return;
        }
        self.last_pointer = None;
        self.refresh_preferences_for_show(app.rt_mut());
        if !self.presence.fading() { self.fit_for_show_in(app, Some(event_loop)); }
        #[cfg(target_os = "windows")]
        if self.wayland_surface != crate::WaylandSurface::SessionLock && self.uses_cpu_layered(app) && self.show_cpu(app, event_loop, fade) { return; }
        // Shown again mid fade-out: the window is still up with current pixels, and its motion
        // carries on rather than settling.
        let fading = self.presence.fading();
        let size = self.at.size;
        self.resolve_size(event_loop);
        let was_live = self.surface.live().is_some();
        let was_pending = self.has_pending_layer();
        if !was_live && !was_pending {
            self.prepare(app, event_loop, true);
            if crate::sync::lock_unpoisoned(&self.shared.failure).is_some() { return; }
        }
        if self.has_pending_layer() {
            if was_pending && size != self.at.size {
                self.resize_pending_layer();
            }
            self.resume_live(app);
            if !fading { self.settle_before_reveal(app.rt_mut()); }
            let effects = self.presence.step(presence::Event::Show, self.release);
            self.carry_out(app, effects);
            self.after_hidden_shown(app);
            self.publish_screen_transform(app.rt());
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            self.sync_layer_outside();
            self.hidden_pace.reset();
            self.backoff_step(crate::window::BackoffEvent::Revealed);
            if !self.retained() || app.rt().has_pending_after_presented() { self.dirty = true; }
            self.idle &= !(app.rt().animating || app.compositor_animating());
            return;
        }
        if self.surface.live().is_none() { return; }
        self.resume_live(app);
        if size != self.at.size { self.resized(app, event_loop); }
        if self.surface.live().is_none() { return; }
        if !fading { self.settle_before_reveal(app.rt_mut()); }
        if let Some(Backing::Window(window)) = self.surface.live().map(|l| &l.backing) {
            let window = window.clone();
            if self.position_owner.is_managed() { self.place_window(app.rt_mut(), event_loop, &window); }
            else { self.sync_origin(app.rt_mut(), &window); }
            if let Some(gpu) = self.gpu.clone() { self.rescale(app, &gpu, crate::window::backing_scale(&window)); }
            if self.surface.live().is_none() { return; }
            #[cfg(target_os = "macos")]
            if self.restore_hidden_drawable_internal() {
                app.rt_mut().invalidate();
            }
            // Retained alpha-zero hosts already have pixels. A hidden update must reach
            // the surface before exposing it, rather than flashing the old frame.
            if !fading { self.refresh_for_reveal_at(app, crate::time::now()); }
            self.show_window(app, &window, fade);
            self.sync_window_backdrop(app.rt_mut(), true);
            // A retained macOS panel drew while hidden during prewarm and does not mark itself
            // dirty on reveal, so exposing its retained pixels is the first visible present.
            if frame::retained_reveal_presents(self.retained(), self.dirty, self.surface.live().is_some()) {
                frame::record_presented(false, app.rt().text.async_fallbacks_unresolved());
            }
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if matches!(self.surface.live().map(|l| &l.backing), Some(Backing::Xwayland(_))) {
            if was_live && size == self.at.size {
                self.place_xwayland(app, Some(event_loop));
                if self.surface.live().is_none() { return; }
            }
            if let Some(Live { backing: Backing::Xwayland(surface), .. }) = self.surface.live_mut() {
                surface.show();
            }
        }
        let effects = self.presence.step(presence::Event::Show, self.release);
        self.carry_out(app, effects);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.sync_layer_outside();
        self.after_hidden_shown(app);
        self.publish_screen_transform(app.rt());
        self.hidden_pace.reset();
        self.backoff_step(crate::window::BackoffEvent::Revealed);
        // Shown onto sleeping displays or under another window, the panel stays occluded.
        #[cfg(target_os = "macos")]
        {
            self.occlusion_read = false;
            // AppKit updates `occlusionState` some milliseconds after the order-in.
            if self.panel.is_some() { self.prime.arm(); }
            self.sync_occlusion(app);
            if !self.presence.occluded() { self.ensure_pacing(); }
        }
        if !self.retained() || app.rt().has_pending_after_presented() { self.dirty = true; }
        self.idle &= !(app.rt().animating || app.compositor_animating());
    }

    /// Makes the overlay's native window and GPU surface: at startup for a prewarmed overlay
    /// (`showing` false), or for the show. A prewarmed `release_gpu_when_hidden` overlay makes
    /// only its window at startup and parks it; its surface, and the GPU device for the first,
    /// wait for the show.
    #[doc(hidden)] pub fn prepare(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop, showing: bool) {
        if self.poll_terminal_gpu_loss(app) { return; }
        if self.surface.live().is_some() || self.has_pending_layer() { return; }
        let wayland = crate::window::is_wayland(event_loop);
        if self.wayland_surface == crate::WaylandSurface::SessionLock && !wayland { self.fail(app, "session lock overlays require Wayland".into()); return; }
        #[cfg(target_os = "windows")]
        if self.uses_cpu_layered(app) {
            self.prepare_cpu(app, event_loop, showing);
            return;
        }
        let surface = showing || !self.defers_gpu();
        // Only an X11 window waits parked for its surface. A Wayland overlay's window is its
        // surface, and a Windows or macOS one that gives its GPU back is made for each show
        // (`park`): both wait.
        let parks = cfg!(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")) && !wayland;
        if !surface && !parks { return; }
        self.fit_for_show_in(app, Some(event_loop));
        self.resolve_size(event_loop);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.owned_display.is_none() {
            self.owned_display = Some(event_loop.owned_display_handle());
        }
        if wayland {
            match self.start_layer(event_loop, showing, app.rt()) {
                super::layer_configure::StartLayer::Started => {
                    // An earlier attempt's failure no longer holds while waiting for initial configure.
                    crate::sync::lock_unpoisoned(&self.shared.failure).take();
                    return;
                }
                super::layer_configure::StartLayer::OutputGone => {
                    self.finish_prepare(app, showing, PrepareOutcome::OutputGone);
                    return;
                }
                super::layer_configure::StartLayer::Failed(reason) => { self.fail(app, reason.into()); return; }
                super::layer_configure::StartLayer::Fallback if self.wayland_surface == crate::WaylandSurface::SessionLock => { self.fail(app, "session lock surface is unavailable".into()); return; }
                super::layer_configure::StartLayer::Fallback => {}
            }
        }
        let outcome = if wayland {
            match self.xwayland(app, event_loop).or_else(|| self.toplevel(app, event_loop)) {
                Some(live) => PrepareOutcome::Live(live),
                None => PrepareOutcome::Failed,
            }
        } else if self.surface.parked().is_some() || self.window(app, event_loop).is_some() {
            // macOS made the surface with its panel; elsewhere the window waits parked.
            match self.surface.take_live() {
                Some(live) => PrepareOutcome::Live(live),
                None if surface => match self.unpark(app) {
                    Some(live) => PrepareOutcome::Live(live),
                    None => PrepareOutcome::Failed,
                },
                None => return self.ready(app, showing),
            }
        } else {
            PrepareOutcome::Failed
        };
        self.finish_prepare(app, showing, outcome);
    }

    #[doc(hidden)] pub fn finish_prepare(&mut self, app: &mut dyn OverlayApp, showing: bool, outcome: PrepareOutcome) {
        match outcome {
            PrepareOutcome::Live(live) => {
                self.surface.made(live);
                // An earlier attempt's failure no longer holds.
                crate::sync::lock_unpoisoned(&self.shared.failure).take();
                // The surface was made before the panel was adopted and placed; its display's
                // scale is known now, before `warm` draws.
                if let Some(Backing::Window(window)) = self.surface.live().map(|l| &l.backing) && let Some(gpu) = self.gpu.clone() {
                    let scale = crate::window::backing_scale(window);
                    self.rescale(app, &gpu, scale);
                    if crate::sync::lock_unpoisoned(&self.shared.failure).is_some() { return; }
                }
                self.sync_window_backdrop(app.rt_mut(), false);
                self.ready(app, showing);
            }
            PrepareOutcome::OutputGone => {
                self.fail_after_committed(app);
            }
            PrepareOutcome::Failed => {
                self.fail_after_committed(app);
                let has_failure = crate::sync::lock_unpoisoned(&self.shared.failure).is_some();
                if !has_failure {
                    self.fail(app, "the platform could not create its window or surface".into());
                } else {
                    self.set_availability_notify(app, Availability::Unavailable);
                }
            }
        }
    }

    /// Updates availability via atomic swap and invokes `OverlaySpec::on_availability`
    /// only when the value actually changed.
    #[doc(hidden)] pub fn set_availability_notify(&mut self, app: &mut dyn OverlayApp, a: Availability) -> bool {
        let next = Self::availability_code(a);
        let prev = self.shared.availability.swap(next, Ordering::AcqRel);
        if prev == next {
            return false;
        }
        if app.notify_availability(a) {
            self.clipboard.flush_core(app.rt_mut());
            app.rt_mut().schedule_pending_wakes();
            self.dirty = true;
        }
        true
    }

    /// Marks the overlay `Unavailable` and keeps why, for `OverlayHandle::failure`, then fires
    /// `OverlaySpec::on_availability` when availability changed.
    #[doc(hidden)] pub fn fail(&mut self, app: &mut dyn OverlayApp, reason: String) {
        self.reset_frame_hold();
        self.fail_after_committed(app);
        let msg = format!("overlay {} can't show: {reason}", self.name);
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Overlay,
            rune_core::diagnostic::DiagnosticSeverity::Error,
            rune_core::diagnostic::DiagnosticCode::OverlayUnavailable,
            Some(self.name),
            &msg,
        );
        *crate::sync::lock_unpoisoned(&self.shared.failure) = Some(reason);
        self.set_availability_notify(app, Availability::Unavailable);
    }

    /// Handles a Wayland layer surface closed by the compositor (`zwlr_layer_surface_v1.closed`)
    /// or a fatal display connection failure: hides and drops the surface like a refused GPU
    /// surface, records why in `OverlayHandle::failure`, and notifies `on_availability`.
    #[cfg_attr(
        not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn layer_closed(&mut self, app: &mut dyn OverlayApp, reason: Option<&str>) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            if let Some(blur) = self.surface.live_mut().and_then(|l| l.wayland_backdrop.as_mut()) {
                blur.mark_closed();
            }
            if reason.is_some() {
                self.wayland_globals = None;
            }
        }
        let reason = reason.unwrap_or("compositor closed layer surface").to_owned();
        self.surface_refused(app, reason);
        self.poll_activation_tokens(crate::time::now());
    }

    /// Handles a Wayland layer surface whose `wl_output` was unplugged: hides and drops the
    /// surface without marking the overlay `Unavailable` or recording a failure, so the app hears
    /// of it as a display removal rather than a broken surface.
    #[cfg_attr(
        not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn layer_output_gone(&mut self, app: &mut dyn OverlayApp) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(blur) = self.surface.live_mut().and_then(|l| l.wayland_backdrop.as_mut()) {
            blur.mark_closed();
        }
        self.drain_tokens_none();
        self.hide(app);
        self.fail_after_committed(app);
        self.release();
        crate::overlay::surface::clear_detached_render_tier(app.rt_mut());
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        app.rt_mut().clear_wayland_backdrop();
        self.poll_activation_tokens(crate::time::now());
    }

    /// The window exists, with its surface or parked: the overlay can show. A prewarmed one
    /// warms what it has (parked, only the view); one that makes its surface for each show
    /// draws its own first frame instead.
    #[doc(hidden)] pub fn ready(&mut self, app: &mut dyn OverlayApp, showing: bool) {
        crate::sync::lock_unpoisoned(&self.shared.failure).take();
        self.set_availability_notify(app, Availability::Available);
        if !self.animate_reveal { app.rt_mut().settle_reveal(); }
        self.dirty = true;
        self.idle = true;
        if self.options.prewarm && !(showing && self.defers_gpu()) { self.warm(app); }
        if !self.surface.announced() && let Some(created) = &mut self.on_created {
            self.surface.announce();
            let (window_number, capabilities) = *crate::sync::lock_unpoisoned(&self.shared.native);
            created(crate::OverlayCreated { window_number, capabilities });
        }
    }

    // A retained host can be prepared while hidden. Resume sampling before warm/reveal so
    // hidden publications reach that first visible frame, without waking hidden hosts.
    #[doc(hidden)] pub fn resume_live(&mut self, app: &mut dyn OverlayApp) {
        app.set_live_visible(true);
        if app.rt().live_pending() || app.rt().text.async_fallbacks_ready() { self.dirty = true; }
    }

    #[doc(hidden)] pub fn settle_before_reveal(&mut self, rt: &mut RuntimeCore) {
        // Initial retained pixels were settled by warm(). Leaving a settle flag pending here
        // would snap changes arriving after that frame, in the same turn as show().
        if !self.retained() && !self.animate_reveal { rt.settle_reveal(); }
    }

    /// macOS keeps a prewarmed host's alpha-zero surface, and its pixels, while hidden, unless
    /// it gives its GPU back.
    #[doc(hidden)] pub fn retained(&self) -> bool { cfg!(target_os = "macos") && self.options.prewarm && !self.defers_gpu() }

    #[doc(hidden)] pub fn refresh_for_reveal_at(&mut self, app: &mut dyn OverlayApp, now: Instant) {
        if self.retained() && (self.dirty || app.rt().animating) {
            self.commit_at(app, now);
            self.warm_frame(app);
        }
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn rejoin_shown_panel(&mut self, app: &mut dyn OverlayApp) {
        if self.panel.as_ref().is_some_and(|panel| panel.rejoin_shown()) {
            self.after_panel_rejoined(app);
        }
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn rejoin_active_space_panel(&mut self, app: &mut dyn OverlayApp) {
        if self.presence.shown()
            && self.panel.as_ref().is_some_and(|panel| panel.rejoin_on_active_space_change())
        {
            self.after_panel_rejoined(app);
        }
    }

    #[cfg(target_os = "macos")]
    fn after_panel_rejoined(&mut self, app: &mut dyn OverlayApp) {
        self.occlusion_read = false;
        self.prime.arm();
        self.sync_occlusion(app);
        if !self.presence.occluded() { self.ensure_pacing(); }
    }
}
