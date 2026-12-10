//! X11 event translation and dispatch (pointer hover/motion/buttons/wheel, outside clicks,
//! keyboard keys, `FocusOut`, parent move/unmap/destroy, and keymap refresh) for
//! [`super::backend::X11PopupBackend`].

use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::KeyButMask;

use crate::popup::{BackendEvent, BackendKeyEvent, PopupInputKind};
use crate::{Key, Mods};

use super::backend::X11PopupBackend;
use super::geometry::physical_to_logical;
use super::keys::{decode_x11_modifiers, should_dismiss_on_x11_focus_out, translate_x11_key};
use super::machine::{
    X11ButtonAction, X11GrabEvent, X11PointerHit, decode_x11_button, hit_test_root_point,
};
use super::window::{key_but_mask_bits, notify_detail_u8, notify_mode_u8};

impl X11PopupBackend {
    pub(super) fn dispatch_xevent(&mut self, ev: XEvent) {
        match ev {
            XEvent::MappingNotify(_) => {
                if let Some(conn) = self.conn.as_mut() {
                    conn.refresh_keymap();
                }
            }

            XEvent::ConfigureNotify(c) => {
                if self.parent_xid == Some(c.window)
                    && !self.popups.is_empty()
                    && let Some(origin) = self
                        .conn
                        .as_ref()
                        .and_then(|conn| conn.window_root_origin(c.window))
                    && self.last_parent_origin.is_some_and(|prev| prev != origin)
                {
                    self.last_parent_origin = Some(origin);
                    self.push_event(BackendEvent::ParentMoved);
                }
            }

            XEvent::UnmapNotify(u) => {
                if self.parent_xid == Some(u.window) && !self.popups.is_empty() {
                    self.apply_grab_event(X11GrabEvent::ReleaseAll);
                    self.push_event(BackendEvent::ParentMinimized);
                }
            }

            XEvent::DestroyNotify(d) => {
                if self.parent_xid == Some(d.window) {
                    self.apply_grab_event(X11GrabEvent::ReleaseAll);
                    self.push_event(BackendEvent::ParentClosed);
                } else if let Some(&id) = self.window_to_id.get(&d.window) {
                    self.teardown_popup(id, true);
                    self.push_event(BackendEvent::PopupDone { id });
                }
            }

            XEvent::FocusOut(f) => {
                let mode = notify_mode_u8(f.mode);
                let detail = notify_detail_u8(f.detail);
                if self.parent_xid == Some(f.event)
                    && !self.popups.is_empty()
                    && should_dismiss_on_x11_focus_out(mode, detail)
                {
                    self.apply_grab_event(X11GrabEvent::ReleaseAll);
                    self.push_event(BackendEvent::ParentDeactivated);
                }
            }

            XEvent::EnterNotify(e) => {
                let Some(&id) = self.window_to_id.get(&e.event) else {
                    return;
                };
                let Some(scale) = self.popups.get(&id).and_then(|p| p.state.scale_factor()) else {
                    return;
                };
                let (x, y) = physical_to_logical(i32::from(e.event_x), i32::from(e.event_y), scale);
                if let Some(prev) = self.hovered.replace(id)
                    && prev != id
                {
                    self.push_event(BackendEvent::PointerLeave { id: prev });
                }
                self.push_event(BackendEvent::PointerEnter { id, x, y });
            }

            XEvent::LeaveNotify(e) => {
                let Some(&id) = self.window_to_id.get(&e.event) else {
                    return;
                };
                let held = KeyButMask::BUTTON1 | KeyButMask::BUTTON2 | KeyButMask::BUTTON3;
                if !e.state.intersects(held) && self.hovered == Some(id) {
                    self.hovered = None;
                    self.push_event(BackendEvent::PointerLeave { id });
                }
            }

            XEvent::MotionNotify(m) => {
                let windows = self.hit_windows_snapshot();
                match hit_test_root_point(i32::from(m.root_x), i32::from(m.root_y), &windows) {
                    X11PointerHit::InsidePopup {
                        id,
                        local_x,
                        local_y,
                    } => {
                        if self.hovered != Some(id) {
                            if let Some(prev) = self.hovered.replace(id) {
                                self.push_event(BackendEvent::PointerLeave { id: prev });
                            }
                            self.push_event(BackendEvent::PointerEnter {
                                id,
                                x: local_x,
                                y: local_y,
                            });
                        } else {
                            self.push_event(BackendEvent::PointerMotion {
                                id,
                                x: local_x,
                                y: local_y,
                            });
                        }
                    }
                    X11PointerHit::OutsideAllPopups => {
                        if let Some(prev) = self.hovered.take() {
                            self.push_event(BackendEvent::PointerLeave { id: prev });
                        }
                    }
                }
            }

            XEvent::ButtonPress(b) => {
                self.handle_button_event(b.detail, b.root_x, b.root_y, b.state, true);
            }

            XEvent::ButtonRelease(b) => {
                self.handle_button_event(b.detail, b.root_x, b.root_y, b.state, false);
            }

            XEvent::KeyPress(k) => {
                self.handle_key_event(k.detail, k.state, true);
            }

            XEvent::KeyRelease(k) => {
                self.handle_key_event(k.detail, k.state, false);
            }

            _ => {}
        }
    }

    fn handle_button_event(
        &mut self,
        detail: u8,
        root_x: i16,
        root_y: i16,
        state: KeyButMask,
        pressed: bool,
    ) {
        let (mods, _) = decode_x11_modifiers(key_but_mask_bits(state));
        let Some(action) = decode_x11_button(detail, mods) else {
            return;
        };
        let windows = self.hit_windows_snapshot();
        match hit_test_root_point(i32::from(root_x), i32::from(root_y), &windows) {
            X11PointerHit::InsidePopup {
                id,
                local_x,
                local_y,
            } => match action {
                X11ButtonAction::Pointer(button) => {
                    let serial = if pressed {
                        self.alloc_input_serial(PopupInputKind::Pointer)
                    } else {
                        0
                    };
                    self.push_event(BackendEvent::PointerButton {
                        id,
                        seat: 1,
                        serial,
                        button,
                        pressed,
                        x: local_x,
                        y: local_y,
                    });
                }
                X11ButtonAction::Wheel(wheel) if pressed => {
                    self.push_event(BackendEvent::PointerWheel {
                        id,
                        x: local_x,
                        y: local_y,
                        wheel,
                    });
                }
                X11ButtonAction::Wheel(_) => {}
            },
            X11PointerHit::OutsideAllPopups => {
                if pressed && matches!(action, X11ButtonAction::Pointer(_)) {
                    self.push_event(BackendEvent::OutsidePointerPress);
                }
            }
        }
    }

    fn handle_key_event(&mut self, keycode: u8, state: KeyButMask, pressed: bool) {
        let mask_bits = key_but_mask_bits(state);
        let (mods, mod_state) = decode_x11_modifiers(mask_bits);
        let (eff_sym, base_sym) = self.conn.as_ref().map_or((None, None), |c| {
            c.lookup_keysym(keycode, mods.shift, mod_state.caps_lock())
        });
        let translated = translate_x11_key(keycode, eff_sym, base_sym, mask_bits, pressed);

        let is_plain_escape = pressed
            && translated
                .logical
                .as_ref()
                .is_some_and(|ev| ev.key == Key::Escape && ev.mods == Mods::default());

        let target = self.grab.owner().or_else(|| {
            is_plain_escape
                .then(|| self.topmost_escape_target())
                .flatten()
        });
        let Some(target_id) = target else {
            return;
        };
        let serial = if pressed {
            self.alloc_input_serial(PopupInputKind::Keyboard)
        } else {
            0
        };
        self.push_event(BackendEvent::KeyboardKey(Box::new(BackendKeyEvent {
            id: target_id,
            seat: 1,
            serial,
            physical: translated.physical,
            logical: translated.logical,
            text: translated.text,
            consumed_mods: translated.consumed_mods,
            logical_modifier: translated.logical_modifier,
            mods: translated.mods,
            modifier_state: translated.modifier_state,
            pressed,
            repeat: false,
        })));
    }
}