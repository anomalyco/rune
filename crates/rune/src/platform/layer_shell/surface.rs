//! Creating, placing, feeding and tearing down a layer surface.

use super::*;

pub(crate) fn wayland_input_rect(r: &[f32; 4]) -> Option<[i32; 4]> {
    if r.iter().any(|v| v.is_nan()) { return None; }
    let x0 = (r[0].floor() as i64).clamp(i64::from(i32::MIN), i64::from(i32::MAX));
    let y0 = (r[1].floor() as i64).clamp(i64::from(i32::MIN), i64::from(i32::MAX));
    let x1 = (r[2].ceil() as i64).clamp(x0, i64::from(i32::MAX));
    let y1 = (r[3].ceil() as i64).clamp(y0, i64::from(i32::MAX));
    let (w, h) = ((x1 - x0).min(i64::from(i32::MAX)) as i32, (y1 - y0).min(i64::from(i32::MAX)) as i32);
    (w > 0 && h > 0).then_some([x0 as i32, y0 as i32, w, h])
}

impl LayerSurface {
    /// Creates and commits a Wayland layer-shell surface without waiting for the compositor's
    /// initial `configure`. The caller holds it without a GPU surface until `dispatch()`
    /// delivers the first `configure` (`is_configured()`), a compositor `closed` / output
    /// removal, or a fatal display error. `KeyPolicy::OnDemand` on layer-shell v4+ commits
    /// `OnDemand` interactivity immediately so clicks can focus the surface without stealing focus
    /// on map; `KeyPolicy::Exclusive` commits `Exclusive` only when `hold_keys` is true so a
    /// recreated surface never maps without the keyboard. Returns `Err` when the display isn't
    /// Wayland, the compositor lacks layer-shell, or the display connection fails.
    #[cfg(test)]
    pub fn new(display: RawDisplayHandle, namespace: &str, at: Placement, interactive: bool, options: &OverlayOptions, output_id: Option<u32>, hold_keys: bool) -> Result<LayerSurface, NewError> {
        Self::new_anchored(display, namespace, at, interactive, options, Default::default(), output_id, hold_keys, None, None)
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_layer_config(
        display: RawDisplayHandle,
        namespace: &str,
        at: Placement,
        interactive: bool,
        options: &OverlayOptions,
        layer_config: crate::overlay::wayland_layer::WaylandLayerConfig,
        output_id: Option<u32>,
        hold_keys: bool,
    ) -> Result<LayerSurface, NewError> {
        Self::new_anchored(display, namespace, at, interactive, options, layer_config, output_id, hold_keys, None, None)
    }

    /// Like [`LayerSurface::new`], carrying the Wayland layer-shell configuration, target output's
    /// logical area, and tracked display-local pointer coordinates so `OverlayPlacement::AtPointer`
    /// and bar/dock options commit before the compositor's initial `configure`.
    #[allow(clippy::too_many_arguments)]
    pub fn new_anchored(
        display: RawDisplayHandle,
        namespace: &str,
        at: Placement,
        interactive: bool,
        options: &OverlayOptions,
        layer_config: crate::overlay::wayland_layer::WaylandLayerConfig,
        output_id: Option<u32>,
        hold_keys: bool,
        output_area: Option<(f32, f32)>,
        pointer_anchor: Option<(f32, f32)>,
    ) -> Result<LayerSurface, NewError> {
        let RawDisplayHandle::Wayland(display) = display else { return Err(NewError::Unavailable) };
        let want_keys = options.keys.takes_keys();
        if want_keys { compose::warm(); }
        let (globals, shell) = globals::SharedGlobals::acquire(display, namespace).ok_or(NewError::Unavailable)?;
        let queue = globals.conn().new_event_queue::<State>();
        let qh = queue.handle();
        let output = match output_id {
            Some(id) => Some(globals.output(id).ok_or(NewError::OutputGone)?),
            None => {
                globals.bind_all_outputs();
                None
            }
        };
        let want_overlay_pointer = options.input.resolved(interactive) != OverlayInput::None;
        let seat = if want_overlay_pointer || want_keys { globals.bind_seat(&qh) } else { None };
        let surface = globals.compositor().create_surface(&qh, ());
        let region = globals.compositor().create_region(&qh, ());
        surface.set_input_region(Some(&region));
        region.destroy();
        let layer = shell.get_layer_surface(
            &surface,
            output.as_ref(),
            wayland_layer(layer_config.layer),
            namespace.to_owned(),
            &qh,
            (),
        );
        layer.set_keyboard_interactivity(wayland_interactivity(keyboard::interactivity(options.keys, layer.version(), hold_keys)));
        let shapes = want_overlay_pointer.then(|| globals.cursor_shape_manager()).flatten();
        let pointer_gestures = want_overlay_pointer.then(|| globals.pointer_gestures()).flatten();
        let text_input = want_keys
            .then(|| globals.text_input_manager())
            .flatten()
            .zip(seat.as_ref())
            .map(|(manager, seat)| manager.get_text_input(seat, &qh, ()));
        let mut idle_inhibit = idle_inhibit_machine::State::Idle;
        let mut idle_inhibitor = None;
        if options.inhibit_idle
            && let Some(manager) = globals.idle_inhibit_manager()
        {
            for effect in idle_inhibit_machine::step(
                &mut idle_inhibit,
                idle_inhibit_machine::Event::Set { inhibit: true, manager_available: true },
            ) {
                if effect == idle_inhibit_machine::Effect::Create {
                    idle_inhibitor = Some(manager.create_inhibitor(&surface, &qh, ()));
                }
            }
        }
        let shortcuts_inhibit = Arc::new(std::sync::Mutex::new(
            shortcuts_inhibit::ShortcutsInhibitorSlot::default(),
        ));
        if options.inhibit_shortcuts
            && keyboard::supports_keys(options.keys, layer.version(), seat.is_some())
            && let Some(seat_ref) = seat.as_ref()
            && let Some(manager) = globals.shortcuts_inhibit_manager()
        {
            crate::sync::lock_unpoisoned(&shortcuts_inhibit)
                .create_if_requested(&manager, &surface, seat_ref, &qh);
        }
        let (scale, current_scale, fractional_scale, viewport) =
            if let Some((frac_mgr, viewporter)) = globals.fractional_scale_globals() {
                (
                    scale_machine::State::fractional(),
                    scale_machine::SurfaceScale::Fractional(scale_machine::FRACTIONAL_DENOMINATOR),
                    Some(frac_mgr.get_fractional_scale(&surface, &qh, ())),
                    Some(viewporter.get_viewport(&surface, &qh, ())),
                )
            } else {
                (
                    scale_machine::State::integer(),
                    scale_machine::SurfaceScale::Integer(1),
                    None,
                    None,
                )
            };
        let state = State {
            output: output_machine::SurfaceOutput::new(output_id),
            released_outputs: Some(globals.released_outputs()),
            surface: Some(surface.clone()),
            want_overlay_pointer,
            want_catcher_pointer: false,
            want_keys,
            shapes,
            pointer_gestures,
            text_input,
            idle_inhibit,
            idle_inhibitor,
            shortcuts_inhibit,
            scale,
            fractional_scale,
            viewport,
            display_key: display.display.as_ptr() as usize,
            ..State::default()
        };
        let seen_drain_gen = globals.inner_drain_gen();
        let mut this = LayerSurface {
            namespace: namespace.to_owned(),
            regions: std::cell::RefCell::new(Some(Vec::new())),
            seat,
            options: options.clone(),
            layer_config,
            output_area,
            pointer_anchor,
            queue,
            state,
            role: role::SurfaceRole::Layer(layer),
            surface,
            current_scale,
            display: display.display,
            seen_drain_gen,
            close_reason: None,
            wake: None,
            secure_focus: false,
            key_watchdog: None,
            #[cfg(test)]
            key_watchdog_stall: key_watchdog::STALL_TIMEOUT,
            globals,
        };
        this.sync_data_device();
        this.place(at);
        this.surface.commit();
        this.flush_checked();
        if this.state.readiness.closed() { return Err(NewError::Unavailable); }
        Ok(this)
    }

    /// Attaches the overlay event loop's waker so an exclusive keyboard hold is monitored by the
    /// stall watchdog (`layer_shell_machine::key_watchdog`). Pass the same `hold_keys` given to
    /// [`LayerSurface::new`]: a recreated surface already holding exclusive keys is armed at once.
    pub(crate) fn watch_exclusive_keys(&mut self, wake: Waker, hold_keys: bool) {
        self.state.dnd.set_wake(wake.clone());
        self.wake = Some(wake);
        if !self.options.release_keys_on_stall {
            return;
        }
        let Some(layer) = self.role.layer() else { return };
        if keyboard::interactivity(self.options.keys, layer.version(), hold_keys)
            == keyboard::Interactivity::Exclusive
        {
            self.arm_key_watchdog(|| {});
        }
    }

    /// Publishes whether keyboard focus is inside a secure (password) field so the watchdog never
    /// releases exclusive keys while secrets may be typed.
    pub(crate) fn set_secure_focus(&mut self, secure: bool) {
        self.secure_focus = secure;
        if let Some(watchdog) = &self.key_watchdog {
            watchdog.set_secure_focus(secure);
        }
    }

    #[cfg(test)]
    pub(super) fn watch_exclusive_keys_with_stall(&mut self, wake: Waker, hold_keys: bool, stall: Duration) {
        self.key_watchdog_stall = stall;
        self.watch_exclusive_keys(wake, hold_keys);
    }

    /// Runs `send` and arms the exclusive-keyboard watchdog under its lock, lazily spawning the
    /// watchdog thread on the first exclusive hold when enabled and a loop waker is attached.
    fn arm_key_watchdog(&mut self, send: impl FnOnce()) {
        if !self.options.release_keys_on_stall {
            send();
            return;
        }
        if self.key_watchdog.is_none()
            && !self.state.readiness.closed()
            && let Some(wake) = &self.wake
        {
            #[cfg(test)]
            let stall = self.key_watchdog_stall;
            #[cfg(not(test))]
            let stall = key_watchdog::STALL_TIMEOUT;
            let Some(layer) = self.role.layer().cloned() else {
                send();
                return;
            };
            let conn = self.globals.conn().clone();
            let fd = std::os::fd::AsRawFd::as_raw_fd(&std::os::fd::AsFd::as_fd(&conn));
            let surface = self.surface.clone();
            let shortcuts_inhibit = Arc::clone(&self.state.shortcuts_inhibit);
            self.key_watchdog = key_watchdog::KeyWatchdog::spawn_fd(
                fd,
                stall,
                self.secure_focus,
                wake.clone(),
                move || {
                    crate::sync::lock_unpoisoned(&shortcuts_inhibit).watchdog_release();
                    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
                    surface.commit();
                    conn.flush().ok();
                    eprintln!(
                        "rune: overlay event loop stalled for {stall:?} while holding exclusive keyboard; released keys"
                    );
                },
            );
        }
        match &self.key_watchdog {
            Some(watchdog) => watchdog.arm_with(send),
            None => send(),
        }
    }

    /// Returns a lightweight handle that keeps this display's shared layer-shell globals alive
    /// across overlay hide/show cycles without retaining any per-surface resources.
    pub(crate) fn globals_handle(&self) -> SharedGlobalsHandle {
        self.globals.handle()
    }

    pub fn set_placement(&mut self, placement: Option<OverlayPlacement>) {
        self.options.placement = placement;
        self.sync_catcher_exclusive_zone();
    }

    /// True when the bound `zwlr_layer_surface_v1` supports live `set_layer` (protocol v2+).
    pub fn supports_set_layer(&self) -> bool {
        self.role.layer().is_some_and(|layer| placement_machine::supports_live_layer_change(layer.version()))
    }

    /// Updates layer choice, exclusive zone, and edge-spanning policy; sends `set_layer` on v2+
    /// when the layer changed and keeps any active outside-press catcher's layer and exclusive
    /// zone in sync (caller commits the overlay surface with `place` + `commit`).
    pub fn set_layer_config(&mut self, config: crate::overlay::wayland_layer::WaylandLayerConfig) {
        let mut catcher_dirty = false;
        if config.layer != self.layer_config.layer
            && let Some(layer) = self.role.layer()
            && placement_machine::supports_live_layer_change(layer.version())
        {
            let wl_layer = wayland_layer(config.layer);
            layer.set_layer(wl_layer);
            catcher_dirty |= self.stage_catcher_layer(config.layer);
        }
        self.layer_config = config;
        catcher_dirty |= self.stage_catcher_exclusive_zone();
        if catcher_dirty {
            self.commit_catcher();
        }
    }

    /// Updates the output logical area and display-local pointer anchor used by
    /// `OverlayPlacement::AtPointer` and origin tracking on live placement updates.
    pub fn set_pointer_context(&mut self, output_area: Option<(f32, f32)>, pointer_anchor: Option<(f32, f32)>) {
        self.output_area = output_area;
        self.pointer_anchor = pointer_anchor;
    }

    /// Registry-global `wl_output` name this surface is currently on, if known.
    pub fn output_id(&self) -> Option<u32> {
        self.state.output.current()
    }

    #[cfg(test)]
    pub(super) fn layer(&self) -> &ZwlrLayerSurfaceV1 {
        self.role.layer().expect("layer-shell surface role")
    }

    /// True when this surface holds an `ext_session_lock_surface_v1` role.
    pub fn is_session_lock(&self) -> bool {
        self.role.is_session_lock()
    }

    pub fn place(&mut self, at: Placement) {
        let Some(layer) = self.role.layer() else { return };
        let geom = placement_machine::compute_with(
            at,
            self.options.placement,
            self.layer_config,
            self.output_area,
            self.pointer_anchor,
        );
        self.state.surface_origin = geom.origin;
        layer.set_exclusive_zone(geom.exclusive_zone);
        layer.set_size(geom.size.0, geom.size.1);
        layer.set_anchor(wayland_anchor(geom.anchor));
        layer.set_margin(geom.margins.0, geom.margins.1, geom.margins.2, geom.margins.3);
    }

    /// True once the compositor has sent the initial `configure` and the surface is still open.
    pub fn is_configured(&self) -> bool { self.state.readiness.is_ready() }

    /// Sets the surface's pending input region; true when it changed, so it waits for a commit.
    pub fn input_regions(&self, regions: &[[f32; 4]], interactive: bool) -> bool {
        match self.options.input.resolved(interactive) {
            OverlayInput::All => {
                let mut cur = self.regions.borrow_mut();
                if cur.is_none() { return false; }
                *cur = None;
                drop(cur);
                self.surface.set_input_region(None);
            }
            mode => {
                let src = if mode == OverlayInput::Regions { regions } else { &[] };
                let mapped = || src.iter().filter_map(wayland_input_rect);
                let mut cur = self.regions.borrow_mut();
                if cur.as_ref().is_some_and(|prev| mapped().eq(prev.iter().copied())) { return false; }
                let buf = cur.get_or_insert_with(Vec::new);
                buf.clear();
                buf.extend(mapped());
                let region = self.globals.compositor().create_region(&self.queue.handle(), ());
                for &[x, y, w, h] in buf.iter() { region.add(x, y, w, h); }
                drop(cur);
                self.surface.set_input_region(Some(&region));
                region.destroy();
            }
        }
        // No commit here: a drawn frame's presentation commits input and pixels together, and a
        // frame that draws nothing commits it alone (`Overlay::unchanged_frame`).
        true
    }

    pub fn set_input(&mut self, input: OverlayInput) {
        self.options.input = input;
        self.state.want_overlay_pointer = input != OverlayInput::None;
        if self.state.want_overlay_pointer {
            if self.state.shapes.is_none() {
                self.state.shapes = self.globals.cursor_shape_manager();
            }
            if self.state.pointer_gestures.is_none() {
                self.state.pointer_gestures = self.globals.pointer_gestures();
            }
        }
        if self.seat.is_none() && self.state.need_pointer() {
            self.seat = self.globals.bind_seat(&self.queue.handle());
        }
        if let Some(seat) = &self.seat { self.state.update_seat(seat, &self.queue.handle()); }
        self.sync_data_device();
    }

    /// True when `request_keys` (`take == true`) or `release_keys` (`take == false`) will issue a
    /// `wl_surface.commit()` on this surface.
    pub fn will_commit_key_request(&self, take: bool) -> bool {
        let Some(layer) = self.role.layer() else { return false };
        if take {
            keyboard::interactivity(self.options.keys, layer.version(), true)
                != keyboard::Interactivity::None
        } else {
            keyboard::can_request_keys(self.options.keys, layer.version())
        }
    }

    /// Asks for keyboard interactivity: exclusive for `KeyPolicy::Exclusive`, else on demand.
    /// True when an earlier `release_keys` left the compositor's focus on our surface (no
    /// `wl_keyboard.leave` came), so the overlay is focused again at once, for the caller to
    /// deliver; otherwise focus follows the compositor's `enter`.
    pub fn request_keys(&mut self) -> bool {
        let Some(layer) = self.role.layer().cloned() else { return false };
        let mode = keyboard::interactivity(self.options.keys, layer.version(), true);
        if mode == keyboard::Interactivity::None { return false; }
        let surface = self.surface.clone();
        let send = move || {
            layer.set_keyboard_interactivity(wayland_interactivity(mode));
            surface.commit();
        };
        // Synchronize against the watchdog mutex so an in-progress stall release completes before
        // this request is queued and never overwrites it.
        if mode == keyboard::Interactivity::Exclusive {
            self.arm_key_watchdog(send);
        } else {
            match &self.key_watchdog {
                Some(watchdog) => watchdog.disarm_with(send),
                None => send(),
            }
        }
        self.restore_shortcuts_inhibit_on_key_request();
        self.queue.flush().ok();
        let effects = keyboard::step(&mut self.state.keyboard_focus, keyboard::FocusEvent::Requested);
        effects.into_iter().any(|keyboard::FocusEffect::Focus(focused)| focused)
    }

    /// Sets keyboard interactivity back to none on the mapped layer, for `release_keys`. Some
    /// compositors send no `wl_keyboard.leave` for it, so the surface stops repeat and drops its
    /// focus itself (`FocusState::Released`); a leave that does arrive later changes nothing,
    /// and a later `request_keys` refocuses if none came. True when it held the keys, for the
    /// caller to deliver the blur at once.
    pub fn release_keys(&mut self) -> bool {
        let Some(layer) = self.role.layer().cloned() else { return false };
        if !keyboard::can_request_keys(self.options.keys, layer.version()) { return false; }
        let surface = self.surface.clone();
        let send = move || {
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            surface.commit();
        };
        match &self.key_watchdog {
            Some(watchdog) => watchdog.disarm_with(send),
            None => send(),
        }
        self.queue.flush().ok();
        self.state.step_repeat(repeat::Event::Stop);
        self.state.reset_compose();
        let effects = keyboard::step(&mut self.state.keyboard_focus, keyboard::FocusEvent::Released);
        effects.into_iter().any(|keyboard::FocusEffect::Focus(focused)| !focused)
    }

    /// Starts a non-blocking XDG activation token request for a program launched from the overlay
    /// and returns immediately without waiting in a compositor roundtrip; see `activation`.
    pub fn start_activation_token(&self) -> Option<PendingActivationToken> {
        if self.state.readiness.closed() || self.state.readiness.closing() { return None; }
        PendingActivationToken::start(
            &self.globals,
            &self.surface,
            self.seat.as_ref().zip(self.state.input_serial.get()),
            self.state.readiness.closed(),
        )
    }

    pub fn supports_keys(&self) -> bool {
        match &self.role {
            role::SurfaceRole::Layer(layer) => {
                keyboard::supports_keys(self.options.keys, layer.version(), self.seat.is_some())
            }
            role::SurfaceRole::SessionLock(_) => self.seat.is_some(),
        }
    }

    /// Whether the compositor currently advertises `zwp_idle_inhibit_manager_v1`. Reads the shared
    /// registry without binding the manager.
    pub fn supports_idle_inhibit(&self) -> bool {
        self.globals.has_idle_inhibit_manager()
    }

    /// Applies `inhibit` to this surface immediately without committing or waiting for a frame,
    /// and returns whether the compositor currently advertises `zwp_idle_inhibit_manager_v1`.
    pub fn set_inhibit_idle(&mut self, inhibit: bool) -> bool {
        self.options.inhibit_idle = inhibit;
        if self.state.readiness.closed() || self.state.readiness.closing() {
            if self.state.end_idle_inhibit() {
                self.flush_checked();
            }
            return self.globals.has_idle_inhibit_manager();
        }
        let need_create = inhibit && self.state.idle_inhibit == idle_inhibit_machine::State::Idle;
        let manager = if need_create { self.globals.idle_inhibit_manager() } else { None };
        let manager_available = if need_create {
            manager.is_some()
        } else {
            self.globals.has_idle_inhibit_manager()
        };
        let mut sent = false;
        for effect in idle_inhibit_machine::step(
            &mut self.state.idle_inhibit,
            idle_inhibit_machine::Event::Set { inhibit, manager_available },
        ) {
            match effect {
                idle_inhibit_machine::Effect::Create => {
                    if let Some(mgr) = &manager {
                        let qh = self.queue.handle();
                        self.state.idle_inhibitor = Some(mgr.create_inhibitor(&self.surface, &qh, ()));
                        sent = true;
                    }
                }
                idle_inhibit_machine::Effect::Destroy => {
                    if let Some(inhibitor) = self.state.idle_inhibitor.take() {
                        inhibitor.destroy();
                        sent = true;
                    }
                }
            }
        }
        if sent {
            self.flush_checked();
        }
        manager_available
    }

    pub fn has_keyboard_focus(&self) -> bool {
        self.state.keyboard_focus.focused()
    }

    /// Synchronizes `zwp_text_input_v3` enablement and cursor rectangle with `step`.
    pub fn sync_ime(&mut self, step: crate::input::host_events::ImeStep) -> Option<crate::Ime> {
        if self.state.readiness.closed() || self.state.readiness.closing() { return None; }
        let (sent, ime) = self.state.sync_text_input(step);
        if sent { self.flush_checked(); }
        ime
    }

    /// Shows `want` while the pointer is over the surface, once per change. Without
    /// cursor-shape-v1 only `Cursor::Hidden` applies; others keep the cursor the pointer
    /// arrived with, such as a terminal's I-beam.
    pub fn set_cursor(&mut self, want: crate::el::Cursor) {
        let (Over::Overlay { serial, cursor }, Some(pointer)) = (self.state.over, &self.state.pointer) else { return };
        if cursor == Some(want) { return; }
        match (want, &self.state.shape) {
            (crate::el::Cursor::Hidden, _) => pointer.set_cursor(serial, None, 0, 0),
            (want, Some(device)) => device.set_shape(serial, shape(want)),
            (_, None) => return,
        }
        self.state.over = Over::Overlay { serial, cursor: Some(want) };
        self.flush_checked();
    }

    /// Requests a `wl_surface.frame` callback on this surface's private queue without committing,
    /// so it commits alongside the buffer in the immediately following `queue.present`, returning
    /// its callback id when requested.
    pub fn request_frame(&mut self) -> Option<u64> {
        if self.state.readiness.closed() || self.state.readiness.closing() { return None; }
        let mut requested = None;
        for effect in frame_callback::step(&mut self.state.frame, frame_callback::Event::Request) {
            let frame_callback::Effect::Request(id) = effect;
            if let Some((_, prev)) = self.state.frame_callback.take() {
                self.globals.conn().backend().destroy_object(&prev.id()).ok();
            }
            let cb = self.surface.frame(&self.queue.handle(), id);
            self.state.frame_callback = Some((id, cb));
            requested = Some(id);
        }
        requested
    }

    /// True when acquiring and presenting a buffer is still permitted on this surface.
    ///
    /// Returns `false` immediately once a session lock ends (`unlock_and_destroy` or `finished`),
    /// so presenting stops right away without blocking in the graphics driver on unmapped surfaces.
    pub fn can_present(&self) -> bool {
        !self.state.readiness.closed()
            && !self.state.readiness.closing()
            && self.role.lock_is_alive()
    }

    /// Records that a rendered buffer was presented on this surface.
    pub fn note_presented(&mut self) {
        self.role.note_presented();
    }

    /// True when no `wl_surface.frame` callback is outstanding and the surface is not closing, so
    /// acquiring and presenting will not block in Mesa's FIFO wait or draw to a closing surface.
    pub fn frame_ready(&self) -> bool {
        self.can_present() && self.state.frame.ready()
    }

    /// Refresh rate in millihertz of the `wl_output` this surface is currently on, if known.
    pub fn refresh_rate_millihertz(&self) -> Option<u32> {
        self.state.output.current().and_then(|id| self.globals.output_refresh_mhz(id))
    }

    /// True when `commit()` will issue a bufferless `wl_surface.commit()` for this role.
    pub fn can_commit_bufferless(&self) -> bool {
        self.role.can_commit_bufferless(self.is_configured())
    }

    /// Commit role state (placement) without a new buffer; wgpu's present commits buffers.
    pub fn commit(&mut self) {
        if !self.role.can_commit_bufferless(self.is_configured()) {
            return;
        }
        self.surface.commit();
        self.flush_checked();
    }

    /// True when both `wp_fractional_scale_v1` and `wp_viewport` are attached to this surface.
    pub fn uses_fractional_scale(&self) -> bool {
        self.state.scale.is_fractional()
    }

    /// Last backing scale applied to this surface (exact fractional 120ths or whole integer).
    pub fn current_scale(&self) -> scale_machine::SurfaceScale {
        self.current_scale
    }

    /// Synchronizes Wayland buffer scaling and viewport destination for `logical` at `scale`
    /// without committing (the caller's subsequent buffer presentation commits them atomically).
    ///
    /// When `wp_fractional_scale_v1` + `wp_viewport` are attached, keeps
    /// `wl_surface.set_buffer_scale(1)` and updates `wp_viewport.set_destination(logical_w, logical_h)`.
    /// Otherwise falls back to integer `wl_surface.set_buffer_scale`.
    pub fn apply_scale_and_size(
        &mut self,
        logical: (f32, f32),
        scale: scale_machine::SurfaceScale,
    ) {
        let resolved = scale.coerce_mode(self.state.scale.is_fractional());
        self.current_scale = resolved;
        for effect in scale_machine::step(
            &mut self.state.scale,
            scale_machine::Event::Apply { logical, scale: resolved },
        ) {
            match effect {
                scale_machine::Effect::SetBufferScale(factor) => {
                    if self.surface.version() >= 3 {
                        self.surface.set_buffer_scale(factor);
                    }
                }
                scale_machine::Effect::SetDestination(w, h) => {
                    if let Some(viewport) = &self.state.viewport {
                        viewport.set_destination(w, h);
                    }
                }
                scale_machine::Effect::ReportScale(_) => {}
            }
        }
    }

    /// True while the surface has not been closed by the compositor or a fatal display error.
    pub fn is_live(&self) -> bool {
        !self.state.readiness.closed()
    }

    /// Why the surface closed when a fatal display error ended it; `None` for a clean compositor
    /// `zwlr_layer_surface_v1.closed` event.
    pub fn close_reason(&self) -> Option<&str> {
        self.close_reason.as_deref()
    }

    /// True when the surface is still live and libwayland's private event queue already holds
    /// unread events (for example from a mid-turn `wl_display` read during swapchain acquire,
    /// present, or a roundtrip). Checks the queue in memory without syscalls by immediately
    /// dropping any prepared-read guard.
    pub fn has_pending_events(&self) -> bool {
        !self.state.readiness.closed()
            && (self.state.dnd.has_pending_replies()
                || self.globals.has_pending_events(self.seen_drain_gen, self.queue.prepare_read().is_none()))
    }

    /// Next held-key repeat deadline for the overlay's wake timer, or `None` when idle.
    pub fn repeat_deadline(&self) -> Option<crate::time::Instant> {
        self.state.repeat.deadline()
    }

    /// Handles what the compositor sent since the last call (winit reads the socket) and fires
    /// any due held-key repeat.
    pub fn dispatch(&mut self) -> Changes {
        let armed = self.state.repeat.attempt();
        self.turn();
        if !self.state.readiness.closed() && !self.state.readiness.closing() && let Some(attempt) = armed {
            self.state.fire_repeat(attempt, crate::time::now());
        }
        Changes {
            size: self.state.readiness.take_size(),
            input: std::mem::take(&mut self.state.input),
            scale: self.state.readiness.take_scale(),
            closed: self.state.readiness.close_kind(),
            frame_done: std::mem::take(&mut self.state.frame_done),
        }
    }

    /// Handles what the compositor sent to a hidden surface and drops its input, keeping size
    /// and scale for the next `dispatch`; returns why the surface ended once it has. libwayland
    /// frees an undispatched event without closing its fd, so a queue left alone leaks every
    /// `wl_keyboard.keymap` (each virtual keyboard a paste tool makes sends a few).
    pub fn drain(&mut self) -> Option<CloseKind> {
        self.turn();
        self.state.step_repeat(repeat::Event::Stop);
        self.state.reset_compose();
        self.state.step_pointer(pointer::Event::Reset);
        self.state.step_pinch(pinch::Event::Reset);
        if !self.state.readiness.closed() && !self.state.readiness.closing() && self.state.drain_text_input() {
            self.flush_checked();
        }
        self.state.input.clear();
        self.state.frame_done.clear();
        self.state.readiness.close_kind()
    }

    fn turn(&mut self) {
        let was_closed = self.state.readiness.closed();
        if was_closed {
            self.key_watchdog = None;
            return;
        }
        if !self.role.lock_is_alive() {
            let qh = self.queue.handle();
            self.state.step_readiness(readiness::Event::OutputRemoved, self.globals.conn(), &qh);
            return;
        }
        if let Some(watchdog) = &self.key_watchdog {
            watchdog.record_turn();
        }
        let qh = self.queue.handle();
        let inner_err = self.globals.move_inner_queue().err().map(DispatchError::Backend);
        // Dispatch our surface queue first so `wl_surface.enter` / `leave` events from this read
        // update `state.output` before `flush_globals_queue` releases removed `WlOutput` proxies
        // or `reconcile_output` checks live globals. Any `CloseSync` `wl_callback.done` in this
        // read marks `CloseSyncState::Answered` and waits until after `reconcile_output` so an
        // output unplug in the same read still resolves as `OutputGone` rather than `Closed`.
        let dispatch_err = self.queue.dispatch_pending(&mut self.state).err().or(inner_err);
        self.globals.flush_globals_queue();
        self.state.reconcile_output(&self.globals, &qh);
        if matches!(self.state.close_sync, CloseSyncState::Answered) {
            self.state.close_sync = CloseSyncState::Idle;
            self.state.step_readiness(readiness::Event::CloseSyncDone, self.globals.conn(), &qh);
        }
        self.reconcile_catcher();
        self.pump_dnd();
        if self.state.readiness.closed() {
            self.teardown_dnd(true);
        }
        if !self.state.readiness.closed()
            && self.key_watchdog.as_ref().is_some_and(key_watchdog::KeyWatchdog::take_released)
        {
            // Reconcile keyboard focus after a stall release so compositors that emit no
            // `wl_keyboard.leave` still deliver blur to the overlay when the loop resumes.
            self.state.step_repeat(repeat::Event::Stop);
            self.state.reset_compose();
            self.state.step_keyboard_focus(keyboard::FocusEvent::Released);
        }
        self.seen_drain_gen = self.globals.inner_drain_gen();
        let flush_err = self.queue.flush().err();
        let last_err = self.globals.conn().backend().last_error();
        let (kind, reason) = classify_turn_error(dispatch_err, flush_err, last_err);
        match connection::turn_action(was_closed, kind, self.state.readiness.closed()) {
            connection::TurnAction::Continue | connection::TurnAction::AlreadyClosed => {}
            connection::TurnAction::StopClosed => {
                self.key_watchdog = None;
            }
            connection::TurnAction::FailAndClose => self.fail_connection(reason),
        }
    }

    pub(super) fn flush_checked(&mut self) {
        if self.state.readiness.closed() { return; }
        let flush_err = self.queue.flush().err();
        let (kind, reason) = classify_turn_error(None, flush_err, self.globals.conn().backend().last_error());
        if kind.is_some_and(connection::is_fatal) {
            self.fail_connection(reason);
        }
    }

    pub(super) fn fail_connection(&mut self, reason: Option<String>) {
        self.globals.mark_dead();
        self.key_watchdog = None;
        let was_closed = self.state.readiness.closed();
        let _ = readiness::step(&mut self.state.readiness, readiness::Event::ConnectionFailed);
        frame_callback::step(&mut self.state.frame, frame_callback::Event::Reset);
        if let Some((_, cb)) = self.state.frame_callback.take() {
            self.globals.conn().backend().destroy_object(&cb.id()).ok();
        }
        self.state.frame_done.clear();
        if let CloseSyncState::Pending(cb) = std::mem::take(&mut self.state.close_sync) {
            self.globals.conn().backend().destroy_object(&cb.id()).ok();
        } else {
            self.state.close_sync = CloseSyncState::Idle;
        }
        self.teardown_dnd(false);
        self.end_catcher();
        self.state.end_idle_inhibit();
        self.state.end_shortcuts_inhibit();
        self.state.step_repeat(repeat::Event::Stop);
        self.state.reset_text_input_gone();
        self.state.input.clear();
        if !was_closed {
            let msg = match reason {
                Some(reason) => format!("the display connection failed: {reason}"),
                None => "the display connection failed".to_owned(),
            };
            eprintln!("rune: Wayland layer surface '{}' closed: {msg}", self.namespace);
            self.close_reason = Some(msg);
        }
    }

    #[allow(clippy::expect_used)]
    pub fn raw_handles(&self) -> (RawDisplayHandle, RawWindowHandle) {
        let surface = NonNull::new(self.surface.id().as_ptr().cast()).expect("live wl_surface");
        (
            RawDisplayHandle::Wayland(WaylandDisplayHandle::new(self.display)),
            RawWindowHandle::Wayland(WaylandWindowHandle::new(surface)),
        )
    }
}

impl Drop for LayerSurface {
    fn drop(&mut self) {
        // Stop and join the exclusive-key watchdog first so it cannot send on proxies we are
        // about to destroy and releases its cloned proxy handles beforehand.
        self.key_watchdog = None;
        self.state.want_overlay_pointer = false;
        self.state.want_catcher_pointer = false;
        self.state.want_keys = false;
        self.state.surface = None;
        self.state.catcher.clear_surfaces();
        // Mark ended before draining so a queued `closed` does not send a new sync during teardown.
        let _ = readiness::step(&mut self.state.readiness, readiness::Event::ConnectionFailed);
        self.state.input_serial.step(activation_machine::InputEvent::Reset);
        self.state.reset_text_input_gone();
        if self.globals.is_dead() {
            self.state.dnd.abandon_dead_display();
            std::mem::forget(self.state.frame_callback.take());
            std::mem::forget(std::mem::take(&mut self.state.close_sync));
            return;
        }
        // Drain pending events before destroying proxies so any queued `wl_keyboard.keymap` fd is
        // received and closed via `OwnedFd` rather than dropped open by libwayland.
        self.globals.dispatch_inner_queue().ok();
        drain_event_queue(&mut self.queue, &mut self.state);
        let backend = self.globals.conn().backend();
        if let Some((_, cb)) = self.state.frame_callback.take() { backend.destroy_object(&cb.id()).ok(); }
        if let CloseSyncState::Pending(cb) = std::mem::take(&mut self.state.close_sync) { backend.destroy_object(&cb.id()).ok(); }
        self.teardown_dnd(true);
        self.end_catcher();
        self.state.end_idle_inhibit();
        self.state.end_shortcuts_inhibit();
        if let Some(fs) = self.state.fractional_scale.take() { fs.destroy(); }
        if let Some(vp) = self.state.viewport.take() { vp.destroy(); }
        if let Some(ti) = self.state.text_input.take() { ti.destroy(); }
        if let Some(pg) = self.state.pinch_gesture.take() { pg.destroy(); }
        // `pointer_gestures` (`zwp_pointer_gestures_v1`) is owned by `SharedGlobals`: drop the
        // handle without destroying the shared global.
        self.state.pointer_gestures = None;
        if let Some(shape) = self.state.shape.take() { shape.destroy(); }
        // `shapes` (`wp_cursor_shape_manager_v1`) is owned by `SharedGlobals`: drop the handle
        // without destroying the shared global.
        self.state.shapes = None;
        if let Some(pointer) = self.state.pointer.take() {
            if pointer.version() >= 3 { pointer.release(); } else { backend.destroy_object(&pointer.id()).ok(); }
        }
        if let Some(touch) = self.state.touch.take() {
            if touch.version() >= 3 { touch.release(); } else { backend.destroy_object(&touch.id()).ok(); }
        }
        if let Some(keyboard) = self.state.keyboard.take() {
            if keyboard.version() >= 3 { keyboard.release(); } else { backend.destroy_object(&keyboard.id()).ok(); }
        }
        if let Some(seat) = self.seat.take() {
            if seat.version() >= 5 { seat.release(); } else { backend.destroy_object(&seat.id()).ok(); }
        }
        self.role.destroy(&self.globals, self.state.lock_configured);
        self.surface.destroy();
        // Drain again after destroying every per-surface proxy so `EventQueueInner` holds no
        // queued events (each retains `QueueHandle` in a cycle) and no proxy can enqueue more.
        self.globals.dispatch_inner_queue().ok();
        drain_event_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
    }
}

#[cfg(test)]
#[path = "surface_tests.rs"]
mod tests;

