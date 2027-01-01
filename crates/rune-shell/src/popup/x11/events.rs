//! X11 event translation and dispatch (pointer hover/motion/buttons/wheel, outside clicks,
//! keyboard keys, `FocusOut`, parent move/unmap/destroy, and keymap refresh) for
//! [`super::backend::X11PopupBackend`].

use rune_x11::{Event as XEvent, xproto::KeyButMask};

use crate::machine::Effects;
use crate::popup::{BackendEvent, BackendKeyEvent, PopupId, PopupInputKind};
use crate::{Key, KeyModifierState, Mods};

use super::backend::X11PopupBackend;
use super::geometry::{
    anchor_probe_root_point, physical_to_logical, resolve_x11_popup_geometry_with_shadow,
};
use super::keys::{
    decode_x11_modifiers, reconcile_x11_held_mod_sides, should_dismiss_on_x11_focus_out,
    translate_x11_key,
};
use super::machine::{
    X11GrabEvent, X11HitWindow, X11ParentMoveEntry, X11PointerCapture, X11PointerEffect,
    X11PopupEffect, clear_x11_pointer_capture, decode_x11_button, plan_x11_parent_move,
    route_x11_pointer_button, route_x11_pointer_motion, step_reactive_move,
};
use super::window::{key_but_mask_bits, notify_detail_u8, notify_mode_u8};

impl X11PopupBackend {
    #[doc(hidden)] pub fn dispatch_xevent(&mut self, ev: XEvent) {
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
                    self.handle_parent_moved(c.window, origin);
                }
            }

            XEvent::UnmapNotify(u) => {
                if self.parent_xid == Some(u.window) && !self.popups.is_empty() {
                    self.release_all_input();
                    self.push_event(BackendEvent::ParentMinimized);
                }
            }

            XEvent::DestroyNotify(d) => {
                if self.parent_xid == Some(d.window) {
                    self.release_all_input();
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
                    self.release_all_input();
                    self.push_event(BackendEvent::ParentDeactivated);
                }
            }

            XEvent::EnterNotify(e) => {
                if self.active_pointer_capture().is_some() {
                    return;
                }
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
                if self.active_pointer_capture().is_some() {
                    return;
                }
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
                let capture = self.active_pointer_capture();
                let effects = route_x11_pointer_motion(
                    i32::from(m.root_x),
                    i32::from(m.root_y),
                    &windows,
                    capture.as_ref(),
                    &mut self.hovered,
                );
                self.apply_pointer_effects(effects, None);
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

            XEvent::ClientMessage(cm) => {
                self.handle_xdnd_client_message(&cm);
            }

            XEvent::SelectionNotify(sn) => {
                self.handle_xdnd_selection_notify(&sn);
            }

            XEvent::Expose(e) if e.count == 0 => {
                if let Some(&id) = self.window_to_id.get(&e.window)
                    && let Some(surf) = self.popups.get_mut(&id).and_then(|p| p.surface.as_mut())
                {
                    surf.reblit_if_cpu();
                }
            }

            _ => {}
        }
    }

    #[doc(hidden)] pub fn hit_windows_snapshot(&self) -> Vec<X11HitWindow> {
        self.creation_order
            .iter()
            .filter_map(|id| {
                let entry = self.popups.get(id)?;
                if !entry.state.is_open() {
                    return None;
                }
                Some(X11HitWindow {
                    id: *id,
                    rect: entry.state.physical_rect()?,
                    passive: entry.state.is_passive(),
                    scale: entry.state.scale_factor().unwrap_or(1.0),
                })
            })
            .collect()
    }

    #[doc(hidden)] pub fn topmost_escape_target(&self) -> Option<PopupId> {
        self.creation_order.iter().copied().rev().find(|id| {
            self.popups.get(id).is_some_and(|e| {
                e.state.is_open() && !e.state.is_passive() && e.dismiss_on_escape
            })
        })
    }

    fn handle_parent_moved(&mut self, root_xid: u32, root_origin: (i32, i32)) {
        let snapshot: Vec<X11ParentMoveEntry> = self
            .creation_order
            .iter()
            .filter_map(|&id| {
                let entry = self.popups.get(&id).filter(|e| e.state.is_live())?;
                Some(X11ParentMoveEntry {
                    id,
                    parent_popup: entry.parent_popup,
                    reactive: entry.placement.is_reactive(),
                })
            })
            .collect();
        let plan = plan_x11_parent_move(&snapshot);
        let mut kept = Vec::with_capacity(plan.reposition.len());
        let mut failed = Vec::new();
        for id in plan.reposition {
            let parent_failed = self
                .popups
                .get(&id)
                .and_then(|e| e.parent_popup)
                .is_some_and(|pid| failed.contains(&pid));
            if !parent_failed && self.reposition_reactive_popup(root_xid, root_origin, id) {
                kept.push(id);
            } else {
                failed.push(id);
            }
        }
        if kept.is_empty() {
            self.push_event(BackendEvent::ParentMoved);
            return;
        }
        let dismiss_ids: Vec<PopupId> = if failed.is_empty() {
            plan.dismiss
        } else {
            self.creation_order
                .iter()
                .copied()
                .rev()
                .filter(|id| plan.dismiss.contains(id) || failed.contains(id))
                .collect()
        };
        for id in dismiss_ids {
            self.push_event(BackendEvent::ParentMovedPopup { id });
        }
    }

    fn reposition_reactive_popup(
        &mut self,
        root_xid: u32,
        root_origin: (i32, i32),
        id: PopupId,
    ) -> bool {
        let Some((parent_popup, placement, scale, max_dim, req_bleed, translucent, is_open, prev_logical)) =
            self.popups.get(&id).filter(|e| e.state.is_live()).map(|entry| {
                (
                    entry.parent_popup,
                    entry.placement,
                    entry.state.scale_factor().unwrap_or(1.0),
                    entry.max_dim(),
                    entry.requested_shadow_insets,
                    entry.translucent,
                    entry.state.is_open(),
                    entry.state.logical_rect(),
                )
            })
        else {
            return false;
        };
        let parent_origin = match parent_popup {
            None => root_origin,
            Some(_) => match self.resolve_parent_xid_and_origin(root_xid, parent_popup) {
                Ok((_, origin)) => origin,
                Err(_) => return false,
            },
        };
        let probe = anchor_probe_root_point(parent_origin, placement.anchor_rect(), scale);
        let Some(work_area) = self.conn.as_ref().map(|conn| conn.work_area_for_probe(probe)) else {
            return false;
        };
        let Some((resolved, effective_bleed)) = resolve_x11_popup_geometry_with_shadow(
            &placement,
            parent_origin,
            work_area,
            scale,
            max_dim,
            req_bleed,
            translucent,
        ) else {
            return false;
        };
        let next_serial = if prev_logical != Some(resolved.logical_rect) {
            self.alloc_configure_serial()
        } else {
            0
        };
        let Some((xwindow, effects)) = self.popups.get_mut(&id).map(|entry| {
            entry.effective_shadow_insets = effective_bleed;
            let eff = step_reactive_move(
                &mut entry.state,
                resolved.physical_rect,
                resolved.logical_rect,
                resolved.scale_factor,
                next_serial,
            );
            (entry.xwindow, eff)
        }) else {
            return false;
        };
        for effect in effects {
            match effect {
                X11PopupEffect::ConfigureGeometry { rect } => {
                    if let Some(conn) = self.conn.as_ref() {
                        conn.configure_geometry(xwindow, rect, is_open);
                    }
                }
                X11PopupEffect::EmitConfigured { rect, serial } => {
                    self.push_event(BackendEvent::Configured { id, serial, rect });
                }
                _ => {}
            }
        }
        true
    }
    fn release_all_input(&mut self) {
        self.apply_grab_event(X11GrabEvent::ReleaseAll);
        let effects = clear_x11_pointer_capture(
            self.popups.values_mut().map(|entry| &mut entry.state),
            &mut self.hovered,
        );
        self.apply_pointer_effects(effects, None);
    }

    fn active_pointer_capture(&self) -> Option<X11PointerCapture> {
        self.creation_order.iter().copied().rev().find_map(|id| {
            let entry = self.popups.get(&id)?;
            let buttons = entry.state.captured_buttons();
            if buttons.is_empty() {
                return None;
            }
            Some(X11PointerCapture {
                window: X11HitWindow {
                    id,
                    rect: entry.state.physical_rect()?,
                    passive: entry.state.is_passive(),
                    scale: entry.state.scale_factor().unwrap_or(1.0),
                },
                buttons: buttons.clone(),
            })
        })
    }

    fn apply_pointer_effects(
        &mut self,
        effects: Effects<X11PointerEffect>,
        press_mods: Option<(Mods, KeyModifierState)>,
    ) -> bool {
        let mut saw_outside_press = false;
        for effect in effects {
            match effect {
                X11PointerEffect::Enter { id, x, y } => {
                    self.push_event(BackendEvent::PointerEnter { id, x, y });
                }
                X11PointerEffect::Motion { id, x, y } => {
                    self.push_event(BackendEvent::PointerMotion { id, x, y });
                }
                X11PointerEffect::Leave { id } => {
                    self.push_event(BackendEvent::PointerLeave { id });
                }
                X11PointerEffect::SetCapture { id, buttons } => {
                    if let Some(entry) = self.popups.get_mut(&id) {
                        entry.state.set_captured_buttons(buttons);
                    }
                }
                X11PointerEffect::Button {
                    id,
                    button,
                    pressed,
                    x,
                    y,
                } => {
                    let serial = if pressed {
                        if let Some((mods, modifier_state)) = press_mods {
                            let _ = self.grab.update_modifiers(id, (mods, modifier_state));
                            self.push_event(BackendEvent::KeyboardModifiers {
                                id,
                                mods,
                                modifier_state,
                            });
                        }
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
                        x,
                        y,
                    });
                }
                X11PointerEffect::Wheel { id, x, y, wheel } => {
                    self.push_event(BackendEvent::PointerWheel { id, x, y, wheel });
                }
                X11PointerEffect::OutsidePress => {
                    saw_outside_press = true;
                    self.push_event(BackendEvent::OutsidePointerPress);
                }
            }
        }
        saw_outside_press
    }

    fn all_grabbed_dismiss_on_outside_click(&self) -> bool {
        self.popups
            .values()
            .filter(|e| e.state.is_open() && e.state.grab_attached())
            .all(|e| e.dismiss_on_outside_click)
    }

    fn handle_button_event(
        &mut self,
        detail: u8,
        root_x: i16,
        root_y: i16,
        state: KeyButMask,
        pressed: bool,
    ) {
        use super::machine::{X11GrabState, X11PointerAllow, decide_x11_pointer_allow};

        let mask_bits = key_but_mask_bits(state);
        if let Some(held_mod_sides) = self.grab.held_mod_sides_mut() {
            reconcile_x11_held_mod_sides(held_mod_sides, mask_bits);
        }
        let (mods, modifier_state) = decode_x11_modifiers(mask_bits);
        let is_outside_press = if let Some(action) = decode_x11_button(detail, mods) {
            let windows = self.hit_windows_snapshot();
            let capture = self.active_pointer_capture();
            let effects = route_x11_pointer_button(
                action,
                pressed,
                i32::from(root_x),
                i32::from(root_y),
                &windows,
                capture.as_ref(),
                &mut self.hovered,
            );
            self.apply_pointer_effects(effects, pressed.then_some((mods, modifier_state)))
        } else {
            false
        };
        let all_dismiss = self.all_grabbed_dismiss_on_outside_click();
        match decide_x11_pointer_allow(self.grab, is_outside_press, all_dismiss) {
            X11PointerAllow::None => {}
            X11PointerAllow::SyncPointer => {
                if let Some(conn) = self.conn.as_ref() {
                    conn.allow_sync_pointer();
                }
            }
            X11PointerAllow::ReplayAndUngrab => {
                // Transition to Ungrabbed without emitting a premature blur so `PopupHost` keeps
                // parent focus-restore semantics and tearing down nested popups does not briefly
                // re-grab an ancestor that is also about to dismiss.
                self.grab = X11GrabState::Ungrabbed;
                if let Some(conn) = self.conn.as_ref() {
                    conn.replay_pointer_and_ungrab();
                }
            }
        }
    }

    fn handle_key_event(&mut self, keycode: u8, state: KeyButMask, pressed: bool) {
        let mask_bits = key_but_mask_bits(state);
        let (pre_mods, pre_mod_state) = decode_x11_modifiers(mask_bits);
        let (eff_sym, base_sym) = self.conn.as_ref().map_or((None, None), |c| {
            c.lookup_keysym(keycode, pre_mods.shift, pre_mod_state.caps_lock())
        });
        let mut ungrabbed_mod_sides = 0u8;
        let held_mod_sides = self
            .grab
            .held_mod_sides_mut()
            .unwrap_or(&mut ungrabbed_mod_sides);
        let translated = translate_x11_key(
            keycode,
            eff_sym,
            base_sym,
            mask_bits,
            pressed,
            held_mod_sides,
        );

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
        if self
            .grab
            .update_modifiers(target_id, (translated.mods, translated.modifier_state))
        {
            self.push_event(BackendEvent::KeyboardModifiers {
                id: target_id,
                mods: translated.mods,
                modifier_state: translated.modifier_state,
            });
        }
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
