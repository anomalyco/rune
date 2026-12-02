//! An overlay's lifetime: making its native window and GPU surface, showing, hiding and
//! fading it, and giving its GPU back while hidden.

use super::*;
use crate::window::DriverBridge;

/// Result of preparing a native surface for an overlay.
#[allow(clippy::large_enum_variant, reason = "built and matched once when an overlay's surface is made; boxing would only add an allocation")]
pub(super) enum PrepareOutcome {
    /// A live native window and GPU surface were created.
    Live(Live),
    /// The targeted display is already gone: make no surface and report no failure.
    OutputGone,
    /// The platform could not create a window or surface.
    Failed,
}

/// Resolution of `OverlayOptions::display` for Wayland layer-shell creation.
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WaylandOutputTarget {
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
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub(super) fn resolve_wayland_output(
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
    /// An overlay that fits its content (`ConfiguredOverlay::fit_content_height`) about to
    /// show: when its state, input or width changed since its last commit, or it has none,
    /// measures its content at its width and takes that height, so the first frame shown
    /// draws at it. It measures without committing: the first visible frame builds as any
    /// show's does, so the show settles or, with `animate_reveal`, plays what the state
    /// started, and that frame's commit keeps its own bookkeeping.
    #[cfg(test)]
    pub(super) fn fit_for_show(&mut self, app: &mut dyn OverlayApp) {
        self.fit_for_show_in(app, None);
    }

    /// Refreshes OS appearance and accessibility preferences before showing an overlay that was
    /// hidden (or had no native handle yet) and so missed redraws or `WM_SETTINGCHANGE` broadcasts.
    pub(super) fn refresh_preferences_for_show(&mut self, rt: &mut RuntimeCore) {
        let was_dirty = rt.stale();
        rt.set_system_dark(crate::platform::preferences::dark().unwrap_or(self.dark));
        crate::input::host_events::refresh_accessibility_preferences(rt);
        if !was_dirty && rt.stale() {
            self.dirty = true;
        }
        self.accent_changed(rt, crate::system_accent());
        self.scroll_bars_changed(rt, crate::platform::scroll_bars::current());
    }

    pub(super) fn show_fading(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop, fade: Duration) {
        if self.poll_terminal_gpu_loss(app) { return; }
        if self.presence.shown() { return; }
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
            if !self.retained() { self.dirty = true; }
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
            self.restore_hidden_drawable();
            // Retained alpha-zero hosts already have pixels. A hidden update must reach
            // the surface before exposing it, rather than flashing the old frame.
            if !fading { self.refresh_for_reveal_at(app, crate::time::now()); }
            self.show_window(app, &window, fade);
            self.sync_window_backdrop(app.rt_mut(), true);
            // A retained macOS panel drew while hidden during prewarm and does not mark itself
            // dirty on reveal, so exposing its retained pixels is the first visible present.
            if frame::retained_reveal_presents(self.retained(), self.dirty, self.surface.live().is_some()) {
                frame::record_presented(false);
            }
        }
        #[cfg(x11)]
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
        if !self.retained() { self.dirty = true; }
        self.idle &= !(app.rt().animating || app.compositor_animating());
    }

    /// Makes the overlay's native window and GPU surface: at startup for a prewarmed overlay
    /// (`showing` false), or for the show. A prewarmed `release_gpu_when_hidden` overlay makes
    /// only its window at startup and parks it; its surface, and the GPU device for the first,
    /// wait for the show.
    pub(super) fn prepare(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop, showing: bool) {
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
        let parks = cfg!(x11) && !wayland;
        if !surface && !parks { return; }
        self.fit_for_show_in(app, Some(event_loop));
        self.resolve_size(event_loop);
        if wayland {
            match self.start_layer(event_loop, showing) {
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

    pub(super) fn finish_prepare(&mut self, app: &mut dyn OverlayApp, showing: bool, outcome: PrepareOutcome) {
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
            PrepareOutcome::OutputGone => {}
            PrepareOutcome::Failed => {
                let has_failure = crate::sync::lock_unpoisoned(&self.shared.failure).is_some();
                if !has_failure {
                    self.fail(app, "the platform could not create its window or surface".into());
                } else {
                    self.set_availability_notify(app, Availability::Unavailable);
                }
            }
        }
    }

    /// Updates availability via atomic swap and invokes `ConfiguredOverlay::on_availability`
    /// only when the value actually changed.
    pub(super) fn set_availability_notify(&mut self, app: &mut dyn OverlayApp, a: Availability) -> bool {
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
    /// `ConfiguredOverlay::on_availability` when availability changed.
    pub(super) fn fail(&mut self, app: &mut dyn OverlayApp, reason: String) {
        self.reset_frame_hold();
        eprintln!("rune: overlay {} can't show: {reason}", self.name);
        *crate::sync::lock_unpoisoned(&self.shared.failure) = Some(reason);
        self.set_availability_notify(app, Availability::Unavailable);
    }

    /// Handles a Wayland layer surface closed by the compositor (`zwlr_layer_surface_v1.closed`)
    /// or a fatal display connection failure: hides and drops the surface like a refused GPU
    /// surface, records why in `OverlayHandle::failure`, and notifies `on_availability`.
    #[cfg_attr(
        not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
        allow(dead_code)
    )]
    pub(super) fn layer_closed(&mut self, app: &mut dyn OverlayApp, reason: Option<&str>) {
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
        not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
        allow(dead_code)
    )]
    pub(super) fn layer_output_gone(&mut self, app: &mut dyn OverlayApp) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(blur) = self.surface.live_mut().and_then(|l| l.wayland_backdrop.as_mut()) {
            blur.mark_closed();
        }
        self.drain_tokens_none();
        self.hide(app);
        self.release();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        app.rt_mut().clear_wayland_backdrop();
        self.poll_activation_tokens(crate::time::now());
    }

    /// The window exists, with its surface or parked: the overlay can show. A prewarmed one
    /// warms what it has (parked, only the view); one that makes its surface for each show
    /// draws its own first frame instead.
    pub(super) fn ready(&mut self, app: &mut dyn OverlayApp, showing: bool) {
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
    pub(super) fn resume_live(&mut self, app: &mut dyn OverlayApp) {
        app.set_live_visible(true);
        if app.rt().live_pending() || app.rt().text.async_fallbacks_ready() { self.dirty = true; }
    }

    pub(super) fn settle_before_reveal(&mut self, rt: &mut RuntimeCore) {
        // Initial retained pixels were settled by warm(). Leaving a settle flag pending here
        // would snap changes arriving after that frame, in the same turn as show().
        if !self.retained() && !self.animate_reveal { rt.settle_reveal(); }
    }

    /// macOS keeps a prewarmed host's alpha-zero surface, and its pixels, while hidden, unless
    /// it gives its GPU back.
    pub(super) fn retained(&self) -> bool { cfg!(target_os = "macos") && self.options.prewarm && !self.defers_gpu() }

    pub(super) fn refresh_for_reveal_at(&mut self, app: &mut dyn OverlayApp, now: Instant) {
        if self.retained() && (self.dirty || app.rt().animating) {
            self.commit_at(app, now);
            self.warm_frame(app);
        }
    }

    pub(super) fn hide(&mut self, app: &mut dyn OverlayApp) { self.hide_fading(app, Duration::ZERO) }

    pub(super) fn hide_fading(&mut self, app: &mut dyn OverlayApp, fade: Duration) {
        self.reset_frame_hold();
        // Any Fn change the monitor saw reaches the view while it's still shown; the hide
        // then releases what it held.
        #[cfg(target_os = "macos")]
        { self.fn_key(app); self.media_keys(app); self.prime.stop(); }
        // Commit any activation-token requests queued before a synchronous hide (such as
        // `Shell::Close` from an input handler) while the surface is still shown and live.
        self.start_queued_tokens(crate::time::now());
        // Only macOS and Windows fade the window; elsewhere it goes at once, and so does drawing.
        let fade = if cfg!(any(target_os = "macos", target_os = "windows")) { fade } else { Duration::ZERO };
        let effects = self.presence.step(presence::Event::Hide { fade, now: crate::time::now() }, self.release);
        self.carry_out(app, effects);
    }

    /// A fade-out's end, or a hidden surface's release, may be due. Ending the fade finishes
    /// native hiding too: AppKit's completion may stall while displays sleep. On Windows, steps
    /// a fading window's alpha until then.
    pub(super) fn presence_due(&mut self, app: &mut dyn OverlayApp, now: Instant) {
        let effects = self.presence.step(presence::Event::Due { now }, self.release);
        self.carry_out(app, effects);
        #[cfg(target_os = "windows")]
        if let Presence::FadingOut { until, length, .. } = self.presence {
            let alpha = fade_alpha(until, length, now);
            if let Some(native) = &self.native { native.fade(alpha); }
            if self.has_cpu() { self.fade_cpu(alpha); }
        }
    }

    pub(super) fn carry_out(&mut self, app: &mut dyn OverlayApp, effects: crate::machine::Effects<presence::Effect>) {
        for effect in effects {
            match effect {
                presence::Effect::StopDrawing => self.stop_drawing(app),
                presence::Effect::HideWindow { fade } => {
                    let surface_destroyed = self.hide_window(app, fade);
                    if !self.presence.drawing() {
                        #[cfg(target_os = "macos")]
                        if crate::window::HiddenDrawable::should_shrink_overlay(false, self.release == Release::Now) {
                            self.shrink_hidden_drawable();
                        }
                        self.after_hidden_did_hide(app, surface_destroyed);
                    }
                }
                presence::Effect::ReleaseGpu => {
                    app.release_compositor_gpu();
                    self.park();
                    if !self.options.prewarm {
                        app.rt_mut().drop_hidden_masks();
                    }
                }
            }
        }
    }

    /// A hidden overlay draws nothing more: its display link, timer frames and live values stop.
    fn stop_drawing(&mut self, app: &mut dyn OverlayApp) {
        if let Some(live) = self.surface.live_mut() {
            live.presented_once = false;
            live.reset_damage();
            #[cfg(target_os = "macos")]
            if let Some(pacing) = &mut live.pacing { pacing.stop(); }
        }
        app.set_live_visible(false);
        self.backoff_step(crate::window::BackoffEvent::Lapsed);
        self.quiet.step(frame::QuietEvent::Forget);
        if self.release == Release::Now {
            self.rest = crate::window::Rest::Rested;
            app.rt_mut().drop_images();
            app.rt_mut().rest();
        } else {
            self.rest_step(app, crate::window::RestEvent::Unseen, crate::time::now());
            app.rt_mut().drop_images();
        }
    }

    /// Records a visible frame reaching the screen so unused pools are given back once the
    /// overlay rests.
    pub(super) fn note_presented(&mut self, now: Instant) {
        self.note_presented_with(now, crate::window::rest::low_memory());
    }

    pub(super) fn note_presented_with(&mut self, now: Instant, low: bool) {
        let _ = crate::window::rest::step(&mut self.rest, crate::window::RestEvent::Drew { now, low });
    }

    pub(super) fn rest_step(&mut self, app: &mut dyn OverlayApp, event: crate::window::RestEvent, now: Instant) {
        for effect in crate::window::rest::step(&mut self.rest, event) {
            match effect {
                crate::window::RestEffect::GiveBackUnused => self.give_back(app, false, now),
                crate::window::RestEffect::GiveBackAll => self.give_back(app, true, now),
            }
        }
    }

    fn give_back(&mut self, app: &mut dyn OverlayApp, all: bool, now: Instant) {
        if all {
            app.rt_mut().drop_images();
        }
        app.rt_mut().rest();
        if let (Some(gpu), Some(renderer)) = (&self.gpu, &mut self.renderer) {
            self.retire.give_back(gpu, renderer, app.rt_mut(), all, now);
        }
        crate::window::rest::maybe_trim_heap();
    }

    /// Input stops, and the native window hides over `fade`. A fading window stays up while
    /// `presence_due` steps its alpha (Windows), then hides it. Returns whether a live Wayland
    /// surface was destroyed as part of the hide.
    fn hide_window(&mut self, app: &mut dyn OverlayApp, fade: Duration) -> bool {
        self.key_hold.step(keys::KeyHoldEvent::Release);
        // A hide need not report a blur (a Wayland surface goes without `wl_keyboard.leave`),
        // and a hidden overlay hears none. A focused one blurs here, so `on_focus(false)` runs
        // and the next show's focus is a change; what it held is released.
        if self.options.keys.takes_keys() {
            if app.rt().window_has_focus() {
                app.window_focus(false);
                // The overlay is already hiding: discard a close request from `on_focus(false)` so
                // a fade-out's native blur (or the next show's focus event) cannot hide it again.
                if matches!(app.rt().shell_request, Some(crate::el::Shell::Close)) {
                    app.rt_mut().shell_request = None;
                }
            }
            app.rt_mut().keys_lost();
        }
        self.mods = Default::default();
        self.control_click = false;
        self.ime.clear();
        self.files = Default::default();
        self.pointer_owner.step(pointer_inject::OwnershipEvent::Reset);
        self.drop_injected_pointers();
        self.publish_screen_transform(app.rt());
        app.popup_cancel(&mut self.popup);
        app.driver(|rt, app| rt.cancel_frame_captures(app, crate::CaptureError::WindowClosed));
        app.rt_mut().cancel_pointer();
        self.apply_cursor(app.rt());
        self.hidden_input(app);
        // Any token requested by `on_focus(false)` while already hiding cannot wait for a live surface.
        self.drain_tokens_none();
        #[cfg(target_os = "windows")]
        if let Some(window) = self.cpu.as_ref().map(|c| c.window.clone()) {
            if self.options.keys.takes_keys() {
                crate::platform::ime::cancel(&window);
                window.set_ime_allowed(false);
            }
            let fading = self.presence.fading();
            if let Some(native) = &mut self.native {
                if fading { native.fade(255) } else { native.hide() }
            }
            if !fading { self.on_hide_cpu(); }
            return false;
        }
        let pending_destroyed = self.cancel_pending_layer();
        let Some(live) = self.surface.live() else { return pending_destroyed };
        #[cfg_attr(
            not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
            allow(unused_mut)
        )]
        let mut surface_destroyed = pending_destroyed;
        match &live.backing {
            Backing::Window(window) => {
                if self.options.keys.takes_keys() {
                    crate::platform::ime::cancel(window);
                    window.set_ime_allowed(false);
                }
                #[cfg(x11)]
                if let Some(x11) = &self.x11 { x11.hide(); }
                #[cfg(target_os = "windows")]
                {
                    let _ = (window, fade);
                    if let Some(native) = &mut self.native {
                        if self.presence.fading() { native.fade(255) } else { native.hide() }
                    }
                }
                #[cfg(target_os = "macos")]
                if let Some(panel) = &self.panel {
                    panel.hide(fade);
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                let _ = fade;
                #[cfg(not(target_os = "windows"))]
                window.set_visible(false);
                // Wayland can't hide a toplevel: it goes with the hide, as a layer surface does.
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                if super::toplevel::is_toplevel(window) {
                    crate::platform::wayland::pointer::clear_window_focus(window);
                    self.surface.take_live();
                    let rt = app.rt_mut();
                    rt.clear_wayland_backdrop();
                    self.drop_hidden_images(app);
                    surface_destroyed = true;
                }
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            Backing::Layer(_) => {
                self.wayland_resize.step(super::sizing::WaylandResizeEvent::Reset);
                self.surface.take_live();
                let rt = app.rt_mut();
                rt.clear_wayland_backdrop();
                self.drop_hidden_images(app);
                surface_destroyed = true;
            }
            #[cfg(x11)]
            Backing::Xwayland(_) => {
                self.wayland_resize.step(super::sizing::WaylandResizeEvent::Reset);
                self.surface.take_live();
                let rt = app.rt_mut();
                rt.clear_wayland_backdrop();
                self.drop_hidden_images(app);
            }
        }
        surface_destroyed
    }

    /// Drops the last shown frame's `Pixels` references, CPU image atlas pages and GPU image
    /// textures when a Wayland overlay's surface is destroyed on hide. The next show rebuilds
    /// the view and uploads whatever images it still draws.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(super) fn drop_hidden_images(&mut self, app: &mut dyn OverlayApp) {
        app.rt_mut().drop_images();
        let dropped_gpu = self.renderer.as_mut().is_some_and(Renderer::clear_images);
        if dropped_gpu && self.release != Release::Now
            && let Some(gpu) = &self.gpu
        {
            self.retire.retire_now(gpu, crate::time::now());
        }
    }

    /// Shared undecorated always-on-top window attributes for every window-backed overlay path.
    pub(super) fn base_window_attributes(&self, transparent: bool) -> winit::window::WindowAttributes {
        Window::default_attributes()
            .with_title(self.name)
            .with_inner_size(LogicalSize::new(self.at.size.0 as f64, self.at.size.1 as f64))
            .with_decorations(false)
            .with_resizable(false)
            .with_transparent(transparent)
            .with_active(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
    }

    /// Makes the native window: on macOS with its GPU surface (`live`), which binds winit's view
    /// before the view moves into the panel; elsewhere without one (`parked`).
    pub(super) fn window(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop) -> Option<()> {
        let mut attrs = self.base_window_attributes(true).with_visible(false);
        if let Some(p) = position(event_loop, self.at, &self.options) {
            attrs = attrs.with_position(p);
        }
        #[cfg(x11)]
        {
            use winit::platform::x11::{WindowAttributesExtX11, WindowType};
            attrs = attrs.with_override_redirect(true).with_x11_window_type(vec![WindowType::Notification]);
            if let Some(id) = crate::tooling::app_id() {
                attrs = attrs.with_name(id, id);
            }
        }
        #[cfg(target_os = "windows")]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            // DirectComposition draws the overlay (`Gpu::instance`); without a redirection bitmap
            // nothing under it paints the window black.
            attrs = attrs.with_skip_taskbar(true).with_undecorated_shadow(false).with_no_redirection_bitmap(true);
        }
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::WindowAttributesExtMacOS;
            attrs = attrs.with_has_shadow(false);
        }
        #[cfg(target_os = "windows")]
        let created = crate::platform::win32::dark_mode::with_system_theme_query(|| event_loop.create_window(attrs));
        #[cfg(not(target_os = "windows"))]
        let created = event_loop.create_window(attrs);
        let window = match created {
            Ok(window) => Arc::new(window),
            Err(error) => {
                self.fail(app, format!("could not create its window: {error}"));
                return None;
            }
        };
        crate::window::displays::track(&window);
        #[cfg(target_os = "macos")]
        crate::native_menu::adopt_standard_view();
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        crate::platform::portal_appearance::follow(&window);
        #[cfg(all(target_os = "linux", not(feature = "dbus")))]
        crate::platform::preferences::follow_fallback(&window);
        crate::platform::text_scale::follow(&window);
        self.dark = window.theme().map_or_else(|| crate::platform::preferences::desktop_dark(&window).unwrap_or(true), |t| t == winit::window::Theme::Dark);
        app.rt_mut().set_system_dark(self.dark);
        if self.cursor.is_none() { self.cursor = Some(crate::cursor::os::OsCursor::new()); }
        // The surface first: on macOS it binds winit's view and its layer, which then move
        // into the panel.
        #[cfg(target_os = "macos")]
        let live = self.attach(app, Backing::Window(window.clone()), crate::window::backing_scale(&window))?;
        #[cfg(target_os = "macos")]
        {
            let wake = crate::sync::lock_unpoisoned(&self.shared.wake).clone();
            self.panel = Some(crate::platform::macos::Panel::adopt(&window, self.at, self.interactive, &self.options, self.macos_color_space, self.wide_color, wake)?);
            let panel = self.panel.as_ref().unwrap();
            if let Some(level) = self.macos_level { panel.set_level(level); }
            let native = (Some(panel.window_number()), crate::OverlayCapabilities::placed(
                panel.capture_exclusion(), super::keys::keys_support(self.options.keys, true), OverlaySupport::Supported,
            ));
            *crate::sync::lock_unpoisoned(&self.shared.native) = native;
        }
        #[cfg(not(target_os = "macos"))]
        {
            window.set_cursor_hittest(self.options.input.resolved(self.interactive) == OverlayInput::All).ok();
            #[cfg(x11)]
            {
                let wake = crate::sync::lock_unpoisoned(&self.shared.wake).clone();
                self.x11 = crate::platform::x11::overlay::InputWindow::new(&window, wake, self.options.input.resolved(self.interactive), self.options.follow_pointer, self.options.keys);
                if self.options.input == OverlayInput::Regions && self.x11.is_none() { return None; }
                self.x11_drag_window = crate::platform::x11::drag_source::WindowGuard::register(&window);
                crate::sync::lock_unpoisoned(&self.shared.native).1 = crate::OverlayCapabilities::placed(
                    OverlaySupport::Unsupported, super::keys::keys_support(self.options.keys, self.x11.is_some()), OverlaySupport::Supported,
                );
            }
            #[cfg(target_os = "windows")]
            {
                let wake = crate::sync::lock_unpoisoned(&self.shared.wake).clone();
                match crate::platform::win32::OverlayWindow::new(&window, self.interactive, &self.options, wake) {
                    Ok(native) => self.native = Some(native),
                    Err(error) => {
                        self.fail(app, error);
                        return None;
                    }
                }
                crate::sync::lock_unpoisoned(&self.shared.native).1 = crate::OverlayCapabilities::placed(
                    self.native.as_ref().unwrap().capture_exclusion(), super::keys::keys_support(self.options.keys, true), OverlaySupport::Supported,
                );
            }
        }
        self.place_window(app.rt_mut(), event_loop, &window);
        #[cfg(target_os = "macos")]
        self.surface.made(live);
        #[cfg(not(target_os = "macos"))]
        self.surface.park(Backing::Window(window));
        Some(())
    }

    /// The parked window's GPU surface, and the device for the first surface. Failing, the
    /// window stays parked for the next show to try again.
    pub(super) fn unpark(&mut self, app: &mut dyn OverlayApp) -> Option<Live> {
        let Some(Backing::Window(window)) = self.surface.take_parked() else { return None };
        let live = self.attach(app, Backing::Window(window.clone()), crate::window::backing_scale(&window));
        if live.is_none() { self.surface.park(Backing::Window(window)); }
        live
    }

    /// `release_gpu_when_hidden` or `release_gpu_after` (see `Release::new`).
    pub(super) fn defers_gpu(&self) -> bool { self.release != Release::Keep }

    /// Whether this non-prewarmed overlay is hidden with its GPU surface given back, so CPU
    /// glyph/icon masks placed by a hidden commit should be dropped again.
    pub(in crate::overlay) fn masks_released(&self) -> bool {
        !self.options.prewarm && self.presence.gpu_released(self.release)
    }

    /// `release_gpu_when_hidden`: the hidden overlay gives back its surface, swapchain and
    /// renderer, and its hold on the GPU device, which waits a while for the next surface
    /// (`render::park_gpu`) once no other surface draws with it. The
    /// window stays parked on X11 only. On Windows a hidden topmost window, often
    /// display-sized, in a process that draws with DXGI is enough for game capture tools such
    /// as NVIDIA's Instant Replay to take the app for the running game; on macOS 27 hidden
    /// screen-sized panels that join every Space empty Mission Control's Space thumbnails.
    /// There the window goes too, and the next show makes a new one.
    pub(super) fn park(&mut self) {
        self.assert_no_live_frame_texture();
        self.rest = crate::window::Rest::Rested;
        #[cfg(target_os = "windows")]
        if self.has_cpu() {
            self.release();
            return;
        }
        if let Some(live) = self.surface.live() {
            if !matches!(live.backing, Backing::Window(_)) { return; }
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            self.release();
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            {
                let Some(Live { alpha, surface, backing, .. }) = self.surface.take_live() else { return };
                // The surface goes before the device that made it and the window it draws into.
                drop(alpha);
                drop(surface);
                self.surface.park(backing);
            }
        }
        // The device goes to the next surface rather than with this one; one another
        // surface still draws with stays there, polled without waiting so finished frames
        // retire now and anything still in flight retires on a later turn.
        let latch = self.terminal_loss.latch().cloned();
        match (self.gpu.take(), self.renderer.take()) {
            (Some(gpu), Some(renderer)) => match Arc::try_unwrap(gpu) {
                Ok(gpu) => {
                    self.retire.clear();
                    if let Some(latch) = &latch {
                        // Never park a Terminal-latch-bound (or failed) GPU into the global warm
                        // slot: 5-minute expiry would falsely trip the latch or hand it to another
                        // owner. Detach cleanly and drop it instead.
                        gpu.prepare_clean_drop_for(latch, true);
                        drop((renderer, gpu));
                    } else {
                        crate::render::park_gpu(gpu, renderer);
                    }
                }
                Err(gpu) => {
                    if let Some(latch) = &latch {
                        gpu.detach_terminal_latch(latch);
                    }
                    drop(renderer);
                    self.retire.retire_now(&gpu, crate::time::now());
                }
            },
            (Some(gpu), None) => {
                if Arc::strong_count(&gpu) > 1 {
                    if let Some(latch) = &latch {
                        gpu.detach_terminal_latch(latch);
                    }
                    self.retire.retire_now(&gpu, crate::time::now());
                } else {
                    if let Some(latch) = &latch {
                        gpu.prepare_clean_drop_for(latch, true);
                    }
                    self.retire.clear();
                }
            }
            (None, renderer) => drop(renderer),
        }
        *crate::sync::lock_unpoisoned(&self.shared.surface) = None;
    }
}

#[cfg(test)]
#[path = "lifetime_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "fit_tests.rs"]
mod fit_tests;
