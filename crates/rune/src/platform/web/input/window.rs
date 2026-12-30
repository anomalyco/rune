//! Winit window events on the web: the pointer, wheel, keys and touches the canvas hears,
//! committed inside the DOM handler when the input needs a user activation.

use crate::platform::web::app::WebAppExt as _;
use std::sync::Arc;

use rune_window::event::{ElementState, MouseScrollDelta, TouchPhase, WindowEvent};
use rune_window::window::Window;

use super::{performance_now, sync_key, sync_secondary, sync_tab_exit, sync_wheel};
use crate::platform::web::{Running, pointer_telemetry};
use crate::platform::web_math;

impl Running {
    /// Resolves a canvas-relative CSS-pixel `WheelEvent` coordinate into a view-space point.
    /// Returns `Ok(None)` when no coordinate was captured (or pointer lock pins the target), and
    /// `Err(())` when a captured coordinate fell off the installed pointer map.
    pub(super) fn resolve_wheel_point(&mut self, raw: Option<(f32, f32)>) -> Result<Option<(f32, f32)>, ()> {
        let Some((wx, wy)) = raw else { return Ok(None) };
        match self.app.map_window_point(wx, wy) {
            Some(pt) => Ok(Some(pt)),
            None if self.app.rt().pointer_locked() => Ok(None),
            None => Err(()),
        }
    }

    pub(in crate::platform::web) fn window_input(&mut self, event: &WindowEvent, window: &Arc<Window>) -> bool {
        // Safari/WebKit trackpad GestureEvent forwarding wakes `window_input` via a zero-delta
        // synthetic `wheel` event without polluting `wheelMetaQueue`.
        if matches!(
            event,
            WindowEvent::MouseWheel { delta: MouseScrollDelta::PixelDelta(pos), .. }
                if pos.x == 0.0 && pos.y == 0.0
        ) && let Some(first) = pointer_telemetry::take_web_gesture(&self.input.handle)
        {
            let mut redraw = false;
            let mut next = Some(first);
            while let Some(mut ev) = next {
                ev.point = ev.point.and_then(|(x, y)| self.app.map_window_point(x, y));
                if crate::input::host_events::web_gesture(self.app.rt_mut(), ev) {
                    redraw = true;
                }
                next = pointer_telemetry::take_web_gesture(&self.input.handle);
            }
            return self.frame_touch.mark_full_if(redraw);
        }
        // Prevent double-zooming on Safari/WebKit when a trackpad pinch also emits `Ctrl+wheel`.
        if matches!(event, WindowEvent::MouseWheel { .. })
            && crate::input::host_events::web_wheel_suppressed_by_gesture(
                crate::window::map_mods(self.input.mods),
                pointer_telemetry::is_web_gesture_active(&self.input.handle),
            )
        {
            sync_wheel(&self.input.handle, true);
            return false;
        }
        let (wheel_meta, wheel_point) = match event {
            WindowEvent::MouseWheel { delta: MouseScrollDelta::PixelDelta(pos), .. } => {
                let scale = window.scale_factor();
                if scale.is_finite() && scale > 0.0 {
                    super::take_web_wheel_meta(&self.input.handle, 0, pos.x / scale, pos.y / scale)
                } else {
                    (None, None)
                }
            }
            WindowEvent::MouseWheel { delta: MouseScrollDelta::LineDelta(dx, dy), .. } => {
                super::take_web_wheel_meta(&self.input.handle, 1, f64::from(*dx), f64::from(*dy))
            }
            _ => (None, None),
        };
        if let Some(redraw) = self.in_canvas_window_input(event, window, wheel_meta, wheel_point) { return self.frame_touch.mark_full_if(redraw); }
        let scale = window.scale_factor() as f32;
        let mut activate = crate::input::host_events::WebActivate::Never;
        let (mut immediate, mut is_key_down, mut touch_scroll_only) = (false, false, false);
        let mut touch_end_range_before: Option<(bool, Option<u64>, bool)> = None;
        let mut touch_end_guard: Option<(bool, bool, u64)> = None;
        match event {
            WindowEvent::ModifiersChanged(mods) => {
                return self.frame_touch.mark_full_if(self.app.sync_modifiers(&mut self.input.mods, mods.state()));
            }
            WindowEvent::CursorMoved { position, .. } if !self.app.rt().touching() => {
                let (x, y) = web_math::viewport_keyboard::scale_winit_physical_point(
                    (position.x, position.y),
                    window.scale_factor(),
                    self.app.rt().window_scale(),
                );
                let changed = pointer_telemetry::observe_cursor(&mut *self.app, &self.input.handle, x, y);
                if !self.app.rt().pointer_locked() {
                    let on = self.app.rt().pointer().is_some() && !self.app.rt().pointer_left();
                    self.cursor.apply(window, if on { self.app.rt().cursor() } else { crate::el::Cursor::Default }, on);
                }
                return self.frame_touch.mark_full_if(changed);
            }
            WindowEvent::CursorLeft { .. } if !self.app.rt().touching() => {
                self.app.rt_mut().pointer_leave();
                if !self.app.rt().pointer_locked() {
                    self.cursor.apply(window, crate::el::Cursor::Default, false);
                }
            }
            WindowEvent::MouseInput { button, state, .. } if !self.app.rt().touching() => {
                if *state == ElementState::Pressed {
                    self.input.touch_selection.on_mouse_input();
                    self.sync_touch_handles(false);
                }
                let _drained = self.drain_native_view_focus();
                if *state == ElementState::Pressed && self.native_views.has_hosted_first_responder() {
                    self.native_views.schedule_reclaim_on_rune_press();
                }
                immediate = true;
                let mapped_button = crate::window::pointer_button(*button);
                // Off the pointer map's plane, or with no pointer, only a release is handled.
                let off_plane = self.app.has_pointer_map() && self.app.rt().pointer_left();
                let Some((x, y)) = self.app.rt().pointer().filter(|_| !off_plane) else {
                    return self.frame_touch.mark_full_if(*state == ElementState::Released && self.app.release_off_plane(mapped_button));
                };
                let mods = crate::window::map_mods(self.input.mods);
                let action = pointer_telemetry::mouse_button(
                    &mut *self.app,
                    &self.input.handle,
                    crate::input::host_events::MouseButtonInput {
                        x,
                        y,
                        button: mapped_button,
                        pressed: *state == ElementState::Pressed,
                        mods,
                        ctrl_click_is_secondary: self.input.is_mac,
                        // Queued after `web_focus_field` below so the text-field fast path still
                        // sees `Action::Focus` as its sole activation-sensitive action.
                        queue_mods_on_primary_down: false,
                    },
                    &mut self.input.control_click,
                );
                activate = crate::input::host_events::web_mouse_activate(action);
                match action {
                    crate::input::host_events::ButtonAction::PrimaryDown => {
                        if self.input.is_mac && mods.ctrl { sync_secondary(&self.input.handle, "primary"); }
                        // A press into a text field: the field takes focus now (a key may follow
                        // before the next frame, and a phone's keyboard opens only inside the
                        // press); the frame waits for the display's.
                        if self.app.web_focus_field() && self.sync_live_edit() {
                            self.app.rt_mut().physical_input(crate::PhysicalInput::Modifiers(mods));
                            super::activate(&self.input.handle);
                            self.frame_touch.mark_full();
                            return true;
                        }
                        self.app.rt_mut().physical_input(crate::PhysicalInput::Modifiers(mods));
                    }
                    crate::input::host_events::ButtonAction::PrimaryUp => {
                        // Only a release with a handler runs its frame inside the event. A field's
                        // own selection step (a move while held) runs as a press into it does.
                        immediate = self.app.rt().web_release_needs_frame() && !(self.app.web_focus_field() && self.sync_live_edit());
                    }
                    crate::input::host_events::ButtonAction::SecondaryDown => {
                        // The browser's own menu opens where Rune's doesn't (bridge.js).
                        sync_secondary(&self.input.handle, self.app.rt().secondary_claim_web());
                    }
                    crate::input::host_events::ButtonAction::SecondaryUp
                    | crate::input::host_events::ButtonAction::OtherDown(_)
                    | crate::input::host_events::ButtonAction::OtherUp(_) => {}
                }
            }
            WindowEvent::MouseWheel { delta, phase, inverted, .. } => {
                // Browsers give WheelEvent no gesture phase (always Moved), matching unphased
                // desktop mouse wheels so WheelLock uses its idle timeout.
                let points = self.input.wheel_line_points(self.app.rt().wheel_line(), matches!(delta, MouseScrollDelta::LineDelta(_, _)));
                let (phase, cancelled) = crate::input::host_events::gesture_step(*phase);
                let input = crate::input::host_events::web_mouse_wheel_input_with_meta(
                    *delta, phase, cancelled, scale,
                    crate::window::map_mods(self.input.mods),
                    self.input.is_mac,
                    points,
                    wheel_meta,
                );
                let Ok(point) = self.resolve_wheel_point(wheel_point) else {
                    if !self.input.fit_height { sync_wheel(&self.input.handle, false); }
                    return false;
                };
                let (redraw, wheel_used) = crate::input::host_events::web_wheel_at(self.app.rt_mut(), input, self.input.document, self.input.fit_height, *inverted, point);
                if let Some(used) = wheel_used { sync_wheel(&self.input.handle, used); }
                if !redraw { return false; }
            }
            // A page's Tab is the browser's, through the mirror's links and buttons.
            WindowEvent::KeyboardInput { event, .. }
                if self.input.document && event.logical_key == rune_window::keyboard::Key::Named(rune_window::keyboard::NamedKey::Tab) => return false,
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } => {
                self.observability.report_key(
                    event.state == ElementState::Pressed,
                    event.repeat,
                    self.app.rt().has_focus(),
                    crate::input::time::current(),
                );
                // Browsers expose no synchronous layout key_without_modifiers, so `key_base`
                // derives `Tx::key_base` from `KeyboardEvent.key` when unmodified (or for shifted
                // letters) while physical US positions arrive in `physical_key`.
                is_key_down = event.state == ElementState::Pressed;
                if is_key_down {
                    let rt = self.app.rt_mut();
                    rt.take_key_consumed();
                    rt.take_tab_exit();
                }
                if !self.app.keyboard(event, self.input.mods) {
                    if is_key_down { sync_key(&self.input.handle, false); }
                    return false;
                }
                immediate = true;
                // Any key that puts Rune's focus in a field (Tab, or a shortcut such as the
                // prompt's) hands the page's own field the browser's focus, so a screen reader is
                // in a real text field with its text, not on the canvas's stand-in for it.
                activate = if is_key_down { crate::input::host_events::WebActivate::Always } else { crate::input::host_events::WebActivate::Never };
            }
            // On a canvas as tall as its content the browser takes vertical pans and cancels the
            // touch; taps and horizontal drags stay Rune's.
            WindowEvent::Touch(touch) => {
                let was_touch_pan = matches!(touch.phase, TouchPhase::Moved | TouchPhase::Ended)
                    && self.app.rt().touch_pan_active_for(touch.id);
                let lookup_id = web_math::pointer_telemetry::encode_web_touch_lookup_id(touch.id);
                let (ts_ms, telemetry) = pointer_telemetry::take_touch(&self.input.handle, lookup_id, touch.phase, self.app.rt().zoom());
                let is_finger = telemetry.as_ref().is_none_or(|t| t.kind == crate::PointerKind::Touch);
                let (rt_now, perf_now_ms) = match crate::input::time::current()
                    .and_then(|at| crate::time::instant_page_ms(at).map(|ms| (self.app.rt().input_clock(), ms)))
                {
                    Some(pair) => pair,
                    None => (self.app.rt().now_clock(), performance_now()),
                };
                let event_time = web_math::web_touch_event_time(rt_now, ts_ms, perf_now_ms);
                let pan_pose_before = (is_finger && matches!(touch.phase, TouchPhase::Moved))
                    .then(|| self.app.rt().touch_pan_pose(touch.id))
                    .flatten();
                let was_select_drag = self.app.rt().touch_in_select_drag();
                let (tx, ty) = web_math::viewport_keyboard::scale_winit_physical_point(
                    (touch.location.x, touch.location.y),
                    window.scale_factor(),
                    self.app.rt().window_scale(),
                );
                if matches!(touch.phase, TouchPhase::Ended) {
                    let surf_scale = f64::from(self.app.rt().window_scale());
                    let release_pos = (surf_scale.is_finite() && surf_scale > 0.0)
                        .then(|| self.app.map_window_point((tx / surf_scale) as f32, (ty / surf_scale) as f32))
                        .flatten();
                    let rt = self.app.rt();
                    let before = rt.touch_selection_kind_and_rev();
                    let had_range = before.is_some_and(|(k, _)| matches!(
                        k,
                        crate::TouchSelectionKind::SelectableRange | crate::TouchSelectionKind::FieldRange
                    ));
                    touch_end_range_before = Some((had_range, before.map(|(_, rev)| rev), was_select_drag));
                    touch_end_guard = Some((
                        rt.touch_suppresses_activation(),
                        rt.touch_release_is_moved_gesture(touch.id, release_pos),
                        rt.focus_gen(),
                    ));
                }
                let scaled_touch = rune_window::event::Touch {
                    location: rune_window::dpi::PhysicalPosition::new(tx, ty),
                    ..*touch
                };
                self.app.touch_at_with(&scaled_touch, event_time, telemetry);
                self.sync_touch_hold();
                let now_select_drag = self.app.rt().touch_in_select_drag();
                if !was_select_drag && now_select_drag {
                    super::hide_menu(&self.input.handle);
                }
                let touch_select_active = self.app.rt().touch_in_menu()
                    || now_select_drag
                    || (matches!(touch.phase, TouchPhase::Ended) && was_select_drag);
                if touch_select_active || was_select_drag {
                    self.sync_touch_handles(touch_select_active);
                }
                // A tap is a user activation: links, the clipboard and focus act before the handler
                // returns. A pure single-finger scroll-pan lift skips the synchronous `frame(0.0)`
                // and keeps `ScrollOnly` so the coasting fling starts on the next rAF without
                // hitching; all other releases commit immediately and resolve DOM activation after
                // `frame(0.0)` using the pre-release gesture and focus-generation guard.
                if matches!(touch.phase, TouchPhase::Ended) {
                    let plan = web_math::focus_policy::plan_web_touch_end(
                        self.app.rt(),
                        was_touch_pan,
                        is_finger,
                        was_select_drag,
                    );
                    immediate = plan.immediate;
                    touch_scroll_only = false;
                } else {
                    if web_math::focus_policy::should_skip_noop_web_touch_move(
                        matches!(touch.phase, TouchPhase::Moved),
                        is_finger,
                        pan_pose_before,
                        pan_pose_before.and_then(|_| self.app.rt().touch_pan_pose(touch.id)),
                        was_select_drag,
                        touch_select_active,
                    ) {
                        return false;
                    }
                    touch_scroll_only = was_touch_pan && is_finger && self.app.rt().touch_pan_active_for(touch.id);
                }
            }
            _ => return false,
        }
        // Moves and wheels are coalesced by rAF. Only activation-sensitive input must
        // commit before the DOM handler returns (clipboard, links and keyboard focus).
        if immediate {
            self.commit_event_frame();
            if let Some((suppress, was_gesture, gen_before)) = touch_end_guard {
                activate = web_math::focus_policy::resolve_web_touch_end_activate(
                    self.app.rt(),
                    self.input.document,
                    suppress,
                    was_gesture,
                    gen_before,
                );
            }
            if is_key_down {
                let rt = self.app.rt_mut();
                sync_key(&self.input.handle, rt.take_key_consumed());
                if rt.take_tab_exit().is_some() {
                    sync_tab_exit(&self.input.handle);
                }
            }
            self.commit_requests(window);
            if let Some((had_range, rev_before, ended_select_drag)) = touch_end_range_before {
                let after = self.app.rt().touch_selection_kind_and_rev();
                let has_range = after.is_some_and(|(k, _)| matches!(
                    k,
                    crate::TouchSelectionKind::SelectableRange | crate::TouchSelectionKind::FieldRange
                ));
                if has_range && (ended_select_drag || !had_range || after.map(|(_, rev)| rev) != rev_before) {
                    self.input.touch_selection.note_touch_selection();
                }
            }
            let focus = web_math::focus_policy::should_activate_web_for_policy(activate, self.app.rt(), self.input.preserve_host_focus);
            self.sync_input(focus);
            self.sync_native_views();
            let rt = self.app.rt();
            if !rt.pointer_locked() {
                self.cursor.apply(window, rt.cursor(), rt.pointer().is_some());
            }
        } else if matches!(event, WindowEvent::MouseInput { .. })
            || matches!(
                event,
                WindowEvent::Touch(t)
                    if web_math::focus_policy::should_sync_click_through_on_deferred_touch(
                        matches!(t.phase, TouchPhase::Ended | TouchPhase::Cancelled),
                        touch_scroll_only,
                    )
            )
        {
            self.sync_click_through_state();
        }
        if matches!(event, WindowEvent::MouseWheel { .. }) || touch_scroll_only { self.frame_touch.mark_scroll(); } else { self.frame_touch.mark_full(); }
        true
    }
}
