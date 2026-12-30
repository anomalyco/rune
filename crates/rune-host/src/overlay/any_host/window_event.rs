//! The overlay's window input: the pointer, wheel, gesture, touch, key, IME and file events its
//! window delivers, and the moves and scale changes that rescale it.
use super::*;

impl OverlayCore {
    /// Whether a native touch event should be delivered: `Started` and `Moved` require
    /// `input_enabled`, while `Ended` and `Cancelled` still finish an active contact if input was
    /// disabled mid-touch.
    #[doc(hidden)] pub fn accepts_touch(
        phase: winit::event::TouchPhase,
        input_enabled: bool,
        touching: bool,
    ) -> bool {
        input_enabled
            || (touching && matches!(phase, winit::event::TouchPhase::Ended | winit::event::TouchPhase::Cancelled))
    }

    /// Routes a native touch event, claiming native pointer ownership while a contact is active,
    /// ignoring new touches when input is disabled or injected input owns the pointer (while still
    /// forwarding `Ended` / `Cancelled` when a contact is already active), cancelling the contact
    /// if it starts a native window drag, and releasing ownership plus flushing deferred
    /// input/cursor on end or cancel.
    #[doc(hidden)] pub fn handle_touch(&mut self, app: &mut dyn OverlayApp, touch: &winit::event::Touch) {
        let is_end = matches!(touch.phase, winit::event::TouchPhase::Ended | winit::event::TouchPhase::Cancelled);
        let input_enabled = self.options.input.resolved(self.interactive) != OverlayInput::None;
        if !Self::accepts_touch(touch.phase, input_enabled && !self.pointer_owner.is_injected(), app.rt().touching()) {
            return;
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if matches!(touch.phase, winit::event::TouchPhase::Started | winit::event::TouchPhase::Moved)
            && let Some(window) = self.live_window()
        {
            crate::platform::wayland::pointer::note_window_motion(window, touch.location.x, touch.location.y);
        }
        let is_start = touch.phase == winit::event::TouchPhase::Started;
        let is_edge = is_end || is_start;
        app.touch(touch);
        if is_start && app.rt().touching() {
            let _ = self.pointer_owner.step(super::super::pointer_inject::OwnershipEvent::TouchStart);
        }
        if self.take_titlebar_action(app) {
            if touch.phase != winit::event::TouchPhase::Cancelled {
                let cancelled = winit::event::Touch { phase: winit::event::TouchPhase::Cancelled, ..*touch };
                app.touch(&cancelled);
            }
            app.rt_mut().cancel_pointer();
            let rt = app.rt();
            self.apply_input(rt);
            self.apply_cursor(rt);
        } else {
            self.begin_drag_out(app.rt_mut());
        }
        if is_end {
            self.step_position_owner(input::PositionEvent::LeftReleased);
        }
        self.dirty = true;
        if !(is_edge && self.dispatch_immediate_pointer(app)) {
            self.release_frame_hold();
        }
        if is_end {
            if !app.rt().touching() && !self.pointer_owner.is_injected() {
                let ev = if app.rt().any_button_down() {
                    super::super::pointer_inject::OwnershipEvent::TouchEnd
                } else {
                    super::super::pointer_inject::OwnershipEvent::Reset
                };
                let _ = self.pointer_owner.step(ev);
            }
            let rt = app.rt();
            self.apply_input(rt);
            self.apply_cursor(rt);
        }
    }

    /// Handles the subset of window events that still update overlay state while hidden or fading
    /// out, without delivering input, drawing, or waking an idle hidden overlay.
    #[doc(hidden)] pub fn handle_hidden_window_event(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        event: &WindowEvent,
    ) {
        if let WindowEvent::ScaleFactorChanged { scale_factor, .. } = *event {
            self.handle_scale_factor_changed(app, event_loop, scale_factor);
        }
    }

    /// Handles `WindowEvent::ScaleFactorChanged` whether the overlay is shown, fading out, or
    /// hidden.
    #[doc(hidden)] pub fn handle_scale_factor_changed(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        scale_factor: f64,
    ) {
        #[cfg(target_os = "linux")]
        if !crate::window::is_wayland(event_loop) {
            crate::platform::text_scale::refresh_x11_dpi();
            if app.rt_mut().set_system_text_scale(crate::platform::text_scale::cached()) {
                self.dirty = true;
            }
        }
        let work_area = self
            .sizing
            .mode
            .fits_any()
            .then(|| self.target_metrics(event_loop).0)
            .flatten();
        self.apply_scale_factor_changed(app, scale_factor as f32, work_area);
    }

    /// Applies a backing-scale change and optional refreshed target `work_area`.
    ///
    /// While drawing (shown or fading out), rescales the live GPU or Windows CPU surface at once.
    /// While hidden, records `pending_scale`, updates `last_work_area` and the runtime viewport
    /// scale, and marks the overlay dirty for the next reveal without configuring or recreating a
    /// surface, un-shrinking a hidden macOS drawable, or waking the event loop.
    #[doc(hidden)] pub fn apply_scale_factor_changed(
        &mut self,
        app: &mut dyn OverlayApp,
        scale: f32,
        work_area: Option<(f32, f32)>,
    ) {
        self.release_frame_hold();
        let fits = self.sizing.mode.fits_any();
        let area_changed = fits && work_area.is_some() && work_area != self.last_work_area;
        if fits && work_area.is_some() {
            self.last_work_area = work_area;
        }
        if !(scale.is_finite() && scale > 0.0) {
            if area_changed {
                self.dirty = true;
            }
            return;
        }
        if !self.presence.drawing() {
            let prev = self.effective_scale(app.rt());
            let rt_changed = (app.rt().window_scale() - scale).abs() > f32::EPSILON;
            if (prev - scale).abs() > f32::EPSILON || rt_changed {
                self.pending_scale = Some(scale);
                if rt_changed {
                    app.rt_mut().set_viewport(self.at.size, scale);
                }
                self.dirty = true;
            } else if area_changed {
                self.dirty = true;
            }
            return;
        }
        self.pending_scale = None;
        if fits {
            self.dirty = true;
        }
        if let Some(gpu) = self.gpu.clone() {
            self.rescale(app, &gpu, scale);
        }
        #[cfg(target_os = "windows")]
        if self.has_cpu() {
            self.rescale_cpu(app, scale);
        }
    }

    /// The overlay's current backing scale for sizing and layout, preferring any scale change
    /// recorded while hidden over a not-yet-reconfigured live surface.
    #[inline]
    #[doc(hidden)] pub fn effective_scale(&self, rt: &RuntimeCore) -> f32 {
        self.pending_scale
            .or_else(|| self.live_scale())
            .unwrap_or_else(|| rt.window_scale())
    }

    /// Consumes any backing scale recorded while hidden and returns the scale to apply on show.
    #[doc(hidden)] pub fn take_show_scale(&mut self, window_scale: f32, moved: bool) -> f32 {
        Self::resolve_show_scale(self.pending_scale.take(), window_scale, self.live_scale(), moved)
    }

    /// Resolves the backing scale to apply when showing a window-backed overlay.
    ///
    /// A `window_scale` that differs from `live_scale`, or was read after `place_window` moved the
    /// overlay to a new origin, wins. When a stationary window still reports its old `live_scale`,
    /// the recorded `pending` scale wins so a stale OS query on a hidden window cannot drop the
    /// change.
    #[doc(hidden)] pub fn resolve_show_scale(
        pending: Option<f32>,
        window_scale: f32,
        live_scale: Option<f32>,
        moved: bool,
    ) -> f32 {
        let valid = |s: f32| (s.is_finite() && s > 0.0).then_some(s);
        match (pending.and_then(valid), valid(window_scale), live_scale.and_then(valid)) {
            (Some(p), Some(w), Some(live)) if !moved && (w - live).abs() <= f32::EPSILON => p,
            (_, Some(w), _) => w,
            (Some(p), None, _) => p,
            (None, None, Some(live)) => live,
            (None, None, None) => 1.0,
        }
    }

    /// Routes one window event `AnyHost::window_event` passed on after its focus, theme and
    /// geometry handling; `input_enabled` is whether the overlay takes pointer input now.
    #[doc(hidden)] pub fn route_window_input(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        event: WindowEvent,
        input_enabled: bool,
    ) {
        use crate::input::host_events;
        let core = self;
        match event {
            WindowEvent::Moved(_) => {
                core.step_position_owner(input::PositionEvent::WindowMoved);
                if core.sizing.mode.fits_any() {
                    let (area, _) = core.target_metrics(event_loop);
                    if area.is_some() { core.last_work_area = area; }
                }
                #[cfg(target_os = "windows")]
                if let Some(live) = core.surface.live_mut()
                    && let Some(w) = live.backing.window()
                {
                    let monitor = crate::platform::win32::vblank_clock::monitor_key_for_window(w);
                    if monitor.is_unspecified() || monitor != live.compositor_pace.monitor() {
                        let hz = w
                            .current_monitor()
                            .and_then(|m| m.refresh_rate_millihertz())
                            .map(|mhz| mhz as f64 / 1000.0);
                        live.compositor_pace.on_display_changed(hz, monitor);
                    }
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
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                core.handle_scale_factor_changed(app, event_loop, scale_factor);
            }
            WindowEvent::RedrawRequested | WindowEvent::Resized(_) => {
                // A new accent, scroller style or Linux portal preference asks every window to redraw.
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                if let Some(dark) = crate::platform::preferences::dark() && dark != core.dark {
                    core.theme_changed(app.rt_mut(), dark);
                }
                let dark = core.dark;
                core.accent_changed(app.rt_mut(), crate::platform::accent::current_for(dark));
                core.scroll_bars_changed(app.rt_mut(), crate::platform::scroll_bars::current());
                app.rt_mut().set_system_text_scale(crate::platform::text_scale::cached());
                #[cfg(target_os = "macos")]
                app.rt_mut().sync_os_hour_cycle(crate::platform::hour_cycle::cached());
                #[cfg(target_os = "windows")]
                {
                    let rt = app.rt_mut();
                    rt.sync_windows_tablet_mode_if_changed();
                    rt.sync_windows_languages_if_changed();
                    rt.sync_windows_hour_cycle_if_changed();
                    if rt.sync_system_font_smoothing_if_changed()
                        && rt.text.respect_user_font_smoothing()
                        && rt.text.atlas.lcd_wanted
                    {
                        rt.set_detected_subpixel_order(crate::text::subpixel::system_order());
                    }
                }
                #[cfg(not(any(target_os = "linux", target_arch = "wasm32")))]
                crate::platform::caret_blink::sync_if_overridden(app.rt_mut());
                #[cfg(target_os = "linux")]
                {
                    let rt = app.rt_mut();
                    rt.set_system_reduced_motion(crate::platform::preferences::reduced_motion());
                    rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
                    let has_contrast = rt.system_contrast().is_some();
                    rt.set_system_increased_contrast(crate::platform::preferences::increased_contrast_with(has_contrast));
                    rt.set_system_double_click_interval(crate::platform::preferences::double_click_interval());
                    rt.set_system_caret_blink(crate::platform::caret_blink::current());
                    rt.sync_os_hour_cycle(crate::platform::hour_cycle::cached());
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
            WindowEvent::CaptureLost => {
                core.dispatch_pointer(app, super::super::pointer_inject::InputSource::Native, crate::PointerInput::Cancel);
            }
            WindowEvent::MouseWheel { delta, phase, source, inverted, momentum, .. } if input_enabled => {
                #[cfg(target_os = "macos")]
                if matches!(delta, winit::event::MouseScrollDelta::PixelDelta(_))
                    && let Some(pacing) = core.surface.live_mut().and_then(|l| l.pacing.as_mut())
                {
                    let active = matches!(phase, winit::event::TouchPhase::Started | winit::event::TouchPhase::Moved);
                    pacing.note_precise_scroll(crate::time::now(), active);
                }
                core.native_mouse_wheel(app, delta, phase, source, inverted, momentum);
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
            WindowEvent::Touch(touch) if Self::accepts_touch(touch.phase, input_enabled, app.rt().touching()) => {
                core.handle_touch(app, &touch);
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
                let pressed = event.state == winit::event::ElementState::Pressed;
                let live_window = pressed.then(|| core.live_window().cloned()).flatten();
                let key_commands = live_window
                    .as_ref()
                    .map(|window| host_events::ime_take_key_commands(window))
                    .unwrap_or_default();
                let mut force_immediate = false;
                let queued = if let Some(window) = live_window.as_ref()
                    && let Some(text) = host_events::ime_take_direct_commit(window)
                {
                    let has_on_ime = app.has_on_ime();
                    let mut redraw = host_events::ime(app.rt_mut(), has_on_ime, window, &mut core.ime, winit::event::Ime::Commit(text)).redraw;
                    let follow_up = crate::runtime::hooks::key_commands_from_macos_selectors(&key_commands);
                    if !follow_up.cmds.is_empty() {
                        app.rt_mut().queue_edit_commands(follow_up);
                        redraw = true;
                    }
                    redraw
                } else if let Some(window) = live_window.as_ref()
                    && let Some(preedit) = host_events::ime_take_dead_key_preedit(window)
                {
                    host_events::dead_key_with_preedit(app.rt_mut(), &event, core.mods, preedit);
                    force_immediate = true;
                    true
                } else {
                    let suppress = core.ime.step_dead_key(&event);
                    let commands = if pressed && !suppress {
                        crate::runtime::hooks::key_commands_from_macos_selectors(&key_commands)
                    } else {
                        crate::edit::KeyCommands::default()
                    };
                    app.keyboard_with_commands(&event, core.mods, None, suppress, commands)
                };
                if queued {
                    core.dirty = true;
                    let drained = if force_immediate {
                        core.run_immediate_dispatch(app)
                    } else {
                        core.dispatch_immediate_keyboard(app)
                    };
                    if !drained {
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
                    {
                        let point = core.native.as_ref().and_then(|p| p.take_click(pressed));
                        core.left_button_window(app, pressed, point);
                    }
                    #[cfg(not(target_os = "windows"))]
                    core.left_button(app, pressed, None);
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
}
