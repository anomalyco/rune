//! An overlay's frame on its surface: whether one is due, the acquire, the step and the draw,
//! and the occlusion and pacing that decide when the next comes.

use super::*;
use crate::window::DriverBridge;
use crate::frame::host_step;

#[cfg(any(target_os = "windows", test))]
mod damage;
mod present;
#[doc(hidden)] pub mod warm;
mod work;

#[cfg(target_os = "windows")]
pub(crate) use damage::{
    set_dx12_overlay_present_rects, should_set_windows_overlay_present_rects,
    windows_overlay_retained_damage_policy,
};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use present::{CoveredCommitGate, covered_commit_gate};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use work::overlay_requires_whole_frame;
#[cfg(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
#[doc(hidden)] pub use present::present_mode_commits_without_frame_callback;

#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
use warm::{deliver_layer_ime, sync_layer_ime};
#[cfg(any(test, feature = "test-hooks"))]
use warm::layer_resize_scale;

#[doc(hidden)] pub struct PreparedOverlayFrame {
    encoder: rune_gpu::CommandEncoder,
    #[doc(hidden)] pub view: rune_gpu::TextureView,
    #[doc(hidden)] pub frame: rune_gpu::SurfaceTexture,
    target_format: rune_gpu::TextureFormat,
    #[doc(hidden)] pub size: (u32, u32),
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    present_input: Option<crate::window::damage::PresentInput>,
    #[cfg(target_os = "windows")]
    part: Option<crate::window::damage::RectList<[i32; 4]>>,
    #[cfg(target_os = "windows")]
    present_rect: Option<crate::window::damage::RectList<[i32; 4]>>,
    capture: Option<crate::frame::capture::GpuCaptureBatch>,
}

#[doc(hidden)] pub struct OverlayFrame<'a> {
    #[doc(hidden)] pub core: &'a mut OverlayCore,
    #[doc(hidden)] pub app: &'a mut dyn OverlayApp,
    event_loop: Option<&'a ActiveEventLoop>,
    #[doc(hidden)] pub prewarm: bool,
    read_occlusion: bool,
    paced: bool,
    content_resized: bool,
    pending_content_size: Option<(f32, f32)>,
    #[cfg(target_os = "macos")]
    target: Option<Instant>,
    #[cfg(any(target_os = "macos", all(target_os = "windows", feature = "windows-system-material")))]
    materials_checked: bool,
    /// This frame draws presuming the panel on screen (`OverlayCore::prime`).
    #[cfg(target_os = "macos")]
    presume: bool,
    /// Whether this frame required drawable `COPY_SRC` (captured before `take_frame_captures`).
    #[cfg(target_os = "macos")]
    used_copy_src: bool,
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    covered_commit_bypass: bool,
    only_loops: bool,
    looped: Option<Vec<u32>>,
    #[doc(hidden)] pub now: Option<Instant>,
    more: bool,
}

impl OverlayCore {
    #[doc(hidden)] pub fn draw(&mut self, app: &mut dyn OverlayApp, event_loop: Option<&ActiveEventLoop>) -> bool {
        self.presence_due(app, crate::time::now());
        if !self.presence.drawing() {
            self.drain_hidden(app);
            return false;
        }
        #[cfg(target_os = "windows")]
        self.sync_win32_occlusion(app, false);
        #[cfg(not(target_os = "macos"))]
        if self.presence.occluded() {
            if self.after_committed.has_waiting_commit() {
                self.fail_waiting_after_committed(app);
            }
            if !self.closed
                && !self.dialog_suspend.is_suspended()
                && (app.rt().has_input_waiting() || app.rt().keys_queued() || app.rt().drag_ends_pending())
            {
                self.advance(app);
            }
            if !self.closed {
                self.drain_hidden(app);
            }
            return false;
        }
        let more = self.draw_frame(app, event_loop, false);
        self.open_popup(app);
        self.open_file_dialog(app);
        more
    }

    /// A layer or XWayland surface kept while hidden (prewarmed, not shown yet) still drains its
    /// connection so nothing queues for the first show.
    fn drain_hidden(&mut self, app: &mut dyn OverlayApp) {
        self.poll_pending_layer(app);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.sync_layer_drop_interest(app.rt());
            let closed = match self.surface.live_mut().map(|l| &mut l.backing) {
                Some(Backing::Layer(layer)) => layer.drain().map(|kind| (kind, layer.close_reason().map(str::to_owned))),
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                Some(Backing::Xwayland(surface)) => {
                    surface.drain();
                    None
                }
                _ => None,
            };
            if let Some((kind, reason)) = closed {
                match kind {
                    crate::platform::layer_shell_machine::readiness::CloseKind::Closed => {
                        self.layer_closed(app, reason.as_deref());
                    }
                    crate::platform::layer_shell_machine::readiness::CloseKind::OutputGone => {
                        self.layer_output_gone(app);
                    }
                }
            }
            self.poll_wayland_backdrop(app.rt_mut());
        }
        crate::haptics::flush_live(app.rt_mut(), false);
    }

    /// One input event a layer or XWayland surface read on its own connection.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn surface_input(&mut self, app: &mut dyn OverlayApp, input: crate::platform::layer_shell::Input) {
        use crate::platform::layer_shell::Input;
        let _input = (!matches!(input, Input::Focus(_) | Input::EnteredKeys(_) | Input::ClearEnteredKeys(_) | Input::PointerTelemetry(_))
            && !(matches!(input, Input::Ime(_)) && !self.options.keys.takes_keys()))
            .then(crate::input::time::arrived_now);
        match input {
            Input::PointerTelemetry(telemetry) => {
                self.layer_pointer_telemetry = telemetry;
                return;
            }
            Input::Move(x, y) => {
                let prev = app.rt_mut().replace_pointer_telemetry(self.layer_pointer_telemetry);
                self.native_surface_move(app, x, y);
                let _ = app.rt_mut().replace_pointer_telemetry(prev);
                return;
            }
            Input::Leave => {
                self.layer_pointer_telemetry = None;
                self.native_pointer_leave(app);
                return;
            }
            Input::Cancel => {
                self.layer_pointer_telemetry = None;
                self.dispatch_pointer(app, pointer_inject::InputSource::Native, crate::PointerInput::Cancel);
                return;
            }
            Input::Button(down) => {
                let prev = app.rt_mut().replace_pointer_telemetry(self.layer_pointer_telemetry);
                self.native_button(app, crate::PointerButton::Primary, down);
                let _ = app.rt_mut().replace_pointer_telemetry(prev);
                if !self.dispatch_immediate_pointer(app) { self.release_frame_hold(); }
                return;
            }
            Input::Secondary(down) => {
                let prev = app.rt_mut().replace_pointer_telemetry(self.layer_pointer_telemetry);
                self.native_button(app, crate::PointerButton::Secondary, down);
                let _ = app.rt_mut().replace_pointer_telemetry(prev);
                if !self.dispatch_immediate_pointer(app) { self.release_frame_hold(); }
                return;
            }
            Input::ExtraButton(button, down) => {
                let prev = app.rt_mut().replace_pointer_telemetry(self.layer_pointer_telemetry);
                self.native_button(app, button, down);
                let _ = app.rt_mut().replace_pointer_telemetry(prev);
                if !self.dispatch_immediate_pointer(app) { self.release_frame_hold(); }
                return;
            }
            Input::Wheel(wheel) => {
                if !self.native_surface_wheel(app, wheel) { return; }
            }
            Input::Pinch { delta, phase, cancelled } => {
                if self.pointer_owner.is_injected() { return; }
                if crate::input::host_events::magnify(app.rt_mut(), delta, phase, cancelled) {
                    self.dirty = true;
                    self.release_frame_hold();
                }
                return;
            }
            Input::Rotate { degrees, phase, cancelled } => {
                if self.pointer_owner.is_injected() { return; }
                if crate::input::host_events::rotate(app.rt_mut(), degrees, phase, cancelled) {
                    self.dirty = true;
                    self.release_frame_hold();
                }
                return;
            }
            Input::Focus(focused) => {
                let was_focused = app.rt().window_has_focus();
                app.driver(|rt, app| rt.window_focus_keep_hover(app, focused));
                if !focused {
                    self.clear_a11y_focus();
                    self.finish_blur(app, was_focused, true);
                    if self.options.keys.takes_keys() {
                        self.ime.clear();
                        if let Some(Live { backing: Backing::Layer(layer), .. }) = self.surface.live_mut()
                            && let Some(ime) = layer.sync_ime(crate::input::host_events::ImeStep {
                                cancel: false,
                                set_allowed: Some(false),
                                set_purpose: None,
                                cursor_area: None,
                            })
                        {
                            crate::input::host_events::ime_core(app.rt_mut(), None, ime);
                        }
                    }
                }
                app.rt_mut().ignore_minimize("an overlay");
                if matches!(app.rt_mut().shell_request.take(), Some(crate::el::Shell::Close)) {
                    self.hide(app);
                    return;
                }
            }
            Input::Key(key) => {
                if matches!(key.key, crate::Key::Media(_)) && !app.rt().media_keys() { return; }
                app.rt_mut().key(key);
                self.dirty = true;
                if !self.dispatch_immediate_keyboard(app) { self.release_frame_hold(); }
                return;
            }
            Input::KeyRepeat(key) => {
                if matches!(key.key, crate::Key::Media(_)) && !app.rt().media_keys() { return; }
                app.rt_mut().repeat_key(key);
                self.dirty = true;
                if !self.dispatch_immediate_keyboard(app) { self.release_frame_hold(); }
                return;
            }
            Input::KeyUp(key) => {
                if app.key_up(key) {
                    self.dirty = true;
                    if !self.dispatch_immediate_keyboard(app) { self.release_frame_hold(); }
                }
                return;
            }
            Input::KeyModifierState(state) => {
                self.apply_key_modifier_state(app, state);
                return;
            }
            Input::EnteredKeys(keys) => {
                app.rt_mut().seed_held_modifiers(&keys);
                return;
            }
            Input::ClearEnteredKeys(keys) => {
                app.rt_mut().unseed_held_modifiers(&keys);
                return;
            }
            Input::Physical(event, fallback, logical_modifier) => {
                let drag_mods = match event {
                    crate::PhysicalInput::Modifiers(mods) if app.rt().dragging_files() => Some(mods),
                    _ => None,
                };
                let keep = matches!(event, crate::PhysicalInput::Key { pressed: true, .. }) || app.rt().wants_key_up();
                let media_keys = app.rt().media_keys();
                let mut queued = app.physical_with_modifier(
                    event,
                    fallback.filter(|ev| keep && (media_keys || !matches!(ev.key, crate::Key::Media(_)))),
                    logical_modifier,
                );
                if let Some(mods) = drag_mods {
                    queued |= app.rt_mut().update_drag_mods(mods);
                }
                if queued {
                    self.dirty = true;
                    if !self.dispatch_immediate_keyboard(app) { self.release_frame_hold(); }
                }
                return;
            }
            Input::Ime(ime) if self.options.keys.takes_keys() => {
                let is_commit = matches!(ime, crate::Ime::Commit(_));
                deliver_layer_ime(app.rt_mut(), &mut self.ime, ime);
                self.dirty = true;
                if !(is_commit && self.dispatch_immediate_keyboard(app)) {
                    self.release_frame_hold();
                }
                return;
            }
            Input::Ime(_) => return,
            Input::OutsidePress(press) => {
                self.deliver_outside_press_detail(app, press);
                return;
            }
            Input::FileDrop(step) => {
                let moved = matches!(
                    step,
                    crate::window::FileStep::EnterWith { .. }
                        | crate::window::FileStep::MoveWith { .. }
                );
                if self.files.dispatch_steps(app.rt_mut(), vec![step], |_| None, |_| None)
                    || (moved && self.has_pending_promised_drop_feedback())
                {
                    self.dirty = true;
                    self.release_frame_hold();
                }
                return;
            }
        }
        self.dirty = true;
        self.release_frame_hold();
    }

    /// Updates the runtime's extended modifier and lock state (Caps Lock, Num Lock, Scroll Lock,
    /// AltGr, Hyper, XKB Meta), marking the overlay dirty and releasing any active frame hold only
    /// when the state changed so `poll` observes lock transitions without redrawing on Shift or
    /// Ctrl alone.
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)] pub fn apply_key_modifier_state(
        &mut self,
        app: &mut dyn OverlayApp,
        state: crate::KeyModifierState,
    ) -> bool {
        if app.rt().key_modifier_state() == state {
            return false;
        }
        app.rt_mut().set_key_modifier_state(state);
        self.dirty = true;
        self.release_frame_hold();
        true
    }

    /// Opens the pop-up menu a handler asked for over the overlay's panel. A hidden or occluded
    /// overlay answers `None`, committed with its next frame. One anchored to an element waits
    /// for the frame that commits what changed since the last.
    #[doc(hidden)] pub fn open_popup(&mut self, app: &mut dyn OverlayApp) {
        let window = (self.presence.shown() && !self.presence.occluded()).then(|| self.live_window().cloned()).flatten();
        if app.popup_open(&mut self.popup, window.as_ref(), true) {
            self.dirty = true;
            if !app.rt().pointer_captured() && !app.rt().any_button_down() {
                let _ = self.pointer_owner.step(pointer_inject::OwnershipEvent::Reset);
                #[cfg(target_os = "macos")]
                if let Some(panel) = &self.panel && panel.pointer_captured() {
                    panel.pointer_released();
                }
                let rt = app.rt();
                self.apply_input(rt);
                self.apply_cursor(rt);
            }
        }
    }

    /// Publishes whether keyboard focus is inside a secure field to a live or pending Wayland
    /// layer surface so its exclusive-keyboard stall watchdog never releases keys mid-password.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn sync_layer_secure_focus(&mut self, rt: &RuntimeCore) {
        let secure = rt.has_secure_focus();
        match self.surface.live_mut() {
            Some(Live { backing: Backing::Layer(layer), .. }) => layer.set_secure_focus(secure),
            _ => {
                if let Some(layer) = self.pending_layer.layer_mut() {
                    layer.set_secure_focus(secure);
                }
            }
        }
    }

    /// Snapshot key gating `RuntimeCore::drop_target_kinds()` scans for a Wayland layer surface.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn layer_drop_sync_key(
        rt: &RuntimeCore,
    ) -> crate::platform::wayland::drop::binding::SyncKey {
        crate::platform::wayland::drop::binding::SyncKey {
            commit: rt.commit_generation(),
            modal: rt.active_modal(),
            active_drag: false,
            text_drag_and_drop: rt.text_drag_and_drop(),
        }
    }

    /// Computes incoming `DropInterest` for a Wayland layer surface from `rt`'s live view tree.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn layer_drop_interest(
        rt: &RuntimeCore,
    ) -> crate::platform::wayland::drop::types::DropInterest {
        let (files, text) = rt.drop_target_kinds();
        crate::platform::wayland::drop::types::DropInterest { files, text, mimes: false }
    }

    /// Syncs the overlay's computed `DropInterest` to its live or pending Wayland layer surface
    /// whenever `SyncKey` changes (zero tree scans on steady frames).
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn sync_layer_drop_interest(&mut self, rt: &RuntimeCore) {
        if self.active_layer().is_none() {
            self.layer_drop_sync = None;
            return;
        }
        let key = Self::layer_drop_sync_key(rt);
        if self.layer_drop_sync == Some(key) {
            return;
        }
        let interest = Self::layer_drop_interest(rt);
        if let Some(layer) = self.active_layer_mut() {
            layer.set_drop_interest(interest);
            self.layer_drop_sync = Some(key);
        }
    }

    /// Syncs OS IME allowance and cursor area for overlays that accept on-demand keyboard focus.
    /// Returns true when the sync queued an immediate IME state event for the runtime.
    #[doc(hidden)] pub fn sync_ime(&mut self, app: &mut dyn OverlayApp) -> bool {
        if !self.options.keys.takes_keys() { return false; }
        let Some(live) = self.surface.live_mut() else { return false };
        match &mut live.backing {
            Backing::Window(window) => {
                #[cfg(target_os = "macos")]
                let focused = self.panel.as_ref().map_or_else(|| window.has_focus(), |p| p.is_key());
                #[cfg(not(target_os = "macos"))]
                let focused = window.has_focus();
                crate::input::host_events::sync_ime(window, app.rt_mut(), &mut self.ime, focused);
                false
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            Backing::Layer(layer) => {
                layer.set_secure_focus(app.rt().has_secure_focus());
                let focused = layer.has_keyboard_focus();
                let compose_active = layer.has_pending_compose();
                sync_layer_ime(app.rt_mut(), &mut self.ime, focused, compose_active, |step| layer.sync_ime(step))
            }
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Backing::Xwayland(_) => false,
        }
    }


    #[doc(hidden)] pub fn draw_frame(&mut self, app: &mut dyn OverlayApp, event_loop: Option<&ActiveEventLoop>, prewarm: bool) -> bool {
        let _mask = crate::frame::stage::mask_outer_scope();
        let mut frame = OverlayFrame {
            core: self,
            app,
            event_loop,
            prewarm,
            read_occlusion: false,
            paced: false,
            content_resized: false,
            pending_content_size: None,
            #[cfg(target_os = "macos")]
            target: None,
            #[cfg(any(target_os = "macos", all(target_os = "windows", feature = "windows-system-material")))]
            materials_checked: false,
            #[cfg(target_os = "macos")]
            presume: false,
            #[cfg(target_os = "macos")]
            used_copy_src: false,
            #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
            covered_commit_bypass: false,
            only_loops: false,
            looped: None,
            now: None,
            more: false,
        };
        host_step::run(&mut frame);
        frame.more
    }

    /// Handles a failed drawable acquisition during `draw_frame`.
    #[doc(hidden)] pub fn acquire_missed(&mut self, app: &mut dyn OverlayApp, missed: crate::window::Missed, paced: bool, prewarm: bool, built: bool) {
        if missed == crate::window::Missed::Unconfigured {
            if built {
                self.take_window_requests(app.rt_mut());
                self.sync_drop_feedback(app.rt_mut());
                self.clipboard.flush_core(app.rt_mut());
            }
            crate::haptics::flush_live(app.rt_mut(), false);
            if !prewarm {
                self.frame_reports.skipped(crate::FrameSkip::Surface);
            }
            self.surface_refused(app, "its GPU surface refused a new configuration".into());
            return;
        }
        if !prewarm {
            #[cfg(target_os = "macos")]
            if missed == crate::window::Missed::Occluded { self.set_occluded(app, true); }
            self.missed(app, missed, paced, built);
            self.frame_reports.skipped(crate::frame::encoded::skip_from_missed(missed));
            if missed == crate::window::Missed::Timeout
                && self.awaiting_layer_frame()
                && self.staged_layer_deadline.is_none()
            {
                self.commit_staged_live_layer_geometry_only();
            }
            if self.after_committed.has_waiting_commit()
                && (missed == crate::window::Missed::Occluded
                    || (self.awaiting_layer_frame() && missed == crate::window::Missed::Timeout))
            {
                self.fail_waiting_after_committed(app);
            }
        }
    }

    /// A timer frame that would draw what's on screen: what a drawn frame does besides drawing.
    fn unchanged_frame(&mut self, app: &mut dyn OverlayApp) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.unchanged_frame_with_commit(app, false, Self::commit_live_layer_geometry_only)
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            self.unchanged_frame_with_commit(app, false, |_| {})
        }
    }

    /// Runs `unchanged_frame`'s side effects and calls `commit_layer` when hit regions changed
    /// (or when `force_regions_changed` is set by a test without a live Wayland connection).
    #[doc(hidden)] pub fn unchanged_frame_with_commit(
        &mut self,
        app: &mut dyn OverlayApp,
        force_regions_changed: bool,
        commit_layer: impl FnOnce(&mut Self),
    ) -> bool {
        if self.take_shell_close(app) {
            self.take_window_requests(app.rt_mut());
            self.clipboard.flush_core(app.rt_mut());
            return false;
        }
        self.take_window_requests(app.rt_mut());
        self.begin_drag_out(app.rt_mut());
        if let (Some(gpu), Some(renderer)) = (self.gpu.as_ref(), self.renderer.as_mut()) {
            crate::frame::host_step::watch_element_shaders(renderer, gpu, app.rt_mut());
        }
        self.sync_drop_feedback(app.rt_mut());
        self.clipboard.flush_core(app.rt_mut());
        crate::haptics::flush_live(app.rt_mut(), true);
        let follow_up = self.sync_ime(app) || app.rt().files_held();
        // Hit regions paint nothing, so a frame can change only them (a full-screen drawing
        // surface turning on); no presentation follows to commit them.
        let regions_changed = self.publish_regions(app.rt()) || force_regions_changed;
        if regions_changed || (!follow_up && self.has_staged_live_layer_geometry()) {
            commit_layer(self);
        }
        self.meter.redraw(true);
        self.dirty = follow_up;
        self.idle = !follow_up;
        self.runtime_idle = !follow_up;
        self.meter.set_pacing(self.pacing_state(follow_up));
        follow_up
    }

    /// Host conditions governing whether this overlay frame may take `RuntimeCore::loop_step`
    /// and `Renderer::arm_loop` instead of an ordinary full frame.
    #[doc(hidden)] pub fn loop_gate(
        &self,
        app: &dyn OverlayApp,
        prewarm: bool,
        first_surface_frame: bool,
        native_blocking: bool,
    ) -> frame::LoopGate {
        frame::LoopGate {
            dirty: self.dirty,
            input_waiting: app.rt().has_input_waiting(),
            hidden: !self.presence.shown() || self.presence.occluded(),
            prewarm,
            first_surface_frame,
            awaiting_frame: self.awaiting_layer_frame() || self.wayland_resize.is_pending(),
            has_compositor: app.has_compositor(),
            app_wake_pending: self.app_woken.as_ref().is_some_and(crate::window::WakeGate::is_pending),
            native_blocking,
        }
    }

    /// Handles a native `WindowEvent::Occluded` delivery, reconciling against the hosting
    /// `NSPanel` and rebuilding display-link pacing on macOS when already marked visible.
    #[doc(hidden)] pub fn handle_occluded_event(&mut self, app: &mut dyn OverlayApp, occluded: bool) {
        #[cfg(target_os = "macos")]
        {
            let occluded = self.panel.as_ref().map_or(occluded, |p| p.occluded());
            let occluded = self.occlusion_reading(occluded);
            let was_occluded = self.presence.occluded();
            self.occluded(app, occluded);
            if !occluded && !was_occluded && self.presence.drawing() {
                self.rebuild_pacing();
            }
        }
        #[cfg(not(target_os = "macos"))]
        if occluded != self.presence.occluded() {
            self.occluded(app, occluded);
        }
    }

    /// Windows: reconciles `OverlayWindow` shell/session occlusion and `session_lock` inactivity
    /// against `Presence`. Pass `refresh = true` on `WakeEvent::SessionRevalidate` so the cached
    /// per-HWND bit is re-sampled without waiting for a follow-up Win32 message.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn sync_win32_occlusion(&mut self, app: &mut dyn OverlayApp, refresh: bool) {
        if self.closed || !self.presence.drawing() || !self.is_live() {
            return;
        }
        let occluded = self.native.as_ref().map_or_else(
            crate::platform::win32::occlusion::is_session_inactive_for_desktop,
            |native| {
                if refresh {
                    native.refresh_system_occluded()
                } else {
                    let _ = native.take_system_occluded_change();
                    native.system_occluded()
                }
            },
        );
        self.handle_occluded_event(app, occluded);
    }

    /// Records whether the shown overlay is on screen. Occluded, it stops its pacing,
    /// ambient loops and live values, and rests caches immediately; uncovered, it redraws once
    /// and resumes them. A fading-out overlay never becomes occluded (`Presence::set_occluded`).
    #[doc(hidden)] pub fn occluded(&mut self, app: &mut dyn OverlayApp, occluded: bool) {
        self.occluded_at(app, occluded, crate::time::now());
    }

    #[doc(hidden)] pub fn occluded_at(&mut self, app: &mut dyn OverlayApp, occluded: bool, now: Instant) {
        let prior = self.presence;
        if !self.presence.set_occluded(occluded) { return; }
        self.idle = true;
        // What it last presented may not be what shows once uncovered.
        self.quiet.step(frame::QuietEvent::Forget);
        if occluded {
            self.reset_frame_hold();
            self.fail_after_committed(app);
            if let Some(live) = self.surface.live_mut() {
                live.presented_once = false;
                live.reset_damage();
                #[cfg(target_os = "macos")]
                if let Some(pacing) = &mut live.pacing { pacing.stop(); }
                #[cfg(target_os = "windows")]
                live.compositor_pace.stop();
            }
            app.set_live_visible(false);
            self.rest_step(app, crate::window::RestEvent::Unseen, now);
        } else if self.presence.drawing() {
            self.dirty = true;
            self.release_frame_hold();
            if let Some(event) = frame::uncover_backoff(prior, self.turn_frame.missed(), now) {
                self.backoff_step(event);
            }
            app.set_live_visible(true);
            #[cfg(target_os = "macos")]
            self.rebuild_pacing();
            #[cfg(not(target_os = "macos"))]
            if let Some(window) = self.live_window() {
                window.request_redraw();
            }
        }
    }

    /// Reads the panel's occlusion directly: one shown onto covered or sleeping displays gets
    /// no event saying so. Once a loop turn: the tick's draw and `about_to_wait` share it, and
    /// `Occluded` events land in between.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn sync_occlusion(&mut self, app: &mut dyn OverlayApp) {
        if std::mem::replace(&mut self.occlusion_read, true) { return; }
        let occluded = self.panel.as_ref().is_some_and(|p| p.occluded());
        let occluded = self.occlusion_reading(occluded);
        self.set_occluded(app, occluded);
    }

    /// What a reading of the panel's occlusion means now. Right after a show AppKit may not yet
    /// report the panel on screen, so a primed overlay stays shown and its first frames draw
    /// (`prime`); a visible reading ends that.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn occlusion_reading(&mut self, occluded: bool) -> bool {
        if !occluded { self.prime.stop(); }
        occluded && !self.prime.presumes()
    }

    /// Applies an occlusion reading when it changes what the panel holds.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn set_occluded(&mut self, app: &mut dyn OverlayApp, occluded: bool) {
        if occluded != self.presence.occluded() { self.occluded(app, occluded); }
    }

    /// A display link made while the displays slept fails; try again once they may be back. One
    /// that exists follows the panel to the display it is on now.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn ensure_pacing(&mut self) {
        let (Some(live), Some(wake)) = (self.surface.live_mut(), &self.frame_wake) else { return };
        let Backing::Window(window) = &live.backing;
        if live.pacing.is_some() {
            crate::platform::display_link::DisplayLink::update_slot(&mut live.pacing, window);
        } else {
            live.pacing = crate::platform::display_link::DisplayLink::new(window, wake.clone());
        }
    }

    /// Unconditionally rebuilds an existing display link after uncover / display wake (even when
    /// `CGDirectDisplayID` and `NSView*` are unchanged), or creates one if missing.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn rebuild_pacing(&mut self) {
        let (Some(live), Some(wake)) = (self.surface.live_mut(), &self.frame_wake) else { return };
        let Backing::Window(window) = &live.backing;
        crate::platform::display_link::DisplayLink::rebuild_or_create_slot(&mut live.pacing, window, wake, |p| p);
    }

}
