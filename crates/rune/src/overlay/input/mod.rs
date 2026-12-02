//! An overlay's input requests from other threads, the size they ask for, and the position
//! ownership and layer recreation they decide.

use super::*;
use crate::window::DriverBridge;

mod hold;
mod native;
mod wake;

/// Whether a live Wayland layer-shell surface must be destroyed and recreated for `requests`.
/// `zwlr_layer_surface_v1` fixes its `wl_output` at creation, so only changing the target
/// display requires a new surface; placement changes (size, anchors, margins) update in place.
#[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
pub(in crate::overlay) fn should_recreate_layer(current_display: &DisplayTarget, requests: &Requests, is_layer: bool) -> bool {
    is_layer && requests.display.as_ref().is_some_and(|display| display != current_display)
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

impl OverlayCore {
    /// The size this turn's requests (`size`, `fit_size`) give the overlay. Fitted axes come
    /// from content measurement (`fit_size` or the current `canvas_size`); fixed axes come
    /// from `OverlayHandle::resize` (`size`).
    pub(in crate::overlay) fn requested_size(&self, rt: &RuntimeCore, size: Option<(f32, f32)>, fit_size: Option<(f32, f32)>) -> Option<(f32, f32)> {
        let mode = rt.host.content_sizing;
        if mode.is_fixed() { return size; }
        if size.is_none() && fit_size.is_none() { return None; }
        let w = if mode.fits_width() {
            fit_size.map_or(self.canvas_size.0, |s| s.0)
        } else {
            size.map_or(self.canvas_size.0, |s| s.0)
        };
        let h = if mode.fits_height() {
            fit_size.map_or(self.canvas_size.1, |s| s.1)
        } else {
            size.map_or(self.canvas_size.1, |s| s.1)
        };
        Some((w, h))
    }

    /// What a step asked of a window: dropped, except a content-sized overlay takes any
    /// pending content size not already consumed in the same frame by `take_live_fit_resize`.
    /// A hidden overlay records it for its next show; a shown one queues it.
    pub(in crate::overlay) fn take_window_requests(&mut self, rt: &mut RuntimeCore) {
        let Some(raw) = drop_window_requests(rt) else { return };
        if !self.sizing_active() { return; }
        let scale = self.live_scale().unwrap_or_else(|| rt.window_scale());
        let resolved = super::sizing::resolve_content_size(
            self.sizing,
            self.options.placement,
            self.canvas_size,
            raw,
            self.last_work_area,
            scale,
            self.max_phys_dim(),
        );
        if matches!(self.presence, Presence::Hidden { .. }) {
            self.canvas_size = resolved;
            return;
        }
        self.shared.request(|q| q.fit_size = Some(resolved));
    }

    /// Applies requests from other threads: updates, edge, show and hide.
    pub(in crate::overlay) fn sync(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop) {
        if self.shared.is_closed() {
            self.close_host(app);
            return;
        }
        if self.poll_terminal_gpu_loss(app) {
            self.close_tokens();
            self.close_after_hidden(app);
            return;
        }
        self.record_wayland_display(event_loop);
        self.poll_activation_tokens(crate::time::now());
        self.clipboard_due(app);
        if app.popup_answer(&mut self.popup) {
            self.dirty = true;
            self.release_frame_hold();
            if self.frameless() { self.advance(app); }
        }
        if app.rt().live_pending() || app.rt().text.async_fallbacks_ready() {
            self.dirty = true;
            self.release_frame_hold();
        }
        self.drag_ends_due(app);
        let mut requests = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.shared.requests));
        let new_after_hidden = app.take_after_hidden();
        self.start_tokens(requests.tokens.take(), crate::time::now());
        if let Some(input) = requests.input { self.pending_input = Some(input); }
        self.apply_input(app.rt());
        if let Some(exclude) = requests.exclude_from_capture { self.set_capture_exclusion(exclude); }
        if let Some(allow) = requests.xwayland_input { self.options.xwayland_input = allow; }
        if let Some(inhibit) = requests.inhibit_idle { self.options.inhibit_idle = inhibit; }
        if let Some(area) = requests.outside.clone() { self.outside_area = area; }
        if let Some(follow) = requests.follow_pointer {
            self.options.follow_pointer = follow;
            #[cfg(target_os = "macos")]
            if let Some(panel) = &self.panel { panel.set_follow_pointer(follow); }
            #[cfg(target_os = "windows")]
            if let Some(native) = &mut self.native { native.set_follow_pointer(follow); }
            #[cfg(x11)]
            if let Some(x11) = &self.x11 { x11.set_follow_pointer(follow); }
        }
        let reset_position = self.position_owner.apply_requests(&requests);
        let options_changed = requests.placement.is_some() || requests.display.is_some();
        let was_shown = self.presence.shown();
        let was_holding_keys = self.key_hold.is_held();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let recreate_layer = should_recreate_layer(
            &self.options.display,
            &requests,
            matches!(self.surface.live().map(|l| &l.backing), Some(Backing::Layer(_))) || self.has_pending_layer(),
        );
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let layer_was_visible = was_shown;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if recreate_layer { self.hide(app); }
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
                if let Some(Live { backing: Backing::Layer(layer), .. }) = self.surface.live_mut() {
                    let anchor = crate::platform::wayland::pointer::pointer_position_for_output(
                        display_key,
                        layer.output_id().or(fallback_output),
                    );
                    layer.set_pointer_context(area, anchor);
                    layer.set_placement(placement);
                } else if let Some(layer) = self.pending_layer.layer_mut() {
                    let anchor = crate::platform::wayland::pointer::pointer_position_for_output(
                        display_key,
                        layer.output_id().or(fallback_output),
                    );
                    layer.set_pointer_context(area, anchor);
                    layer.set_placement(placement);
                }
            }
        }
        if let Some(display) = requests.display { self.options.display = display; }
        self.apply_wake(app, requests.woken);
        let mut at = self.at;
        at.edge = requests.edge.unwrap_or(at.edge);
        at.margin = requests.margin.unwrap_or(at.margin);
        if let Some((align, inset)) = requests.align {
            (at.align, at.inset) = (align, inset);
        }
        let old_size = self.at.size;
        let size = self.requested_size(app.rt(), requests.size, requests.fit_size);
        if let Some(size) = size { self.canvas_size = size; }
        at.size = size.unwrap_or(at.size);
        if at != self.at || options_changed || reset_position {
            self.at = at;
            if self.sizing_active() && (requests.size.is_some() || options_changed) {
                self.fit_for_show_in(app, Some(event_loop));
                self.dirty = true;
            }
            self.resolve_size(event_loop);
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
        if let Some(level) = requests.macos_level {
            self.macos_level = Some(level);
            #[cfg(target_os = "macos")]
            if let Some(panel) = &self.panel { panel.set_level(level); }
        }
        if let Some(backdrop) = requests.window_backdrop {
            self.window_backdrop = backdrop;
            self.sync_window_backdrop(app.rt_mut(), false);
        }
        if let Some(backdrop) = app.rt_mut().host.window_backdrop_request.take() {
            self.window_backdrop = backdrop;
            self.sync_window_backdrop(app.rt_mut(), false);
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let had_live_layer = matches!(self.surface.live().map(|l| &l.backing), Some(Backing::Layer(_))) || self.has_pending_layer();
        let will_show = keys::will_be_shown(was_shown, requests.visibility);
        self.key_hold = keys::next_key_hold(was_holding_keys, will_show, self.options.keys, requests.keys);
        match requests.visibility {
            Some(Visibility::Show(fade)) => self.show_fading(app, event_loop, fade),
            Some(Visibility::Hide(fade)) => self.hide_fading(app, fade),
            None => {}
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if recreate_layer && self.surface.live().is_none() && !self.has_pending_layer() {
            if layer_was_visible && !matches!(requests.visibility, Some(Visibility::Hide(_))) { self.show_fading(app, event_loop, Duration::ZERO); }
            else if self.options.prewarm { self.prepare(app, event_loop, false); }
        }
        if !self.presence.shown() {
            self.key_hold.step(keys::KeyHoldEvent::Release);
        }
        if new_after_hidden {
            self.after_hidden_queued(app);
        }
        if requests.refollow && self.presence.shown() && let Some(point) = Self::sample_pointer(event_loop) {
            self.refollow(app, event_loop, point);
        }
        self.apply_input(app.rt());
        self.drain_injected_pointers(app);
        if self.frameless() && (app.rt().has_input_waiting() || app.rt().drag_ends_pending()) { self.advance(app); }
        if self.presence.shown() {
            #[cfg(target_os = "macos")]
            if let Some(panel) = &self.panel { crate::sync::lock_unpoisoned(&self.shared.native).1.global_pointer = panel.global_pointer(); }
            #[cfg(target_os = "windows")]
            if let Some(native) = &self.native { crate::sync::lock_unpoisoned(&self.shared.native).1.global_pointer = native.global_pointer(); }
            #[cfg(x11)]
            if let Some(x11) = &self.x11 { crate::sync::lock_unpoisoned(&self.shared.native).1.global_pointer = x11.global_pointer(); }
        }
        #[cfg(target_os = "macos")]
        if requests.keys == Some(KeyRequest::Take) && self.presence.shown() && self.options.keys.takes_keys()
            && let Some(panel) = &self.panel { panel.request_keys(); }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if requests.outside.is_some() && had_live_layer && !recreate_layer && self.presence.shown() {
            self.sync_layer_outside();
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(inhibit) = requests.inhibit_idle && had_live_layer && !recreate_layer {
            let layer = match self.surface.live_mut() {
                Some(Live { backing: Backing::Layer(layer), .. }) => Some(layer),
                _ => self.pending_layer.layer_mut(),
            };
            if let Some(layer) = layer {
                let supported = layer.set_inhibit_idle(inhibit);
                crate::sync::lock_unpoisoned(&self.shared.native).1.idle_inhibit = if supported {
                    OverlaySupport::Supported
                } else {
                    OverlaySupport::Unsupported
                };
            }
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(req) = keys::should_apply_layer_key_request(had_live_layer, requests.keys, self.presence.shown(), self.options.keys) {
            let layer = match self.surface.live_mut() {
                Some(Live { backing: Backing::Layer(layer), .. }) => Some(layer),
                _ => self.pending_layer.layer_mut(),
            };
            let focus = layer.and_then(|layer| match req {
                KeyRequest::Take => layer.request_keys().then_some(true),
                KeyRequest::Release => layer.release_keys().then_some(false),
            });
            if let Some(focused) = focus {
                self.surface_input(app, crate::platform::layer_shell::Input::Focus(focused));
            }
        }
        #[cfg(x11)]
        if requests.keys == Some(KeyRequest::Take) && self.presence.shown() && self.options.keys.takes_keys()
            && let Some(x11) = &self.x11 { x11.request_keys(); }
        #[cfg(target_os = "windows")]
        if requests.keys == Some(KeyRequest::Take) && self.presence.shown() && self.options.keys.takes_keys()
            && let Some(native) = &self.native { native.request_keys(); }
    }
}

#[cfg(test)]
#[path = "../input_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "../hold_tests.rs"]
mod hold_tests;
