//! X11 keyboard, XInput2 pointer/scroll/focus/touch, and raw device event handlers.

use std::collections::HashMap;
use std::sync::Weak;

use x11rb::protocol::xinput;
use x11rb::protocol::xproto;

use crate::dpi::PhysicalPosition;
use crate::event::{
    DeviceEvent, DeviceId, ElementState, Modifiers, MouseScrollDelta, Touch, TouchPhase,
    WindowEvent,
};

use super::super::input::{
    ScrollAxis, fp1616_to_f64, fp3232_to_f64, ignores_xinput2_focus, x11_button_to_mouse,
};
use super::super::make_window_id;
use super::super::window::X11WindowInner;
use super::X11EventProcessor;

impl X11EventProcessor {
    pub(super) fn on_key_event(
        &mut self,
        ev: &xproto::KeyPressEvent,
        pressed: bool,
        windows: &HashMap<u32, Weak<X11WindowInner>>,
    ) {
        self.xconn.set_timestamp(ev.time);
        if !windows.contains_key(&ev.event) {
            return;
        }
        if self.xim.as_mut().is_some_and(|xim| xim.filter_key_event(ev, pressed)) {
            return;
        }
        if ev.detail != 0 && !self.composing_windows.contains(&ev.event) {
            if let Some(win_ev) = self.build_xkb_key_event(u32::from(ev.detail), pressed) {
                self.events_sink.push_window_event(win_ev, make_window_id(ev.event));
            }
        }
    }

    pub(super) fn build_xkb_key_event(&mut self, keycode: u32, pressed: bool) -> Option<WindowEvent> {
        let code_u8 = keycode as u8;
        let repeat = if pressed {
            !self.pressed_keys.insert(code_u8)
        } else {
            self.pressed_keys.remove(&code_u8);
            false
        };
        let state = if pressed { ElementState::Pressed } else { ElementState::Released };
        let mut ctx = self.xkb.key_context()?;
        let event = ctx.process_key_event(keycode, state, repeat);
        Some(WindowEvent::KeyboardInput { device_id: DeviceId(1), event, is_synthetic: false })
    }

    pub(super) fn on_xi_button(
        &mut self,
        ev: &xinput::ButtonPressEvent,
        pressed: bool,
        windows: &HashMap<u32, Weak<X11WindowInner>>,
    ) {
        self.xconn.set_timestamp(ev.time);
        if ev.flags.contains(xinput::PointerEventFlags::POINTER_EMULATED)
            || !windows.contains_key(&ev.event)
        {
            return;
        }
        if let Some(button) = x11_button_to_mouse(ev.detail) {
            self.events_sink.push_window_event(
                WindowEvent::MouseInput {
                    device_id: DeviceId(u64::from(ev.deviceid)),
                    state: if pressed { ElementState::Pressed } else { ElementState::Released },
                    button,
                },
                make_window_id(ev.event),
            );
        } else if pressed {
            let (dx, dy) = match ev.detail {
                4 => (0.0, 1.0),
                5 => (0.0, -1.0),
                6 => (1.0, 0.0),
                7 => (-1.0, 0.0),
                _ => return,
            };
            self.events_sink.push_window_event(
                WindowEvent::MouseWheel {
                    device_id: DeviceId(u64::from(ev.deviceid)),
                    delta: MouseScrollDelta::LineDelta(dx, dy),
                    phase: TouchPhase::Moved,
                },
                make_window_id(ev.event),
            );
        }
    }

    pub(super) fn on_xi_motion(
        &mut self,
        ev: &xinput::MotionEvent,
        windows: &HashMap<u32, Weak<X11WindowInner>>,
    ) {
        self.xconn.set_timestamp(ev.time);
        if ev.flags.contains(xinput::PointerEventFlags::POINTER_EMULATED)
            || !windows.contains_key(&ev.event)
        {
            return;
        }
        let wid = make_window_id(ev.event);
        let device_id = DeviceId(u64::from(ev.deviceid));
        self.events_sink.push_window_event(
            WindowEvent::CursorMoved {
                device_id,
                position: PhysicalPosition::new(fp1616_to_f64(ev.event_x), fp1616_to_f64(ev.event_y)),
            },
            wid,
        );

        // Decode smooth XI2 scroll valuators when present.
        let mut val_idx = 0usize;
        let mut scroll_x = 0.0f32;
        let mut scroll_y = 0.0f32;
        for (word_idx, &mask_word) in ev.valuator_mask.iter().enumerate() {
            for bit in 0..32u16 {
                if (mask_word & (1u32 << bit)) == 0 {
                    continue;
                }
                let val_num = (word_idx as u16) * 32 + bit;
                let Some(&raw) = ev.axisvalues.get(val_idx) else {
                    break;
                };
                val_idx += 1;
                let value = fp3232_to_f64(raw);
                if let Some(info) = self.valuators.scroll.get_mut(&(ev.sourceid, val_num)) {
                    if let Some(prev) = info.last_value {
                        let delta = -((value - prev) / info.increment) as f32;
                        if delta.is_finite() && delta != 0.0 {
                            match info.axis {
                                ScrollAxis::Horizontal => scroll_x += delta,
                                ScrollAxis::Vertical => scroll_y += delta,
                            }
                        }
                    }
                    info.last_value = Some(value);
                }
            }
        }
        if scroll_x != 0.0 || scroll_y != 0.0 {
            self.events_sink.push_window_event(
                WindowEvent::MouseWheel {
                    device_id,
                    delta: MouseScrollDelta::LineDelta(scroll_x, scroll_y),
                    phase: TouchPhase::Moved,
                },
                wid,
            );
        }
    }

    pub(super) fn on_xi_focus_in(
        &mut self,
        ev: &xinput::FocusInEvent,
        windows: &HashMap<u32, Weak<X11WindowInner>>,
    ) {
        self.xconn.set_timestamp(ev.time);
        if ignores_xinput2_focus(ev.mode, ev.detail) {
            return;
        }
        let Some(win) = windows.get(&ev.event).and_then(Weak::upgrade) else {
            return;
        };
        if let Some(xim) = self.xim.as_mut() {
            xim.focus(ev.event);
        }
        if self.active_window != Some(ev.event) {
            self.active_window = Some(ev.event);
            win.state.lock().unwrap().has_focus = true;
            let wid = make_window_id(ev.event);
            self.events_sink.push_window_event(WindowEvent::Focused(true), wid);
            if let Some(st) = self.xkb.state_mut() {
                self.events_sink.push_window_event(
                    WindowEvent::ModifiersChanged(Modifiers::from(st.modifiers())),
                    wid,
                );
            }
        }
    }

    pub(super) fn on_xi_focus_out(
        &mut self,
        ev: &xinput::FocusOutEvent,
        windows: &HashMap<u32, Weak<X11WindowInner>>,
    ) {
        self.xconn.set_timestamp(ev.time);
        if ignores_xinput2_focus(ev.mode, ev.detail) || !windows.contains_key(&ev.event) {
            return;
        }
        self.collect_ime_events();
        self.composing_windows.remove(&ev.event);
        if let Some(xim) = self.xim.as_mut() {
            xim.unfocus(ev.event);
        }
        self.collect_ime_events();
        self.bump_ime_generation(ev.event);

        if self.active_window == Some(ev.event) {
            self.active_window = None;
            self.pressed_keys.clear();
            if let Some(win) = windows.get(&ev.event).and_then(Weak::upgrade) {
                win.state.lock().unwrap().has_focus = false;
            }
            let wid = make_window_id(ev.event);
            self.events_sink
                .push_window_event(WindowEvent::ModifiersChanged(Modifiers::default()), wid);
            self.events_sink.push_window_event(WindowEvent::Focused(false), wid);
        }
    }

    pub(super) fn on_xi_touch(
        &mut self,
        ev: &xinput::TouchBeginEvent,
        phase: TouchPhase,
        windows: &HashMap<u32, Weak<X11WindowInner>>,
    ) {
        self.xconn.set_timestamp(ev.time);
        if !windows.contains_key(&ev.event) {
            return;
        }
        self.events_sink.push_window_event(
            WindowEvent::Touch(Touch {
                device_id: DeviceId(u64::from(ev.deviceid)),
                phase,
                location: PhysicalPosition::new(fp1616_to_f64(ev.event_x), fp1616_to_f64(ev.event_y)),
                force: None,
                id: u64::from(ev.detail),
            }),
            make_window_id(ev.event),
        );
    }

    pub(super) fn on_xi_raw_motion(&mut self, ev: &xinput::RawMotionEvent) {
        if !self.allows_raw_device_events() {
            return;
        }
        let device_id = DeviceId(u64::from(ev.deviceid));
        let mut dx = 0.0;
        let mut dy = 0.0;
        let mut idx = 0usize;
        for (word_idx, &mask_word) in ev.valuator_mask.iter().enumerate() {
            for bit in 0..32u32 {
                if (mask_word & (1u32 << bit)) == 0 {
                    continue;
                }
                let axis = (word_idx as u32) * 32 + bit;
                let Some(&raw) = ev.axisvalues_raw.get(idx) else {
                    break;
                };
                idx += 1;
                let v = fp3232_to_f64(raw);
                if axis == 0 {
                    dx = v;
                } else if axis == 1 {
                    dy = v;
                }
                self.events_sink.push_device_event(DeviceEvent::Motion { axis, value: v }, device_id);
            }
        }
        if dx != 0.0 || dy != 0.0 {
            self.events_sink
                .push_device_event(DeviceEvent::MouseMotion { delta: (dx, dy) }, device_id);
        }
    }
}