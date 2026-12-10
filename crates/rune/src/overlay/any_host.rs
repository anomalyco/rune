//! The overlay as a host on the shared event loop: its window events, wake deadline and
//! connection.

use super::*;
use crate::window::DriverBridge;

#[path = "pacing.rs"]
mod pacing;

impl OverlayCore {
    /// Answers what assistive clients asked of the overlay and sends its tree's changes. An
    /// action draws the frame that runs it.
    fn a11y_turn(&mut self, rt: &mut RuntimeCore) -> bool {
        #[cfg(target_os = "windows")]
        let adapter = self.surface.live_mut().and_then(|l| l.a11y.as_mut()).or_else(|| self.cpu.as_mut().and_then(|c| c.a11y.as_mut()));
        #[cfg(not(target_os = "windows"))]
        let adapter = self.surface.live_mut().and_then(|l| l.a11y.as_mut());
        let Some(adapter) = adapter else { return false };
        let queued = adapter.service_core(rt, self.name);
        if queued {
            self.dirty = true;
            self.idle = false;
            self.release_frame_hold();
        }
        queued
    }
}

impl AnyHost for OverlayHost {
    fn finished(&self) -> bool {
        self.core.closed
    }

    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        if self.core.closed || self.core.poll_terminal_gpu_loss(&mut *self.app) { return; }
        self.core.after_hidden_new_turn(&mut *self.app);
        self.core.after_presented_new_turn();
        self.core.meter.turn(matches!(cause, StartCause::ResumeTimeReached { .. } | StartCause::Poll), crate::frame::surface_stats::slept(cause));
        self.core.turn_frame.step(frame::TurnEvent::NewEvents);
        #[cfg(target_os = "macos")]
        { self.core.occlusion_read = false; }
        let now = crate::time::now();
        self.core.tick_frame_hold(now);
        if matches!(cause, StartCause::ResumeTimeReached { .. } | StartCause::Poll) {
            self.core.wake_due(&mut *self.app, now);
        }
    }

    fn wake_deadline(&self) -> Option<Instant> {
        self.core.wake_deadline(self.app.rt())
    }

    #[cfg(any(
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    ))]
    fn turn_ends(&mut self, _event_loop: &ActiveEventLoop, now: Instant) {
        self.core.sync_poll_pace(self.app.rt(), now);
    }

    fn prepare_session_lock_app_wake(&mut self) -> bool {
        if self.core.wayland_surface != crate::WaylandSurface::SessionLock {
            return false;
        }
        self.core.clear_app_wake();
        self.staged_requests = Some(std::mem::take(
            &mut *crate::sync::lock_unpoisoned(&self.core.shared.requests),
        ));
        true
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let staged = self.staged_requests.take();
        self.core.sync_with_requests(&mut *self.app, event_loop, staged);
    }

    fn vanish(&mut self) {
        self.core.cancel_after_hidden(&mut *self.app);
        self.core.hide(&mut *self.app);
    }

    #[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    fn release_wayland_surface(&mut self) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.core.after_hidden.sync = None;
            let _ = self.core.surface.take_live();
            let _ = self.core.surface.take_parked();
            self.core.wayland_globals = None;
        }
    }

    fn terminate(&mut self) {
        self.core.close_tokens();
        self.app.close_updates();
        self.core.close_after_hidden(&mut *self.app);
        self.core.close_after_presented(&mut *self.app);
    }

    #[cfg(target_os = "macos")]
    fn stop_pacing(&mut self) {
        if let Some(pacing) = self.core.surface.live_mut().and_then(|l| l.pacing.as_mut()) {
            pacing.stop();
        }
    }

    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    fn on_material_policy_changed(&mut self) {
        let contrast = crate::platform::preferences::contrast();
        let mut effects = crate::system_material::windows::current_policy();
        effects.high_contrast |= contrast.is_some();
        {
            let rt = self.app.rt_mut();
            rt.set_system_contrast(contrast);
            rt.set_system_increased_contrast(crate::platform::preferences::increased_contrast_with(contrast.is_some()));
            rt.set_system_text_scale(crate::platform::text_scale::current());
            rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
        }
        if let Some(live) = self.core.surface.live_mut() {
            let redraw = live.materials.on_policy_changed(effects, live.handover.as_mut());
            let now_native = live.materials.native();
            self.app.rt_mut().paint.set_windows_acrylic_materials(now_native);
            if redraw || self.app.rt().stale() {
                self.core.dirty = true;
                if self.core.presence.shown()
                    && let Some(w) = live.backing.window()
                {
                    w.request_redraw();
                }
            }
        } else if self.app.rt().stale() {
            self.core.dirty = true;
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: WakeEvent) {
        let staged = self.staged_requests.take();
        if matches!(event, WakeEvent::App(_)) && staged.is_none() {
            self.core.clear_app_wake();
        }
        if self.core.shared.is_closed() {
            self.core.close_host(&mut *self.app);
            return;
        }
        if self.core.poll_terminal_gpu_loss(&mut *self.app) {
            self.core.close_tokens();
            self.core.close_after_hidden(&mut *self.app);
            self.core.close_after_presented(&mut *self.app);
            return;
        }
        self.core.meter.waited();
        #[cfg(target_os = "windows")]
        if let WakeEvent::FrameSlot(_, ticket) = event
            && let Some(live) = self.core.surface.live_mut()
        {
            // The frame that waited for room in the swap chain draws when signalled, or re-checks
            // swap-chain and GPU liveness on the next `about_to_wait` turn after a timeout. It
            // waited from a turn `frame::turn` said had a frame to draw, and that turn left
            // `dirty` and `idle` as they were, so the gate still does.
            let _ = live.slot.came_back(ticket);
        }
        #[cfg(target_os = "macos")]
        if matches!(event, WakeEvent::DisplayTick(_)) {
            let fallback_draw = self.core.surface.live_mut().is_some_and(|live| {
                let Backing::Window(window) = &live.backing;
                crate::platform::display_link::DisplayLink::refresh_stale_slot(&mut live.pacing, window)
            });
            if fallback_draw || self.core.surface.live().and_then(|l| l.pacing.as_ref()).is_some_and(|p| p.paced()) {
                self.core.draw(&mut *self.app, Some(event_loop));
            } else if let Some(pacing) = self.core.surface.live_mut().and_then(|l| l.pacing.as_mut()) {
                pacing.stop_expired();
            }
        }
        if let WakeEvent::App(_) = event {
            self.core.sync_with_requests(&mut *self.app, event_loop, staged);
        }
    }

    fn owns(&self, id: WindowId) -> bool {
        #[cfg(target_os = "windows")]
        if self.core.cpu.as_ref().is_some_and(|c| c.window.id() == id) {
            return true;
        }
        let window = match self.core.surface.backing() {
            Some(Backing::Window(w)) => Some(w),
            _ => None,
        };
        window.is_some_and(|w| w.id() == id)
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let core = &mut self.core;
        let app = &mut *self.app;
        if core.closed || core.poll_terminal_gpu_loss(app) { return; }
        if !matches!(event, WindowEvent::RedrawRequested) { core.meter.waited(); }
        #[cfg(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        ))]
        if matches!(event, WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. }) {
            if let Some(live) = core.surface.live_mut() {
                let _ = live.poll_pace.step(crate::window::poll_pace::PollPaceEvent::DisplayChanged);
            }
            #[cfg(target_os = "windows")]
            if let Some(cpu) = core.cpu.as_mut() {
                let _ = cpu.poll_pace.step(crate::window::poll_pace::PollPaceEvent::DisplayChanged);
                cpu.pace_grid = None;
            }
        }
        #[cfg(target_os = "macos")]
        if matches!(event, WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } | WindowEvent::Occluded(true))
            && let Some(live) = core.surface.live_mut()
        {
            let Backing::Window(window) = &live.backing;
            crate::platform::display_link::DisplayLink::update_slot(&mut live.pacing, window);
        }
        // The panel's own state, which winit's source window forwards; kept while hidden too.
        #[cfg(target_os = "macos")]
        if let WindowEvent::Occluded(occluded) = event {
            let occluded = core.panel.as_ref().map_or(occluded, |p| p.occluded());
            let occluded = core.occlusion_reading(occluded);
            let was_occluded = core.presence.occluded();
            core.occluded(app, occluded);
            if !occluded && !was_occluded && core.presence.drawing() {
                core.rebuild_pacing();
            }
            return;
        }
        if let WindowEvent::Focused(focused) = &event {
            #[cfg(target_os = "macos")]
            if core.panel.as_ref().is_some_and(|p| p.is_key() != *focused) { return; }
            app.window_focus(*focused);
            if !*focused {
                core.control_click = false;
                if core.options.keys.takes_keys()
                    && let Some(window) = core.live_window().cloned()
                {
                    crate::platform::ime::cancel(&window);
                    window.set_ime_allowed(false);
                    core.ime.clear();
                }
            } else if core.options.keys.takes_keys() {
                core.ime.reset_dead_key();
                if let Some(window) = core.live_window().cloned() {
                    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                    window.reset_dead_keys();
                    host_events::sync_ime(&window, app.rt_mut(), &mut core.ime, true);
                }
            }
            app.rt_mut().ignore_minimize("an overlay");
            match app.rt_mut().shell_request.take() {
                Some(crate::el::Shell::Close) => core.hide(app),
                Some(shell @ (crate::el::Shell::Quit | crate::el::Shell::Relaunch)) => {
                    let after = shell.after().unwrap_or(crate::quit::After::Exit);
                    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                    let deferred = crate::window::is_wayland(event_loop)
                        && crate::platform::wayland::flash::any_blocking()
                        && crate::platform::wayland::flash::try_defer_quit(
                            true,
                            core.gpu_loss_failed(),
                            event_loop.exiting(),
                            crate::platform::wayland::flash::has_display_error(event_loop),
                            after,
                        );
                    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
                    let deferred = false;
                    if !deferred && crate::quit::request_programmatic_quit(after) {
                        event_loop.exit();
                    }
                }
                None => {}
            }
        }
        // Hidden too, so the retained surface redraws in the new theme before it's revealed.
        if let WindowEvent::ThemeChanged(theme) = event {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            let dark = crate::window::resolve_theme_changed_dark(
                crate::platform::preferences::reread_dark(),
                theme,
            );
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            let dark = theme == winit::window::Theme::Dark;
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if dark == core.dark {
                return;
            }
            core.release_frame_hold();
            return core.theme_changed(app.rt_mut(), dark);
        }
        // Hidden too: the queued rects are delivered with the next shown frame.
        if matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }) {
            core.sync_live_origin(app.rt_mut());
        }
        if !core.presence.shown() { return; }
        #[cfg(x11)]
        if matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. })
            && let Some(x11) = &core.x11 { x11.update_geometry(); }
        #[cfg(target_os = "windows")]
        if matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. })
            && let Some(native) = &core.native { native.update_geometry(); }
        // A click gives an overlay that may take keys the focus, as it does the macOS panel; the
        // window manager gives an override-redirect window none.
        #[cfg(x11)]
        if let WindowEvent::MouseInput { state: winit::event::ElementState::Pressed, .. } = event
            && !core.pointer_owner.captured_by_injected()
            && let Some(x11) = &core.x11 { x11.request_keys(); }
        use crate::input::host_events;
        if matches!(event, WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. } | WindowEvent::MouseInput { .. }) {
            let (drop_event, dirty) = host_events::drop_touch_promoted_mouse(
                app.rt_mut(),
                !matches!(event, WindowEvent::CursorLeft { .. }),
            );
            if drop_event {
                core.dirty |= dirty;
                return;
            }
        }
        let input_enabled = core.options.input.resolved(core.interactive) != OverlayInput::None;
        if input_enabled
            && core.options.keys.takes_keys()
            && matches!(event, WindowEvent::MouseInput { state: winit::event::ElementState::Pressed, .. })
            && let Some(window) = core.live_window().cloned()
        {
            host_events::reset_dead_keys_on_pointer_press(&window, &mut core.ime, app.rt().has_focus());
        }
        match event {
            WindowEvent::Moved(_) => {
                core.position_owner.step(input::PositionEvent::WindowMoved);
                if core.sizing.mode.fits_any() {
                    let (area, _) = core.target_metrics(event_loop);
                    if area.is_some() { core.last_work_area = area; }
                }
                if let Some(live) = core.surface.live() && let Some(w) = live.backing.window() {
                    let scale = crate::window::backing_scale(w);
                    if (scale - live.scale).abs() > f32::EPSILON && let Some(gpu) = core.gpu.clone() {
                        core.rescale(app, &gpu, scale);
                    }
                }
                #[cfg(target_os = "windows")]
                if let Some(window) = core.cpu.as_ref().map(|c| c.window.clone()) {
                    let scale = crate::window::backing_scale(&window);
                    core.rescale_cpu(app, scale);
                    core.dirty = true;
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                #[cfg(target_os = "linux")]
                if !crate::window::is_wayland(event_loop) {
                    crate::platform::text_scale::refresh_x11_dpi();
                    if app.rt_mut().set_system_text_scale(crate::platform::text_scale::cached()) {
                        core.dirty = true;
                    }
                }
                core.release_frame_hold();
                if core.sizing.mode.fits_any() {
                    let (area, _) = core.target_metrics(event_loop);
                    if area.is_some() { core.last_work_area = area; }
                    core.dirty = true;
                }
                if let Some(gpu) = core.gpu.clone() {
                    core.rescale(app, &gpu, scale_factor as f32);
                }
                #[cfg(target_os = "windows")]
                if core.has_cpu() {
                    core.rescale_cpu(app, scale_factor as f32);
                }
            }
            WindowEvent::RedrawRequested | WindowEvent::Resized(_) => {
                // A new accent, scroller style or Linux portal preference asks every window to redraw.
                core.accent_changed(app.rt_mut(), crate::system_accent());
                core.scroll_bars_changed(app.rt_mut(), crate::platform::scroll_bars::current());
                app.rt_mut().set_system_text_scale(crate::platform::text_scale::cached());
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                if let Some(dark) = crate::platform::preferences::dark() && dark != core.dark {
                    core.theme_changed(app.rt_mut(), dark);
                }
                #[cfg(target_os = "windows")]
                {
                    let rt = app.rt_mut();
                    rt.sync_windows_tablet_mode_if_changed();
                    rt.sync_windows_languages_if_changed();
                }
                #[cfg(target_os = "linux")]
                {
                    let rt = app.rt_mut();
                    rt.set_system_reduced_motion(crate::platform::preferences::reduced_motion());
                    rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
                    let has_contrast = rt.system_contrast().is_some();
                    rt.set_system_increased_contrast(crate::platform::preferences::increased_contrast_with(has_contrast));
                    rt.double_click_interval = crate::platform::preferences::double_click_interval();
                    rt.set_system_caret_blink(crate::platform::caret_blink::current());
                }
                core.dirty = true;
                core.release_frame_hold();
            }
            WindowEvent::CursorEntered { .. } if input_enabled => {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                if let Some(window) = core.live_window() {
                    crate::platform::wayland::pointer::note_window_enter(window);
                }
            }
            WindowEvent::CursorMoved { position, .. } if input_enabled => {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                if let Some(window) = core.live_window() {
                    crate::platform::wayland::pointer::note_window_motion(window, position.x, position.y);
                }
                let Some((x, y)) = app.map_physical_point(position.x, position.y) else {
                    core.native_pointer_leave(app);
                    return;
                };
                #[cfg(target_os = "macos")]
                if let Some(pointer) = core.native_pointer() { return core.native_moved(app, &pointer, x, y); }
                core.cursor_moved(app, x, y);
            }
            WindowEvent::CursorLeft { .. } if input_enabled => {
                core.native_pointer_leave(app);
            }
            WindowEvent::MouseWheel { delta, phase, .. } if input_enabled => {
                #[cfg(target_os = "macos")]
                if matches!(delta, winit::event::MouseScrollDelta::PixelDelta(_))
                    && let Some(pacing) = core.surface.live_mut().and_then(|l| l.pacing.as_mut())
                {
                    let active = matches!(phase, winit::event::TouchPhase::Started | winit::event::TouchPhase::Moved);
                    pacing.note_precise_scroll(crate::time::now(), active);
                }
                core.native_mouse_wheel(app, delta, phase);
            }
            WindowEvent::PinchGesture { delta, phase, .. } if input_enabled => {
                let (phase, cancelled) = host_events::gesture_step(phase);
                if host_events::magnify(app.rt_mut(), delta, phase, cancelled) {
                    core.dirty = true;
                    core.release_frame_hold();
                }
            }
            WindowEvent::RotationGesture { delta, phase, .. } if input_enabled => {
                let (phase, cancelled) = host_events::gesture_step(phase);
                if host_events::rotate(app.rt_mut(), delta, phase, cancelled) {
                    core.dirty = true;
                    core.release_frame_hold();
                }
            }
            WindowEvent::DoubleTapGesture { .. } if input_enabled => {
                if host_events::smart_magnify(app.rt_mut()) {
                    core.dirty = true;
                    core.release_frame_hold();
                }
            }
            WindowEvent::Touch(touch) if input_enabled => {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                if matches!(touch.phase, winit::event::TouchPhase::Started | winit::event::TouchPhase::Moved)
                    && let Some(window) = core.live_window()
                {
                    crate::platform::wayland::pointer::note_window_motion(window, touch.location.x, touch.location.y);
                }
                let is_edge = matches!(
                    touch.phase,
                    winit::event::TouchPhase::Started
                        | winit::event::TouchPhase::Ended
                        | winit::event::TouchPhase::Cancelled
                );
                app.touch(&touch);
                core.take_titlebar_action(app);
                core.begin_drag_out(app.rt_mut());
                if matches!(touch.phase, winit::event::TouchPhase::Ended | winit::event::TouchPhase::Cancelled) {
                    core.position_owner.step(input::PositionEvent::LeftReleased);
                }
                core.dirty = true;
                if !(is_edge && core.dispatch_immediate_pointer(app)) {
                    core.release_frame_hold();
                }
            }
            WindowEvent::ModifiersChanged(m) => {
                if app.modifiers(&mut core.mods, m.state()) {
                    core.dirty = true;
                    core.release_frame_hold();
                }
            }
            WindowEvent::Focused(focused) => {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                if let Some(window) = core.live_window() {
                    crate::platform::wayland::pointer::note_window_focus(window, focused);
                }
                #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
                let _ = focused;
                host_events::refresh_focus_preferences(app.rt_mut(), None);
                core.dirty = true;
                core.release_frame_hold();
            }
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } if core.options.keys.takes_keys() => {
                #[cfg(target_os = "macos")]
                if (matches!(event.physical_key, winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::Escape))
                    || matches!(event.logical_key, winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)))
                    && rune_transfer::drag_out::macos::consume_escape(
                        event.state == winit::event::ElementState::Pressed,
                        event.repeat,
                    )
                {
                    return;
                }
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                if crate::platform::wayland::serial::wire::has_listeners() {
                    crate::platform::wayland::serial::wire::drain_all();
                }
                let pressed = event.state == winit::event::ElementState::Pressed;
                let live_window = pressed.then(|| core.live_window().cloned()).flatten();
                let key_commands = live_window
                    .as_ref()
                    .map(|window| crate::platform::ime::take_key_commands(window))
                    .unwrap_or_default();
                let queued = if let Some(window) = live_window
                    && let Some(text) = crate::platform::ime::take_direct_commit(&window)
                {
                    let has_on_ime = app.has_on_ime();
                    let mut redraw = host_events::ime(app.rt_mut(), has_on_ime, &window, &mut core.ime, winit::event::Ime::Commit(text)).redraw;
                    let follow_up = crate::edit::KeyCommands::from_macos_selectors(&key_commands);
                    if !follow_up.cmds.is_empty() {
                        app.rt_mut().queue_edit_commands(follow_up);
                        redraw = true;
                    }
                    redraw
                } else {
                    let suppress = core.ime.step_dead_key(&event);
                    let commands = if pressed && !suppress {
                        crate::edit::KeyCommands::from_macos_selectors(&key_commands)
                    } else {
                        crate::edit::KeyCommands::default()
                    };
                    app.keyboard_with_commands(&event, core.mods, None, suppress, commands)
                };
                if queued {
                    core.dirty = true;
                    if !core.dispatch_immediate_keyboard(app) {
                        core.release_frame_hold();
                    }
                }
            }
            WindowEvent::Ime(ime) if core.options.keys.takes_keys() => {
                let is_commit = matches!(ime, winit::event::Ime::Commit(_));
                if let Some(window) = core.live_window().cloned() {
                    let has_on_ime = app.has_on_ime();
                    let outcome = host_events::ime(app.rt_mut(), has_on_ime, &window, &mut core.ime, ime);
                    if outcome.redraw {
                        core.dirty = true;
                        if !(is_commit && core.dispatch_immediate_keyboard(app)) {
                            core.release_frame_hold();
                        }
                    } else if outcome.sync_area && window.has_focus() {
                        host_events::sync_ime(&window, app.rt_mut(), &mut core.ime, true);
                    }
                }
            }
            WindowEvent::MouseInput { state, button: winit::event::MouseButton::Left, .. } => {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                if crate::platform::wayland::serial::wire::has_listeners() {
                    crate::platform::wayland::serial::wire::drain_all();
                }
                let pressed = state.is_pressed();
                let _activation = pressed
                    .then(|| core.live_window().map(|w| crate::input::press_activation::for_window(w)))
                    .flatten()
                    .map(crate::input::press_activation::scope);
                if pressed {
                    core.control_click = host_events::is_control_click(
                        app.rt(),
                        app.rt().pointer(),
                        core.mods.control_key(),
                        cfg!(target_os = "macos"),
                    );
                }
                if core.control_click {
                    if !pressed { core.control_click = false; }
                    if input_enabled {
                        core.native_button(app, crate::PointerButton::Secondary, pressed);
                        if !core.dispatch_immediate_pointer(app) { core.release_frame_hold(); }
                    }
                    core.apply_input(app.rt());
                    return;
                }
                #[cfg(target_os = "macos")]
                {
                    match core.native_pointer() {
                        Some(pointer) => core.native_left(app, &pointer, pressed),
                        None => core.left_edge(app, None, pressed, None),
                    }
                    if !pressed && let Some(panel) = &core.panel { panel.pointer_released(); }
                }
                #[cfg(not(target_os = "macos"))]
                if input_enabled {
                    #[cfg(target_os = "windows")]
                    let point = core.native.as_ref().and_then(|p| p.take_click(pressed));
                    #[cfg(not(target_os = "windows"))]
                    let point: Option<(f32, f32)> = None;
                    core.left_button(app, pressed, point);
                }
                if input_enabled && !core.dispatch_immediate_pointer(app) {
                    core.release_frame_hold();
                }
                core.apply_input(app.rt());
            }
            WindowEvent::MouseInput { state, button: winit::event::MouseButton::Right, .. } if input_enabled => {
                let _activation = state.is_pressed()
                    .then(|| core.live_window().map(|w| crate::input::press_activation::for_window(w)))
                    .flatten()
                    .map(crate::input::press_activation::scope);
                core.native_button(app, crate::PointerButton::Secondary, state.is_pressed());
                if !core.dispatch_immediate_pointer(app) { core.release_frame_hold(); }
                core.apply_input(app.rt());
            }
            WindowEvent::MouseInput { state, button, .. } if input_enabled => {
                let _activation = state.is_pressed()
                    .then(|| core.live_window().map(|w| crate::input::press_activation::for_window(w)))
                    .flatten()
                    .map(crate::input::press_activation::scope);
                let button = crate::window::pointer_button(button);
                core.native_button(app, button, state.is_pressed());
                if !core.dispatch_immediate_pointer(app) { core.release_frame_hold(); }
                core.apply_input(app.rt());
            }
            WindowEvent::HoveredFile(path) if input_enabled => {
                core.files.file(path, false);
            }
            WindowEvent::DroppedFile(path) if input_enabled => {
                core.files.file(path, true);
            }
            WindowEvent::HoveredFileCancelled if input_enabled => {
                core.files.steps.push(crate::window::FileStep::Leave);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) -> bool {
        let core = &mut self.core;
        let app = &mut *self.app;
        if core.shared.is_closed() {
            core.close_host(app);
            return false;
        }
        if core.poll_terminal_gpu_loss(app) {
            core.close_tokens();
            return false;
        }
        #[cfg(target_os = "macos")]
        {
            core.fn_key(app);
            core.media_keys(app);
        }
        // A window switched the font families (`Tx::set_font_families`).
        core.dirty |= app.rt_mut().follow_font_families();
        // Pump completed X11 drag-out outcomes whether the overlay is shown or hidden.
        core.drag_ends_due(app);
        // A fading-out overlay takes no input; it only draws its exit.
        if !core.presence.shown() {
            core.poll_after_presented(app);
            core.hidden_input(app);
            #[cfg(target_os = "windows")]
            let more = if core.has_cpu() { core.draw_cpu(app, Some(_event_loop)) } else { core.draw(app, Some(_event_loop)) };
            #[cfg(not(target_os = "windows"))]
            let more = core.draw(app, Some(_event_loop));
            core.poll_activation_tokens(crate::time::now());
            core.poll_after_hidden(app);
            return core.a11y_turn(app.rt_mut()) || more;
        }
        #[cfg(x11)]
        if let Some(live) = core.surface.live() && let Some(x11) = &core.x11 && let Some((point, desktop)) = x11.take_pointer(live.scale) {
            core.observe_pointer(app, point.0, point.1);
            core.follow_pointer(app, _event_loop, desktop);
        }
        #[cfg(target_os = "windows")]
        if core.is_live() && let Some(point) = core.native.as_ref().and_then(|p| p.take_pointer()) && app.rt().pointer() != Some(point) {
            core.observe_pointer(app, point.0, point.1);
            if let Some(point) = crate::platform::win32::pointer_position() { core.follow_pointer(app, _event_loop, point); }
        }
        // Covering or sleeping displays can come without an event the overlay sees.
        #[cfg(target_os = "macos")]
        if core.surface.live().is_some() { core.sync_occlusion(app); }
        #[cfg(target_os = "macos")]
        if core.surface.live().is_some() && let Some(panel) = &core.panel {
            // Covered or asleep, the 120 Hz regions poll rests; input events still sample.
            panel.observe_pointer(crate::time::now(), !core.presence.occluded());
            let pointer = panel.pointer_state();
            if let Some((x, y)) = core.turn_position(app, &pointer) && app.rt().pointer() != Some((x, y)) {
                core.observe_pointer(app, x, y);
                if core.position_owner.is_managed() && core.options.follow_pointer && core.options.display == DisplayTarget::UnderPointer {
                    let size = core.at.size;
                    core.resolve_size(_event_loop);
                    if size != core.at.size { core.resized(app, _event_loop); }
                    else if let Some(panel) = &core.panel { panel.place(core.at, &core.options); }
                    core.sync_live_origin(app.rt_mut());
                }
            }
        }
        core.flush_files(app);
        core.poll_after_presented(app);
        #[cfg(target_os = "windows")]
        let more = if core.has_cpu() { core.draw_cpu(app, Some(_event_loop)) } else { core.draw(app, Some(_event_loop)) };
        #[cfg(not(target_os = "windows"))]
        let more = core.draw(app, Some(_event_loop));
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if core.presence.shown() && crate::window::is_wayland(_event_loop) {
            crate::platform::wayland::primary_selection::wire::ensure_for_event_loop(_event_loop);
            crate::platform::wayland::drop::ensure_clipboard_for_event_loop(_event_loop);
        }
        core.poll_activation_tokens(crate::time::now());
        core.apply_cursor(app.rt());
        let a11y = core.a11y_turn(app.rt_mut());
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        core.sync_layer_secure_focus(app.rt());
        a11y || more
    }

    fn has_live_wayland_layer(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        return matches!(self.core.surface.live().map(|l| &l.backing), Some(Backing::Layer(layer)) if layer.is_live())
            || self.core.has_live_pending_layer()
            || self.core.has_live_wayland_backdrop_watch()
            || self.core.has_live_wayland_hide_sync()
            || self.core.has_live_wayland_activation_tokens()
            || self.core.has_live_wayland_present();
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        false
    }

    fn has_pending_platform_events(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        return matches!(self.core.surface.live().map(|l| &l.backing), Some(Backing::Layer(layer)) if layer.has_pending_events())
            || self.core.has_pending_layer_events()
            || self.core.has_pending_wayland_backdrop_events()
            || self.core.has_pending_wayland_hide_sync_events()
            || self.core.has_pending_wayland_activation_token_events()
            || self.core.has_pending_wayland_present_events();
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        false
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn primary_selection_lost(&mut self) {
        #[cfg(target_os = "linux")]
        self.app.rt_mut().primary_selection_lost();
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn primary_text_wanted(&mut self, source: u64) -> bool {
        #[cfg(target_os = "linux")]
        if self.app.rt_mut().primary_text_wanted(source) {
            self.core.primary_due(self.app.as_mut());
            return true;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = source;
        false
    }

    fn keeps_loop(&self) -> bool {
        false
    }

    fn cancel_menus(&mut self) { self.app.popup_cancel(&mut self.core.popup); }
}

impl PendingOverlay for OverlayHost {
    fn set_app_wake_gate(&mut self, gate: crate::window::WakeGate) { self.core.app_woken = Some(gate); }
    #[cfg(target_os = "windows")]
    fn set_slot_wake_ticketed(&mut self, wake: SlotWake) { self.core.set_slot_wake_ticketed(wake); }
    fn connect(&mut self, wake: Waker, frame_wake: Waker, slot_wake: Waker, gpu: Rc<RefCell<Weak<Gpu>>>) {
        self.core.connect(&mut *self.app, wake, frame_wake, slot_wake, gpu);
    }
    fn inherit_font_smoothing(&mut self, mode: crate::FontSmoothing) { OverlayHost::inherit_font_smoothing(self, mode); }
    fn inherit_wheel_glide(&mut self, on: bool) { OverlayHost::inherit_wheel_glide(self, on); }
    fn inherit_wheel_curve(&mut self, curve: crate::WheelCurve) {
        OverlayHost::inherit_wheel_curve(self, curve);
    }
    fn inherit_wheel_line(&mut self, points: Option<f32>) {
        OverlayHost::inherit_wheel_line(self, points);
    }
    fn inherit_trackpad_momentum(&mut self, on: bool) {
        OverlayHost::inherit_trackpad_momentum(self, on);
    }
    fn inherit_in_window_popup_menus(&mut self, enabled: bool) {
        OverlayHost::inherit_in_window_popup_menus(self, enabled);
    }
    fn set_prewarm_effects(&mut self, effects: crate::PrewarmEffects) {
        OverlayHost::set_prewarm_effects(self, effects);
    }
    fn set_gpu_loss_latch(&mut self, latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>) {
        OverlayHost::set_gpu_loss_latch(self, latch);
    }
    fn opens_at_launch(&self) -> bool {
        self.core.options.prewarm
            || matches!(
                crate::sync::lock_unpoisoned(&self.core.shared.requests).visibility,
                Some(super::requests::Visibility::Show(_))
            )
    }
    fn into_overlay_host(self: Box<Self>) -> OverlayHost { *self }
    #[cfg(test)]
    fn font_smoothing(&self) -> crate::FontSmoothing {
        self.app.rt().font_smoothing()
    }
    #[cfg(test)]
    fn wheel_glide(&self) -> bool {
        self.app.rt().wheel_glide()
    }
    #[cfg(test)]
    fn wheel_curve(&self) -> crate::WheelCurve {
        self.app.rt().wheel_curve()
    }
    #[cfg(test)]
    fn wheel_line(&self) -> Option<f32> {
        self.app.rt().wheel_line()
    }
    #[cfg(test)]
    fn trackpad_momentum(&self) -> bool {
        self.app.rt().trackpad_momentum()
    }
    #[cfg(test)]
    fn in_window_popup_menus(&self) -> bool {
        self.app.rt().in_window_popup_menus()
    }
    #[cfg(test)]
    fn gpu_loss_latch(&self) -> Option<Arc<crate::render::loss_latch::GpuLossLatch>> {
        self.core.terminal_loss.latch().cloned()
    }
}
