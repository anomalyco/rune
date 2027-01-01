//! Win32 popup event draining and reactive parent-window move repositioning for
//! [`super::Win32PopupBackend`].

use rune_win32::Win32::Foundation::HWND;

use crate::popup::{BackendEvent, BackendKeyEvent, PopupId};

use super::Win32PopupBackend;
use super::input::Win32Event;
use super::machine::{
    Win32ParentMoveEntry, Win32PopupEffect, plan_win32_parent_move, step_reactive_move,
};
use super::window::{is_hwnd_iconic, is_hwnd_on_current_thread, move_resize_popup_hwnd};

impl Win32PopupBackend {
    pub(super) fn drain_events_impl(&mut self) -> Vec<BackendEvent> {
        let raw = self.inbox.drain();
        let mut out = Vec::with_capacity(raw.len());
        for ev in raw {
            match ev {
                Win32Event::ParentMoved => {
                    self.handle_parent_moved(&mut out);
                }
                other => {
                    let mapped = match other {
                        Win32Event::Configured { id, serial, rect } => {
                            BackendEvent::Configured { id, serial, rect }
                        }
                        Win32Event::Repositioned { id, token } => {
                            BackendEvent::Repositioned { id, token }
                        }
                        Win32Event::PreferredScale { id, scale_factor } => {
                            BackendEvent::PreferredFractionalScale { id, scale_factor }
                        }
                        Win32Event::PointerEnter { id, x, y } => {
                            BackendEvent::PointerEnter { id, x, y }
                        }
                        Win32Event::PointerMotion { id, x, y } => {
                            BackendEvent::PointerMotion { id, x, y }
                        }
                        Win32Event::PointerLeave { id } => BackendEvent::PointerLeave { id },
                        Win32Event::PointerButton {
                            id,
                            seat,
                            serial,
                            button,
                            pressed,
                            x,
                            y,
                        } => BackendEvent::PointerButton {
                            id,
                            seat,
                            serial,
                            button,
                            pressed,
                            x,
                            y,
                        },
                        Win32Event::PointerWheel { id, x, y, wheel } => {
                            BackendEvent::PointerWheel { id, x, y, wheel }
                        }
                        Win32Event::KeyboardFocus { id, focused } => {
                            BackendEvent::KeyboardFocus { id, focused }
                        }
                        Win32Event::KeyboardKey {
                            id,
                            seat,
                            serial,
                            physical,
                            logical,
                            text,
                            mods,
                            modifier_state,
                            pressed,
                            repeat,
                        } => BackendEvent::KeyboardKey(Box::new(BackendKeyEvent {
                            id,
                            seat,
                            serial,
                            physical,
                            logical,
                            text,
                            consumed_mods: crate::Mods::default(),
                            logical_modifier: None,
                            mods,
                            modifier_state,
                            pressed,
                            repeat,
                        })),
                        Win32Event::FileDrop { id, step } => BackendEvent::FileDrop { id, step },
                        Win32Event::OutsidePointerPress => BackendEvent::OutsidePointerPress,
                        Win32Event::ParentMoved => unreachable!("handled above"),
                        Win32Event::ParentMinimized => {
                            self.focused_grab_popup = None;
                            BackendEvent::ParentMinimized
                        }
                        Win32Event::ParentDeactivated => {
                            self.focused_grab_popup = None;
                            BackendEvent::ParentDeactivated
                        }
                        Win32Event::ParentClosed => {
                            self.focused_grab_popup = None;
                            BackendEvent::ParentClosed
                        }
                        Win32Event::ExternalHwndDestroyed { id } => {
                            self.teardown_popup(id, true);
                            BackendEvent::PopupDone { id }
                        }
                    };
                    out.push(mapped);
                }
            }
        }
        out
    }

    fn handle_parent_moved(&mut self, out: &mut Vec<BackendEvent>) {
        let snapshot: Vec<Win32ParentMoveEntry> = self
            .creation_order
            .iter()
            .filter_map(|&id| {
                let entry = self.popups.get(&id).filter(|e| e.state.is_live())?;
                Some(Win32ParentMoveEntry {
                    id,
                    parent_popup: entry.parent_popup,
                    reactive: entry.placement.is_reactive(),
                })
            })
            .collect();
        if snapshot.is_empty() {
            return;
        }
        let plan = plan_win32_parent_move(&snapshot);
        if plan.reposition.is_empty() {
            out.push(BackendEvent::ParentMoved);
            return;
        }
        let Some(root_hwnd) = self.parent_hwnd.filter(|&h| is_hwnd_on_current_thread(h)) else {
            out.push(BackendEvent::ParentMoved);
            return;
        };
        if is_hwnd_iconic(root_hwnd) {
            return;
        }
        let mut kept = Vec::with_capacity(plan.reposition.len());
        let mut failed = Vec::new();
        for id in plan.reposition {
            let parent_failed = self
                .popups
                .get(&id)
                .and_then(|e| e.parent_popup)
                .is_some_and(|pid| failed.contains(&pid));
            if !parent_failed && self.reposition_reactive_popup(root_hwnd, id, out) {
                kept.push(id);
            } else {
                failed.push(id);
            }
        }
        if kept.is_empty() {
            out.push(BackendEvent::ParentMoved);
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
            out.push(BackendEvent::ParentMovedPopup { id });
        }
    }

    fn reposition_reactive_popup(
        &mut self,
        root_hwnd: HWND,
        id: PopupId,
        out: &mut Vec<BackendEvent>,
    ) -> bool {
        let Some((parent_popup, placement, prev_scale, max_dim, req_bleed, prev_logical, destroyed)) =
            self.popups.get(&id).filter(|e| e.state.is_live()).map(|entry| {
                (
                    entry.parent_popup,
                    entry.placement,
                    entry.state.scale_factor().unwrap_or(1.0),
                    entry.max_dim(),
                    entry.requested_shadow_insets,
                    entry.state.logical_rect(),
                    entry.window_data.is_destroyed(),
                )
            })
        else {
            return false;
        };
        if destroyed {
            return false;
        }
        let Ok((owner_hwnd, parent_origin)) =
            self.resolve_owner_and_origin(root_hwnd, parent_popup)
        else {
            return false;
        };
        let (resolved, effective_bleed) = Self::resolve_placement_for_owner(
            owner_hwnd,
            parent_origin,
            &placement,
            prev_scale,
            max_dim,
            req_bleed,
        );
        let scale_changed = (prev_scale - resolved.scale_factor).abs() > f32::EPSILON;
        let logical_changed = prev_logical != Some(resolved.logical_rect);
        let next_serial = if logical_changed || scale_changed {
            self.alloc_configure_serial()
        } else {
            0
        };
        let Some((hwnd, effects)) = self.popups.get_mut(&id).map(|entry| {
            entry.effective_shadow_insets = effective_bleed;
            entry.window_data.set_scale(resolved.scale_factor);
            let eff = step_reactive_move(
                &mut entry.state,
                resolved.physical_rect,
                resolved.logical_rect,
                resolved.scale_factor,
                next_serial,
            );
            (entry.hwnd, eff)
        }) else {
            return false;
        };
        for effect in effects {
            match effect {
                Win32PopupEffect::MoveResizeNoActivate { rect } => {
                    move_resize_popup_hwnd(hwnd, rect);
                }
                Win32PopupEffect::EmitPreferredScale { scale_factor } => {
                    out.push(BackendEvent::PreferredFractionalScale { id, scale_factor });
                }
                Win32PopupEffect::EmitConfigured { rect, serial } => {
                    out.push(BackendEvent::Configured { id, serial, rect });
                }
                _ => {}
            }
        }
        true
    }
}
