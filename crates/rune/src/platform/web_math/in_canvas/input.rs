//! Pointer, wheel, keyboard, outside-press, and interactive chrome routing for
//! [`InCanvasManager`].

use crate::el::Cursor;
use crate::input::host_events::{self, ButtonAction, MouseButtonInput, WheelInput};
use crate::runtime::RuntimeCore;
use crate::{Mods, PointerButton, ResizeEdge};

use super::HitRegion;
use super::host::InCanvasManager;
use super::slot::Slot;
use super::machine::{
    self, InteractionEffect, InteractionEvent, InteractionState, MoveConstraints,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PointerOutcome {
    /// True when an in-canvas window/overlay (or active drag/resize) consumed the move.
    pub(crate) consumed: bool,
    /// True when a redraw is required.
    pub(crate) redraw: bool,
    /// Cursor requested by the hit chrome or window content when `consumed` is `true`.
    pub(crate) cursor: Option<Cursor>,
}

/// Result of routing a mouse button press or release through [`InCanvasManager::mouse_button`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MouseOutcome {
    /// True when an in-canvas window/overlay (or chrome) consumed the event.
    pub(crate) consumed: bool,
    /// True when a redraw is required.
    pub(crate) redraw: bool,
    /// True when focus moved between primary and an in-canvas entry.
    pub(crate) focus_changed: bool,
    /// Whether the primary canvas window should now consider itself focused (given `host_focused`).
    pub(crate) primary_focused: bool,
    /// Resulting mouse action when content handled the button.
    pub(crate) action: Option<ButtonAction>,
    /// True when the event touched a text field inside the focused window.
    pub(crate) focus_text_field: bool,
    /// True when an interactive drag/resize/close requests an updated cursor.
    pub(crate) cursor: Option<Cursor>,
}


impl InCanvasManager {
    pub(crate) fn hit_test_top(&self, pos: (f32, f32)) -> Option<(usize, HitRegion)> {
        for &idx in self.z_order.iter().rev() {
            let Some(slot) = self.slots.get(idx).and_then(Option::as_ref) else {
                continue;
            };
            if let Some(hit) = slot.hit_test(pos) {
                return Some((idx, hit));
            }
        }
        None
    }

    fn move_constraints_for(&self, idx: usize) -> MoveConstraints {
        match self.slots.get(idx).and_then(Option::as_ref) {
            Some(Slot::Window(win)) => {
                let metrics = win.metrics();
                MoveConstraints {
                    canvas: self.canvas_size,
                    min_content: win.min_content(),
                    max_content: win.max_content(),
                    aspect: win.aspect_ratio(),
                    titled: metrics.titled,
                    close_rect: metrics.close_button_rect(win.outer()),
                }
            }
            _ => MoveConstraints {
                canvas: self.canvas_size,
                min_content: (1.0, 1.0),
                max_content: None,
                aspect: None,
                titled: false,
                close_rect: None,
            },
        }
    }

    pub(super) fn start_titlebar_drag(&mut self, idx: usize, pos: (f32, f32)) {
        let Some(Slot::Window(win)) = self.slots.get(idx).and_then(Option::as_ref) else {
            return;
        };
        let frame = win.outer();
        self.pointer_capture = None;
        self.interaction = InteractionState::Idle;
        let _ = machine::step(
            &mut self.interaction,
            InteractionEvent::PointerDown { slot: idx, hit: HitRegion::TitleBar, pos, frame },
        );
    }

    pub(super) fn start_resize_drag(&mut self, idx: usize, edge: ResizeEdge, pos: (f32, f32)) {
        let Some(Slot::Window(win)) = self.slots.get(idx).and_then(Option::as_ref) else {
            return;
        };
        let frame = win.outer();
        self.pointer_capture = None;
        self.interaction = InteractionState::Idle;
        let _ = machine::step(
            &mut self.interaction,
            InteractionEvent::PointerDown { slot: idx, hit: HitRegion::Resize(edge), pos, frame },
        );
    }

    fn clear_hover(&mut self) -> bool {
        let mut changed = self.close_hovered.take().is_some();
        if let Some(prev) = self.hovered.take()
            && let Some(slot) = self.slots.get_mut(prev).and_then(Option::as_mut)
            && let Some(rt) = slot.rt_mut()
        {
            rt.pointer_leave();
            changed = true;
        }
        if changed {
            self.dirty_composite = true;
        }
        changed
    }

    /// Routes a logical canvas pointer move.
    pub(crate) fn pointer_move(&mut self, pos: (f32, f32)) -> PointerOutcome {
        self.last_pointer = Some(pos);
        if let Some(active_slot) = self.interaction.slot() {
            let constraints = self.move_constraints_for(active_slot);
            let effects = machine::step(
                &mut self.interaction,
                InteractionEvent::PointerMove { pos, constraints },
            );
            let mut cursor = None;
            let mut redraw = false;
            for eff in effects {
                match eff {
                    InteractionEffect::SetFrame { slot, frame } => {
                        let canvas = self.canvas_size;
                        let scale = self.scale;
                        if let Some(Slot::Window(win)) = self.slots.get_mut(slot).and_then(Option::as_mut)
                            && win.outer() != frame
                        {
                            win.set_outer_rect(frame, canvas, scale);
                            self.dirty_composite = true;
                            redraw = true;
                        }
                    }
                    InteractionEffect::SetCursor(c) => cursor = Some(c),
                    InteractionEffect::Repaint => {
                        self.dirty_composite = true;
                        redraw = true;
                    }
                    _ => {}
                }
            }
            return PointerOutcome { consumed: true, redraw, cursor };
        }
        if let Some(cap) = self.pointer_capture
            && let Some(slot) = self.slots.get_mut(cap).and_then(Option::as_mut)
        {
            let content = slot.content();
            let lx = pos.0 - content[0];
            let ly = pos.1 - content[1];
            let mut changed = false;
            slot.with_driver(&mut |rt, app| {
                changed = rt.observe_pointer(app, lx, ly);
            });
            let cursor = slot.rt().map(RuntimeCore::cursor);
            return PointerOutcome { consumed: true, redraw: changed, cursor };
        }
        let Some((idx, hit)) = self.hit_test_top(pos) else {
            let redraw = self.clear_hover();
            return PointerOutcome { consumed: false, redraw, cursor: None };
        };
        let mut redraw = false;
        let next_close = matches!(hit, HitRegion::CloseButton).then_some(idx);
        if self.close_hovered != next_close {
            self.close_hovered = next_close;
            self.dirty_composite = true;
            redraw = true;
        }
        if self.hovered != Some(idx) {
            if let Some(prev) = self.hovered.take()
                && let Some(slot) = self.slots.get_mut(prev).and_then(Option::as_mut)
                && let Some(rt) = slot.rt_mut()
            {
                rt.pointer_leave();
                redraw = true;
            }
            self.hovered = Some(idx);
        }
        if let Some(c) = machine::hover_cursor(hit) {
            if let Some(slot) = self.slots.get_mut(idx).and_then(Option::as_mut)
                && let Some(rt) = slot.rt_mut()
            {
                rt.pointer_leave();
            }
            return PointerOutcome { consumed: true, redraw, cursor: Some(c) };
        }
        if let Some(slot) = self.slots.get_mut(idx).and_then(Option::as_mut) {
            let content = slot.content();
            let lx = pos.0 - content[0];
            let ly = pos.1 - content[1];
            let mut moved = false;
            slot.with_driver(&mut |rt, app| {
                moved = rt.observe_pointer(app, lx, ly);
            });
            let cursor = slot.rt().map(RuntimeCore::cursor);
            return PointerOutcome { consumed: true, redraw: redraw || moved, cursor };
        }
        PointerOutcome::default()
    }

    /// Clears hover state when the pointer leaves the browser canvas.
    pub(crate) fn pointer_leave(&mut self) -> bool {
        self.clear_hover()
    }

    /// Routes a mouse button press or release at `self.last_pointer`.
    pub(crate) fn mouse_button(
        &mut self,
        button: PointerButton,
        pressed: bool,
        mods: Mods,
        is_mac: bool,
        control_click: &mut bool,
    ) -> MouseOutcome {
        let mut out = MouseOutcome {
            primary_focused: self.primary_should_have_focus(),
            ..Default::default()
        };
        let Some(pos) = self.last_pointer else {
            return out;
        };
        if !pressed && let Some(active_slot) = self.interaction.slot() {
            let close_rect = self
                .slots
                .get(active_slot)
                .and_then(Option::as_ref)
                .and_then(|s| s.metrics().close_button_rect(s.outer()));
            let effects = machine::step(
                &mut self.interaction,
                InteractionEvent::PointerUp { pos, close_rect },
            );
            let mut removed = Vec::new();
            for eff in effects {
                match eff {
                    InteractionEffect::RequestClose(slot) => {
                        if self.close_window_slot(slot, true, &mut removed) {
                            out.focus_changed = true;
                        }
                        out.redraw = true;
                    }
                    InteractionEffect::SetCursor(c) => out.cursor = Some(c),
                    InteractionEffect::Repaint => {
                        self.dirty_composite = true;
                        out.redraw = true;
                    }
                    _ => {}
                }
            }
            out.consumed = true;
            out.primary_focused = self.primary_should_have_focus();
            return out;
        }
        if !pressed && let Some(cap) = self.pointer_capture.take() {
            if let Some(slot) = self.slots.get_mut(cap).and_then(Option::as_mut) {
                let content = slot.content();
                let lx = pos.0 - content[0];
                let ly = pos.1 - content[1];
                let mut action = None;
                slot.with_driver(&mut |rt, app| {
                    action = Some(host_events::mouse_button_core(
                        rt,
                        app,
                        MouseButtonInput {
                            x: lx,
                            y: ly,
                            button,
                            pressed: false,
                            mods,
                            ctrl_click_is_secondary: is_mac,
                            queue_mods_on_primary_down: false,
                        },
                        control_click,
                    ));
                    let _ = rt.frame(app, 0.0);
                });
                out.action = action;
                out.cursor = slot.rt().map(RuntimeCore::cursor);
                out.consumed = true;
                out.redraw = true;
            }
            out.primary_focused = self.primary_should_have_focus();
            return out;
        }
        if pressed {
            let hit = self.hit_test_top(pos);
            let hit_slot = hit.map(|(idx, _)| idx);
            // Notify visible overlays that registered `on_outside_press` when pressing elsewhere.
            // `z_order` and `slots` are disjoint fields: walk the order in place, no per-press clone.
            for &idx in &self.z_order {
                if hit_slot == Some(idx) {
                    continue;
                }
                if let Some(Slot::Overlay(ov)) = self.slots.get_mut(idx).and_then(Option::as_mut)
                    && ov.visible()
                    && !super::point_in_rect(ov.rect(), pos)
                    && ov.fire_outside_press(button)
                {
                    out.redraw = true;
                }
            }
            let Some((idx, region)) = hit else {
                if self.set_focus(None) {
                    out.focus_changed = true;
                    out.redraw = true;
                }
                out.primary_focused = self.primary_should_have_focus();
                return out;
            };
            self.raise_slot(idx);
            let wants_focus = self
                .slots
                .get(idx)
                .and_then(Option::as_ref)
                .is_some_and(Slot::accepts_focus);
            if wants_focus && self.set_focus(Some(idx)) {
                out.focus_changed = true;
            }
            if button == PointerButton::Primary && !matches!(region, HitRegion::Content) {
                let frame = self.slots[idx].as_ref().map_or([0.0; 4], Slot::outer);
                let effects = machine::step(
                    &mut self.interaction,
                    InteractionEvent::PointerDown { slot: idx, hit: region, pos, frame },
                );
                for eff in effects {
                    match eff {
                        InteractionEffect::SetCursor(c) => out.cursor = Some(c),
                        InteractionEffect::Repaint => self.dirty_composite = true,
                        _ => {}
                    }
                }
                out.consumed = true;
                out.redraw = true;
                out.primary_focused = self.primary_should_have_focus();
                return out;
            }
            if matches!(region, HitRegion::Content) {
                self.pointer_capture = Some(idx);
                if let Some(slot) = self.slots.get_mut(idx).and_then(Option::as_mut) {
                    let content = slot.content();
                    let lx = pos.0 - content[0];
                    let ly = pos.1 - content[1];
                    let mut action = None;
                    let mut focused_field = false;
                    slot.with_driver(&mut |rt, app| {
                        let _ = rt.observe_pointer(app, lx, ly);
                        let act = host_events::mouse_button_core(
                            rt,
                            app,
                            MouseButtonInput {
                                x: lx,
                                y: ly,
                                button,
                                pressed: true,
                                mods,
                                ctrl_click_is_secondary: is_mac,
                                queue_mods_on_primary_down: true,
                            },
                            control_click,
                        );
                        if matches!(act, ButtonAction::PrimaryDown) {
                            focused_field = rt.web_focus_field(app);
                        }
                        let _ = rt.frame(app, 0.0);
                        action = Some(act);
                    });
                    out.action = action;
                    out.focus_text_field = focused_field;
                    out.cursor = slot.rt().map(RuntimeCore::cursor);
                }
                out.consumed = true;
                out.redraw = true;
                out.primary_focused = self.primary_should_have_focus();
                return out;
            }
            out.consumed = true;
            out.redraw = true;
        }
        out.primary_focused = self.primary_should_have_focus();
        out
    }

    /// Routes a mouse wheel event to the topmost visible window under `self.last_pointer`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn mouse_wheel(
        &mut self,
        input: WheelInput,
        document: bool,
        fit_height: bool,
    ) -> Option<(bool, Option<bool>)> {
        self.mouse_wheel_with_inverted(input, document, fit_height, None)
    }

    /// Routes a mouse wheel event with optional OS direction-inversion metadata to the topmost
    /// visible window under `self.last_pointer`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn mouse_wheel_with_inverted(
        &mut self,
        input: WheelInput,
        document: bool,
        fit_height: bool,
        inverted: Option<bool>,
    ) -> Option<(bool, Option<bool>)> {
        self.mouse_wheel_at(input, document, fit_height, inverted, None)
    }

    /// Routes a mouse wheel event at an explicit canvas-space `point` (falling back to
    /// `self.last_pointer` when absent) to the topmost visible window under it, without
    /// fabricating persistent hover state when no pointer is currently tracked.
    pub(crate) fn mouse_wheel_at(
        &mut self,
        input: WheelInput,
        document: bool,
        fit_height: bool,
        inverted: Option<bool>,
        point: Option<(f32, f32)>,
    ) -> Option<(bool, Option<bool>)> {
        let pos = point.filter(|(x, y)| x.is_finite() && y.is_finite()).or(self.last_pointer)?;
        let (idx, region) = self.hit_test_top(pos)?;
        if !matches!(region, HitRegion::Content) {
            return Some((false, Some(true)));
        }
        let slot = self.slots.get_mut(idx)?.as_mut()?;
        let content = slot.content();
        let lx = pos.0 - content[0];
        let ly = pos.1 - content[1];
        let has_tracked = self.last_pointer.is_some();
        let mut res = (false, None);
        slot.with_driver(&mut |rt, app| {
            if has_tracked {
                let _ = rt.observe_pointer(app, lx, ly);
            }
            res = host_events::web_wheel_at(rt, input, document, fit_height, inverted, Some((lx, ly)));
        });
        Some(res)
    }

    /// Routes a winit keyboard event to the focused in-canvas window/overlay, if any.
    pub(crate) fn keyboard(
        &mut self,
        event: &winit::event::KeyEvent,
        mods: winit::keyboard::ModifiersState,
    ) -> Option<bool> {
        let idx = self.focused?;
        let slot = self.slots.get_mut(idx)?.as_mut()?;
        let mut redraw = false;
        slot.with_driver(&mut |rt, app| {
            redraw = host_events::keyboard(rt, app, event, mods, None, false);
            if redraw {
                let _ = rt.frame(app, 0.0);
            }
        });
        Some(redraw)
    }
}
