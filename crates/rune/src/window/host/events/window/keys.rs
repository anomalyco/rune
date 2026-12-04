//! Keyboard and focus: the focus a window gains or loses, its keys and input method, and its modifiers.

use super::*;

impl Host {
    /// The focus a window gains or loses before the rest of its event: false when the event
    /// must stop here as the launcher's first unnotified frame or a stale panel does.
    pub(in crate::window) fn on_focus_prologue(&mut self, event_loop: &ActiveEventLoop, focused: bool) -> bool {
        // winit queues an initial false from its hidden source window before
        // adoption. It must not dismiss an already-key panel on first open.
        #[cfg(target_os = "macos")]
        let stale = self.win.as_ref().and_then(|w| w.native.panel.as_ref()).is_some_and(|p| p.is_key() != focused);
        #[cfg(not(target_os = "macos"))]
        let stale = false;
        // Before any return below: a window that goes to the background (deactivated,
        // hidden or another window made key) must not keep blocking other apps' keys.
        if !stale { self.secure_input.window_focus(focused); }
        if self.launcher() && self.win.as_ref().is_some_and(|w| !w.first_frame.notified()) { return false; }
        if stale { return false; }
        #[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
        if let Some(w) = &self.win { crate::file_dialog::window_focus(&w.window, focused && self.life.shown()); }
        #[cfg(target_os = "macos")]
        {
            self.pacing_config.focused = focused;
            if let Some(w) = &mut self.win
                && let Some(pacing) = &mut w.native.pacing
            {
                pacing.set_focused(focused);
            }
        }
        self.observability.report_focus(focused);
        // Deliver independently of drawable availability, including hide/occlusion.
        self.app.window_focus(focused);
        // The key window's App takes the menu bar, so its items act in this window.
        if focused { self.menus.claim(); }
        #[cfg(target_os = "windows")]
        if focused { self.sync_windows_menu_theme(); }
        self.shell(event_loop);
        true
    }

    pub(super) fn on_modifiers_changed(&mut self, m: winit::event::Modifiers) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(unused_mut))]
        let mut redraw = app.modifiers(&mut self.mods, m.state());
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && app.rt().dragging_files() {
            redraw |= app.rt_mut().update_drag_mods(crate::window::map_mods(self.mods));
        }
        if redraw {
            l.request_redraw();
            let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
        }
    }

    pub(super) fn on_focus(&mut self, focused: bool) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        let (chrome, titlebar) = (self.chrome, self.titlebar);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland {
            crate::platform::wayland::pointer::note_window_focus(&l.window, focused);
            if crate::platform::wayland::serial::wire::has_listeners() {
                crate::platform::wayland::serial::wire::note_window_focus(&l.window, focused);
            }
        }
        let rt = app.rt_mut();
        host_events::refresh_focus_preferences(rt, self.args.scroll_bars);
        self.secure_input.set(focused && self.life.uncovered() && rt.has_secure_focus());
        sync_chrome_core(rt, l, chrome, titlebar);
        if !focused {
            // `window_focus` wrote the composition into its field: the input method drops its copy.
            crate::platform::ime::cancel(&l.window);
            l.window.set_ime_allowed(false);
            self.ime.clear();
            // A minimized or occluded window skips redraw.
            l.apply_pointer_lock_core(rt, false);
            l.apply_cursor_core(rt, false);
        } else {
            self.ime.reset_dead_key();
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            l.window.reset_dead_keys();
            l.apply_pointer_lock_core(rt, true);
            host_events::sync_ime(&l.window, rt, &mut self.ime, true);
            l.apply_cursor_core(rt, true);
        }
        if rt.stale() || self.frame_hold.is_holding() {
            l.request_redraw();
            let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
        }
    }

    pub(super) fn on_keyboard_input(&mut self, event_loop: &ActiveEventLoop, event: winit::event::KeyEvent) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && crate::platform::wayland::serial::wire::has_listeners() {
            crate::platform::wayland::serial::wire::drain_window(&l.window);
        }
        let pressed = event.state == ElementState::Pressed;
        self.observability.report_key(
            pressed,
            event.repeat,
            app.rt().has_focus(),
            crate::input::time::current(),
        );
        if pressed { crate::marks::input_arrived(true); }
        if pressed && let Some(text) = crate::platform::ime::take_direct_commit(&l.window) {
            host_events::ime(app.rt_mut(), &l.window, &mut self.ime, winit::event::Ime::Commit(text));
            if !self.dispatch_immediate_keyboard(event_loop) {
                self.reset_frame_hold();
                if let Some(l) = &self.win { l.request_redraw(); }
            }
            return;
        }
        // A menu item handing Rune its key: it acts after, if no handler takes it. So does
        // the window menu's Alt+Space, posted rather than run inside the key's message.
        let suppress = self.ime.step_dead_key(&event);
        let logical = (pressed && !suppress).then(|| map_key_event(&event, self.mods)).flatten();
        #[cfg(target_os = "windows")]
        let win_menu_accel = if pressed && !suppress && !event.repeat {
            let physical = match event.physical_key {
                winit::keyboard::PhysicalKey::Code(code) => Some(code),
                _ => None,
            };
            match self.menus.match_accelerator(physical, logical.as_ref(), map_mods(self.mods)) {
                Some((run, false)) => {
                    run();
                    return;
                }
                Some((run, true)) => Some(crate::runtime::Unhandled::Menu(run)),
                None => None,
            }
        } else {
            None
        };
        #[cfg(not(target_os = "windows"))]
        let win_menu_accel: Option<crate::runtime::Unhandled> = None;
        let unhandled = win_menu_accel
            .or_else(|| crate::native_menu::take_unhandled(logical.as_ref()))
            .or_else(|| {
                logical.as_ref().filter(|ev| ev.is_window_menu_chord() && chrome::has_window_menu(&l.window))
                    .map(|_| crate::runtime::Unhandled::WindowMenu)
            });
        if app.keyboard(&event, self.mods, unhandled, suppress)
            && !self.dispatch_immediate_keyboard(event_loop)
        {
            self.reset_frame_hold();
            if let Some(l) = &self.win { l.request_redraw(); }
        }
    }

    pub(super) fn on_ime(&mut self, event_loop: &ActiveEventLoop, ime: winit::event::Ime) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        let is_commit = matches!(ime, winit::event::Ime::Commit(_));
        host_events::ime(app.rt_mut(), &l.window, &mut self.ime, ime);
        if !(is_commit && self.dispatch_immediate_keyboard(event_loop)) {
            self.reset_frame_hold();
            if let Some(l) = &self.win { l.request_redraw(); }
        }
    }

    #[cfg(target_os = "macos")]
    pub(in crate::window) fn fn_key(&mut self, event_loop: Option<&ActiveEventLoop>) {
        if self.poll_gpu_loss() { return; }
        let changes = {
            let Some(l) = &self.win else { return };
            let Some(changes) = l.native.fn_key.as_ref().map(|f| f.take()) else { return };
            changes
        };
        if !changes.is_empty() {
            self.note_input(crate::time::now());
        }
        let mut redraw = false;
        for pressed in changes {
            redraw |= self.app.physical_with_fallback(crate::PhysicalInput::Key {
                key: winit::keyboard::KeyCode::Fn, mods: map_mods(self.mods), pressed, repeat: false, text: None, consumed_mods: Default::default(),
            }, None);
        }
        if crate::window::should_redraw_after_polled_keys(redraw, event_loop, |el| self.dispatch_immediate_keyboard(el)) {
            self.reset_frame_hold();
            if let Some(l) = &self.win {
                l.request_redraw();
            }
        }
    }


    #[cfg(target_os = "macos")]
    pub(in crate::window) fn media_keys(&mut self, event_loop: Option<&ActiveEventLoop>) {
        if self.poll_gpu_loss() { return; }
        let events = {
            let Some(l) = &self.win else { return };
            let Some(events) = l.native.media_keys.as_ref().map(|m| m.take()) else { return };
            events
        };
        let mut redraw = false;
        for (decoded, mods) in events {
            redraw |= self.app.media_key(decoded, mods);
        }
        if crate::window::should_redraw_after_polled_keys(redraw, event_loop, |el| self.dispatch_immediate_keyboard(el)) {
            self.reset_frame_hold();
            if let Some(l) = &self.win {
                l.request_redraw();
            }
        }
    }
}
