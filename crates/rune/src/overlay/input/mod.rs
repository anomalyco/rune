//! An overlay's input requests from other threads, the size they ask for, and the position
//! ownership and layer recreation they decide.

use super::*;
use crate::window::DriverBridge;

mod hold;
mod native;
mod wake;

/// Whether a live Wayland layer-shell surface must be destroyed and recreated for `requests`.
/// `zwlr_layer_surface_v1` fixes its `wl_output` at creation, and protocol v1 lacks `set_layer`,
/// so changing the target display—or changing `WaylandLayer` on a v1 compositor—requires a new
/// surface; placement, anchors, margins, exclusive zone, and v2+ layer changes update in place.
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub(in crate::overlay) fn should_recreate_layer(
    current_display: &DisplayTarget,
    current_layer: crate::WaylandLayer,
    supports_set_layer: bool,
    requests: &Requests,
    is_layer: bool,
) -> bool {
    if !is_layer {
        return false;
    }
    let display_changed = requests.display.as_ref().is_some_and(|display| display != current_display);
    let layer_needs_recreate = !supports_set_layer
        && requests.wayland_layer.is_some_and(|layer| layer != current_layer);
    display_changed || layer_needs_recreate
}

/// Who owns a window-backed overlay's screen position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PositionOwner {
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
pub(super) enum PositionEvent {
    /// An asynchronous native window drag started (Windows, X11).
    DragStarted,
    /// A synchronous native window drag moved the window (macOS).
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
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
    pub(in crate::overlay) fn is_managed(self) -> bool { self == Self::Managed }

    pub(in crate::overlay) fn step(&mut self, event: PositionEvent) {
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
    pub(in crate::overlay) fn apply_requests(&mut self, requests: &Requests) -> bool {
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
pub(in crate::overlay) fn drop_window_requests(rt: &mut RuntimeCore) -> Option<(f32, f32)> {
    rt.shell_request = None;
    rt.host.user_close_request = false;
    rt.ignore_minimize("an overlay");
    // Overlays size through `OverlayHandle::resize`, not `Tx::resize_window`.
    rt.host.window_frame = None;
    rt.host.window_size_limits = None;
    rt.host.overlay_fit.take()
}

/// What the request drain learned before it changed anything, so the phases that follow can
/// re-place, re-show and re-apply without recomputing it.
#[derive(Clone, Copy)]
struct RequestEffects {
    reset_position: bool,
    prev_stretched: wayland_layer::CompositorSizedAxes,
    options_changed: bool,
    layer_changed: bool,
    span_changed: bool,
    was_shown: bool,
    was_holding_keys: bool,
    /// Whether the layer must be recreated before this turn applies (always false where
    /// layer-shell doesn't exist).
    #[cfg_attr(
        not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
        allow(dead_code)
    )]
    recreate_layer: bool,
}

impl OverlayCore {
    /// The size this turn's requests (`size`, `fit_size`) give the overlay. Compositor-sized
    /// axes (`FullScreen`, `span_edge`) keep `self.at.size`; fitted axes come from content
    /// measurement (`fit_size` or the current `canvas_size`); fixed client axes come from
    /// `OverlayHandle::resize` (`size`).
    #[cfg(test)]
    pub(in crate::overlay) fn requested_size(&self, rt: &RuntimeCore, size: Option<(f32, f32)>, fit_size: Option<(f32, f32)>) -> Option<(f32, f32)> {
        self.requested_size_for(rt, self.compositor_sized_axes(), size, fit_size)
    }

    pub(in crate::overlay) fn requested_size_for(
        &self,
        rt: &RuntimeCore,
        stretched: wayland_layer::CompositorSizedAxes,
        size: Option<(f32, f32)>,
        fit_size: Option<(f32, f32)>,
    ) -> Option<(f32, f32)> {
        let mode = rt.host.content_sizing;
        let fit_size = (!mode.is_fixed()).then_some(fit_size).flatten();
        if size.is_none() && fit_size.is_none() { return None; }
        let cur_w = if stretched.width { self.at.size.0 } else { self.canvas_size.0 };
        let cur_h = if stretched.height { self.at.size.1 } else { self.canvas_size.1 };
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

    /// What a step asked of a window: dropped, except a content-sized overlay takes any
    /// pending content size not already consumed in the same frame by `take_live_fit_resize`.
    /// A hidden overlay records it for its next show; a shown one queues it.
    /// Applies a backdrop the runtime queued from another thread, then clears the request.
    pub(in crate::overlay) fn take_window_backdrop(&mut self, rt: &mut RuntimeCore) {
        if let Some(backdrop) = rt.host.window_backdrop_request.take() {
            self.window_backdrop = backdrop;
            self.sync_window_backdrop(rt, false);
        }
    }

    pub(in crate::overlay) fn take_window_requests(&mut self, rt: &mut RuntimeCore) {
        self.take_window_backdrop(rt);
        let Some(raw) = drop_window_requests(rt) else { return };
        let effective = self.effective_sizing_config();
        if effective.mode.is_fixed() { return; }
        let stretched = self.compositor_sized_axes();
        let base = (
            if stretched.width { self.at.size.0 } else { self.canvas_size.0 },
            if stretched.height { self.at.size.1 } else { self.canvas_size.1 },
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
    pub(in crate::overlay) fn sync_with_requests(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        staged: Option<super::requests::Requests>,
    ) {
        if !self.sync_requests_prelude(app, event_loop) {
            return;
        }
        let mut requests = staged.unwrap_or_else(|| {
            std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.shared.requests))
        });
        let new_after_hidden = app.take_after_hidden();
        let effects = self.apply_request_options(app, event_loop, &mut requests);
        self.apply_request_geometry(app, event_loop, &requests, &effects);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let had_live_layer = self.layer().is_some();
        self.apply_request_appearance(app, &requests);
        self.apply_request_visibility(app, event_loop, &requests, &effects, new_after_hidden);
        self.apply_input(app.rt());
        self.drain_injected_pointers(app);
        if self.frameless() && (app.rt().has_input_waiting() || app.rt().drag_ends_pending()) { self.advance(app); }
        self.apply_request_pointer(&requests);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.apply_request_layer_capabilities(app, &requests, had_live_layer, effects.recreate_layer);
    }

    /// Applies the request fields that only change settings, and reports what the phases that
    /// follow must do: recreate a layer, re-place the surface, re-show the overlay.
    fn apply_request_options(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        requests: &mut super::requests::Requests,
    ) -> RequestEffects {
        self.start_tokens(requests.tokens.take(), crate::time::now());
        if let Some(input) = requests.input { self.pending_input = Some(input); }
        self.apply_input(app.rt());
        if let Some(exclude) = requests.exclude_from_capture { self.set_capture_exclusion(exclude); }
        if let Some(allow) = requests.xwayland_input { self.options.xwayland_input = allow; }
        if let Some(inhibit) = requests.inhibit_idle { self.options.inhibit_idle = inhibit; }
        if let Some(inhibit) = requests.inhibit_shortcuts { self.options.inhibit_shortcuts = inhibit; }
        if let Some(area) = requests.outside.clone() { self.outside_area = area; }
        if let Some(follow) = requests.follow_pointer {
            self.options.follow_pointer = follow;
            self.set_native_follow_pointer(follow);
        }
        let reset_position = self.position_owner.apply_requests(requests);
        let prev_stretched = self.compositor_sized_axes();
        let options_changed = requests.placement.is_some() || requests.display.is_some();
        let was_shown = self.presence.shown();
        let was_holding_keys = self.key_hold.is_held();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let recreate_layer = {
            let (is_layer, supports_set_layer) = self
                .layer()
                .map_or((false, true), |layer| (true, layer.supports_set_layer()));
            should_recreate_layer(
                &self.options.display,
                self.wayland_layer.layer,
                supports_set_layer,
                requests,
                is_layer,
            )
        };
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let recreate_layer = false;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if recreate_layer { self.hide(app); }
        let mut layer_changed = false;
        let mut span_changed = false;
        if let Some(layer) = requests.wayland_layer && layer != self.wayland_layer.layer {
            self.wayland_layer.layer = layer;
            layer_changed = true;
        }
        if let Some(zone) = requests.exclusive_zone && zone != self.wayland_layer.exclusive_zone {
            self.wayland_layer.exclusive_zone = zone;
            layer_changed = true;
        }
        if let Some(span) = requests.span_edge && span != self.wayland_layer.span_edge {
            self.wayland_layer.span_edge = span;
            layer_changed = true;
            span_changed = true;
        }
        self.apply_placement_request(event_loop, requests, layer_changed, recreate_layer);
        self.apply_wake(app, requests.woken);
        RequestEffects {
            reset_position,
            prev_stretched,
            options_changed,
            layer_changed,
            span_changed,
            was_shown,
            was_holding_keys,
            recreate_layer,
        }
    }

    /// Re-places the surface for the size, edge or display the requests named, and readies a
    /// prewarming overlay at the new size.
    fn apply_request_geometry(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        requests: &super::requests::Requests,
        effects: &RequestEffects,
    ) {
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
        let size = self.requested_size_for(app.rt(), next_stretched, requests.size, requests.fit_size);
        if let Some(size) = size {
            if !next_stretched.width { self.canvas_size.0 = size.0; }
            if !next_stretched.height { self.canvas_size.1 = size.1; }
        }
        at.size = size.unwrap_or(at.size);
        if at != self.at || effects.options_changed || effects.layer_changed || effects.reset_position {
            self.at = at;
            let newly_stretched = (next_stretched.width && !effects.prev_stretched.width)
                || (next_stretched.height && !effects.prev_stretched.height);
            let sizing_mode_changed = self.sync_runtime_sizing(app.rt_mut());
            if self.sizing_active() && (requests.size.is_some() || effects.options_changed || effects.span_changed || requests.edge.is_some() || sizing_mode_changed) {
                self.fit_for_show_with_live(app, Some(event_loop), self.has_live_wayland_layer_surface() && !newly_stretched);
                self.dirty = true;
            } else if sizing_mode_changed {
                self.dirty = true;
            }
            if newly_stretched {
                // Re-resolve newly stretched axes from the output area instead of the stale unstretched size.
                if next_stretched.width && !effects.prev_stretched.width { self.at.size.0 = self.canvas_size.0; }
                if next_stretched.height && !effects.prev_stretched.height { self.at.size.1 = self.canvas_size.1; }
            }
            if newly_stretched && self.has_live_wayland_layer_surface() {
                if let Some(monitor) = monitor(event_loop, &self.options.display) {
                    let area = super::placement::monitor_logical_area(event_loop, &monitor);
                    let inset = super::wayland_layer::inset_for_placement(self.at, self.options.placement);
                    let base = super::wayland_layer::stretched_base_size(next_stretched, self.canvas_size, None, Some(area), inset);
                    if next_stretched.width { self.at.size.0 = base.0; }
                    if next_stretched.height { self.at.size.1 = base.1; }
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
                        if let Some(gpu) = self.gpu.clone() { self.rescale(app, &gpu, crate::window::backing_scale(&w)); }
                    }
                    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                    Some(Backing::Layer(layer)) => {
                        layer.place(self.at);
                        layer.commit();
                    }
                    #[cfg(x11)]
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
        if self.options.prewarm && self.shared.availability.load(Ordering::Acquire) == 0 { self.prepare(app, event_loop, false); }
    }

    /// Applies the requests that only change how the native window sits: its macOS level and its
    /// system backdrop.
    fn apply_request_appearance(&mut self, app: &mut dyn OverlayApp, requests: &super::requests::Requests) {
        if let Some(level) = requests.macos_level {
            self.macos_level = Some(level);
            self.set_native_level(level);
        }
        if let Some(backdrop) = requests.window_backdrop {
            self.window_backdrop = backdrop;
            self.sync_window_backdrop(app.rt_mut(), false);
        }
        self.take_window_backdrop(app.rt_mut());
    }

    /// Shows, hides or re-shows the overlay the requests named, and finishes the turn's lifecycle
    /// work (held keys, deferred callbacks, a pending subtree capture).
    fn apply_request_visibility(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        requests: &super::requests::Requests,
        effects: &RequestEffects,
        new_after_hidden: bool,
    ) {
        let will_show = keys::will_be_shown(effects.was_shown, requests.visibility);
        self.key_hold = keys::next_key_hold(effects.was_holding_keys, will_show, self.options.keys, requests.keys);
        match requests.visibility {
            Some(Visibility::Show(fade)) => self.show_fading(app, event_loop, fade),
            Some(Visibility::Hide(fade)) => self.hide_fading(app, fade),
            None => {}
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if effects.recreate_layer && self.surface.live().is_none() && !self.has_pending_layer() {
            if effects.was_shown && !matches!(requests.visibility, Some(Visibility::Hide(_))) { self.show_fading(app, event_loop, Duration::ZERO); }
            else if self.options.prewarm { self.prepare(app, event_loop, false); }
        }
        if !self.presence.shown() {
            self.key_hold.step(keys::KeyHoldEvent::Release);
        }
        if new_after_hidden {
            self.after_hidden_queued(app);
        }
        if app.take_after_presented() && self.presence.drawing() {
            self.mark_dirty();
        }
        if requests.refollow && self.presence.shown() && let Some(point) = Self::sample_pointer(event_loop) {
            self.refollow(app, event_loop, point);
        }
    }

    /// Publishes the pointer for the outside-area hit test and re-takes the keys when the
    /// requests asked for them.
    fn apply_request_pointer(&mut self, requests: &super::requests::Requests) {
        if self.presence.shown() {
            self.publish_native_pointer();
        }
        if requests.keys == Some(KeyRequest::Take) && self.presence.shown() && self.options.keys.takes_keys() {
            self.request_native_keys();
        }
    }

    /// Post-show native and Wayland layer capabilities: the outside area, idle and shortcut
    /// inhibition, and key focus on the live or pending layer surface.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn apply_request_layer_capabilities(
        &mut self,
        app: &mut dyn OverlayApp,
        requests: &super::requests::Requests,
        had_live_layer: bool,
        recreate_layer: bool,
    ) {
        if requests.outside.is_some() && had_live_layer && !recreate_layer && self.presence.shown() {
            self.sync_layer_outside();
        }
        if let Some(inhibit) = requests.inhibit_idle && had_live_layer && !recreate_layer {
            if let Some(layer) = self.layer_mut() {
                let supported = layer.set_inhibit_idle(inhibit);
                crate::sync::lock_unpoisoned(&self.shared.native).1.idle_inhibit = if supported {
                    OverlaySupport::Supported
                } else {
                    OverlaySupport::Unsupported
                };
            }
        }
        if let Some(inhibit) = requests.inhibit_shortcuts && had_live_layer && !recreate_layer {
            if let Some(layer) = self.layer_mut() {
                let supported = layer.set_inhibit_shortcuts(inhibit);
                crate::sync::lock_unpoisoned(&self.shared.native).1.shortcuts_inhibit = if supported {
                    OverlaySupport::Supported
                } else {
                    OverlaySupport::Unsupported
                };
            }
        }
        if let Some(req) = keys::should_apply_layer_key_request(had_live_layer, requests.keys, self.presence.shown(), self.options.keys) {
            let focus = self.layer_mut().and_then(|layer| match req {
                KeyRequest::Take => layer.request_keys().then_some(true),
                KeyRequest::Release => layer.release_keys().then_some(false),
            });
            if let Some(focused) = focus {
                self.surface_input(app, crate::platform::layer_shell::Input::Focus(focused));
            }
        }
    }

    /// Everything a request drain does before it looks at the requests themselves: a closed
    /// overlay, a terminal GPU loss, activation tokens, clipboard work, a popup answer, live
    /// pending work, and drag ends. False when this turn is already over.
    fn sync_requests_prelude(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop) -> bool {
        if self.shared.is_closed() {
            self.close_host(app);
            return false;
        }
        if self.poll_terminal_gpu_loss(app) {
            self.close_tokens();
            self.close_after_hidden(app);
            self.close_after_presented(app);
            return false;
        }
        self.record_wayland_display(event_loop);
        self.poll_activation_tokens(crate::time::now());
        self.clipboard_due(app);
        if app.popup_answer(&mut self.popup) {
            self.mark_dirty();
            if self.frameless() { self.advance(app); }
        }
        if app.rt().live_pending() || app.rt().text.async_fallbacks_ready() {
            self.mark_dirty();
        }
        self.drag_ends_due(app);
        true
    }

    /// An explicit placement or display request: a Wayland layer's config updated in place
    /// (unless the layer must be recreated), plus the pointer context its placement uses.
    fn apply_placement_request(
        &mut self,
        event_loop: &ActiveEventLoop,
        requests: &Requests,
        layer_changed: bool,
        recreate_layer: bool,
    ) {
        let _ = (event_loop, layer_changed, recreate_layer);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let layer_config = self.wayland_layer;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if layer_changed && !recreate_layer {
            if let Some(layer) = self.layer_mut() {
                layer.set_layer_config(layer_config);
            }
        }
        if let Some(placement) = requests.placement {
            self.options.placement = placement;
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if crate::window::is_wayland(event_loop) {
                use winit::platform::wayland::MonitorHandleExtWayland;
                use winit::raw_window_handle::HasDisplayHandle;
                let monitor = monitor(event_loop, &self.options.display);
                let area = monitor.as_ref().map(|m| super::placement::monitor_logical_area(event_loop, m));
                let display_key = event_loop
                    .display_handle()
                    .ok()
                    .and_then(|d| crate::platform::wayland::pointer::display_key(d.as_raw()));
                let fallback_output = monitor.as_ref().map(|m| m.native_id());
                if let Some(layer) = self.layer_mut() {
                    let anchor = crate::platform::wayland::pointer::pointer_position_for_output(
                        display_key,
                        layer.output_id().or(fallback_output),
                    );
                    layer.set_pointer_context(area, anchor);
                    layer.set_placement(placement);
                }
            }
        }
        if let Some(display) = requests.display.clone() { self.options.display = display; }
    }
}

#[cfg(test)]
#[path = "../input_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "../hold_tests.rs"]
mod hold_tests;
