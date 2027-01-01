//! Clocks, timer wake deadlines, viewport updates and native window focus transitions.
use super::*;

/// Pointer-cleanup policy applied on native window blur (`!focused`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlurPointer {
    /// Ordinary window blur: cancel pointer captures, clear hover, and pause hover delays.
    Cancel,
    /// Wayland layer-shell keyboard blur: cancel pointer captures while keeping hover intact.
    KeepHover,
    /// Wayland `wl_data_device.start_drag` keyboard blur: keep an active in-app payload drag owned
    /// by this window (and its hover/preview) alive while the compositor DnD grab owns its end.
    KeepAppDrag,
    /// Same-app macOS key-window transfer: keep hover, hover-delay timers, and any started pointer
    /// press or capture alive while the app stays active (releasing pointer lock only).
    KeepPointer,
}

impl RuntimeCore {
    /// Clock seconds now: the wall clock in a window (input arrives between frames), the
    /// virtual clock headless.
    #[doc(hidden)] pub fn now_clock(&self) -> f64 {
        #[cfg(any(test, feature = "test-helpers"))]
        if let Some(now) = self.frame.test_clock_now() { return now; }
        self.wall_start.map_or(self.clock, |t| crate::time::turn_now().saturating_duration_since(t).as_secs_f64())
    }

    /// Clock seconds stamped on memo entries as they go cold for age expiry on
    /// `RestEffect::TrimUnused`.
    #[inline]
    #[doc(hidden)] pub fn memo_cold_clock(&self) -> f64 {
        self.now_clock()
    }

    /// Clock seconds of the live input event currently being dispatched (on macOS, the hardware
    /// `NSEvent.timestamp()` mapped onto `wall_start` via `crate::input::time::current()`),
    /// falling back to [`Self::now_clock`] when no native event timestamp or wall clock is active.
    #[doc(hidden)] pub fn input_clock(&self) -> f64 {
        if let (Some(start), Some(at)) = (self.wall_start, crate::input::time::current()) {
            return at.saturating_duration_since(start).as_secs_f64();
        }
        self.now_clock()
    }

    /// Height, in view points, reserved at the top of the surface by Rune's active Linux/Wayland
    /// GPU system headerbar (zero on other frames or in full screen).
    #[inline]
    fn system_headerbar_height(&self) -> f32 {
        self.host.titlebar.caption
            .filter(|c| c.system_bar && !c.hidden)
            .map_or(0.0, |c| {
                crate::titlebar::system_bar_height(c.height, self.window_scale(), self.host.zoom.k)
            })
    }

    /// The window's content size in view points for [`Cx::window_size`]: `self.viewport` less
    /// any active Rune system headerbar height, except in `App::web_document` page mode where
    /// `self.viewport.1` is the overscan canvas band and the layout viewport's height is
    /// `page.view / zoom`.
    #[inline]
    #[doc(hidden)] pub fn cx_window_size(&self) -> (f32, f32) {
        let h = match self.host.page {
            Some(page) if page.view > 0.0 => page.view / self.host.zoom.k,
            _ => (self.viewport.1 - self.system_headerbar_height()).max(0.0),
        };
        (self.viewport.0, h)
    }

    /// The window's size in its points and its scale. The view lays out in them over its zoom
    /// ([`Cx::zoom`]), at the scale times the zoom.
    pub fn set_viewport(&mut self, viewport: (f32, f32), scale: f32) {
        (self.host.zoom.window, self.host.zoom.window_scale) = (viewport, scale);
        self.text.set_platform_scale(scale, self.host.zoom.k);
        let (viewport, scale) = self.host.zoom.view();
        if self.fit_resized(viewport.1) {
            self.commit.relayout = true;
            self.commit.set_viewport_stepped(false);
        }
        if self.change_viewport(viewport, scale) { self.commit.set_viewport_stepped(false); }
    }

    /// The viewport one frame of the window's own resize animation moved it to. Unlike a
    /// user's resize it doesn't land running motion: content at rest follows the window and
    /// springs keep going.
    #[doc(hidden)] pub fn step_viewport(&mut self, viewport: (f32, f32), scale: f32) {
        (self.host.zoom.window, self.host.zoom.window_scale) = (viewport, scale);
        self.text.set_platform_scale(scale, self.host.zoom.k);
        let (viewport, scale) = self.host.zoom.view();
        let fresh = !self.commit.relayout;
        if self.change_viewport(viewport, scale) && fresh { self.commit.set_viewport_stepped(true); }
    }

    /// Whether the change needs a layout.
    #[doc(hidden)] pub fn change_viewport(&mut self, viewport: (f32, f32), scale: f32) -> bool {
        // A window or overlay that fits content on an axis lays out the same when only fitted
        // axes change: its own resize must not loop relayout or cut short child springs.
        let fixed_w_same = self.host.content_sizing.fits_width() || viewport.0 == self.viewport.0;
        let fixed_h_same = self.host.content_sizing.fits_height() || viewport.1 == self.viewport.1;
        if self.host.content_sizing.fits_any() && fixed_w_same && fixed_h_same && scale == self.env.scale {
            self.viewport = viewport;
            if self.window_size_moved() {
                self.commit.relayout = true;
                return true;
            }
            return false;
        }
        let scale_changed = scale != self.env.scale;
        let changed = viewport != self.viewport || scale_changed;
        if changed {
            if scale_changed {
                self.motion.clear_flights();
                self.commit.step_feedback(layout_read::FeedbackEvent::Reopened);
                if self.env.scale > 0.0 {
                    self.purge_stale_scale_masks();
                }
            }
            self.viewport = viewport;
            self.env.scale = scale;
            self.scene.set_pixel_scale(scale);
            self.commit.relayout = true;
        }
        changed
    }

    /// Purges stale-scale glyph/icon masks and quad caches when `env.scale` changes (display DPI
    /// move or [`Cx::zoom`]), preserving GPU sparse backing on live GPU windows so new-scale
    /// glyphs pack cleanly onto page 0 without allocating flat CPU page shadows.
    fn purge_stale_scale_masks(&mut self) {
        hooks::paint::invalidate_idle(&mut self.paint);
        self.paint.text_rows.clear();
        hooks::paint::clear_text_and_gradient_quads(&mut self.paint);
        if self.text.has_masks() {
            self.text.release_masks_keeping_backing();
        } else {
            self.text.atlas.resident_caches.clear();
            self.text.atlas.resident_cache_tiles.clear();
        }
    }

    /// Queue a native focus transition. Repeated notifications do not repeat the callback.
    /// Losing focus is also `keys_lost`. Returns whether the window's focus state changed.
    #[doc(hidden)] pub fn window_focus(&mut self, app: &mut dyn AppDriver, focused: bool) -> bool {
        self.window_focus_inner(app, focused, BlurPointer::Cancel)
    }

    /// Like [`Self::window_focus`], preserving pointer position, immediate hover, and hover-delay
    /// timers on blur (used by Wayland layer-shell overlays whose keyboard focus is independent of
    /// pointer focus).
    #[doc(hidden)] pub fn window_focus_keep_hover(&mut self, app: &mut dyn AppDriver, focused: bool) -> bool {
        self.window_focus_inner(app, focused, BlurPointer::KeepHover)
    }

    /// Like [`Self::window_focus`], preserving an active in-app payload drag owned by this window
    /// across blur (used on Wayland when `wl_data_device.start_drag` causes the compositor to
    /// revoke keyboard focus via `wl_keyboard.leave` while owning drag drop/cancel delivery).
    #[doc(hidden)] pub fn window_focus_keep_app_drag(&mut self, app: &mut dyn AppDriver, focused: bool) -> bool {
        self.window_focus_inner(app, focused, BlurPointer::KeepAppDrag)
    }

    /// Like [`Self::window_focus`], preserving hover, hover-delay timers, and any started pointer
    /// press or capture across blur while still releasing pointer lock (used on macOS when another
    /// window of the same active app becomes key).
    #[doc(hidden)] pub fn window_focus_keep_pointer(&mut self, app: &mut dyn AppDriver, focused: bool) -> bool {
        self.window_focus_inner(app, focused, BlurPointer::KeepPointer)
    }

    /// Completes pointer and hover cancellation for an already-blurred window whose blur initially
    /// kept pointer state via [`Self::window_focus_keep_pointer`] (for example when macOS later
    /// deactivates the application or the window hides/minimizes).
    #[doc(hidden)] pub fn finish_blur_pointer(&mut self) {
        self.cancel_pointer();
        self.end_hover_delays();
        self.pointer.hover_paused = true;
    }

    fn blur_pointer(&mut self, policy: BlurPointer) {
        match policy {
            BlurPointer::Cancel => self.cancel_pointer(),
            BlurPointer::KeepHover => self.cancel_pointer_keep_hover(),
            BlurPointer::KeepAppDrag => self.cancel_pointer_keep_app_drag(),
            BlurPointer::KeepPointer => {
                let _ = self.release_pointer_lock();
            }
        }
    }

    fn window_focus_inner(&mut self, app: &mut dyn AppDriver, focused: bool, blur_policy: BlurPointer) -> bool {
        // Every focus gain, even one a hide without blur left unreported.
        if focused { self.kbd.keys_lost = false; self.kbd.focus_lost_sent = false; }
        self.host.press_activation.on_focus(focused);
        self.sync_pointer_focus(focused);
        let was_focused = self.host.window_focused == Some(true);
        let changed = self.host.window_focused != Some(focused);
        if changed {
            if was_focused != focused && self.window_focused_read() {
                self.commit.dirty = true;
            }
            // Refocused, the pointer where it was hovers again; blurred, it waits for a move.
            if focused && self.host.window_focused == Some(false) { self.pointer.hover_paused = false; self.pointer.hover_dirty = true; }
            // A selection takes its active or inactive pair (`El::selection_style`): a focused
            // field's, or a selectable text's.
            if self.host.window_focused.is_some()
                && (self.focused_input().is_some_and(|i| i.selection_style.is_some()) || self.text_selection().is_some_and(|(_, r)| !r.is_empty()))
            {
                self.commit.dirty = true;
            }
            if focused {
                self.edit.caret_blink.activity();
            } else if !self.host.nonactivating_overlay {
                self.edit.caret_blink.deactivate();
            }
            // A focused field's caret goes while the window is inactive and comes back with it.
            if self.focused_input().is_some() || self.caret_browsing_focused_host().is_some() {
                self.commit.dirty = true;
            }
            // Back to the front: a field's keyboard-entry ring stays off until the keys move focus.
            if focused && self.host.window_focused == Some(false) && self.kbd.focus.entered_by_keys() {
                self.kbd.focus.step(crate::runtime::input::focus_machine::FocusEvent::WindowReturned);
                self.commit.dirty = true;
            }
            self.host.window_focused = Some(focused);
            #[cfg(not(target_arch = "wasm32"))]
            if self.shared_popup_owns_focus() {
                self.schedule_wakes([std::time::Duration::ZERO]);
            }
            if app.has_on_focus() {
                let (mut one, stall) = self.begin_update(app);
                if self.panic_recovery_enabled() {
                    let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled());
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| app.on_focus(focused, &mut one))) {
                        Ok(()) => { self.finish_update(app, stall, one, true, false); }
                        Err(payload) => {
                            drop(one);
                            stall.end_named("on_focus");
                            self.handle_caught_panic(app, panic_recovery::PanicPhase::Handler, payload);
                        }
                    }
                } else {
                    app.on_focus(focused, &mut one);
                    self.finish_update(app, stall, one, true, false);
                }
            }
            // Deliver the cancelled Up before FocusLost can commit a view that removes its
            // grip (or the focus callback clears the app's drag state).
            if !focused {
                self.dismiss_popup_menu_fallback(app);
                self.blur_pointer(blur_policy);
                self.kbd.held = physical_dispatch::Activation::Up;
            }
            if self.commit.commits == 0 || self.commit.dirty || self.tree.get_node(self.app_root()).is_some_and(|n| n.handlers.on_window_focus.is_some()) {
                self.frame.queue.push(Action::WindowFocus(focused));
            }
            if !focused {
                self.finish_composition();
                self.keys_lost(app);
                let keep_hover = match blur_policy {
                    BlurPointer::Cancel => false,
                    BlurPointer::KeepHover | BlurPointer::KeepPointer => true,
                    BlurPointer::KeepAppDrag => self.owns_active_app_drag(),
                };
                if !keep_hover {
                    // Losing the window ends hover, rather than waiting out an exit grace. A window
                    // that isn't key still hears the pointer, so its next move starts the wait again.
                    self.end_hover_delays();
                    self.pointer.hover_paused = true;
                }
            }
        } else if !focused {
            // Already logically unfocused, but unfocused pointer/wheel/physical/IME traffic may
            // have left stale held pointers, modifiers, keys, or composition: clear them without
            // re-firing `App::on_focus(false)` or `Action::WindowFocus(false)`.
            if self.has_active_pointer_interaction() || self.any_button_down() {
                self.blur_pointer(blur_policy);
            }
            if self.has_unfocused_keys_to_clear() {
                self.kbd.held = physical_dispatch::Activation::Up;
            }
            self.keys_lost(app);
        }
        if !focused { self.edit.clear_input_click(); self.wheel_lost(); }
        changed
    }

    /// Invokes [`App::on_service_worker_update`](crate::App::on_service_worker_update) when a
    /// waiting Service Worker update is detected. Returns `true` when a handler was registered.
    #[doc(hidden)] pub fn notify_service_worker_update(&mut self, app: &mut dyn AppDriver) -> bool {
        if !app.has_on_service_worker_update() {
            return false;
        }
        let (mut one, stall) = self.begin_update(app);
        if self.panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(
                self.panic_location_capture_enabled(),
            );
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                app.on_service_worker_update(&mut one);
            })) {
                Ok(()) => {
                    self.finish_update(app, stall, one, true, false);
                }
                Err(payload) => {
                    drop(one);
                    stall.end_named("on_service_worker_update");
                    self.handle_caught_panic(app, panic_recovery::PanicPhase::Handler, payload);
                }
            }
        } else {
            app.on_service_worker_update(&mut one);
            self.finish_update(app, stall, one, true, false);
        }
        true
    }

    /// Invokes [`App::on_shake`](crate::App::on_shake) when registered and the runtime is not
    /// latched in a caught panic. Returns `true` when the callback ran.
    #[doc(hidden)] pub fn shake(&mut self, app: &mut dyn AppDriver) -> bool {
        if !app.has_on_shake() || self.is_panicked() {
            return false;
        }
        self.invoke_app_signal(app, "on_shake", |a, tx| a.on_shake(tx))
    }

    /// Invokes [`App::on_screenshot`](crate::App::on_screenshot) when registered and the runtime is
    /// not latched in a caught panic. Returns `true` when the callback ran.
    #[doc(hidden)] pub fn screenshot(&mut self, app: &mut dyn AppDriver) -> bool {
        if !app.has_on_screenshot() || self.is_panicked() {
            return false;
        }
        self.invoke_app_signal(app, "on_screenshot", |a, tx| a.on_screenshot(tx))
    }

    fn invoke_app_signal(
        &mut self,
        app: &mut dyn AppDriver,
        name: &'static str,
        call: fn(&mut dyn AppDriver, &mut Tx),
    ) -> bool {
        let (mut one, stall) = self.begin_update(app);
        if self.panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(
                self.panic_location_capture_enabled(),
            );
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                call(app, &mut one);
            })) {
                Ok(()) => {
                    self.finish_update(app, stall, one, true, false);
                }
                Err(payload) => {
                    drop(one);
                    stall.end_named(name);
                    self.handle_caught_panic(app, panic_recovery::PanicPhase::Handler, payload);
                }
            }
        } else {
            call(app, &mut one);
            self.finish_update(app, stall, one, true, false);
        }
        true
    }

    /// Delivers a browser history URL change (`popstate` / `hashchange`): updates
    /// [`Cx::current_url`](crate::Cx::current_url) and invokes
    /// [`App::on_url_change`](crate::App::on_url_change) when `url` is non-empty and differs
    /// from the current URL. Consecutive identical URLs (such as a `popstate` + `hashchange`
    /// double-fire for the same navigation) are deduplicated and return `false`.
    #[doc(hidden)] pub fn notify_url_change(&mut self, app: &mut dyn AppDriver, url: &str) -> bool {
        self.deliver_url_event(app, url, false)
    }

    /// Delivers a browser `popstate` event even when `url` matches the current URL (for same-URL
    /// history entries such as modal Back-guards). Empty URLs are ignored and return `false`.
    #[doc(hidden)] pub fn notify_popstate(&mut self, app: &mut dyn AppDriver, url: &str) -> bool {
        self.deliver_url_event(app, url, true)
    }

    fn deliver_url_event(&mut self, app: &mut dyn AppDriver, url: &str, allow_same: bool) -> bool {
        if url.is_empty() {
            return false;
        }
        let changed = self.host.set_current_url(Some(url));
        if !changed && !allow_same {
            return false;
        }
        if self.host.syncs_live_page_url
            && crate::runtime::host_hooks::live_page_url().as_deref() == Some(url)
        {
            self.host.live_url_gen = crate::runtime::host_hooks::live_page_url_gen();
        }
        if changed {
            self.commit.dirty = true;
        }
        if app.has_on_url_change() {
            let (mut one, stall) = self.begin_update(app);
            if self.panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled());
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    app.on_url_change(url, &mut one);
                })) {
                    Ok(()) => {
                        self.finish_update(app, stall, one, true, false);
                    }
                    Err(payload) => {
                        drop(one);
                        stall.end_named("on_url_change");
                        self.handle_caught_panic(app, panic_recovery::PanicPhase::Handler, payload);
                    }
                }
            } else {
                app.on_url_change(url, &mut one);
                self.finish_update(app, stall, one, true, false);
            }
            true
        } else {
            changed
        }
    }

    /// Whether stale held modifiers, keys, or queued keyboard/physical events remain that a
    /// repeat `keys_lost()` / `window_focus(false)` still needs to clear via `FocusLost`.
    fn has_unfocused_keys_to_clear(&self) -> bool {
        let held_ext = self.kbd.key_modifier_state.alt_graph()
            || self.kbd.key_modifier_state.hyper()
            || self.kbd.key_modifier_state.xkb_meta();
        if self.kbd.held_mods != crate::Mods::default()
            || held_ext
            || self.edit.shift()
            || !matches!(self.kbd.held, physical_dispatch::Activation::Up)
        {
            return true;
        }
        for action in self.frame.queue.iter().rev() {
            match action {
                Action::Physical(crate::PhysicalInput::FocusLost, _, _) => return false,
                Action::Physical(..) | Action::Key { .. } => return true,
                _ => {}
            }
        }
        self.kbd.has_held_physical_keys()
    }

    /// Whether the last committed view, reused memo/region, or mounted `RetainedRegion` read
    /// `Cx::window_focused`.
    #[inline]
    #[doc(hidden)] pub fn window_focused_read(&self) -> bool {
        self.host.window_focused_read || self.commit.retained.window_focused_read()
    }

    /// The last focus change the window reported was a gain.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn window_has_focus(&self) -> bool { self.host.window_focused == Some(true) }

    /// Clears the tracked native focus state when a window hides, closes, or is replaced
    /// without delivering a blur, so a reopened or replacement window starts unfocused and
    /// suppresses any initial pre-focus `Focused(false)` until it actually gains focus.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn reset_window_focus(&mut self) {
        let was_focused = self.host.window_focused == Some(true);
        self.host.window_focused = None;
        if was_focused && self.window_focused_read() {
            self.commit.dirty = true;
        }
        self.pointer.hover_paused = false;
    }

    /// The window gets no more keys: it lost focus or hid, which may never report a blur. The
    /// focused physical handler hears `FocusLost` and held modifier keys are released, once
    /// until the window has focus again (or until unfocused input leaves held keys/modifiers
    /// stale again). Active or queued IME compositions (including live bound `TextEdit` state
    /// not yet committed into the view, deferred until the queued `FinishIme` rebuilds a stale
    /// view) are finished before releasing keys. A hidden host steps `hidden_timer_frame` while
    /// `keys_queued` to deliver them.
    #[doc(hidden)] pub fn keys_lost(&mut self, app: &mut dyn AppDriver) {
        self.cancel_pending_keymap();
        self.cancel_pending_pastes();
        self.disarm_space_notifying(app);
        let view_stale = self.committed_view_stale();
        if view_stale && self.focused_input().is_some_and(|i| i.access.is_some()) {
            // The committed view is out of date (for example a covered window whose state removed
            // the focused field), so do not call its `on_edit` accessor yet. When no composition is
            // already known from app IME, an empty-preedit start, or queued IME events, queue
            // `FinishIme` without eagerly setting `ime_reset`: draining it rebuilds the view first
            // and finishes (and resets) only if a live field is still composing.
            let (known_visible, known_empty) = self.queued_ime_composition_state(
                self.app_ime_composing(app),
                self.edit.ime_empty_preedit,
            );
            if known_visible || known_empty {
                self.finish_composition();
            } else if self.queued_ime_composition_state(true, false).0 {
                self.frame.queue.push(Action::FinishIme { reset_ime: true });
            }
        } else if self.has_active_or_queued_ime_composition_for(app) {
            self.finish_composition();
        }
        self.keys_lost_physical();
    }

    /// [`Self::keys_lost`] for callers without an [`AppDriver`] (such as `hide_reset`, which
    /// already finishes composition unconditionally ahead of this call).
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn keys_lost_without_app(&mut self) {
        self.cancel_pending_keymap();
        self.cancel_pending_pastes();
        if self.has_active_or_queued_ime_composition() {
            self.finish_composition();
        }
        self.keys_lost_physical();
    }

    fn keys_lost_physical(&mut self) {
        if std::mem::replace(&mut self.kbd.keys_lost, true) && !self.has_unfocused_keys_to_clear() {
            return;
        }
        self.physical_input(crate::PhysicalInput::FocusLost);
    }

    /// Keyboard input, a focus change, a file drag step, a file dialog answer, a share answer or
    /// an `open_url_then` result is queued for the next frame. A browser or share sheet that comes
    /// to the front can hide the window, and its result still has to reach the app.
    #[doc(hidden)] pub fn keys_queued(&self) -> bool {
        self.has_share_answers()
            || self.has_auth_session_answers()
            || self.has_open_with_results()
            || self.has_open_url_results()
            || self.has_trash_answers()
            || self.frame.queue.iter().any(|a| matches!(a, Action::Physical(..) | Action::Key { .. } | Action::KeyUp(_) | Action::Keymap(_) | Action::FinishIme { .. } | Action::WindowFocus(_) | Action::Files(_) | Action::FileDialog(..) | Action::Shared(..) | Action::AuthSession(..) | Action::UserPresence(..) | Action::Payment(..) | Action::UrlOpened(..) | Action::OpenWithDone(..) | Action::Trashed(..)))
    }

    /// Host time on the logical clock.
    #[doc(hidden)] pub fn wall_clock(&self) -> Option<f64> {
        #[cfg(any(test, feature = "test-helpers"))]
        if let Some(now) = self.frame.test_clock_now() { return Some(now); }
        self.wall_start.map(|t0| t0.elapsed().as_secs_f64())
    }

    /// Schedules the `wake_after`s that updates left for a frame, counting from now, when no
    /// frame or hidden poll comes to. The clock stays at the last poll, so the frame-interval
    /// floor on timers (`window::timer_deadline`) still counts from that poll.
    #[doc(hidden)] pub fn schedule_pending_wakes(&mut self) {
        let now = self.now_clock();
        self.frame.schedule_pending_wakes_from(now);
    }

    /// Schedules unkeyed, wall-clock, and keyed wakes drained from `tx` relative to `self.clock`.
    #[doc(hidden)] pub fn schedule_tx_wakes(&mut self, tx: &mut Tx) {
        let now = self.clock;
        if !tx.wakes.is_empty() {
            self.frame.schedule_wakes_from(now, tx.wakes.drain(..));
        }
        if let Some(cold) = tx.cold.as_deref_mut() {
            if !cold.wall_wakes.is_empty() {
                self.frame.schedule_wall_wakes(cold.wall_wakes.drain(..));
            }
            if !cold.keyed_wakes.is_empty() {
                self.frame.schedule_keyed_wakes_from(now, cold.keyed_wakes.drain(..));
            }
        }
    }

    /// Sorted, de-duplicated deadlines on the logical clock.
    #[doc(hidden)] pub fn schedule_wakes(&mut self, wakes: impl IntoIterator<Item = std::time::Duration>) {
        self.schedule_wakes_from(self.clock, wakes);
    }

    /// Wakes for a frame once the clock reaches `due`, as [`Tx::wake_at`] asks from a handler (a
    /// deadline already past wakes the next frame), for the runtime's own timers.
    #[cfg_attr(feature = "frame-profile", track_caller)]
    #[doc(hidden)] pub fn wake_at(&mut self, due: f64) {
        // A deadline no clock can reach (infinite or NaN) never wakes.
        let Some(delay) = Tx::wake_delay(due, self.clock) else { return };
        #[cfg(feature = "frame-profile")]
        crate::runtime::host_hooks::live_log_waker(std::panic::Location::caller(), delay);
        let clock = self.clock;
        self.schedule_wakes_from(clock, [delay]);
    }

    #[inline]
    #[doc(hidden)] pub fn schedule_wakes_from(&mut self, now: f64, wakes: impl IntoIterator<Item = std::time::Duration>) {
        self.frame.schedule_wakes_from(now, wakes);
    }

    /// Schedules an immediate wake at `now_clock()` so an async host callback (such as a
    /// Wayland `open_url_then` completion) still runs via `covered_wake` if the window's
    /// `wl_surface.frame` callback stalls while covered.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn wake_now(&mut self) {
        let now = self.now_clock();
        self.schedule_wakes_from(now, [std::time::Duration::ZERO]);
    }

    /// Next requested wake on the unscaled app clock. None lets the shell sleep indefinitely.
    pub fn wake_deadline(&self) -> Option<f64> {
        self.logical_wake_deadline()
    }

    /// Includes wakes queued by handlers that have not yet been scheduled on the clock.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn has_pending_wakes(&self) -> bool {
        self.frame.pending.has_arming_wakes() || self.wake_deadline().is_some()
    }

    /// The native window or overlay's frame counts; `None` headless.
    pub fn surface_stats(&self) -> Option<crate::SurfaceStats> {
        self.host.surface_stats.as_deref().map(crate::runtime::host_hooks::read_surface_stats)
    }

    /// When `poll` last ran, on `wake_deadline`'s clock.
    #[doc(hidden)] pub fn polled_at(&self) -> f64 {
        self.frame.polled_at(self.clock)
    }

    #[doc(hidden)] pub fn logical_wake_deadline(&self) -> Option<f64> {
        self.poll_wake_deadline().into_iter().chain(self.motion.loop_wake().map(|w| w.0)).min_by(f64::total_cmp)
    }

    /// Earliest wake deadline used by coarse headless timer sub-stepping, skipping any
    /// scheduled keyed wake already cancelled or moved later in `self.frame.pending`.
    #[doc(hidden)] pub fn timer_step_wake_deadline(&self) -> Option<f64> {
        self.poll_wake_deadline_with(self.frame.next_unshadowed_wake_deadline(self.clock))
            .into_iter()
            .chain(self.motion.loop_wake().map(|w| w.0))
            .min_by(f64::total_cmp)
    }

    /// The next due timer of `poll`'s (or an armed touch hold or waiting tooltip), on
    /// `wake_deadline`'s clock.
    #[doc(hidden)] pub fn poll_wake_deadline(&self) -> Option<f64> {
        self.poll_wake_deadline_with(self.frame.next_wake_deadline(self.clock))
    }

    /// Earliest non-app internal timer deadline merged into [`Self::poll_wake_deadline`]
    /// (pointer holds, gesture arena, tooltip delay, press repeat, keymap/paste timeouts, and
    /// covered accessibility refresh). These run in `frame_step`, never in `poll_alone`.
    #[doc(hidden)] pub fn internal_poll_wake_deadline(&self) -> Option<f64> {
        self.poll_wake_deadline_with(None)
    }

    fn poll_wake_deadline_with(&self, next_frame_wake: Option<f64>) -> Option<f64> {
        next_frame_wake.into_iter()
            .chain(self.pointer.touch_hold_deadline())
            .chain(self.pointer.touch_press_delay_deadline())
            .chain(self.pointer.mouse_long_press_deadline())
            .chain(self.kbd.armed_space.long_press_deadline())
            .chain(self.pointer.gesture_arena_deadline())
            .chain(self.pointer.help_wake_deadline(self.clock))
            .chain(self.pointer.press_repeat_deadline())
            .chain(self.kbd.keymap.pending_deadline())
            .chain(self.edit.paste_queue.pending_deadline())
            .chain(self.scroll.web_wheel_phase.deadline())
            .chain(self.covered_a11y_deadline())
            .min_by(f64::total_cmp)
    }

    fn covered_a11y_deadline(&self) -> Option<f64> {
        if self.live_visible()
            || self.host.a11y.is_none()
            || !self.host.system_screen_reader
            || self.host.covered_a11y_commit != self.commit.commits
            || !(self.needs_commit() || self.commit.commits == 0)
        {
            return None;
        }
        self.host.covered_a11y.deadline()
    }

    /// The next frame motion asks for at its own cadence (a loop's next step, a video's next
    /// picture), on `wake_deadline`'s clock.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn motion_wake_deadline(&self) -> Option<f64> {
        self.motion.loop_wake().map(|w| w.0)
    }

    /// Delivers a system clock, time-zone, or sleep/wake change notification: increments
    /// `Cx::clock_generation`, invalidates views and memos so local-time formatting re-runs,
    /// invokes `on_clock_change` if registered, and schedules any wakes requested by the hook so
    /// wall-clock deadlines immediately re-evaluate.
    #[doc(hidden)] pub fn notify_clock_change_with_driver(
        &mut self,
        app: &mut dyn AppDriver,
        kind: crate::ClockChangeKind,
    ) {
        let next_gen = self.host.clock_generation.get().wrapping_add(1);
        self.host.clock_generation.set(next_gen);
        self.commit.dirty = true;
        self.commit.clear_memo(&mut self.tree, &mut self.scene);
        self.cancel_timer_frame();
        if app.has_on_clock_change() && !self.is_panicked() {
            let (mut one, stall) = self.begin_update(app);
            if self.panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled());
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    app.on_clock_change(kind, &mut one);
                })) {
                    Ok(()) => {
                        _ = self.finish_update(app, stall, one, true, false);
                    }
                    Err(payload) => {
                        drop(one);
                        stall.end_named("on_clock_change");
                        self.handle_caught_panic(app, panic_recovery::PanicPhase::Handler, payload);
                    }
                }
            } else {
                app.on_clock_change(kind, &mut one);
                _ = self.finish_update(app, stall, one, true, false);
            }
        }
        self.schedule_pending_wakes();
    }
}
