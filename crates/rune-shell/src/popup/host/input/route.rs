use super::super::runtime::PopupKeyDispatch;
use super::super::expand_surface_rect;
use super::{HostPointerEffect, HostPointerEvent, HostPointerFocus, PopupHost, step_host_pointer};
use crate::input::host_events::WheelInput;
use crate::machine::Effects;
use crate::popup::machine::PopupEvent;
use crate::popup::types::{
    PopupAnchorRect, PopupDismissReason, PopupId, PopupInputKind, PopupNotification,
};
use crate::runtime::{TouchPhase, Unhandled};
use crate::time::Instant;
use crate::{Key, KeyEvent, KeyModifierState, Modifier, Mods, PhysicalKeyCode, PointerButton};

impl PopupHost {
    fn mapped_geometry(&self, id: PopupId) -> Option<(PopupAnchorRect, f32)> {
        let entry = self.entries.get(&id)?;
        if !entry.state.is_mapped() {
            return None;
        }
        let rect = expand_surface_rect(entry.state.rect()?, self.effective_shadow_insets(id));
        Some((rect, entry.effective_scale(self.scale_factor)))
    }

    fn finish_content_input(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale: f32,
        now: Instant,
    ) {
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let (shell_close, user_close, became_dirty) = {
            let Some(entry) = self.entries.get_mut(&id) else {
                return;
            };
            let Some(content) = entry.content.as_deref_mut() else {
                return;
            };
            content.flush_input(rect, scale, dark, srgb, now);
            let shell = content.take_shell_close();
            let user = content.take_user_close_request();
            let dirty = content.is_dirty();
            if dirty {
                entry.frame_wait.on_new_work();
            }
            (shell, user, dirty)
        };
        if became_dirty {
            self.reset_frame_retry();
        }
        if shell_close {
            self.dismiss(id, PopupDismissReason::Programmatic);
        } else if user_close {
            self.dismiss(id, PopupDismissReason::Escape);
        }
    }

    fn apply_host_pointer_effects(&mut self, effects: Effects<HostPointerEffect>, now: Instant) {
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        for effect in effects {
            match effect {
                HostPointerEffect::Leave(prev_id) => {
                    let Some((rect, scale)) = self.mapped_geometry(prev_id) else {
                        continue;
                    };
                    if let Some(content) = self
                        .entries
                        .get_mut(&prev_id)
                        .and_then(|e| e.content.as_deref_mut())
                    {
                        content.ensure_laid_out(rect, scale, dark, srgb, now);
                        content.pointer_leave();
                    }
                    self.finish_content_input(prev_id, rect, scale, now);
                }
                HostPointerEffect::Cancel(cancel_id) => {
                    let mapped = self.mapped_geometry(cancel_id);
                    if let Some(content) = self
                        .entries
                        .get_mut(&cancel_id)
                        .and_then(|e| e.content.as_deref_mut())
                    {
                        if let Some((rect, scale)) = mapped {
                            content.ensure_laid_out(rect, scale, dark, srgb, now);
                        }
                        content.cancel_pointer();
                    }
                    if let Some((rect, scale)) = mapped {
                        self.finish_content_input(cancel_id, rect, scale, now);
                    }
                }
                HostPointerEffect::Move { id, x, y } => {
                    let Some((rect, scale)) = self.mapped_geometry(id) else {
                        continue;
                    };
                    let moved = self
                        .entries
                        .get_mut(&id)
                        .and_then(|e| e.content.as_deref_mut())
                        .is_some_and(|content| {
                            content.ensure_laid_out(rect, scale, dark, srgb, now);
                            content.pointer_move(x, y)
                        });
                    if moved {
                        self.finish_content_input(id, rect, scale, now);
                    }
                }
            }
        }
    }

    #[doc(hidden)] pub fn route_pointer_move(&mut self, id: PopupId, x: f32, y: f32, now: Instant) {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return;
        }
        let effects =
            step_host_pointer(&mut self.pointer_focus, HostPointerEvent::Move { id, x, y });
        self.apply_host_pointer_effects(effects, now);
    }

    #[doc(hidden)] pub fn route_pointer_leave(&mut self, id: PopupId, now: Instant) {
        let effects = step_host_pointer(&mut self.pointer_focus, HostPointerEvent::Leave { id });
        self.apply_host_pointer_effects(effects, now);
    }

    #[doc(hidden)] pub fn route_pointer_cancel(&mut self, id: PopupId, now: Instant) {
        let effects = step_host_pointer(&mut self.pointer_focus, HostPointerEvent::Cancel { id });
        self.apply_host_pointer_effects(effects, now);
    }

    fn dismiss_outside_click_descendants(&mut self, ancestor: PopupId) {
        for child in self.direct_live_children_reverse(ancestor) {
            let wants_dismiss = self
                .entries
                .get(&child)
                .is_some_and(|e| e.state.is_open() && e.dismiss_on_outside_click);
            if wants_dismiss {
                self.dismiss(child, PopupDismissReason::OutsideClick);
            } else {
                self.dismiss_outside_click_descendants(child);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn route_pointer_button(
        &mut self,
        id: PopupId,
        seat: u32,
        serial: u32,
        button: PointerButton,
        pressed: bool,
        x: f32,
        y: f32,
        now: Instant,
    ) {
        if pressed {
            let _ = self.serials.record(seat, serial, PopupInputKind::Pointer);
        }
        self.push_notification(PopupNotification::PointerButtonOnPopup {
            id,
            seat,
            serial,
            pressed,
            x,
            y,
        });
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return;
        }
        // Clicking an ancestor menu row while a child submenu is open unwinds only descendants
        // opting into outside-click dismissal in strict topmost-first order, keeping `id` live so
        // its row handler still fires and may safely open a sibling grabbed submenu.
        if pressed {
            self.dismiss_outside_click_descendants(id);
        }
        let effects =
            step_host_pointer(&mut self.pointer_focus, HostPointerEvent::Move { id, x, y });
        for effect in effects {
            if let HostPointerEffect::Leave(prev_id) = effect
                && let Some((prect, pscale)) = self.mapped_geometry(prev_id)
            {
                let dark = self.system_dark;
                let srgb = self.srgb_blend;
                if let Some(content) = self
                    .entries
                    .get_mut(&prev_id)
                    .and_then(|e| e.content.as_deref_mut())
                {
                    content.ensure_laid_out(prect, pscale, dark, srgb, now);
                    content.pointer_leave();
                }
                self.finish_content_input(prev_id, prect, pscale, now);
            }
        }
        let Some((rect, scale)) = self.mapped_geometry(id) else {
            return;
        };
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let delivered = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .is_some_and(|content| {
                content.ensure_laid_out(rect, scale, dark, srgb, now);
                content.pointer_button(x, y, button, pressed)
            });
        if delivered {
            self.finish_content_input(id, rect, scale, now);
        }
    }

    #[doc(hidden)] pub fn route_pointer_wheel(
        &mut self,
        id: PopupId,
        x: f32,
        y: f32,
        wheel: WheelInput,
        now: Instant,
    ) {
        let Some((rect, scale)) = self.mapped_geometry(id) else {
            return;
        };
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let delivered = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .is_some_and(|content| {
                content.ensure_laid_out(rect, scale, dark, srgb, now);
                content.sync_idle_clock(now);
                content.pointer_wheel(x, y, wheel)
            });
        if delivered {
            self.finish_content_input(id, rect, scale, now);
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn route_touch(
        &mut self,
        id: PopupId,
        seat: u32,
        serial: u32,
        touch_id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        now: Instant,
    ) {
        if phase == TouchPhase::Started {
            let _ = self.serials.record(seat, serial, PopupInputKind::Touch);
        }
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return;
        }
        if phase == TouchPhase::Started {
            self.dismiss_outside_click_descendants(id);
            if let HostPointerFocus::OnPopup(prev_id) = self.pointer_focus
                && prev_id != id
            {
                let effects = step_host_pointer(
                    &mut self.pointer_focus,
                    HostPointerEvent::Leave { id: prev_id },
                );
                self.apply_host_pointer_effects(effects, now);
            }
        }
        let Some((rect, scale)) = self.mapped_geometry(id) else {
            return;
        };
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let delivered = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .is_some_and(|content| {
                content.ensure_laid_out(rect, scale, dark, srgb, now);
                content.sync_idle_clock(now);
                content.touch(touch_id, phase, x, y, now)
            });
        if delivered {
            self.finish_content_input(id, rect, scale, now);
        }
    }

    #[doc(hidden)] pub fn route_keyboard_focus(&mut self, id: PopupId, focused: bool, now: Instant) {
        if !self.entries.contains_key(&id) {
            return;
        }
        self.step_popup_at(id, PopupEvent::KeyboardFocusChanged { focused }, now);
        self.push_notification(PopupNotification::KeyboardFocusChanged { id, focused });
        if let Some(content) = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
        {
            content.window_focus(focused);
        }
        if let Some((rect, scale)) = self.mapped_geometry(id) {
            self.finish_content_input(id, rect, scale, now);
        }
    }

    #[doc(hidden)] pub fn route_keyboard_modifiers(
        &mut self,
        id: PopupId,
        mods: Mods,
        modifier_state: KeyModifierState,
        now: Instant,
    ) {
        let Some((rect, scale)) = self.mapped_geometry(id) else {
            return;
        };
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let queued = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .is_some_and(|content| {
                content.ensure_laid_out(rect, scale, dark, srgb, now);
                content.set_modifiers(mods, modifier_state)
            });
        if queued {
            self.finish_content_input(id, rect, scale, now);
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn route_keyboard_key(
        &mut self,
        id: PopupId,
        seat: u32,
        serial: u32,
        physical: Option<PhysicalKeyCode>,
        logical: Option<KeyEvent>,
        text: Option<String>,
        consumed_mods: Mods,
        logical_modifier: Option<Modifier>,
        mods: Mods,
        modifier_state: KeyModifierState,
        pressed: bool,
        repeat: bool,
        now: Instant,
    ) {
        if pressed && !repeat {
            let _ = self.serials.record(seat, serial, PopupInputKind::Keyboard);
        }
        let Some((is_open, dismiss_on_escape, has_content)) = self
            .entries
            .get(&id)
            .map(|e| (e.state.is_open(), e.dismiss_on_escape, e.content.is_some()))
        else {
            return;
        };
        if !is_open {
            return;
        }
        let is_plain_escape = pressed
            && !repeat
            && logical
                .as_ref()
                .is_some_and(|ev| ev.key == Key::Escape && ev.mods == Mods::default());

        let mapped = self.mapped_geometry(id);
        if !has_content || mapped.is_none() {
            if is_plain_escape && dismiss_on_escape {
                self.dismiss(id, PopupDismissReason::Escape);
            }
            return;
        }
        let Some((rect, scale)) = mapped else {
            return;
        };
        let unhandled = (is_plain_escape && dismiss_on_escape).then_some(Unhandled::Close);
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let queued = self
            .entries
            .get_mut(&id)
            .and_then(|e| e.content.as_deref_mut())
            .is_some_and(|content| {
                content.ensure_laid_out(rect, scale, dark, srgb, now);
                content.keyboard_key(PopupKeyDispatch {
                    physical,
                    logical,
                    text,
                    consumed_mods,
                    logical_modifier,
                    mods,
                    modifier_state,
                    pressed,
                    repeat,
                    unhandled,
                })
            });
        if queued {
            self.finish_content_input(id, rect, scale, now);
        } else if is_plain_escape && dismiss_on_escape {
            self.dismiss(id, PopupDismissReason::Escape);
        }
    }
}
