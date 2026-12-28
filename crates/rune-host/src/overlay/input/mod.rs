//! An overlay's input requests from other threads, the size they ask for, and the position
//! ownership and layer recreation they decide.

use super::*;
use crate::window::DriverBridge;

#[doc(hidden)] pub mod drop_target;
#[doc(hidden)] pub mod hold;
#[doc(hidden)] pub mod native;
#[doc(hidden)] pub mod wake;

/// Whether a live Wayland layer-shell surface must be destroyed and recreated for `requests`.
/// `zwlr_layer_surface_v1` fixes its `wl_output` at creation, and protocol v1 lacks `set_layer`,
/// so changing the target display—or changing `WaylandLayer` on a v1 compositor—requires a new
/// surface; placement, anchors, margins, exclusive zone, and v2+ layer changes update in place.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        )
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub fn should_recreate_layer(
    current_display: &DisplayTarget,
    current_layer: crate::WaylandLayer,
    supports_set_layer: bool,
    requests: &Requests,
    is_layer: bool,
) -> bool {
    if !is_layer {
        return false;
    }
    let display_changed = requests
        .display
        .as_ref()
        .is_some_and(|display| display != current_display);
    let layer_needs_recreate = !supports_set_layer
        && requests
            .wayland_layer
            .is_some_and(|layer| layer != current_layer);
    display_changed || layer_needs_recreate
}

/// Who owns a window-backed overlay's screen position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum PositionOwner {
    /// Positioned by `OverlaySpec`, `OverlayOptions`, or `OverlayHandle` placement requests.
    #[default]
    Managed,
    /// An asynchronous native window drag (Windows, X11) was started; if the OS moves the
    /// window before release, the user owns its position.
    Dragging,
    /// The user moved the overlay by dragging a `.window_drag()` region; preserve its position
    /// across shows, resizes, and pointer following until the app sends a new placement request.
    User,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PositionEvent {
    /// An asynchronous native window drag started (Windows, X11).
    DragStarted,
    /// A synchronous native window drag moved the window (macOS).
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    DragMoved,
    /// The OS reported `WindowEvent::Moved`.
    WindowMoved,
    /// A press ended without moving the window, or a non-drag press arrived.
    LeftReleased,
    /// The app explicitly asked to place or refollow the overlay.
    PlacementRequested,
    /// The native window was destroyed, so a recreated window must be placed fresh.
    WindowReleased,
}

impl PositionOwner {
    #[doc(hidden)] pub fn is_managed(self) -> bool {
        self == Self::Managed
    }

    #[doc(hidden)] pub fn step(&mut self, event: PositionEvent) {
        *self = match (*self, event) {
            (Self::Managed, PositionEvent::DragStarted) => Self::Dragging,
            (state, PositionEvent::DragStarted) => state,
            (_, PositionEvent::DragMoved) => Self::User,
            (Self::Dragging, PositionEvent::WindowMoved) => Self::User,
            (state, PositionEvent::WindowMoved) => state,
            (Self::Dragging, PositionEvent::LeftReleased) => Self::Managed,
            (state, PositionEvent::LeftReleased) => state,
            (_, PositionEvent::PlacementRequested | PositionEvent::WindowReleased) => Self::Managed,
        };
    }

    /// Updates ownership for incoming handle `requests`; returns whether an explicit placement
    /// request reclaimed a user-dragged or in-flight drag position so `sync` must re-place even
    /// when target coordinates match `self.at`.
    #[doc(hidden)] pub fn apply_requests(&mut self, requests: &Requests) -> bool {
        if requests.follow_pointer == Some(true) {
            self.step(PositionEvent::PlacementRequested);
        }
        let explicit = requests.placement.is_some()
            || requests.display.is_some()
            || requests.edge.is_some()
            || requests.margin.is_some()
            || requests.align.is_some();
        let reset = explicit && !self.is_managed();
        if explicit || requests.refollow {
            self.step(PositionEvent::PlacementRequested);
        }
        reset
    }
}

/// An overlay has no window to ask: whatever a step requested of one is dropped. Returns the
/// content's size a commit asked for, when the overlay uses content sizing.
#[doc(hidden)] pub fn drop_window_requests(rt: &mut RuntimeCore) -> Option<(f32, f32)> {
    rt.shell_request = None;
    rt.host.user_close_request = false;
    rt.ignore_minimize("an overlay");
    // Overlays size through `OverlayHandle::resize`, not `Tx::resize_window`.
    rt.host.window_frame = None;
    rt.host.window_opacity = None;
    rt.host.window_size_limits = None;
    rt.host.overlay_fit.take()
}

impl OverlayCore {
    /// The size this turn's requests (`size`, `fit_size`) give the overlay. Compositor-sized
    /// axes (`FullScreen`, `span_edge`) keep `self.at.size`; fitted axes come from content
    /// measurement (`fit_size` or the current `canvas_size`); fixed client axes come from
    /// `OverlayHandle::resize` (`size`).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn requested_size(
        &self,
        rt: &RuntimeCore,
        size: Option<(f32, f32)>,
        fit_size: Option<(f32, f32)>,
    ) -> Option<(f32, f32)> {
        self.requested_size_for(rt, self.compositor_sized_axes(), size, fit_size)
    }

    #[doc(hidden)] pub fn requested_size_for(
        &self,
        rt: &RuntimeCore,
        stretched: wayland_layer::CompositorSizedAxes,
        size: Option<(f32, f32)>,
        fit_size: Option<(f32, f32)>,
    ) -> Option<(f32, f32)> {
        let mode = rt.host.content_sizing;
        let fit_size = (!mode.is_fixed()).then_some(fit_size).flatten();
        if size.is_none() && fit_size.is_none() {
            return None;
        }
        let cur_w = if stretched.width {
            self.at.size.0
        } else {
            self.canvas_size.0
        };
        let cur_h = if stretched.height {
            self.at.size.1
        } else {
            self.canvas_size.1
        };
        let w = if stretched.width {
            cur_w
        } else if mode.fits_width() {
            fit_size.map_or(cur_w, |s| s.0)
        } else {
            size.map_or(cur_w, |s| s.0)
        };
        let h = if stretched.height {
            cur_h
        } else if mode.fits_height() {
            fit_size.map_or(cur_h, |s| s.1)
        } else {
            size.map_or(cur_h, |s| s.1)
        };
        Some((w, h))
    }

    /// Drains any runtime [`Tx::prewarm_shader`] / [`Tx::prewarm_shaders`] requests, merges them
    /// into this overlay's retained prewarm list, and kicks off immediate off-thread compilation
    /// when a live GPU renderer is attached.
    #[doc(hidden)] pub fn apply_prewarm_shaders(&mut self, rt: &mut RuntimeCore) {
        let prewarm = rt.take_prewarm_shaders();
        if prewarm.is_empty() {
            return;
        }
        let changed = rune_render_core::element_shader::merge_prewarm_specs(
            &mut self.prewarm_shaders,
            prewarm.iter().cloned(),
        );
        if let (Some(gpu), Some(renderer)) = (self.gpu.as_ref(), self.renderer.as_mut()) {
            renderer.set_frame_wake(rt.live_wake());
            if changed {
                renderer.set_prewarm_shaders(self.prewarm_shaders.iter().cloned());
            }
            for spec in &prewarm {
                renderer.prewarm_shader(&gpu.device, spec);
            }
            crate::frame::host_step::watch_element_shaders(renderer, gpu, rt);
        }
    }

    /// What a step asked of a window: dropped, except a content-sized overlay takes any
    /// pending content size not already consumed in the same frame by `take_live_fit_resize`.
    /// A hidden overlay records it for its next show; a shown one queues it.
    #[doc(hidden)] pub fn take_window_requests(&mut self, rt: &mut RuntimeCore) {
        crate::platform::reopen::dispatch_app_hide(rt, false);
        self.apply_prewarm_shaders(rt);
        let Some(raw) = drop_window_requests(rt) else {
            return;
        };
        let effective = self.effective_sizing_config();
        if effective.mode.is_fixed() {
            return;
        }
        let stretched = self.compositor_sized_axes();
        let base = (
            if stretched.width {
                self.at.size.0
            } else {
                self.canvas_size.0
            },
            if stretched.height {
                self.at.size.1
            } else {
                self.canvas_size.1
            },
        );
        let scale = self.live_scale().unwrap_or_else(|| rt.window_scale());
        let resolved = super::sizing::resolve_content_size(
            effective,
            self.options.placement,
            base,
            raw,
            self.last_work_area,
            scale,
            self.max_phys_dim(),
        );
        if matches!(self.presence, Presence::Hidden { .. }) {
            self.record_client_size(resolved);
            return;
        }
        self.shared.request(|q| q.fit_size = Some(resolved));
    }

    /// Applies requests from other threads: updates, edge, show and hide. Uses `staged` when
    /// requests were already snapshotted before polling the session lock.
    #[doc(hidden)] pub fn sync_with_requests(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        staged: Option<super::requests::Requests>,
    ) {
        if self.shared.is_closed() {
            self.close_host(app);
            return;
        }
        if self.poll_terminal_gpu_loss(app) {
            self.close_tokens();
            self.close_after_hidden(app);
            self.close_after_presented(app);
            self.close_after_committed(app);
            return;
        }
        self.record_wayland_display(event_loop);
        self.poll_activation_tokens(crate::time::now());
        self.clipboard_due(app);
        if app.popup_answer(&mut self.popup) {
            self.dirty = true;
            self.release_frame_hold();
            if self.frameless() {
                self.advance(app);
            }
        }
        let _ = self.file_dialog_due(app);
        if app.rt().live_pending() || app.rt().text.async_fallbacks_ready() {
            self.dirty = true;
            self.release_frame_hold();
        }
        self.drag_ends_due(app);
        let mut requests = staged.unwrap_or_else(|| {
            std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.shared.requests))
        });
        let new_after_hidden = app.take_after_hidden();
        self.start_tokens(requests.tokens.take(), crate::time::now());
        if let Some(input) = requests.input {
            self.pending_input = Some(input);
        }
        self.apply_input(app.rt());
        if let Some(exclude) = requests.exclude_from_capture {
            self.set_capture_exclusion(exclude);
        }
        if let Some(allow) = requests.xwayland_input {
            self.options.xwayland_input = allow;
        }
        if let Some(inhibit) = requests.inhibit_idle {
            self.options.inhibit_idle = inhibit;
        }
        if let Some(inhibit) = requests.inhibit_shortcuts {
            self.options.inhibit_shortcuts = inhibit;
        }
        let mut suspend_policy_changed = false;
        if let Some(suspend) = requests.suspend_during_file_dialog
            && self.suspend_during_file_dialog != suspend
        {
            self.suspend_during_file_dialog = suspend;
            suspend_policy_changed = true;
        }
        if let Some(area) = requests.outside.clone() {
            self.outside_area = area;
        }
        if let Some(follow) = requests.follow_pointer {
            self.options.follow_pointer = follow;
        }
        let reset_position = self.position_owner.apply_requests(&requests);
        let prev_stretched = self.compositor_sized_axes();
        let options_changed = requests.placement.is_some() || requests.display.is_some();
        let was_shown = self.presence.shown();
        let was_holding_keys = self.key_hold.is_held();
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        let (is_layer, supports_set_layer) = self
            .active_layer()
            .map_or((false, true), |layer| (true, layer.supports_set_layer()));
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        let recreate_layer = should_recreate_layer(
            &self.options.display,
            self.wayland_layer.layer,
            supports_set_layer,
            &requests,
            is_layer,
        );
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        let layer_was_visible = was_shown;
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        if recreate_layer {
            self.hide_fading_inner(app, Duration::ZERO);
        }
        let layer_delta = self.wayland_layer.apply_requests(
            requests.wayland_layer,
            requests.exclusive_zone,
            requests.span_edge,
            requests.span_insets,
        );
        let layer_changed = layer_delta.changed;
        let span_changed = layer_delta.span_changed;
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        if layer_changed && !recreate_layer {
            let config = self.wayland_layer;
            if let Some(layer) = self.active_layer_mut() {
                layer.set_layer_config(config);
            }
        }
        if let Some(placement) = requests.placement {
            self.options.placement = placement;
            #[cfg(all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            ))]
            if crate::window::is_wayland(event_loop) {
                use winit::platform::wayland::MonitorHandleExtWayland;
                use winit::raw_window_handle::HasDisplayHandle;
                let monitor = monitor(event_loop, &self.options.display);
                let area = monitor
                    .as_ref()
                    .map(|m| super::placement::monitor_logical_area(event_loop, m));
                let display_key = event_loop
                    .display_handle()
                    .ok()
                    .and_then(|d| crate::platform::wayland::pointer::display_key(d.as_raw()));
                let fallback_output = monitor.as_ref().map(|m| m.native_id());
                if let Some(layer) = self.active_layer_mut() {
                    let anchor = crate::platform::wayland::pointer::pointer_position_for_output(
                        display_key,
                        layer.output_id().or(fallback_output),
                    );
                    layer.set_pointer_context(area, anchor);
                    layer.set_placement(placement);
                }
            }
        }
        let prev_policy = self.pointer_edge;
        let policy_changed = requests.pointer_edge.is_some_and(|p| p != prev_policy);
        if let Some(policy) = requests.pointer_edge {
            self.pointer_edge = policy;
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
            if policy_changed && let Some(layer) = self.active_layer_mut() { layer.set_pointer_edge(policy); }
        }
        let insets_changed = requests.pointer_insets.is_some_and(|ins| ins != self.options.pointer_insets);
        if let Some(insets) = requests.pointer_insets {
            self.options.pointer_insets = insets;
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
            if insets_changed && let Some(layer) = self.active_layer_mut() { layer.set_pointer_insets(insets); }
        }
        let reposition_policy = (policy_changed || insets_changed)
            && self.position_owner.is_managed()
            && self.options.placement.is_some_and(|p| p.pointer_offset().is_some());
        let policy_bounds_changed = cfg!(target_os = "windows")
            && reposition_policy
            && (prev_policy == crate::PointerEdgePolicy::AllowOverflow || self.pointer_edge == crate::PointerEdgePolicy::AllowOverflow);
        if let Some(display) = requests.display {
            self.options.display = display;
        }
        if options_changed {
            self.last_pointer = None;
        }
        if options_changed || requests.follow_pointer == Some(true) {
            self.clear_pinned_display();
        }
        if requests.follow_pointer.is_some()
            || options_changed
            || policy_changed
            || insets_changed
            || requests.refollow
            || reset_position
        {
            self.sync_native_follow();
        }
        self.apply_wake(app, requests.woken);
        if requests.poll {
            self.apply_poll_wake(app);
        }
        let mut at = self.at;
        at.edge = requests.edge.unwrap_or(at.edge);
        at.margin = requests.margin.unwrap_or(at.margin);
        if let Some((align, inset)) = requests.align {
            (at.align, at.inset) = (align, inset);
        }
        let old_size = self.at.size;
        let next_stretched = wayland_layer::CompositorSizedAxes::for_placement(
            at.edge,
            self.options.placement,
            self.wayland_layer.span_edge,
        );
        let size =
            self.requested_size_for(app.rt(), next_stretched, requests.size, requests.fit_size);
        if let Some(size) = size {
            if !next_stretched.width {
                self.canvas_size.0 = size.0;
            }
            if !next_stretched.height {
                self.canvas_size.1 = size.1;
            }
        }
        at.size = size.unwrap_or(at.size);
        if at != self.at || options_changed || layer_changed || reset_position || reposition_policy {
            self.at = at;
            let newly_stretched = (next_stretched.width && !prev_stretched.width)
                || (next_stretched.height && !prev_stretched.height);
            let sizing_mode_changed = self.sync_runtime_sizing(app.rt_mut());
            let pre_configure_insets_changed = layer_delta.insets_changed
                && next_stretched.any()
                && !self.has_live_wayland_layer_surface();
            if self.sizing_active()
                && (requests.size.is_some()
                    || options_changed
                    || policy_bounds_changed
                    || span_changed
                    || pre_configure_insets_changed
                    || requests.edge.is_some()
                    || sizing_mode_changed)
            {
                self.fit_for_show_with_live(
                    app,
                    Some(event_loop),
                    self.has_live_wayland_layer_surface() && !newly_stretched,
                );
                self.dirty = true;
            } else if sizing_mode_changed {
                self.dirty = true;
            }
            if newly_stretched {
                // Re-resolve newly stretched axes from the output area instead of the stale unstretched size.
                if next_stretched.width && !prev_stretched.width {
                    self.at.size.0 = self.canvas_size.0;
                }
                if next_stretched.height && !prev_stretched.height {
                    self.at.size.1 = self.canvas_size.1;
                }
            }
            if newly_stretched && self.has_live_wayland_layer_surface() {
                if let Some(monitor) = monitor(event_loop, &self.options.display) {
                    let area = super::placement::monitor_logical_area(event_loop, &monitor);
                    let insets = super::wayland_layer::span_insets_for_placement(
                        self.at,
                        self.options.placement,
                        self.wayland_layer.span_insets,
                    );
                    let base = super::wayland_layer::stretched_base_size(
                        next_stretched,
                        self.canvas_size,
                        None,
                        Some(area),
                        insets,
                    );
                    if next_stretched.width {
                        self.at.size.0 = base.0;
                    }
                    if next_stretched.height {
                        self.at.size.1 = base.1;
                    }
                }
            } else {
                self.resolve_size(event_loop);
            }
            if self.at.size != old_size {
                self.resized(app, event_loop);
            } else {
                match self.surface.live_mut().map(|l| &mut l.backing) {
                    Some(Backing::Window(w)) => {
                        let w = w.clone();
                        self.place_window(app.rt_mut(), event_loop, &w);
                        if let Some(gpu) = self.gpu.clone() {
                            self.rescale(app, &gpu, crate::window::backing_scale(&w));
                        }
                    }
                    #[cfg(all(
                        unix,
                        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
                    ))]
                    Some(Backing::Layer(layer)) => layer.place(self.at),
                    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                    Some(Backing::Xwayland(_)) => self.place_xwayland(app, Some(event_loop)),
                    None => {
                        if self.has_pending_layer() {
                            self.resize_pending_layer();
                        }
                        #[cfg(target_os = "windows")]
                        if let Some(w) = self.cpu.as_ref().map(|c| c.window.clone()) {
                            self.place_window(app.rt_mut(), event_loop, &w);
                            self.rescale_cpu(app, crate::window::backing_scale(&w));
                        }
                    }
                }
            }
        }
        if self.options.prewarm && self.shared.availability.load(Ordering::Acquire) == 0 {
            self.prepare(app, event_loop, false);
        }
        if let Some(level) = requests.macos_level {
            self.macos_level = Some(level);
            #[cfg(target_os = "macos")]
            if let Some(panel) = &self.panel {
                panel.set_level(level);
            }
        }
        if let Some(backdrop) = requests.window_backdrop {
            self.window_backdrop = backdrop;
            self.sync_window_backdrop(app.rt_mut(), false);
        }
        self.take_backdrop_request(app.rt_mut());
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        let had_live_layer = self.has_live_wayland_layer_surface() || self.has_pending_layer();
        let will_show = keys::will_be_shown(was_shown, requests.visibility);
        self.key_hold = keys::next_key_hold(
            was_holding_keys,
            will_show,
            self.options.keys,
            requests.keys,
        );
        match requests.visibility {
            Some(Visibility::Show(fade)) => self.show_or_suspend(app, event_loop, fade),
            Some(Visibility::Hide(fade)) => self.hide_fading(app, fade),
            None => {
                if suspend_policy_changed {
                    self.on_suspend_policy_changed(app, event_loop);
                }
            }
        }
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        if recreate_layer && self.surface.live().is_none() && !self.has_pending_layer() {
            if layer_was_visible && !matches!(requests.visibility, Some(Visibility::Hide(_))) {
                self.show_or_suspend(app, event_loop, Duration::ZERO);
            } else if self.options.prewarm {
                self.prepare(app, event_loop, false);
            }
        }
        if !self.presence.shown() {
            self.key_hold.step(keys::KeyHoldEvent::Release);
        }
        if new_after_hidden {
            self.after_hidden_queued(app);
        }
        if app.take_after_presented() && self.presence.drawing() {
            self.dirty = true;
            self.release_frame_hold();
        }
        if requests.refollow && self.presence.shown() {
            if let Some(point) = super::placement::sample_pointer(event_loop) {
                self.refollow(app, event_loop, point);
                #[cfg(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
                if self
                    .options
                    .placement
                    .is_some_and(OverlayPlacement::is_follow_pointer)
                {
                    self.reposition_at_pointer(app, event_loop, point);
                }
            }
            #[cfg(target_os = "macos")]
            if self
                .options
                .placement
                .is_some_and(OverlayPlacement::is_follow_pointer)
                && let Some(panel) = &self.panel
            {
                panel.place_sized(self.at, &self.options, self.sizing.mode, self.pointer_edge);
                self.sync_live_origin(app.rt_mut());
            }
        }
        self.apply_input(app.rt());
        self.drain_injected_pointers(app);
        let _ = self.take_shell_close(app);
        self.sync_after_committed(app);
        if self.frameless()
            && !self.dialog_suspend.is_suspended()
            && (app.rt().has_input_waiting() || app.rt().drag_ends_pending())
        {
            self.advance(app);
        }
        self.open_file_dialog(app);
        if self.presence.shown() {
            #[cfg(target_os = "macos")]
            if let Some(panel) = &self.panel {
                crate::sync::lock_unpoisoned(&self.shared.native)
                    .1
                    .global_pointer = panel.global_pointer();
            }
            #[cfg(target_os = "windows")]
            if let Some(native) = &self.native {
                crate::sync::lock_unpoisoned(&self.shared.native)
                    .1
                    .global_pointer = native.global_pointer();
            }
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            if let Some(x11) = &self.x11 {
                crate::sync::lock_unpoisoned(&self.shared.native)
                    .1
                    .global_pointer = x11.global_pointer();
            }
        }
        #[cfg(target_os = "macos")]
        if requests.keys == Some(KeyRequest::Take)
            && self.presence.shown()
            && self.options.keys.takes_keys()
            && let Some(panel) = &self.panel
        {
            panel.request_keys();
        }
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        if requests.outside.is_some() && had_live_layer && !recreate_layer && self.presence.shown()
        {
            self.sync_layer_outside();
        }
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        if let Some(inhibit) = requests.inhibit_idle
            && had_live_layer
            && !recreate_layer
            && let Some(layer) = self.active_layer_mut()
        {
            let supported = layer.set_inhibit_idle(inhibit);
            crate::sync::lock_unpoisoned(&self.shared.native)
                .1
                .idle_inhibit = if supported {
                OverlaySupport::Supported
            } else {
                OverlaySupport::Unsupported
            };
        }
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        if let Some(inhibit) = requests.inhibit_shortcuts
            && had_live_layer
            && !recreate_layer
            && let Some(layer) = self.active_layer_mut()
        {
            let supported = layer.set_inhibit_shortcuts(inhibit);
            crate::sync::lock_unpoisoned(&self.shared.native)
                .1
                .shortcuts_inhibit = if supported {
                OverlaySupport::Supported
            } else {
                OverlaySupport::Unsupported
            };
        }
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        if let Some(req) = keys::should_apply_layer_key_request(
            had_live_layer,
            requests.keys,
            self.presence.shown(),
            self.options.keys,
        ) {
            let will_commit = matches!(
                self.surface.live(),
                Some(Live { backing: Backing::Layer(layer), .. })
                    if layer.will_commit_key_request(req == KeyRequest::Take)
            );
            if will_commit {
                self.rearm_wayland_presentation_before_layer_commit();
            }
            let focus = self.active_layer_mut().and_then(|layer| match req {
                KeyRequest::Take => layer.request_keys().then_some(true),
                KeyRequest::Release => layer.release_keys().then_some(false),
            });
            if let Some(focused) = focus {
                self.surface_input(app, crate::platform::layer_shell::Input::Focus(focused));
            }
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if requests.keys == Some(KeyRequest::Take)
            && self.presence.shown()
            && self.options.keys.takes_keys()
            && let Some(x11) = &self.x11
        {
            x11.request_keys();
        }
        #[cfg(target_os = "windows")]
        if requests.keys == Some(KeyRequest::Take)
            && self.presence.shown()
            && self.options.keys.takes_keys()
            && let Some(native) = &self.native
        {
            native.request_keys();
        }
    }
}
