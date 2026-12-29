//! Window visibility, drawable readiness and frame pacing.

#[cfg(target_os = "macos")]
use std::time::Duration;

#[cfg(target_os = "windows")]
use super::READY_FALLBACK;
use super::Win;
use crate::frame::surface_stats::Pacing;
use crate::time::Instant;
use crate::window::surface::{self, BackoffEffect, BackoffEvent, Presented};

impl Win {
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn shrink_hidden_drawable(&mut self) {
        if self.shrink_hidden_drawable_internal(surface::HiddenDrawableEvent::Hide) {
            self.native.hidden_drawable_drain.record_busy_if_idle(crate::time::now());
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn shrink_hidden_drawable_internal(
        &mut self,
        event: surface::HiddenDrawableEvent,
    ) -> bool {
        let mut still_busy = self.native.hidden_drawable_drain.is_draining() && self.surface.is_some();
        for effect in self.native.hidden_drawable.step(event) {
            if effect == surface::HiddenDrawableEffect::Shrink {
                still_busy = self.run_hidden_drawable_release();
            }
        }
        still_busy
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn retry_hidden_drawable_shrink_internal(&mut self) -> bool {
        if self.native.hidden_drawable != surface::HiddenDrawable::Shrunk {
            self.native.hidden_drawable_drain.clear();
            return false;
        }
        self.run_hidden_drawable_release()
    }

    #[cfg(target_os = "macos")]
    fn run_hidden_drawable_release(&mut self) -> bool {
        self.native.system_cover_shrink_at = None;
        let Some(surface) = &self.surface else {
            self.native.hidden_drawable_drain.clear();
            return false;
        };
        let busy = crate::platform::macos::surface::release_hidden_drawable(surface);
        self.swap_generation = surface::configure::next_generation();
        self.damage.reset();
        self.presented = None;
        if !busy {
            self.native.hidden_drawable_drain.clear();
        }
        busy
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn schedule_hidden_drawable_drain(&mut self, now: Instant, retire_armed: bool) {
        let shrunk = self.native.hidden_drawable == surface::HiddenDrawable::Shrunk;
        let surface = self.surface.as_ref();
        self.native.hidden_drawable_drain.schedule_after_busy(now, retire_armed, || {
            shrunk && surface.is_some_and(crate::platform::macos::surface::release_hidden_drawable)
        });
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn restore_hidden_drawable(&mut self) {
        let _ = self.restore_hidden_drawable_internal();
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn restore_hidden_drawable_internal(&mut self) -> bool {
        self.native.hidden_drawable_drain.clear();
        self.native.system_cover_shrink_at = None;
        let mut restored = false;
        for effect in self
            .native
            .hidden_drawable
            .step(surface::HiddenDrawableEvent::Wake)
        {
            if effect == surface::HiddenDrawableEffect::Restore
                && let Some(surface) = &self.surface
            {
                crate::platform::macos::surface::restore_hidden_drawable(
                    surface,
                    self.config.width,
                    self.config.height,
                );
                self.swap_generation = surface::configure::next_generation();
                self.damage.reset();
                self.presented = None;
                restored = true;
            }
        }
        if !restored
            && let Some(surface) = &self.surface
            && crate::platform::macos::surface::is_hidden_drawable_suppressed(surface)
        {
            crate::platform::macos::surface::restore_hidden_drawable(
                surface,
                self.config.width,
                self.config.height,
            );
            self.swap_generation = surface::configure::next_generation();
            self.damage.reset();
            self.presented = None;
            restored = true;
        }
        restored
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn note_surface_configured(&mut self) {
        drop(
            self.native
                .hidden_drawable
                .step(surface::HiddenDrawableEvent::Configured),
        );
        self.native.hidden_drawable_drain.clear();
        if let Some(surface) = self.surface.as_ref() {
            self.native.slot_wake.reconfigure_surface(surface);
        }
    }

    /// Whether the native window is visible to the OS, treating pre-first-frame staging windows
    /// and macOS miniaturized Dock windows (where AppKit reports `isVisible == false`) as visible.
    #[doc(hidden)] pub fn is_visible_native(&self) -> bool {
        #[cfg(target_os = "windows")]
        if matches!(&self.native.mode, crate::window::win32::handover::SurfaceMode::Cpu { cpu, .. } if cpu.show.is_some()) {
            return true;
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if self.native.x11_pending_show.get().is_some() {
            return true;
        }
        #[cfg(target_os = "macos")]
        if self.is_minimized_native() {
            return true;
        }
        self.window.is_visible().unwrap_or(true)
    }

    #[doc(hidden)] pub fn show(&mut self, focus: bool) {
        #[cfg(target_os = "macos")]
        {
            self.restore_hidden_drawable();
            if let Some(shadow) = &self.native.shadow {
                shadow.shown();
            }
            if let Some(panel) = &self.native.panel {
                panel.show(std::time::Duration::ZERO);
                crate::platform::macos::transient::ensure_attached_weak(&self.window, &self.native.transient_parent);
                if focus {
                    panel.request_keys();
                }
                // A frame right after order-in can read as occluded before AppKit's commit
                // lands, and launchers drop native occlusion events.
                self.native.prime.arm_panel();
                return;
            }
            // A frame right after order-in can read as occluded before AppKit's commit lands;
            // keep presuming shown until AppKit reports occlusion or `REVEAL_PRIME_LIMIT` expires.
            self.native.prime.arm_window(crate::time::now());
            if !focus {
                if !crate::platform::macos::transient::show_attached_without_focus(&self.window, &self.native.transient_parent)
                    && !crate::platform::macos::handover::apply_incoming_placement(&self.window)
                {
                    crate::platform::macos::show_without_focus(&self.window);
                }
                return;
            }
        }
        // What it presented before it was hidden is gone, or never was: cloaked until it draws.
        #[cfg(target_os = "windows")]
        {
            self.damage.reset();
            self.presented = None;
            self.reset_cpu_pacing();
            let until = crate::time::now() + READY_FALLBACK;
            let handover_win = crate::platform::win32::handover::is_incoming_window(&self.window);
            if self.is_full_screen() && !handover_win {
                self.native.cloak.hold_fullscreen(&self.window, until, false);
            } else if handover_win {
                self.native.cloak.hold_without_transitions(&self.window, until, false);
            } else {
                self.native.cloak.hold(&self.window, until, false);
            }
            self.request_redraw();
            if crate::platform::win32::handover::show_incoming_underneath(&self.window) {
                return;
            }
        }
        self.window.set_visible(true);
        #[cfg(target_os = "macos")]
        crate::platform::macos::transient::ensure_attached_weak(&self.window, &self.native.transient_parent);
        if focus {
            self.window.focus_window();
        }
    }

    /// Maps an X11 replacement window that was kept hidden across runtime transparency recreation
    /// until its first frame presented (or its fallback deadline elapsed).
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)] pub fn reveal_x11_pending(&self) {
        let Some(pending) = self.native.x11_pending_show.take() else {
            return;
        };
        self.window.set_visible(true);
        if pending.window_level != winit::window::WindowLevel::Normal {
            self.window.set_window_level(pending.window_level);
        }
        let maximize_first = pending.open_as.maximizes() && !pending.open_as.full_screens();
        if maximize_first {
            self.window.set_maximized(true);
        }
        if pending.open_as.full_screens() {
            self.window
                .set_fullscreen(Some(winit::window::Fullscreen::Borderless(None)));
        }
        if pending.open_as.maximizes() && !maximize_first {
            self.window.set_maximized(true);
        }
        if pending.focus {
            self.window.focus_window();
        }
    }

    /// Maps a deferred X11 replacement window if `now` reached its first-frame fallback deadline.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)] pub fn lift_x11_cloak_if_due(&self, now: Instant) {
        if self
            .native
            .x11_pending_show
            .get()
            .is_some_and(|pending| now >= pending.deadline)
        {
            self.reveal_x11_pending();
        }
    }

    /// Records a successfully presented GPU frame and maps any deferred X11 replacement window.
    #[doc(hidden)] pub fn note_gpu_frame_presented(&self, text_unresolved: bool) {
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        self.reveal_x11_pending();
        crate::window::frame_presented_for(text_unresolved);
        crate::render::gpu_events::presented();
    }

    /// When a cloaked window shows without its frame.
    #[doc(hidden)] pub fn cloak_deadline(&self) -> Option<Instant> {
        #[cfg(target_os = "windows")]
        return self.native.cloak.deadline();
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        return self
            .native
            .x11_pending_show
            .get()
            .map(|pending| pending.deadline);
        #[cfg(not(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))))]
        None
    }

    #[doc(hidden)] pub fn hide(&self) {
        #[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
        {
            crate::overlay::runtime_hooks::shell_presenters::file_dialog_window_focus(&self.window, false);
            crate::overlay::runtime_hooks::shell_presenters::file_dialog_window_hidden(&self.window);
        }
        #[cfg(target_os = "macos")]
        {
            self.native.attention.cancel();
            crate::platform::macos::transient::detach(&self.window);
        }
        #[cfg(target_os = "macos")]
        if let Some(shadow) = &self.native.shadow {
            shadow.hidden();
        }
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.native.panel {
            panel.hide(std::time::Duration::ZERO);
            return;
        }
        #[cfg(any(
            target_os = "windows",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        self.reset_frame_cap();
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        self.native.x11_pending_show.set(None);
        #[cfg(target_os = "windows")]
        self.native.tooltip.hide_window();
        self.window.set_visible(false);
        // Hidden before its frame: the next show cloaks it again.
        #[cfg(target_os = "windows")]
        self.native.cloak.hidden(&self.window);
    }

    /// Its last frame is on screen and nothing has asked for another since.
    #[doc(hidden)] pub fn rests(&self) -> bool {
        #[cfg(target_os = "macos")]
        if self.native.prime.presumes() {
            return false;
        }
        Presented::is_valid(&self.presented)
    }

    /// The display link or Win11 compositor clock's next tick after `now`, while actively driving redraws.
    #[doc(hidden)] pub fn next_tick(&self, now: Instant) -> Option<Instant> {
        #[cfg(target_os = "macos")]
        return self
            .native
            .pacing
            .as_ref()
            .filter(|p| p.paced())
            .map(|p| p.tick_after(now));
        #[cfg(target_os = "windows")]
        return self.native.compositor_pace.next_tick(now);
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = now;
            None
        }
    }

    /// Whether a display link (macOS) or Win11 compositor clock actively drives redraws (false
    /// while idle, coasting, paused for `FrameCap`, stopped, or degraded).
    #[doc(hidden)] pub fn paced(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.native.pacing.as_ref().is_some_and(|p| p.paced());
        #[cfg(target_os = "windows")]
        return self.native.compositor_pace.paced();
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        false
    }

    /// Arms one-shot urgent frame admission on desktop pacing.
    #[doc(hidden)] pub fn admit_urgent_frame(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(pacing) = &mut self.native.pacing {
            pacing.admit_once();
        }
        #[cfg(target_os = "windows")]
        self.native.compositor_pace.admit_once();
        #[cfg(any(
            target_os = "windows",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        self.admit_frame_cap_once();
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[doc(hidden)] pub fn has_urgent_admission(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.native.pacing.as_ref().is_some_and(|p| p.is_urgent());
        #[cfg(target_os = "windows")]
        return self.native.compositor_pace.has_urgent_admission();
    }

    /// Consumes a macOS `RedrawRequested` on entry to `paint`, returning `true` when a prior
    /// `DisplayTick` or synchronous draw already satisfied it.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn take_redraw_on_paint(&self) -> bool {
        let (next, satisfied) = self.redraw.get().take_on_paint();
        self.redraw.set(next);
        satisfied
    }

    /// Whether something other than events paces the window's redraws: the display link on
    /// macOS; elsewhere vsync (or an explicit `App::vsync(false)` opt-out, which should not trip
    /// `SurfaceMeter`'s spun-surface bug warning).
    #[doc(hidden)] pub fn paced_for_stats(&self) -> bool {
        !cfg!(target_os = "macos") || self.paced()
    }

    /// Steps the window's wait after a frame it couldn't draw, and carries out what that asks: a
    /// display link that would draw sooner than the wait stops.
    #[doc(hidden)] pub fn backoff_step(&mut self, event: BackoffEvent) {
        #[cfg(any(
            target_os = "windows",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        if matches!(event, BackoffEvent::Uncovered) {
            self.reset_frame_cap();
            #[cfg(target_os = "windows")]
            self.reset_cpu_pacing();
        }
        for effect in self.backoff.step(event) {
            match effect {
                BackoffEffect::StopPacing => self.stop_pacing(),
            }
        }
    }

    /// Waiting for a missed frame's retry, or for the timer pacing unpaced motion. A hidden
    /// launcher's first-frame deadline owns its own retries, so a wait it leaves behind doesn't
    /// hold the frame back.
    #[doc(hidden)] pub fn backing_off(&self, now: Instant) -> bool {
        self.backoff.waiting(now) && self.first_frame.deadline().is_none()
    }

    /// What paces the window's frames, for its stats.
    #[doc(hidden)] pub fn pacing_state(&self, moving: bool) -> Pacing {
        #[cfg(target_os = "macos")]
        return crate::platform::display_link::pacing(self.native.pacing.as_ref(), moving);
        #[cfg(target_os = "windows")]
        if moving && self.native.compositor_pace.paced() {
            return Pacing::DisplayLink;
        }
        #[cfg(not(target_os = "macos"))]
        surface::pacing_for_present_mode(moving, self.config.present_mode)
    }

    /// Minimized, as far as drawing goes. On macOS occlusion says it instead (the `Occluded`
    /// event, `natively_occluded`): `isMiniaturized` stays true into a deminiaturize whose
    /// occlusion change and first redraws would otherwise draw nothing, with no event after.
    #[doc(hidden)] pub fn minimized(&self) -> bool {
        !cfg!(target_os = "macos") && self.window.is_minimized().unwrap_or(false)
    }

    /// Whether none of the window is on screen, read from AppKit (a prewarm acquisition reads
    /// as visible).
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn natively_occluded(&self) -> bool {
        match &self.native.panel {
            Some(panel) => panel.occluded(),
            None => crate::platform::macos::window_occluded(&self.window),
        }
    }

    /// Rolls back a tentative display-link or compositor-clock claim when an unchanged quiet
    /// `DisplayTick` declined to acquire or present a drawable.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[doc(hidden)] pub fn unclaim_pacing(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(pacing) = &mut self.native.pacing {
            pacing.unclaim();
        }
        #[cfg(target_os = "windows")]
        self.native.compositor_pace.unclaim_frame();
    }

    /// Keeps the macOS display link coasting briefly (~150 ms) with zero draws and zero presents,
    /// or immediately unsubscribes the Win11 compositor clock (`CoastImmediate`, zero coasting
    /// wakes), when a visible window settles idle after presenting.
    #[doc(hidden)] pub fn coast_pacing(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(pacing) = &mut self.native.pacing {
            pacing.coast();
        }
        #[cfg(target_os = "macos")]
        self.present_with_transaction(false);
        #[cfg(target_os = "windows")]
        self.native.compositor_pace.coast_immediate();
        #[cfg(any(
            target_os = "windows",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        self.note_settle_pace_idle();
    }

    /// Stops a coasting macOS display link once its keep-alive budget hits zero (zero redraws).
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn stop_expired_pacing(&mut self) {
        if self.native.pacing.as_mut().is_some_and(|p| p.stop_expired())
            && let Some(log) = self.native.present_log.as_ref()
        {
            log.note_fifo_acquire(None, None);
        }
    }

    #[doc(hidden)] pub fn stop_pacing(&mut self) {
        #[cfg(target_os = "windows")]
        {
            self.native.compositor_pace.stop();
            self.reset_cpu_pacing();
        }
        #[cfg(target_os = "macos")]
        if let Some(pacing) = &mut self.native.pacing {
            pacing.stop();
        }
        #[cfg(target_os = "macos")]
        if let Some(log) = self.native.present_log.as_ref() {
            log.note_fifo_acquire(None, None);
        }
        #[cfg(target_os = "macos")]
        self.native.slot_wake.clear_retry();
        #[cfg(target_os = "macos")]
        self.present_with_transaction(false);
        #[cfg(any(
            target_os = "windows",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        self.clear_frame_cap_deferred();
    }

    /// Records a submitted frame for display-link presentation-queue drain tracking, skipping
    /// transactional, hidden, live-resize, unpaced, and non-FIFO-vsync frames.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn note_frame_submitted(
        &mut self,
        drawable: Option<u64>,
        target: Option<Instant>,
        cpu_work: Duration,
        hidden: bool,
        live_resize: bool,
        transactional: bool,
    ) {
        let Some(pacing) = self.native.pacing.as_mut() else {
            return;
        };
        if transactional || live_resize {
            pacing.note_transactional_frame();
            return;
        }
        if !hidden {
            pacing.note_cpu_work(cpu_work);
            if surface::present_mode_tracks_fifo_drain(self.config.present_mode)
                && let (Some(seq), Some(target)) = (drawable, target)
            {
                pacing.note_submitted(seq, target, cpu_work);
            }
        }
    }

    /// Clears in-flight presentation-queue drain state after replacing the window's Metal surface.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn reset_present_drain(&mut self) {
        if let Some(log) = self.native.present_log.as_ref() {
            log.clear_pacing();
        }
        if let Some(pacing) = self.native.pacing.as_mut() {
            pacing.reset_drain();
        }
    }

    /// Presents drawables inside Core Animation transactions, while the frame moves.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn present_with_transaction(&mut self, on: bool) {
        if let Some(surface) = &self.surface {
            self.native.materials.set_moving(surface, on);
        }
    }

    /// Presents the frame in the transaction that resizes the window while the user drags its
    /// edge. Before the drawable is acquired: wgpu reads `presentsWithTransaction` then.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn set_live_resize(&mut self, on: bool) {
        if let Some(surface) = &self.surface {
            self.native.materials.set_live(&self.window, surface, on);
        }
    }

    /// Presents a single synchronous non-live-resize frame (macOS zoom / un-zoom animation or
    /// cross-display scale change) inside AppKit's active Core Animation transaction. Callers
    /// pair `true` and `false` through an RAII guard so steady-state async presentation always
    /// resumes immediately afterward when no other `PresentFlag` owner needs transactions.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn set_sync_resize_transaction(&mut self, on: bool) {
        self.native.materials.set_sync_resize(self.surface.as_ref(), on);
    }

    /// Enters borderless full screen on `monitor` (or the current/compositor-chosen display when
    /// `None`). Adopted macOS panels ignore it.
    #[doc(hidden)] pub fn set_full_screen_on(&self, monitor: Option<winit::monitor::MonitorHandle>) {
        if self.is_panel() {
            return;
        }
        #[cfg(target_os = "windows")]
        let changing = !self.is_full_screen() || monitor.is_some();
        #[cfg(target_os = "windows")]
        if changing {
            self.native
                .cloak
                .hold_transition(&self.window, crate::time::now() + READY_FALLBACK);
        }
        crate::window::chrome::set_full_screen_on(&self.window, monitor);
        #[cfg(target_os = "windows")]
        if changing {
            self.request_redraw();
        }
    }
}
