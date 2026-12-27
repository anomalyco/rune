//! Creating, placing, feeding and tearing down a layer surface.

use super::*;

#[doc(hidden)] pub fn wayland_input_rect(r: &[f32; 4]) -> Option<[i32; 4]> {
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
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn new(display: RawDisplayHandle, namespace: &str, at: Placement, interactive: bool, options: &OverlayOptions, output_id: Option<u32>, hold_keys: bool) -> Result<LayerSurface, NewError> {
        Self::new_anchored(display, namespace, at, interactive, options, crate::PointerEdgePolicy::Clamp, Default::default(), output_id, hold_keys, None, None, crate::platform::wayland::drop::types::DropInterest::ALL)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_layer_config(display: RawDisplayHandle, namespace: &str, at: Placement, interactive: bool, options: &OverlayOptions, layer_config: crate::overlay::wayland_layer::WaylandLayerConfig, output_id: Option<u32>, hold_keys: bool) -> Result<LayerSurface, NewError> {
        Self::new_anchored(display, namespace, at, interactive, options, crate::PointerEdgePolicy::Clamp, layer_config, output_id, hold_keys, None, None, crate::platform::wayland::drop::types::DropInterest::ALL)
    }

    /// Like [`LayerSurface::new`], carrying the Wayland layer-shell configuration, target output's
    /// logical area, tracked display-local pointer coordinates, and initial drop payload interest
    /// so `OverlayPlacement::AtPointer`, bar/dock options, and `wl_data_device` filtering are set
    /// before the compositor's initial `configure`.
    #[allow(clippy::too_many_arguments)]
    pub fn new_anchored(
        display: RawDisplayHandle,
        namespace: &str,
        at: Placement,
        interactive: bool,
        options: &OverlayOptions,
        pointer_edge: crate::PointerEdgePolicy,
        layer_config: crate::overlay::wayland_layer::WaylandLayerConfig,
        output_id: Option<u32>,
        hold_keys: bool,
        output_area: Option<(f32, f32)>,
        pointer_anchor: Option<(f32, f32)>,
        drop_interest: crate::platform::wayland::drop::types::DropInterest,
    ) -> Result<LayerSurface, NewError> {
        let RawDisplayHandle::Wayland(display) = display else { return Err(NewError::Unavailable) };
        let want_keys = options.keys.takes_keys();
        if want_keys { compose::warm(); }
        let (globals, shell) = globals::SharedGlobals::acquire(display, namespace).ok_or(NewError::Unavailable)?;
        let queue = globals.conn().new_event_queue::<State>();
        let qh = queue.handle();
        let output = match output_id {
            Some(id) => Some(globals.output(id).ok_or(NewError::OutputGone)?),
            None => { globals.bind_all_outputs(); None }
        };
        let want_overlay_pointer = options.input.resolved(interactive) != OverlayInput::None;
        let surface = globals.compositor().create_surface(&qh, ());
        let (seat_token, seat_pending) =
            globals.register_seat_surface(surface.clone(), want_overlay_pointer, want_keys);
        let region = globals.compositor().create_region(&qh, ());
        surface.set_input_region(Some(&region));
        region.destroy();
        let layer = shell.get_layer_surface(&surface, output.as_ref(), wayland_layer(layer_config.layer), namespace.to_owned(), &qh, ());
        layer.set_keyboard_interactivity(wayland_interactivity(keyboard::interactivity(options.keys, layer.version(), hold_keys)));
        let mut idle_inhibit = idle_inhibit_machine::State::Idle;
        let mut idle_inhibitor = None;
        if options.inhibit_idle && let Some(manager) = globals.idle_inhibit_manager() {
            for effect in idle_inhibit_machine::step(&mut idle_inhibit, idle_inhibit_machine::Event::Set { inhibit: true, manager_available: true }) {
                if effect == idle_inhibit_machine::Effect::Create { idle_inhibitor = Some(manager.create_inhibitor(&surface, &qh, ())); }
            }
        }
        let shortcuts_inhibit = Arc::new(std::sync::Mutex::new(shortcuts_inhibit::ShortcutsInhibitorSlot::default()));
        let seat = (want_overlay_pointer || want_keys).then(|| globals.bound_primary_seat()).flatten();
        if options.inhibit_shortcuts
            && keyboard::supports_keys(options.keys, layer.version(), seat.is_some())
            && let Some(seat_ref) = seat.as_ref()
            && let Some(manager) = globals.shortcuts_inhibit_manager()
        {
            crate::sync::lock_unpoisoned(&shortcuts_inhibit).create_if_requested(&manager, &surface, seat_ref, &qh);
        }
        let (scale, current_scale, fractional_scale, viewport) = match globals.fractional_scale_globals() {
            Some((frac_mgr, viewporter)) => (
                scale_machine::State::fractional(),
                scale_machine::SurfaceScale::Fractional(scale_machine::FRACTIONAL_DENOMINATOR),
                Some(frac_mgr.get_fractional_scale(&surface, &qh, ())),
                Some(viewporter.get_viewport(&surface, &qh, ())),
            ),
            None => (scale_machine::State::integer(), scale_machine::SurfaceScale::Integer(1), None, None),
        };
        let state = State {
            output: output_machine::SurfaceOutput::new(output_id),
            released_outputs: Some(globals.released_outputs()),
            surface: Some(surface.clone()),
            want_overlay_pointer,
            want_catcher_pointer: false,
            want_keys,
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
            seat_token,
            seat_pending,
            options: options.clone(),
            pointer_edge,
            layer_config,
            output_area,
            pointer_anchor,
            queue,
            state,
            role: role::SurfaceRole::Layer(layer),
            surface,
            current_scale,
            staged: placement::StagedSurfaceState::default(),
            display: display.display,
            seen_drain_gen,
            close_reason: None,
            wake: None,
            secure_focus: false,
            popup_parent: None,
            key_watchdog: None,
            #[cfg(any(test, feature = "test-hooks"))]
            key_watchdog_stall: key_watchdog::STALL_TIMEOUT,
            globals,
        };
        this.set_drop_interest(drop_interest);
        this.sync_data_device();
        this.place(at);
        this.flush_staged();
        this.surface.commit();
        this.flush_checked();
        if this.state.readiness.closed() { return Err(NewError::Unavailable); }
        Ok(this)
    }

    /// Attaches the overlay event loop's waker so an exclusive keyboard hold is monitored by the
    /// stall watchdog (`layer_shell_machine::key_watchdog`). Pass the same `hold_keys` given to
    /// [`LayerSurface::new`]: a recreated surface already holding exclusive keys is armed at once.
    #[doc(hidden)] pub fn watch_exclusive_keys(&mut self, wake: Waker, hold_keys: bool) {
        self.set_dnd_wake(wake.clone());
        self.wake = Some(wake);
        if !self.options.release_keys_on_stall { return; }
        let Some(layer) = self.role.layer() else { return };
        if keyboard::interactivity(self.options.keys, layer.version(), hold_keys) == keyboard::Interactivity::Exclusive {
            self.arm_key_watchdog(|| {});
        }
    }

    /// Publishes whether keyboard focus is inside a secure (password) field so the watchdog never
    /// releases exclusive keys while secrets may be typed.
    #[doc(hidden)] pub fn set_secure_focus(&mut self, secure: bool) {
        self.secure_focus = secure;
        if let Some(watchdog) = &self.key_watchdog { watchdog.set_secure_focus(secure); }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn watch_exclusive_keys_with_stall(&mut self, wake: Waker, hold_keys: bool, stall: Duration) {
        self.key_watchdog_stall = stall;
        self.watch_exclusive_keys(wake, hold_keys);
    }

    /// Runs `send` and arms the exclusive-keyboard watchdog under its lock, lazily spawning the
    /// watchdog thread on the first exclusive hold when enabled and a loop waker is attached.
    fn arm_key_watchdog(&mut self, send: impl FnOnce()) {
        if !self.options.release_keys_on_stall { send(); return; }
        if self.key_watchdog.is_none() && !self.state.readiness.closed() && let Some(wake) = &self.wake {
            #[cfg(any(test, feature = "test-hooks"))]
            let stall = self.key_watchdog_stall;
            #[cfg(not(any(test, feature = "test-hooks")))]
            let stall = key_watchdog::STALL_TIMEOUT;
            let Some(layer) = self.role.layer().cloned() else { send(); return; };
            let conn = self.globals.conn().clone();
            let fd = std::os::fd::AsRawFd::as_raw_fd(&std::os::fd::AsFd::as_fd(&conn));
            let surface = self.surface.clone();
            let shortcuts_inhibit = Arc::clone(&self.state.shortcuts_inhibit);
            let namespace = self.namespace.clone();
            self.key_watchdog = key_watchdog::KeyWatchdog::spawn_fd(fd, stall, self.secure_focus, wake.clone(), move || {
                crate::sync::lock_unpoisoned(&shortcuts_inhibit).watchdog_release();
                layer.set_keyboard_interactivity(KeyboardInteractivity::None);
                surface.commit();
                conn.flush().ok();
                Some(key_watchdog::ReleaseDiagnostic {
                    window: Some(namespace.clone()),
                    message: format!("overlay event loop stalled for {stall:?} while holding exclusive keyboard; released keys"),
                })
            });
        }
        if let Some(watchdog) = &self.key_watchdog { watchdog.arm_with(send); } else { send(); }
    }

    fn is_ending(&self) -> bool { self.state.readiness.closed() || self.state.readiness.closing() }

    /// Returns a lightweight handle that keeps this display's shared layer-shell globals alive
    /// across overlay hide/show cycles without retaining any per-surface resources.
    #[doc(hidden)] pub fn globals_handle(&self) -> SharedGlobalsHandle { self.globals.handle() }

    /// Registry-global `wl_output` name this surface is currently on, if known.
    pub fn output_id(&self) -> Option<u32> { self.state.output.current() }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn layer(&self) -> &ZwlrLayerSurfaceV1 { self.role.layer().expect("layer-shell surface role") }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn seat(&self) -> Option<WlSeat> { self.globals.bound_primary_seat() }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn pointer_id(&self) -> Option<u32> { self.globals.primary_seat_device_ids()?.pointer }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn keyboard_id(&self) -> Option<u32> { self.globals.primary_seat_device_ids()?.keyboard }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn touch_id(&self) -> Option<u32> { self.globals.primary_seat_device_ids()?.touch }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn pinch_gesture_id(&self) -> Option<u32> { self.globals.primary_seat_device_ids()?.pinch_gesture }

    /// True when this surface holds an `ext_session_lock_surface_v1` role.
    pub fn is_session_lock(&self) -> bool { self.role.is_session_lock() }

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
        if !self.state.want_overlay_pointer {
            self.state.pointer_over.retain(|_, o| !o.inside_overlay());
            self.state.pointer_axes.clear();
            self.state.pointer_buttons.clear();
            if self.state.over.inside_overlay() {
                self.state.pointer_seat = None;
                self.state.sync_over_summary();
                self.state.last_pointer_local = None;
                self.state.step_pinch(pinch::Event::Reset);
            }
        }
        self.globals.update_seat_surface(
            self.seat_token,
            self.state.want_overlay_pointer,
            self.state.want_catcher_pointer,
            self.state.want_keys,
            None,
        );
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

    /// Synchronizes keyboard interactivity against the watchdog mutex so an in-progress stall
    /// release completes before the new request is queued and never overwrites it.
    fn set_key_interactivity(&mut self, layer: ZwlrLayerSurfaceV1, mode: KeyboardInteractivity, arm: bool) {
        let surface = self.surface.clone();
        let send = move || {
            layer.set_keyboard_interactivity(mode);
            surface.commit();
        };
        if arm {
            self.arm_key_watchdog(send);
        } else if let Some(watchdog) = &self.key_watchdog {
            watchdog.disarm_with(send);
        } else {
            send();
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
        self.set_key_interactivity(layer, wayland_interactivity(mode), mode == keyboard::Interactivity::Exclusive);
        self.restore_shortcuts_inhibit_on_key_request();
        self.queue.flush().ok();
        keyboard::step(&mut self.state.keyboard_focus, keyboard::FocusEvent::Requested)
            .into_iter()
            .any(|keyboard::FocusEffect::Focus(focused)| focused)
    }

    /// Sets keyboard interactivity back to none on the mapped layer, for `release_keys`. Some
    /// compositors send no `wl_keyboard.leave` for it, so the surface stops repeat and drops its
    /// focus itself (`FocusState::Released`); a leave that does arrive later changes nothing,
    /// and a later `request_keys` refocuses if none came. True when it held the keys, for the
    /// caller to deliver the blur at once.
    pub fn release_keys(&mut self) -> bool {
        let Some(layer) = self.role.layer().cloned() else { return false };
        if !keyboard::can_request_keys(self.options.keys, layer.version()) { return false; }
        self.set_key_interactivity(layer, KeyboardInteractivity::None, false);
        self.queue.flush().ok();
        self.state.stop_surface_repeats();
        self.state.reset_compose();
        keyboard::step(&mut self.state.keyboard_focus, keyboard::FocusEvent::Released)
            .into_iter()
            .any(|keyboard::FocusEffect::Focus(focused)| !focused)
    }

    /// Starts a non-blocking XDG activation token request for a program launched from the overlay
    /// and returns immediately without waiting in a compositor roundtrip; see `activation`.
    pub fn start_activation_token(&self) -> Option<PendingActivationToken> {
        if self.is_ending() { return None; }
        let seat_serial = self.state.input_serial.get().and_then(|serial| {
            let seat = self.globals.seat_by_name(self.state.input_serial_seat?)?;
            Some((seat, serial))
        });
        PendingActivationToken::start(
            &self.globals,
            &self.surface,
            seat_serial.as_ref().map(|(seat, serial)| (seat, *serial)),
            self.state.readiness.closed(),
        )
    }

    pub fn supports_keys(&self) -> bool {
        match &self.role {
            role::SurfaceRole::Layer(layer) => {
                self.options.keys.takes_keys()
                    && keyboard::supports_keys(
                        self.options.keys,
                        layer.version(),
                        self.globals.bound_primary_seat().is_some(),
                    )
            }
            role::SurfaceRole::SessionLock(_) => self.globals.bound_primary_seat().is_some(),
        }
    }

    /// Whether the compositor currently advertises `zwp_idle_inhibit_manager_v1`. Reads the shared
    /// registry without binding the manager.
    pub fn supports_idle_inhibit(&self) -> bool { self.globals.has_idle_inhibit_manager() }

    /// Applies `inhibit` to this surface immediately without committing or waiting for a frame,
    /// and returns whether the compositor currently advertises `zwp_idle_inhibit_manager_v1`.
    pub fn set_inhibit_idle(&mut self, inhibit: bool) -> bool {
        self.options.inhibit_idle = inhibit;
        if self.is_ending() {
            if self.state.end_idle_inhibit() { self.flush_checked(); }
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

    pub fn has_keyboard_focus(&self) -> bool { self.state.keyboard_focus.focused() }

    /// Whether the surface's native XKB compose state currently holds an unfinished dead-key or
    /// Compose sequence.
    pub fn has_pending_compose(&self) -> bool { self.state.compose.is_composing() }

    /// Synchronizes `zwp_text_input_v3` enablement and cursor rectangle with `step`.
    pub fn sync_ime(&mut self, step: crate::input::host_events::ImeStep) -> Option<crate::Ime> {
        if self.is_ending() { return None; }
        let (sent, ime) = self.state.sync_text_input(&self.globals, self.seat_token, step);
        if sent { self.flush_checked(); }
        ime
    }

    /// Shows `want` while the pointer is over the surface, once per change. Without
    /// cursor-shape-v1 only `Cursor::Hidden` applies; others keep the cursor the pointer
    /// arrived with, such as a terminal's I-beam.
    pub fn set_cursor(&mut self, want: crate::el::Cursor) {
        let Over::Overlay { serial, cursor, pos } = self.state.over else { return };
        if cursor == Some(want) { return; }
        let Some(seat_name) = self.state.pointer_seat else { return };
        if !self.globals.set_pointer_cursor(self.seat_token, seat_name, serial, want) { return; }
        let updated = Over::Overlay { serial, cursor: Some(want), pos };
        self.state.over = updated;
        self.state.pointer_over.insert(seat_name, updated);
        self.flush_checked();
    }

    /// Requests a `wl_surface.frame` callback on this surface's private queue without committing,
    /// so it commits alongside the buffer in the immediately following `queue.present`, returning
    /// its callback id when requested.
    pub fn request_frame(&mut self) -> Option<u64> {
        if self.is_ending() { return None; }
        let mut requested = None;
        for frame_callback::Effect::Request(id) in frame_callback::step(&mut self.state.frame, frame_callback::Event::Request) {
            if let Some((_, prev)) = self.state.frame_callback.take() {
                self.globals.conn().backend().destroy_object(&prev.id()).ok();
            }
            self.state.frame_callback = Some((id, self.surface.frame(&self.queue.handle(), id)));
            requested = Some(id);
        }
        requested
    }

    /// True when acquiring and presenting a buffer is still permitted on this surface.
    ///
    /// Returns `false` immediately once a session lock ends (`unlock_and_destroy` or `finished`),
    /// so presenting stops right away without blocking in the graphics driver on unmapped surfaces.
    pub fn can_present(&self) -> bool { !self.is_ending() && self.role.lock_is_alive() }

    /// Records that a rendered buffer was presented on this surface.
    pub fn note_presented(&mut self) { self.role.note_presented(); }

    /// True when no `wl_surface.frame` callback is outstanding and the surface is not closing, so
    /// acquiring and presenting will not block in Mesa's FIFO wait or draw to a closing surface.
    pub fn frame_ready(&self) -> bool { self.can_present() && self.state.frame.ready() }

    /// Refresh rate in millihertz of the `wl_output` this surface is currently on, if known.
    pub fn refresh_rate_millihertz(&self) -> Option<u32> {
        self.state.output.current().and_then(|id| self.globals.output_refresh_mhz(id))
    }

    /// True when `commit()` will issue a bufferless `wl_surface.commit()` for this role.
    pub fn can_commit_bufferless(&self) -> bool { self.role.can_commit_bufferless(self.is_configured()) }

    /// Flushes staged role/scale state and commits without a new buffer; wgpu's present commits buffers.
    pub fn commit(&mut self) {
        if !self.role.can_commit_bufferless(self.is_configured()) { return; }
        self.flush_staged();
        self.surface.commit();
        self.flush_checked();
    }

    /// Flushes only staged layer and placement state (leaving `scale_and_size` staged for the
    /// next buffer presentation) and commits without a new buffer.
    pub fn commit_staged_geometry_only(&mut self) {
        if !self.role.can_commit_bufferless(self.is_configured()) { return; }
        self.flush_staged_geometry_only();
        self.surface.commit();
        self.flush_checked();
    }

    /// Commits pending non-staged surface state (such as input regions or a size-configure
    /// request) without flushing staged layer, placement, or scale/viewport updates.
    pub fn commit_without_staged(&mut self) {
        if !self.role.can_commit_bufferless(self.is_configured()) { return; }
        self.surface.commit();
        self.flush_checked();
    }

    /// True when both `wp_fractional_scale_v1` and `wp_viewport` are attached to this surface.
    pub fn uses_fractional_scale(&self) -> bool { self.state.scale.is_fractional() }

    /// Last backing scale applied to this surface (exact fractional 120ths or whole integer).
    pub fn current_scale(&self) -> scale_machine::SurfaceScale { self.current_scale }

    /// Updates [`Self::current_scale`] immediately and stages buffer-scale and viewport updates
    /// until the next [`Self::flush_staged`] or [`Self::commit`].
    pub fn stage_scale_and_size(&mut self, logical: (f32, f32), scale: scale_machine::SurfaceScale) {
        self.current_scale = scale.coerce_mode(self.state.scale.is_fractional());
        self.staged.scale_and_size = Some((logical, self.current_scale));
    }

    /// Synchronizes Wayland buffer scaling and viewport destination for `logical` at `scale`
    /// without committing (the caller's subsequent buffer presentation commits them atomically).
    ///
    /// When `wp_fractional_scale_v1` + `wp_viewport` are attached, keeps
    /// `wl_surface.set_buffer_scale(1)` and updates `wp_viewport.set_destination(logical_w, logical_h)`.
    /// Otherwise falls back to integer `wl_surface.set_buffer_scale`.
    pub fn apply_scale_and_size(&mut self, logical: (f32, f32), scale: scale_machine::SurfaceScale) {
        self.staged.scale_and_size = None;
        let resolved = scale.coerce_mode(self.state.scale.is_fractional());
        self.current_scale = resolved;
        for effect in scale_machine::step(&mut self.state.scale, scale_machine::Event::Apply { logical, scale: resolved }) {
            match effect {
                scale_machine::Effect::SetBufferScale(factor) if self.surface.version() >= 3 => self.surface.set_buffer_scale(factor),
                scale_machine::Effect::SetDestination(w, h) => {
                    if let Some(viewport) = &self.state.viewport { viewport.set_destination(w, h); }
                }
                scale_machine::Effect::SetBufferScale(_) | scale_machine::Effect::ReportScale(_) => {}
            }
        }
    }

    /// True while the surface has not been closed by the compositor or a fatal display error.
    pub fn is_live(&self) -> bool { !self.state.readiness.closed() }

    /// Why the surface closed when a fatal display error ended it; `None` for a clean compositor
    /// `zwlr_layer_surface_v1.closed` event.
    pub fn close_reason(&self) -> Option<&str> { self.close_reason.as_deref() }

    /// True when the surface is still live and libwayland's private event queue already holds
    /// unread events (for example from a mid-turn `wl_display` read during swapchain acquire,
    /// present, or a roundtrip). Checks the queue in memory without syscalls by immediately
    /// dropping any prepared-read guard.
    pub fn has_pending_events(&self) -> bool {
        !self.state.readiness.closed()
            && (self.seat_pending.load(Ordering::Acquire)
                || self.globals.seat_queue_dirty()
                || self.state.dnd.has_pending_replies()
                || self.globals.has_pending_events(self.seen_drain_gen, self.queue.prepare_read().is_none()))
    }

    /// Next held-key repeat deadline for the overlay's wake timer, or `None` when idle.
    pub fn repeat_deadline(&self) -> Option<crate::time::Instant> {
        self.state.next_repeat_deadline()
    }

    /// Handles what the compositor sent since the last call (winit reads the socket) and fires
    /// any due held-key repeat.
    pub fn dispatch(&mut self) -> Changes {
        let armed = self.state.armed_repeats();
        self.turn(true);
        if !self.is_ending() && !armed.is_empty() {
            let now = crate::time::now();
            for (seat, attempt) in armed {
                self.state.fire_repeat(seat, attempt, now);
            }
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
        self.turn(false);
        self.state.stop_surface_repeats();
        self.state.reset_compose();
        self.state.pointer_axes.clear();
        self.state.pointer_buttons.clear();
        self.state.step_pinch(pinch::Event::Reset);
        if !self.is_ending() && self.state.drain_text_input(&self.globals, self.seat_token) { self.flush_checked(); }
        self.state.input.clear();
        self.state.frame_done.clear();
        self.state.readiness.close_kind()
    }

    fn turn(&mut self, deliver_dnd: bool) {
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
        // Dispatch our surface queue first so `wl_surface.enter` / `leave` events from this read
        // update `state.output` before `flush_globals_queue` releases removed `WlOutput` proxies
        // or `reconcile_output` checks live globals. Any `CloseSync` `wl_callback.done` in this
        // read marks `CloseSyncState::Answered` and waits until after `reconcile_output` so an
        // output unplug in the same read still resolves as `OutputGone` rather than `Closed`.
        let dispatch_err = self.globals.dispatch_peer_pending(&mut self.queue, &mut self.state).err();
        self.globals.flush_globals_queue();
        let (seat_events, seat_err) = self.globals.pump_seat_events(self.seat_token, &self.seat_pending);
        for event in seat_events {
            self.state.apply_seat_event(&self.globals, self.seat_token, event);
        }
        let dispatch_err = dispatch_err.or(seat_err);
        self.state.reconcile_output(&self.globals, &qh);
        if matches!(self.state.close_sync, CloseSyncState::Answered) {
            self.state.close_sync = CloseSyncState::Idle;
            self.state.step_readiness(readiness::Event::CloseSyncDone, self.globals.conn(), &qh);
        }
        self.reconcile_catcher();
        if self.is_ending() {
            self.teardown_dnd(true);
        } else {
            self.pump_dnd_inner(deliver_dnd);
        }
        if !self.state.readiness.closed()
            && self.key_watchdog.as_ref().is_some_and(key_watchdog::KeyWatchdog::take_released)
        {
            // Reconcile keyboard focus after a stall release so compositors that emit no
            // `wl_keyboard.leave` still deliver blur to the overlay when the loop resumes.
            self.state.stop_surface_repeats();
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
        self.publish_popup_parent();
    }

    #[doc(hidden)] pub fn flush_checked(&mut self) {
        if self.state.readiness.closed() { return; }
        let flush_err = self.queue.flush().err();
        let (kind, reason) = classify_turn_error(None, flush_err, self.globals.conn().backend().last_error());
        if kind.is_some_and(connection::is_fatal) {
            self.fail_connection(reason);
        }
    }

    fn destroy_callbacks_and_aux(&mut self, notify_dnd: bool) {
        let backend = self.globals.conn().backend();
        if let Some((_, cb)) = self.state.frame_callback.take() { backend.destroy_object(&cb.id()).ok(); }
        if let CloseSyncState::Pending(cb) = std::mem::take(&mut self.state.close_sync) {
            backend.destroy_object(&cb.id()).ok();
        }
        self.teardown_dnd(notify_dnd);
        self.state.end_shortcuts_inhibit();
        self.state.end_idle_inhibit();
        // Skip seat reconciliation here so `unregister_seat_surface` runs `disable` + `commit`
        // before releasing shared keyboard/text-input devices.
        self.end_catcher_inner(false);
    }

    #[doc(hidden)] pub fn fail_connection(&mut self, reason: Option<String>) {
        self.globals.mark_dead();
        self.seat_pending.store(false, Ordering::Release);
        self.key_watchdog = None;
        let was_closed = self.state.readiness.closed();
        readiness::step(&mut self.state.readiness, readiness::Event::ConnectionFailed);
        frame_callback::step(&mut self.state.frame, frame_callback::Event::Reset);
        self.state.frame_done.clear();
        self.destroy_callbacks_and_aux(false);
        self.state.stop_surface_repeats();
        self.state.reset_text_input_gone();
        self.state.input.clear();
        if !was_closed {
            let msg = match reason {
                Some(reason) => format!("the display connection failed: {reason}"),
                None => "the display connection failed".to_owned(),
            };
            let diag_msg = format!("Wayland layer surface '{}' closed: {msg}", self.namespace);
            eprintln!("rune: {diag_msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                rune_core::diagnostic::DiagnosticSeverity::Error,
                rune_core::diagnostic::DiagnosticCode::OverlayUnavailable,
                Some(self.namespace.as_str()),
                &diag_msg,
            );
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
        let surface_proto_id = self.surface.id().protocol_id();
        self.clear_popup_parent();
        crate::platform::wayland::popup::wire::destroy_for_parent_surface(self.globals.display, surface_proto_id);
        self.state.want_overlay_pointer = false;
        self.state.want_catcher_pointer = false;
        self.state.want_keys = false;
        self.state.surface = None;
        self.state.catcher.clear_surfaces();
        // Mark ended before draining so a queued `closed` does not send a new sync during teardown.
        readiness::step(&mut self.state.readiness, readiness::Event::ConnectionFailed);
        self.state.input_serial.step(activation_machine::InputEvent::Reset);
        self.state.input_serial_seat = None;
        self.state.keyboards.clear();
        self.state.focused_seats.clear();
        self.state.fingers.clear();
        self.state.pointer_over.clear();
        self.state.pointer_axes.clear();
        self.state.pointer_buttons.clear();
        self.state.reset_text_input_gone();
        if self.globals.is_dead() {
            self.globals.unregister_seat_surface(self.seat_token);
            winit::platform::wayland::note_surface_destroyed(self.globals.display, surface_proto_id);
            self.state.dnd.abandon_dead_display();
            std::mem::forget(self.state.frame_callback.take());
            std::mem::forget(std::mem::take(&mut self.state.close_sync));
            return;
        }
        // Drain pending events before destroying proxies so any queued `wl_keyboard.keymap` fd is
        // received and closed via `OwnedFd` rather than dropped open by libwayland.
        self.globals.dispatch_inner_queue().ok();
        let _ = self.globals.drain_peer_queue(&mut self.queue, &mut self.state);
        self.globals.drain_seat_queue();
        // Destroy shortcuts inhibitor strictly before unregistering from the shared seat so
        // `DestroyInhibitor` precedes any `ReleaseKeyboard` when the last key consumer drops.
        self.destroy_callbacks_and_aux(true);
        self.globals.unregister_seat_surface(self.seat_token);
        winit::platform::wayland::note_surface_destroyed(self.globals.display, surface_proto_id);
        if let Some(fs) = self.state.fractional_scale.take() { fs.destroy(); }
        if let Some(vp) = self.state.viewport.take() { vp.destroy(); }
        self.role.destroy(&self.globals, self.state.lock_configured);
        self.surface.destroy();
        // Drain again after destroying every per-surface proxy so `EventQueueInner` holds no
        // queued events (each retains `QueueHandle` in a cycle) and no proxy can enqueue more.
        self.globals.dispatch_inner_queue().ok();
        let _ = self.globals.drain_peer_queue(&mut self.queue, &mut self.state);
        self.globals.drain_seat_queue();
        self.queue.flush().ok();
    }
}
