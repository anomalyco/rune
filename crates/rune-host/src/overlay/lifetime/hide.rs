//! Hiding an overlay and releasing resources when drawing stops.

use crate::overlay::*;
use crate::window::DriverBridge;

impl OverlayCore {
    #[doc(hidden)] pub fn hide(&mut self, app: &mut dyn OverlayApp) { self.hide_fading(app, Duration::ZERO) }

    #[doc(hidden)] pub fn hide_fading(&mut self, app: &mut dyn OverlayApp, fade: Duration) {
        self.on_explicit_hide(app);
        self.hide_fading_inner(app, fade);
    }

    /// Temporarily hides this overlay while a file dialog is open without clearing suspension or
    /// cancelling any in-flight file dialog opened by this overlay itself.
    #[doc(hidden)] pub fn hide_for_suspend(&mut self, app: &mut dyn OverlayApp) {
        self.hide_fading_inner(app, Duration::ZERO);
    }

    #[doc(hidden)] pub fn hide_fading_inner(&mut self, app: &mut dyn OverlayApp, fade: Duration) {
        self.last_pointer = None;
        self.clear_pinned_display();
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
        let was_drawing = self.presence.drawing();
        let effects = self.presence.step(presence::Event::Hide { fade, now: crate::time::now() }, self.release);
        self.carry_out(app, effects);
        if was_drawing && !self.presence.drawing() {
            self.discard_after_presented_on_hide(app);
            self.fail_after_committed(app);
        }
    }

    /// A fade-out's end, or a hidden surface's release, may be due. Ending the fade finishes
    /// native hiding too: AppKit's completion may stall while displays sleep. On Windows, steps
    /// a fading window's alpha until then.
    #[doc(hidden)] pub fn presence_due(&mut self, app: &mut dyn OverlayApp, now: Instant) {
        let was_drawing = self.presence.drawing();
        let effects = self.presence.step(presence::Event::Due { now }, self.release);
        self.carry_out(app, effects);
        if was_drawing && !self.presence.drawing() {
            self.discard_after_presented_on_hide(app);
            self.fail_after_committed(app);
        }
        #[cfg(target_os = "windows")]
        if let Presence::FadingOut { until, length, .. } = self.presence {
            let alpha = fade_alpha(until, length, now);
            if let Some(native) = &self.native { native.fade(alpha); }
            if self.has_cpu() { self.fade_cpu(alpha); }
        }
    }

    #[doc(hidden)] pub fn carry_out(&mut self, app: &mut dyn OverlayApp, effects: crate::machine::Effects<presence::Effect>) {
        for effect in effects {
            match effect {
                presence::Effect::StopDrawing => self.stop_drawing(app),
                presence::Effect::HideWindow { fade } => {
                    let surface_destroyed = self.hide_window(app, fade);
                    if !self.presence.drawing() {
                        #[cfg(target_os = "macos")]
                        if crate::window::HiddenDrawable::should_shrink_overlay(false, self.release == Release::Now)
                            && self.shrink_hidden_drawable()
                            && self.gpu.is_some()
                        {
                            if self.retire.deadline().is_none() && let Some(gpu) = self.gpu.as_ref() {
                                self.retire.retire_now(gpu, crate::time::now());
                            }
                            if self.retire.deadline().is_none() {
                                let _ = self.apply_hidden_drawable_shrink(crate::window::HiddenDrawableEvent::Drained);
                            }
                        }
                        self.after_hidden_did_hide(app, surface_destroyed);
                    }
                }
                presence::Effect::ReleaseGpu => {
                    app.release_compositor_gpu();
                    self.park();
                    crate::overlay::surface::clear_detached_render_tier(app.rt_mut());
                    if !self.options.prewarm {
                        app.rt_mut().drop_hidden_masks();
                    }
                }
            }
        }
    }

    /// A hidden overlay draws nothing more: its display link, timer frames and live values stop.
    fn stop_drawing(&mut self, app: &mut dyn OverlayApp) {
        self.last_pointer = None;
        if let Some(live) = self.surface.live_mut() {
            live.presented_once = false;
            live.reset_damage();
            #[cfg(target_os = "macos")]
            if let Some(pacing) = &mut live.pacing { pacing.stop(); }
            #[cfg(target_os = "windows")]
            live.compositor_pace.stop();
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
            if !rune_image::gpu_budget_active() {
                app.rt_mut().drop_images();
            }
        }
    }

    /// Records a visible frame reaching the screen so unused pools are given back once the
    /// overlay rests.
    #[doc(hidden)] pub fn note_presented(&mut self, now: Instant) {
        #[cfg(target_os = "macos")]
        crate::window::rest::note_active_frame_at(now);
        self.note_presented_with(now, crate::window::rest::low_memory());
    }

    #[doc(hidden)] pub fn note_presented_with(&mut self, now: Instant, low: bool) {
        let _ = crate::window::rest::step_with_delay(&mut self.rest, crate::window::RestEvent::Drew { now, low }, self.rest_after);
    }

    #[doc(hidden)] pub fn rest_step(&mut self, app: &mut dyn OverlayApp, event: crate::window::RestEvent, now: Instant) {
        for effect in crate::window::rest::step_with_delay(&mut self.rest, event, self.rest_after) {
            match effect {
                crate::window::RestEffect::TrimUnused => self.trim_unused(app),
                crate::window::RestEffect::GiveBackUnused => self.give_back(app, false, now),
                crate::window::RestEffect::GiveBackAll => self.give_back(app, true, now),
            }
        }
    }

    fn trim_unused(&mut self, app: &mut dyn OverlayApp) {
        app.rt_mut().trim_unused();
        let comp_dropped = app.trim_compositor_caches(crate::compose::CacheTrim::Active);
        if let (Some(gpu), Some(renderer)) = (&self.gpu, &mut self.renderer) {
            // An overlay has no window handle, so it publishes owner totals only.
            self.retire.trim_unused_with_drop(
                gpu,
                renderer,
                app.rt_mut(),
                crate::render::residency::ResidencyDetail::Owners,
                comp_dropped,
            );
        }
        crate::window::rest::maybe_trim_heap();
    }

    fn give_back(&mut self, app: &mut dyn OverlayApp, all: bool, now: Instant) {
        if all {
            if rune_image::gpu_budget_active() {
                app.rt_mut().rest_unseen();
            } else {
                app.rt_mut().drop_images();
                app.rt_mut().rest();
            }
        } else {
            app.rt_mut().rest();
        }
        let comp_dropped = app.trim_compositor_caches(crate::compose::CacheTrim::Rest { all });
        if let (Some(gpu), Some(renderer)) = (&self.gpu, &mut self.renderer) {
            self.retire.give_back_with_drop(
                gpu,
                renderer,
                app.rt_mut(),
                all,
                now,
                crate::render::residency::ResidencyDetail::Owners,
                comp_dropped,
            );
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
        if self.options.keys.takes_keys() && app.rt().window_has_focus() {
            app.window_focus(false);
            // The overlay is already hiding: discard a close request from `on_focus(false)` so
            // a fade-out's native blur (or the next show's focus event) cannot hide it again.
            if matches!(app.rt().shell_request, Some(crate::el::Shell::Close)) {
                app.rt_mut().shell_request = None;
            }
        }
        app.keys_lost();
        self.mods = Default::default();
        app.rt_mut().set_key_modifier_state(crate::KeyModifierState::default());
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
        // Draining `keys_lost` or cancel input on hide can commit a view whose images
        // `stop_drawing` just dropped; drop them again so hidden overlays retain no image pages.
        if !self.presence.drawing() && (self.release == Release::Now || !rune_image::gpu_budget_active()) {
            app.rt_mut().drop_images();
        }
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
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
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
                if toplevel::is_toplevel(window) {
                    crate::platform::wayland::pointer::clear_window_focus(window);
                    self.surface.take_live();
                    let rt = app.rt_mut();
                    crate::overlay::surface::clear_detached_render_tier(rt);
                    rt.clear_wayland_backdrop();
                    self.drop_hidden_images(app);
                    surface_destroyed = true;
                }
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            Backing::Layer(_) => {
                self.wayland_resize.step(sizing::WaylandResizeEvent::Reset);
                self.surface.take_live();
                let rt = app.rt_mut();
                crate::overlay::surface::clear_detached_render_tier(rt);
                rt.clear_wayland_backdrop();
                self.drop_hidden_images(app);
                surface_destroyed = true;
            }
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Backing::Xwayland(_) => {
                self.wayland_resize.step(sizing::WaylandResizeEvent::Reset);
                self.surface.take_live();
                let rt = app.rt_mut();
                crate::overlay::surface::clear_detached_render_tier(rt);
                rt.clear_wayland_backdrop();
                self.drop_hidden_images(app);
            }
        }
        surface_destroyed
    }

    /// Drops the last shown frame's `Pixels` references, CPU image atlas pages and GPU image
    /// textures when a Wayland overlay's surface is destroyed on hide. The next show rebuilds
    /// the view and uploads whatever images it still draws.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn drop_hidden_images(&mut self, app: &mut dyn OverlayApp) {
        app.rt_mut().drop_images();
        let dropped_gpu = self.renderer.as_mut().is_some_and(|r| r.clear_images());
        if dropped_gpu && self.release != Release::Now
            && let Some(gpu) = &self.gpu
        {
            self.retire.retire_now(gpu, crate::time::now());
        }
    }
}
