//! Keyboard and focus: the focus a window gains or loses, its keys and input method, and its modifiers.

use super::*;

/// Whether `ev` is Windows' `Alt+F4` window-close chord (`Alt+F4` with no Shift, Ctrl, or
/// Super/Win modifiers).
#[doc(hidden)] pub fn is_windows_close_chord(ev: &crate::KeyEvent) -> bool {
    let m = ev.mods;
    ev.key == crate::Key::Function(4) && m.alt && !m.shift && !m.ctrl && !m.cmd && !m.logo
}

/// Pure decision for platform window-level keyboard fallbacks (`Alt+F4` close on Windows when the
/// close button is enabled; `Alt+Space` window menu when the window exposes a system menu).
#[doc(hidden)] pub fn resolve_window_key_fallback(
    logical: Option<&crate::KeyEvent>,
    is_windows: bool,
    closable: bool,
    has_window_menu: bool,
) -> Option<crate::runtime::Unhandled> {
    let ev = logical?;
    if is_windows && closable && is_windows_close_chord(ev) {
        return Some(crate::runtime::Unhandled::Close);
    }
    if ev.is_window_menu_chord() && has_window_menu {
        return Some(crate::runtime::Unhandled::WindowMenu);
    }
    None
}

/// Marks `timer_frame` non-quiet and `loop_frame` touched when `outcome.redraw` is true.
/// Leaves both untouched on idle no-op IME repeats.
#[doc(hidden)] pub fn note_ime_pacing(
    timer_frame: &mut crate::window::surface::TimerFrame,
    loop_frame: &mut crate::window::surface::LoopFrame,
    outcome: host_events::ImeOutcome,
) -> bool {
    if outcome.redraw {
        timer_frame.no_longer_quiet();
        loop_frame.touched();
    }
    outcome.redraw
}

/// Resolves the platform window-level keyboard fallback for `window` on the current OS.
#[doc(hidden)] pub fn window_key_fallback(
    logical: Option<&crate::KeyEvent>,
    window: &winit::window::Window,
) -> Option<crate::runtime::Unhandled> {
    resolve_window_key_fallback(
        logical,
        cfg!(target_os = "windows"),
        window.enabled_buttons().contains(winit::window::WindowButtons::CLOSE),
        chrome::has_window_menu(window),
    )
}

/// Cancels any active unfocused pointer interaction when a repeat `WindowEvent::Focused(false)`
/// bypasses `RuntimeCore::window_focus(false)`, returning `true` if a pointer interaction was active.
#[doc(hidden)] pub fn clear_unfocused_blur_pointer(rt: &mut crate::runtime::RuntimeCore) -> bool {
    if rt.has_active_pointer_interaction() || rt.any_button_down() {
        rt.cancel_pointer();
        true
    } else {
        false
    }
}

/// Like [`clear_unfocused_blur_pointer`], preserving an active Wayland compositor-driven in-app
/// payload drag owned by this window across a repeat `WindowEvent::Focused(false)`.
#[doc(hidden)] pub fn clear_unfocused_blur_pointer_keep_app_drag(rt: &mut crate::runtime::RuntimeCore) -> bool {
    if rt.has_active_pointer_interaction() || rt.any_button_down() {
        rt.cancel_pointer_keep_app_drag();
        true
    } else {
        false
    }
}

/// Whether a macOS window blur should preserve hover and any started pointer press because key
/// focus stayed within the same active application.
#[inline]
#[doc(hidden)] pub const fn should_keep_same_app_blur_pointer(
    eligible: bool,
    app_active: bool,
    resigning: bool,
) -> bool {
    eligible && app_active && !resigning
}

/// Whether a blurred window is currently preserving hover and any started pointer press across a
/// same-app key-window transfer (macOS).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum SameAppBlurState {
    #[default]
    Idle,
    /// Blurred while the app remained active at `deactivation_gen`; must finish cancelling pointer
    /// and hover if the app later deactivates or the window stops being eligible.
    Kept { deactivation_gen: u64 },
}

/// Outcome of stepping [`SameAppBlurState`] on blur or end-of-turn reconciliation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SameAppBlurAction {
    /// Leave pointer state unchanged.
    None,
    /// Finish cancelling the pointer and hover that an earlier same-app blur preserved.
    CancelPointer,
}

impl SameAppBlurState {
    /// Whether pointer state is currently preserved across a same-app blur.
    #[inline]
    #[doc(hidden)] pub const fn is_kept(self) -> bool {
        matches!(self, Self::Kept { .. })
    }

    /// Clears kept blur state when the window regains key focus.
    #[inline]
    #[doc(hidden)] pub fn on_focus_gained(&mut self) {
        *self = Self::Idle;
    }

    /// Records a blur decision at `deactivation_gen`, returning [`SameAppBlurAction::CancelPointer`]
    /// if a previously kept blur must now finish cancelling.
    #[doc(hidden)] pub fn on_blur(&mut self, keep: bool, deactivation_gen: u64) -> SameAppBlurAction {
        if keep {
            *self = Self::Kept { deactivation_gen };
            SameAppBlurAction::None
        } else {
            let was_kept = self.is_kept();
            *self = Self::Idle;
            if was_kept { SameAppBlurAction::CancelPointer } else { SameAppBlurAction::None }
        }
    }

    /// Reconciles a kept blur against current focus, window eligibility, and app activity.
    #[doc(hidden)] pub fn reconcile(
        &mut self,
        focused: bool,
        eligible: bool,
        app_active: bool,
        resigning: bool,
        deactivation_gen: u64,
    ) -> SameAppBlurAction {
        let Self::Kept { deactivation_gen: kept_gen } = *self else {
            return SameAppBlurAction::None;
        };
        if focused {
            *self = Self::Idle;
            return SameAppBlurAction::None;
        }
        if !should_keep_same_app_blur_pointer(eligible, app_active, resigning)
            || deactivation_gen != kept_gen
        {
            *self = Self::Idle;
            return SameAppBlurAction::CancelPointer;
        }
        SameAppBlurAction::None
    }
}

impl Host {
    /// Whether a native `WindowEvent::Focused` transition should be delivered to
    /// `App::on_focus` and `El::on_window_focus`: focus gains always deliver, while blurs
    /// only deliver when the window was actually focused (suppressing initial pre-focus blurs
    /// such as X11 `MapNotify` re-issuing `Focused(false)` and duplicate blurs).
    #[doc(hidden)] pub const fn should_deliver_native_focus(
        currently_focused: bool,
        next_focused: bool,
    ) -> bool {
        next_focused || currently_focused
    }

    /// Whether `Host::on_focus` should re-sample the OS light/dark preference on macOS/Windows:
    /// skipped on blur or when `--theme` overrides the OS preference, and still sampled when
    /// window chrome is pinned via `ColorScheme` so `Cx::system_dark()` stays accurate
    /// (`RuntimeCore::set_system_dark` suppresses unchanged values with zero redraw).
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    #[doc(hidden)] pub const fn should_reread_dark_on_focus(
        focused: bool,
        has_theme_arg: bool,
    ) -> bool {
        focused && !has_theme_arg
    }

    /// The focus a window gains or loses before the rest of its event: false when the event
    /// must stop here as the launcher's first unnotified frame or a stale panel does.
    #[doc(hidden)] pub fn on_focus_prologue(&mut self, event_loop: &ActiveEventLoop, focused: bool) -> bool {
        // winit queues an initial false from its hidden source window before
        // adoption. It must not dismiss an already-key panel on first open.
        #[cfg(target_os = "macos")]
        let stale = self.win.as_ref().and_then(|w| w.native.panel.as_ref()).is_some_and(|p| p.is_key() != focused);
        #[cfg(not(target_os = "macos"))]
        let stale = false;
        // Before any return below: a window that goes to the background (deactivated,
        // hidden or another window made key) must not keep blocking other apps' keys.
        if !stale { self.secure_input.window_focus(focused); self.on_shortcuts_inhibit_focus(focused); }
        if self.launcher() && self.win.as_ref().is_some_and(|w| !w.first_frame.notified()) { return false; }
        if stale { return false; }
        #[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
        if let Some(w) = &self.win { crate::overlay::runtime_hooks::shell_presenters::file_dialog_window_focus(&w.window, focused && self.life.shown()); }
        #[cfg(target_os = "macos")]
        {
            if focused {
                crate::runtime::hooks::spell_refresh_user_replacements();
            }
            self.pacing_config.focused = focused;
            if let Some(w) = &mut self.win
                && let Some(pacing) = &mut w.native.pacing
            {
                pacing.set_focused(focused);
            }
        }
        #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        self.set_desktop_frame_cap_focused(focused);
        if let Some((_, renderer)) = &mut self.gpu {
            renderer.core.on_window_focus(focused);
        }
        #[cfg(target_os = "windows")]
        if !focused { self.cancel_direct_manipulation(); }
        #[cfg(target_os = "macos")]
        if !focused { self.drain_momentum_pace(); }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let keep_app_drag = !focused
            && self.wayland
            && self.app.rt().owns_active_app_drag()
            && self.win.as_ref().is_some_and(|w| crate::platform::wayland::drop::owns_active_app_drag(&w.window));
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let keep_app_drag = false;
        let deliver_focus = Self::should_deliver_native_focus(self.app.rt().window_has_focus(), focused);
        #[cfg(target_os = "macos")]
        let (keep_same_app_pointer, cancel_kept_pointer) = {
            let app_active = crate::platform::macos::app_active::ns_app_is_active();
            if focused {
                if let Some(w) = self.win.as_mut() {
                    w.native.same_app_blur.on_focus_gained(app_active);
                }
                (false, false)
            } else {
                let eligible = self.macos_same_app_blur_eligible();
                let rt = self.app.rt();
                let arm = deliver_focus
                    || rt.has_active_pointer_interaction()
                    || rt.any_button_down()
                    || rt.pointer().is_some();
                match self.win.as_mut() {
                    Some(w) => {
                        let (keep, action) = w.native.same_app_blur.on_blur(eligible, app_active, arm);
                        (keep, action == SameAppBlurAction::CancelPointer)
                    }
                    None => (false, false),
                }
            }
        };
        #[cfg(not(target_os = "macos"))]
        let (keep_same_app_pointer, cancel_kept_pointer) = (false, false);
        if deliver_focus {
            self.observability.report_focus(focused);
            // Deliver independently of drawable availability, including hide/occlusion.
            if keep_app_drag {
                self.app.window_focus_keep_app_drag(focused);
            } else if keep_same_app_pointer {
                self.app.window_focus_keep_pointer(focused);
            } else {
                self.app.window_focus(focused);
            }
            // The key window's App takes the menu bar, so its items act in this window.
            if focused { self.menus.claim(); }
            self.app.set_menu_focus(focused);
            #[cfg(target_os = "windows")]
            if focused { self.sync_windows_menu_theme(); }
            self.shell(event_loop);
        } else {
            // Clear unfocused held pointers, keys, and IME without firing `App::on_focus(false)` or
            // `El::on_window_focus(false)`, while still returning `true` so `on_focus(false)`
            // runs internal host blur cleanup (modifiers, IME, pointer lock, cursor).
            let cleared = if keep_app_drag {
                clear_unfocused_blur_pointer_keep_app_drag(self.app.rt_mut())
            } else if keep_same_app_pointer {
                let _ = self.app.rt_mut().release_pointer_lock();
                false
            } else if cancel_kept_pointer {
                self.app.rt_mut().finish_blur_pointer();
                true
            } else {
                clear_unfocused_blur_pointer(self.app.rt_mut())
            };
            if cleared {
                self.control_click = false;
            }
            self.app.keys_lost();
            if let Some(l) = self.win.as_mut() {
                l.apply_cursor_core(self.app.rt(), false);
            }
        }
        #[cfg(target_os = "macos")]
        if focused && !self.life.finished() {
            let recovered = self.recover_stale_macos_system_cover();
            let launcher = self.launcher();
            let life = self.life;
            if let Some(w) = self.win.as_mut()
                && super::geometry::should_arm_macos_focus_cover_probe(
                    recovered,
                    launcher,
                    life,
                    w.backoff.deadline().is_some(),
                )
            {
                let _ = w.backoff.step(crate::window::surface::BackoffEvent::At(
                    crate::time::now() + crate::window::surface::pacing::OCCLUDED_RETRY,
                ));
            }
            if !self.is_away_for_hidden_surface() && self.note_hidden_surface_shown() && let Some(w) = self.win.as_ref() {
                w.request_redraw();
            }
        } else if !focused && !self.life.finished() && self.is_away_for_hidden_surface() {
            self.shrink_macos_unseen_drawable();
            self.note_hidden_surface_away(crate::time::now());
        }
        if self.release_gpu_minimized.is_some() && !self.life.finished() && self.win.is_some() {
            if focused && !self.is_minimized_now() {
                self.note_window_restored();
            } else if !focused && self.is_minimized_now() {
                self.note_window_minimized(crate::time::now());
            }
        }
        true
    }

    #[doc(hidden)] pub fn on_modifiers_changed(&mut self, m: winit::event::Modifiers) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        let prev_mods = self.mods;
        #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(unused_mut))]
        let mut redraw = app.modifiers(&mut self.mods, m.state());
        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        {
            use winit::keyboard::ModifiersState;
            #[cfg(target_os = "windows")]
            let mask = ModifiersState::SHIFT | ModifiersState::CAPS_LOCK;
            #[cfg(all(target_os = "linux", feature = "dbus"))]
            let mask = ModifiersState::SHIFT
                | ModifiersState::CAPS_LOCK
                | ModifiersState::CONTROL
                | ModifiersState::SUPER;
            if (prev_mods ^ m.state()).intersects(mask) {
                crate::platform::input_source::mark_dirty_in_turn();
            }
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && app.rt().dragging_files() {
            redraw |= app.rt_mut().update_drag_mods(crate::window::map_mods(self.mods));
        }
        if redraw {
            l.request_redraw();
            let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
        }
    }

    #[doc(hidden)] pub fn on_focus(&mut self, focused: bool) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        let (chrome, titlebar) = (self.chrome, self.titlebar);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland {
            crate::platform::wayland::pointer::note_window_focus(&l.window, focused);
            if crate::platform::wayland::serial::wire::has_listeners() {
                crate::platform::wayland::serial::wire::note_window_focus(&l.window, focused);
            }
        } else {
            l.native.native_views.on_host_focus_change(focused);
        }
        let rt = app.rt_mut();
        host_events::refresh_focus_preferences(rt, self.args.scroll_bars);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if Self::should_reread_dark_on_focus(focused, self.args.theme.is_some())
            && let Some(dark) = crate::platform::preferences::reread_dark()
        {
            rt.set_system_dark(dark);
            #[cfg(target_os = "macos")]
            rt.set_system_accent(crate::platform::accent::current_for_scheme(self.color_scheme, dark));
        }
        self.secure_input.set(focused && self.life.uncovered() && rt.has_secure_focus());
        rune_el::hooks::set_focus_claims_menu_keys(focused && rt.focus_claims_menu_keys());
        sync_chrome_core(rt, l, chrome, titlebar);
        if !focused {
            self.mods &= winit::keyboard::ModifiersState::CAPS_LOCK
                | winit::keyboard::ModifiersState::NUM_LOCK
                | winit::keyboard::ModifiersState::SCROLL_LOCK;
            #[cfg(target_os = "macos")]
            let kept_pointer = l.native.same_app_blur.is_kept();
            #[cfg(not(target_os = "macos"))]
            let kept_pointer = false;
            if !kept_pointer {
                self.control_click = false;
            }
            let next_ext = rt
                .key_modifier_state()
                .with_alt_graph(false)
                .with_hyper(false)
                .with_xkb_meta(false);
            rt.set_key_modifier_state(next_ext);
            // `window_focus` wrote the composition into its field: the input method drops its copy.
            host_events::ime_blur_cleanup(&l.window);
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
        #[cfg(target_os = "windows")]
        self.sync_windows_input_pane_focus();
        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        if focused {
            crate::platform::input_source::mark_dirty_in_turn();
        }
    }

    #[doc(hidden)] pub fn on_keyboard_input(&mut self, event_loop: &ActiveEventLoop, event: winit::event::KeyEvent) {
        #[cfg(target_os = "macos")]
        if (matches!(event.physical_key, winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::Escape))
            || matches!(event.logical_key, winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)))
            && crate::overlay::runtime_hooks::shell_presenters::drag_out_consume_macos_escape(
                event.state == ElementState::Pressed,
                event.repeat,
            )
        {
            return;
        }
        #[cfg(target_os = "windows")]
        if event.state == ElementState::Pressed {
            self.note_windows_hardware_key();
        }
        #[cfg(target_os = "windows")]
        if matches!(
            event.physical_key,
            winit::keyboard::PhysicalKey::Code(
                winit::keyboard::KeyCode::ShiftLeft
                    | winit::keyboard::KeyCode::ShiftRight
                    | winit::keyboard::KeyCode::CapsLock
            )
        ) {
            crate::platform::input_source::mark_dirty_in_turn();
        }
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        #[cfg(target_os = "windows")]
        if host_events::ime_take_layout_changed(&l.window) && !self.ime_waits {
            host_events::sync_ime(&l.window, app.rt_mut(), &mut self.ime, l.window.has_focus());
        }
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
        let key_commands = if pressed {
            host_events::ime_take_key_commands(&l.window)
        } else {
            Vec::new()
        };
        if pressed && let Some(text) = host_events::ime_take_direct_commit(&l.window) {
            let has_on_ime = app.has_on_ime();
            let mut redraw = host_events::ime(app.rt_mut(), has_on_ime, &l.window, &mut self.ime, winit::event::Ime::Commit(text)).redraw;
            // Multi-action `DefaultKeyBinding.dict` macros (such as `("insertText:", "()", "moveBackward:")`)
            // emit both a direct insert and follow-up selectors in one `keyDown:`; queue any
            // recognized commands behind `Ime::Commit` so they run in FIFO order.
            let follow_up = crate::runtime::hooks::key_commands_from_macos_selectors(&key_commands);
            if !follow_up.cmds.is_empty() {
                app.rt_mut().queue_edit_commands(follow_up);
                redraw = true;
            }
            if redraw && !self.dispatch_immediate_keyboard(event_loop) {
                self.reset_frame_hold();
                if let Some(l) = &self.win { l.request_redraw(); }
            }
            return;
        }
        if pressed && let Some(preedit) = host_events::ime_take_dead_key_preedit(&l.window) {
            host_events::dead_key_with_preedit(app.rt_mut(), &event, self.mods, preedit);
            // Drain immediately so a handler claiming the dead key discards AppKit's marked text
            // before the next `keyDown:` reaches `NSTextInputContext`.
            if !self.run_immediate_dispatch(event_loop) {
                self.reset_frame_hold();
                if let Some(l) = &self.win { l.request_redraw(); }
            }
            return;
        }
        // A menu item handing Rune its key: it acts after, if no handler takes it. So do
        // Windows' Alt+F4 close shortcut and the window menu's Alt+Space.
        let suppress = self.ime.step_dead_key(&event);
        let commands = if pressed && !suppress {
            crate::runtime::hooks::key_commands_from_macos_selectors(&key_commands)
        } else {
            crate::edit::KeyCommands::default()
        };
        let mapped_mods = map_mods(self.mods);
        let logical = (pressed && !suppress)
            .then(|| crate::window::map_key_event_with_mods(&event, self.mods, mapped_mods))
            .flatten();
        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        let win_menu_accel = if pressed && !suppress && !event.repeat {
            let physical = match event.physical_key {
                winit::keyboard::PhysicalKey::Code(code) => Some(code),
                _ => None,
            };
            match self.menus.match_accelerator(physical, logical.as_ref(), mapped_mods, self.mods.alt_graph()) {
                Some((run, keys_first)) if keys_first || app.rt().focus_claims_menu_keys() => {
                    Some(crate::runtime::Unhandled::Menu(run))
                }
                Some((run, _)) => {
                    run();
                    return;
                }
                None => None,
            }
        } else {
            None
        };
        #[cfg(not(any(target_os = "windows", all(target_os = "linux", feature = "dbus"))))]
        let win_menu_accel: Option<crate::runtime::Unhandled> = None;
        #[cfg(target_os = "macos")]
        let macos_lookup = (pressed
            && !suppress
            && !event.repeat
            && logical.as_ref().is_some_and(crate::platform::macos::lookup::is_lookup_chord))
            .then(|| {
                let id = l.window.id();
                crate::runtime::Unhandled::Menu(std::sync::Arc::new(move || {
                    crate::platform::macos::lookup::request_keyboard_lookup(id);
                }))
            });
        #[cfg(not(target_os = "macos"))]
        let macos_lookup: Option<crate::runtime::Unhandled> = None;
        let unhandled = win_menu_accel
            .or_else(|| crate::overlay::runtime_hooks::shell_presenters::native_menu_take_unhandled(logical.as_ref()))
            .or_else(|| window_key_fallback(logical.as_ref(), &l.window))
            .or(macos_lookup);
        let pre_mapped_logical = (pressed && !suppress).then_some(logical);
        if app.keyboard_with_pre_mapped(&event, self.mods, mapped_mods, pre_mapped_logical, unhandled, suppress, commands)
            && !self.dispatch_immediate_keyboard(event_loop)
        {
            self.reset_frame_hold();
            if let Some(l) = &self.win { l.request_redraw(); }
        }
        #[cfg(target_os = "macos")]
        self.drain_macos_keyboard_lookup();
    }

    #[doc(hidden)] pub fn on_ime(&mut self, event_loop: &ActiveEventLoop, ime: winit::event::Ime) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        let is_commit = matches!(ime, winit::event::Ime::Commit(_));
        let has_on_ime = app.has_on_ime();
        let outcome = host_events::ime(app.rt_mut(), has_on_ime, &l.window, &mut self.ime, ime);
        if !note_ime_pacing(&mut l.timer_frame, &mut l.loop_frame, outcome) {
            if outcome.sync_area && !self.ime_waits && l.window.has_focus() {
                host_events::sync_ime(&l.window, app.rt_mut(), &mut self.ime, true);
            }
            return;
        }
        if crate::input::time::current().is_some() {
            self.note_input_now();
        }
        if !(is_commit && self.dispatch_immediate_keyboard(event_loop)) {
            self.reset_frame_hold();
            if let Some(l) = &self.win { l.request_redraw(); }
        }
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn fn_key(&mut self, event_loop: Option<&ActiveEventLoop>) {
        if self.poll_gpu_loss() { return; }
        let changes = {
            let Some(l) = &self.win else { return };
            let Some(changes) = l.native.fn_key.as_ref().map(|f| f.take()) else { return };
            changes
        };
        if !changes.is_empty() {
            self.note_input_now();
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
    #[doc(hidden)] pub fn media_keys(&mut self, event_loop: Option<&ActiveEventLoop>) {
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

    #[cfg(target_os = "macos")]
    fn macos_same_app_blur_eligible(&self) -> bool {
        !self.life.finished()
            && self.life.shown()
            && !self.launcher()
            && !self.is_away_for_hidden_surface()
            && !self.file_dialog.is_active(self.app.rt())
            && self.win.as_ref().is_some_and(|w| {
                w.native.panel.is_none() && w.window.is_visible() != Some(false)
            })
    }

    /// Cancels hover and any started press preserved across a macOS same-app key-window blur once
    /// the application deactivates (or the window stops being shown/eligible).
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn reconcile_macos_same_app_blur(&mut self) {
        if !self.win.as_ref().is_some_and(|w| w.native.same_app_blur.is_kept()) {
            return;
        }
        let focused = self.app.rt().window_has_focus();
        let eligible = self.macos_same_app_blur_eligible();
        let app_active = crate::platform::macos::app_active::ns_app_is_active();
        let action = match self.win.as_mut() {
            Some(w) => w.native.same_app_blur.reconcile(focused, eligible, app_active),
            None => return,
        };
        if action != SameAppBlurAction::CancelPointer {
            return;
        }
        self.app.rt_mut().finish_blur_pointer();
        self.control_click = false;
        let stale = self.app.rt().stale();
        if let Some(l) = self.win.as_mut() {
            l.apply_cursor_core(self.app.rt(), false);
            if stale || self.frame_hold.is_holding() {
                l.timer_frame.no_longer_quiet();
                l.loop_frame.touched();
                l.request_redraw();
                let _ = crate::window::frame_hold::step(
                    &mut self.frame_hold,
                    crate::window::FrameHoldEvent::Reset,
                );
            }
        }
    }
}
