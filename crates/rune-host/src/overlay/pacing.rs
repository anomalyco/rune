//! Overlay wake deadlines, sub-frame poll pacing, event-loop connection, and host teardown.

use crate::overlay::*;
use crate::window::DriverBridge;

impl OverlayCore {
    /// macOS CPU work-interval budget when this overlay is visible and unoccluded.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn work_interval_budget(&self) -> Option<std::time::Duration> {
        if self.closed || !self.presence.drawing() || self.presence.occluded() {
            return None;
        }
        let now = crate::time::now();
        let period = self
            .surface
            .live()
            .and_then(|l| l.pacing.as_ref())
            .map(|p| p.effective_period_at(now));
        Some(crate::frame::work_interval::frame_budget(period, None, now))
    }

    /// Windows: its next frame waits for room in the swap chain, and comes when there is
    /// (`slot`).
    #[doc(hidden)] pub fn waits_for_slot(&self) -> bool {
        #[cfg(target_os = "windows")]
        return self.surface.live().is_some_and(|l| l.slot.waiting());
        #[cfg(not(target_os = "windows"))]
        false
    }

    #[cfg(any(
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    ))]
    fn poll_pace_active(&self) -> bool {
        self.presence.shown() && !self.frameless() && !self.waits_for_slot()
    }

    #[cfg(any(
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    ))]
    #[doc(hidden)] pub fn sync_poll_pace(&mut self, rt: &RuntimeCore, now: Instant) {
        let active = self.poll_pace_active();
        #[cfg(target_os = "windows")]
        if let Some(cpu) = self.cpu.as_mut() {
            let window = cpu.window.clone();
            cpu.poll_pace.sync_with(rt, now, active, |previous, _polled| {
                let mhz = window.current_monitor().and_then(|m| m.refresh_rate_millihertz());
                crate::platform::win32::vsync_grid(now, mhz, previous)
            });
            return;
        }
        let Some(live) = self.surface.live_mut() else { return };
        let Live { poll_pace, backing, .. } = live;
        poll_pace.sync_with(rt, now, active, |previous, polled| {
            #[cfg(target_os = "windows")]
            {
                let _ = polled;
                let mhz = backing.window().and_then(|w| w.current_monitor()).and_then(|m| m.refresh_rate_millihertz());
                crate::platform::win32::vsync_grid(now, mhz, previous)
            }
            #[cfg(not(target_os = "windows"))]
            {
                let mhz = match backing {
                    Backing::Window(w) => crate::window::poll_pace::window_refresh_mhz(w),
                    Backing::Layer(layer) => layer.refresh_rate_millihertz(),
                    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                    Backing::Xwayland(_) => None,
                };
                crate::window::poll_pace::monitor_grid(mhz, previous, polled)
            }
        });
    }

    #[doc(hidden)] pub fn poll_deadline(&self, rt: &RuntimeCore) -> Option<Instant> {
        #[cfg(target_os = "windows")]
        if let Some(cpu) = &self.cpu {
            return cpu.poll_pace.deadline_for(rt, self.poll_pace_active());
        }
        #[cfg(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        ))]
        if self.poll_pace_active()
            && let Some(live) = self.surface.live()
        {
            return live.poll_pace.deadline_for(rt, true);
        }
        frame::timer_deadline(rt, self.awaiting_layer_frame())
    }

    #[doc(hidden)] pub fn wake_deadline(&self, rt: &RuntimeCore) -> Option<Instant> {
        if self.closed || self.gpu_loss_failed() { return None; }
        // A running display link consumes due runtime timers. Keep the independent
        // pointer deadline, but do not spin on an overdue animation timer. Without one (hidden,
        // covered, faded out or unpaced), a timer due sooner than a frame waits a frame.
        let deadline = self.poll_deadline(rt);
        // A frame waiting for room in the swap chain comes when there is (`slot`): its timers
        // would turn the loop at once until then.
        let deadline = deadline.filter(|_| !self.waits_for_slot());
        #[cfg(target_os = "macos")]
        let deadline = deadline.filter(|_| !self.surface.live().and_then(|l| l.pacing.as_ref()).is_some_and(|p| p.paced()));
        #[cfg(target_os = "windows")]
        let deadline = deadline.filter(|_| !self.surface.live().is_some_and(|l| l.compositor_pace.paced()));
        #[cfg(target_os = "macos")]
        let deadline = deadline.into_iter().chain(self.panel.as_ref().and_then(|p| p.pointer_deadline(self.presence.occluded()))).min();
        // A Windows fade-out steps its alpha once a frame.
        #[cfg(target_os = "windows")]
        let deadline = deadline.into_iter().chain(self.presence.fading().then(|| crate::time::now() + crate::window::TIMER_FRAME)).min();
        // Wayland layer-shell overlays schedule held-key repeats on the overlay wake timer.
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let deadline = deadline.into_iter().chain(self.presence.drawing().then(|| {
            match self.surface.live().map(|l| &l.backing) {
                Some(Backing::Layer(layer)) => layer.repeat_deadline(),
                _ => None,
            }
        }).flatten()).min();
        deadline.into_iter().chain(self.backoff.deadline().filter(|_| self.presence.drawing())).chain(self.presence.deadline())
            .chain(self.hidden_pace.deadline().filter(|_| !self.presence.drawing()))
            .chain((self.presence.shown() && self.files.pointer.is_some()).then(|| crate::time::now() + crate::window::DROP_SAMPLE))
            .chain(self.activation_tokens.deadline())
            .chain(self.frame_hold.deadline())
            .chain(self.staged_layer_deadline.filter(|_| self.presence.drawing() && self.has_staged_live_layer_geometry()))
            .chain(self.rest.deadline())
            .chain(self.retire.deadline()).chain(self.hidden_drawable_drain_deadline()).min()
    }

    #[doc(hidden)] pub fn clear_app_wake(&self) {
        if let Some(gate) = &self.app_woken {
            gate.clear();
        }
    }

    /// Wraps `base` so wakes from the live accessibility adapter latch `a11y_woken`. Starts
    /// latched once per attach so a toggle between [`Self::refresh_preferences_for_show`] and OS
    /// hook/observer registration (including async Wayland layer configure) is not missed.
    #[doc(hidden)] pub fn wrap_a11y_wake(&mut self, base: Waker) -> Waker {
        let woken = Arc::new(AtomicBool::new(true));
        self.a11y_woken = Some(Arc::clone(&woken));
        Arc::new(move || {
            woken.store(true, Ordering::Release);
            base();
        })
    }

    /// Atomically clears and returns whether the live accessibility adapter has woken this overlay.
    #[inline]
    #[doc(hidden)] pub fn take_a11y_woken(flag: Option<&AtomicBool>) -> bool {
        flag.is_some_and(|f| f.load(Ordering::Acquire) && f.swap(false, Ordering::AcqRel))
    }

    /// Re-samples `probe` only when the overlay is shown and its accessibility adapter woke since
    /// the last refresh. Returns `true` when the value flipped for a reading view/retained region.
    #[inline]
    #[doc(hidden)] pub fn refresh_screen_reader_if_woken(
        shown: bool,
        woken: Option<&AtomicBool>,
        rt: &mut RuntimeCore,
        probe: impl FnOnce() -> bool,
    ) -> bool {
        if !shown || !Self::take_a11y_woken(woken) {
            return false;
        }
        let was_sr = rt.host.system_screen_reader;
        let sr = probe();
        rt.set_system_screen_reader(sr);
        #[cfg(all(feature = "accessibility", target_os = "windows"))]
        rt.set_a11y_expand_static_text_runs(sr);
        was_sr != sr && rt.system_screen_reader_read()
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn set_slot_wake_ticketed(&mut self, wake: SlotWake) {
        self.slot_wake = Some(wake);
    }

    #[doc(hidden)] pub fn connect(&mut self, app: &mut dyn OverlayApp, wake: Waker, _frame_wake: Waker, _slot_wake: Waker, gpu: Rc<RefCell<Weak<Gpu>>>) {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        { self.frame_wake = Some(_frame_wake); }
        // All live sources (including Pixels) must share this registration: a second
        // set_live_waker call replaces the wake lane and resets its subscriptions.
        {
            let rt = app.rt_mut();
            rt.set_live_waker(wake.clone());
            rt.enable_async_system_fallbacks();
            rt.host.open_urls_natively = true;
            rt.host.set_open_with_waker(wake.clone());
            #[cfg(not(target_arch = "wasm32"))]
            rt.host.set_open_url_waker(wake.clone());
            rt.frame.set_record_events(false);
        }
        self.clipboard.connect(wake.clone());
        self.frame_capture.connect(wake.clone());
        app.rt_mut().host.trash.connect(wake.clone());
        self.popup.connect(wake.clone());
        self.file_dialog.connect(wake.clone());
        self.gpu_pool = gpu;
        {
            let mut slot = self.shared.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.shared.is_closed() {
                drop(slot);
                self.close_host(app);
                return;
            }
            *slot = Some(wake.clone());
        }
        self.connect_terminal_gpu_wake();
        let rerun = || -> Waker {
            let shared = self.shared.clone();
            Arc::new(move || {
                if shared.is_closed() { return; }
                let first = !std::mem::replace(&mut crate::sync::lock_unpoisoned(&shared.requests).woken, true);
                if first { shared.wake(); }
            })
        };
        // A live-edit patch re-runs the view like new data does, shown or hidden.
        #[cfg(feature = "hot")]
        if crate::app::tooling_hooks::hot_enabled() && !app.rt().frame.has_hot() {
            crate::app::tooling_hooks::connect_hot_session(app.rt_mut(), rerun());
        }
        app.run_setup(rerun());
        // Requests made before the loop existed.
        wake();
    }

    /// Marks the overlay finished after `OverlayHandle::close`, tearing down its native surface,
    /// cancelling pending callbacks/menus, and clearing its handle's waker so the event loop
    /// drops the host in `cleanup`.
    #[doc(hidden)] pub fn close_host(&mut self, app: &mut dyn OverlayApp) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.reset_frame_hold();
        self.terminal_loss.disconnect_wake();
        *self.shared.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.close_tokens();
        app.close_updates();
        app.close_after_hidden();
        self.cancel_after_hidden(app);
        self.drop_injected_pointers();
        app.popup_cancel(&mut self.popup);
        app.driver(|rt, app| rt.cancel_frame_captures(app, crate::CaptureError::WindowClosed));
        self.close_after_presented(app);
        self.close_after_committed(app);
        self.hide(app);
        crate::platform::reopen::dispatch_app_hide(app.rt_mut(), false);
        self.release();
        crate::overlay::surface::clear_detached_render_tier(app.rt_mut());
        self.set_availability(Availability::Unavailable);
    }
}
