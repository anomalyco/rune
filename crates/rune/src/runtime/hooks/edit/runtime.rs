//! `RuntimeCore` hook dispatchers backed by `EDIT_HOOK`.

use super::edit;
use crate::KeyEvent;
use crate::edit::EditOutcome;
use crate::el::{EditFn, Tx};
use crate::runtime::app_ime::{KeyboardEdit, KeyboardTarget};
use crate::runtime::{AppDriver, RuntimeCore, field_menu, frame, paint, selection};

impl RuntimeCore {
    #[inline]
    pub(in crate::runtime) fn with_focused_state_dyn(
        &mut self,
        app: &mut dyn AppDriver,
        cause: crate::InputCause,
        f: &mut dyn FnMut(crate::states::States<'_>, &EditFn, &mut Tx) -> EditOutcome,
        app_closure: bool,
        tx: &mut Tx,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.with_focused_state_dyn)(self, app, cause, f, app_closure, tx)
    }

    #[inline]
    pub(in crate::runtime) fn copy_or_cut_focused(
        &mut self,
        app: &mut dyn AppDriver,
        cut: bool,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.copy_or_cut_focused)(self, app, cut, one)
    }

    #[inline]
    pub(in crate::runtime) fn run_input_key(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.run_input_key)(self, app, ev, one)
    }

    #[inline]
    pub(in crate::runtime) fn run_focused_edit_commands(
        &mut self,
        app: &mut dyn AppDriver,
        cmds: &[crate::edit::EditCmd],
        read_only: bool,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.run_focused_edit_commands)(self, app, cmds, read_only, one)
    }

    #[inline]
    pub(in crate::runtime) fn try_focused_tab_edit(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        read_only: bool,
        key_platform: crate::KeyPlatform,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.try_focused_tab_edit)(self, app, ev, read_only, key_platform, one)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(in crate::runtime) fn try_focused_key_edit(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        commands: &crate::edit::KeyCommands,
        read_only: bool,
        key_platform: crate::KeyPlatform,
        ext_mod: bool,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.try_focused_key_edit)(self, app, ev, commands, read_only, key_platform, ext_mod, one)
    }

    #[inline]
    pub(in crate::runtime) fn paste_into_focused_field(
        &mut self,
        app: &mut dyn AppDriver,
        content: &crate::ClipboardContent,
        commit_content: bool,
        one: &mut Tx,
    ) -> (bool, bool) {
        let Some(h) = edit() else {
            return (false, false);
        };
        (h.paste_into_focused_field)(self, app, content, commit_content, one)
    }

    #[inline]
    pub(in crate::runtime) fn field_menu(
        &mut self,
        app: &mut dyn AppDriver,
        path: String,
        at: (f32, f32),
        hit_at: Option<(f32, f32)>,
        from_touch: bool,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.field_menu)(self, app, path, at, hit_at, from_touch, one)
    }

    #[inline]
    pub(in crate::runtime) fn build_field_menu(
        &self,
        app: &mut dyn AppDriver,
        i: usize,
        path: String,
        at: (f32, f32),
        hit_offset: Option<usize>,
    ) -> Option<(crate::PopupMenu, field_menu::FieldMenu)> {
        let h = edit()?;
        (h.build_field_menu)(self, app, i, path, at, hit_offset)
    }

    #[inline]
    pub(in crate::runtime) fn field_menu_pick(
        &mut self,
        app: &mut dyn AppDriver,
        menu: field_menu::FieldMenu,
        picked: &str,
        one: &mut Tx,
    ) {
        if let Some(h) = edit() {
            (h.field_menu_pick)(self, app, menu, picked, one);
        }
    }

    #[inline]
    pub(in crate::runtime) fn latch_field_menu_resolution(
        &mut self,
        app: &mut dyn AppDriver,
        picked: Option<String>,
        one: &mut Tx,
    ) {
        if let Some(h) = edit() {
            (h.latch_field_menu_resolution)(self, app, picked, one);
        }
    }

    #[inline]
    pub(in crate::runtime) fn finish_deferred_field_menu(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        end_of_frame: Option<&mut frame::EndOfFrameRequests>,
    ) {
        if let Some(h) = edit() {
            (h.finish_deferred_field_menu)(self, app, tx, end_of_frame);
        }
    }

    #[cfg(any(target_os = "ios", target_os = "windows", test))]
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    #[inline]
    pub(crate) fn can_perform_edit_action(
        &self,
        app: &mut dyn AppDriver,
        action: field_menu::EditAction,
    ) -> bool {
        if let Some(h) = edit() {
            return (h.can_perform_edit_action)(self, app, action);
        }
        match action {
            field_menu::EditAction::Paste => self.app_paste_handler().is_some(),
            field_menu::EditAction::Copy | field_menu::EditAction::SelectAll => {
                self.can_perform_selection_edit_action(action)
            }
            field_menu::EditAction::Cut
            | field_menu::EditAction::Undo
            | field_menu::EditAction::Redo => false,
        }
    }

    #[cfg(any(target_os = "ios", target_os = "windows", test))]
    #[inline]
    pub(crate) fn perform_edit_action(
        &mut self,
        app: &mut dyn AppDriver,
        action: field_menu::EditAction,
    ) -> bool {
        if action == field_menu::EditAction::Paste && self.has_input_waiting() {
            self.hidden_timer_frame(app);
            let wake_clock = self.polled_at();
            self.drain_hidden_input(app, wake_clock);
        }
        if let Some(h) = edit() {
            return (h.perform_edit_action)(self, app, action);
        }
        match action {
            field_menu::EditAction::Paste => {
                if self.app_paste_handler().is_some() {
                    self.queue_paste_request(None);
                    true
                } else {
                    false
                }
            }
            field_menu::EditAction::Copy | field_menu::EditAction::SelectAll => {
                self.perform_selection_edit_action(app, action)
            }
            field_menu::EditAction::Cut
            | field_menu::EditAction::Undo
            | field_menu::EditAction::Redo => false,
        }
    }

    #[inline]
    pub(in crate::runtime) fn run_ime(
        &mut self,
        app: &mut dyn AppDriver,
        ev: crate::Ime,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.run_ime)(self, app, ev, one)
    }

    #[inline]
    pub(in crate::runtime) fn finish_ime(
        &mut self,
        app: &mut dyn AppDriver,
        one: &mut Tx,
        reset_ime: bool,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.finish_ime)(self, app, one, reset_ime)
    }

    #[inline]
    pub(in crate::runtime) fn run_keyboard_edit(
        &mut self,
        app: &mut dyn AppDriver,
        target: KeyboardTarget,
        ev: KeyboardEdit,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.run_keyboard_edit)(self, app, target, ev, one)
    }

    #[inline]
    pub(in crate::runtime) fn run_keyboard_closed(
        &mut self,
        app: &mut dyn AppDriver,
        target: KeyboardTarget,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.run_keyboard_closed)(self, app, target, one)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(in crate::runtime) fn input_down(
        &mut self,
        ji: usize,
        at: (f32, f32),
        down_at: f64,
        second: bool,
        link: Option<usize>,
        direct: bool,
        activation: Option<crate::PressActivation>,
    ) {
        let Some(h) = edit() else {
            debug_assert!(false, "input_down dispatched without edit hook registered");
            return;
        };
        (h.input_down)(self, ji, at, down_at, second, link, direct, activation);
    }

    #[inline]
    pub(in crate::runtime) fn input_touch_down(
        &mut self,
        ji: usize,
        at: (f32, f32),
        down_at: f64,
        second: bool,
        link: Option<usize>,
    ) {
        let Some(h) = edit() else {
            debug_assert!(
                false,
                "input_touch_down dispatched without edit hook registered"
            );
            return;
        };
        (h.input_touch_down)(self, ji, at, down_at, second, link);
    }

    #[inline]
    pub(in crate::runtime) fn input_drag(&mut self, x: f32, y: f32, drag_move: bool) {
        if let Some(h) = edit() {
            (h.input_drag)(self, x, y, drag_move);
        }
    }

    #[inline]
    pub(in crate::runtime) fn focus_input(
        &mut self,
        app: &mut dyn AppDriver,
        path: String,
        x: f32,
        y: f32,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.focus_input)(self, app, path, x, y, one)
    }

    #[inline]
    pub(in crate::runtime) fn drag_field_handle_view(
        &mut self,
        app: &mut dyn AppDriver,
        x: f32,
        y: f32,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.drag_field_handle_view)(self, app, x, y)
    }

    #[inline]
    pub(in crate::runtime) fn step_text_drag_move(
        &mut self,
        x: f32,
        y: f32,
        allow_start_and_handoff: bool,
    ) {
        if let Some(h) = edit() {
            (h.step_text_drag_move)(self, x, y, allow_start_and_handoff);
        }
    }

    #[inline]
    pub(in crate::runtime) fn handoff_text_drag_to_drag_out(&mut self, at: (f32, f32)) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.handoff_text_drag_to_drag_out)(self, at)
    }

    #[inline]
    pub(in crate::runtime) fn finish_text_drag_on_release(&mut self, x: f32, y: f32) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.finish_text_drag_on_release)(self, x, y)
    }

    #[inline]
    pub(in crate::runtime) fn run_text_drag_drop(
        &mut self,
        app: &mut dyn AppDriver,
        drop: selection::drag::TextDragDrop,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.run_text_drag_drop)(self, app, drop, one)
    }

    #[inline]
    pub(in crate::runtime) fn run_text_drag_os_end(
        &mut self,
        app: &mut dyn AppDriver,
        path: &str,
        outcome: crate::DragOutcome,
        one: &mut Tx,
    ) -> bool {
        let Some(h) = edit() else {
            return false;
        };
        (h.run_text_drag_os_end)(self, app, path, outcome, one)
    }

    #[inline]
    pub(in crate::runtime) fn paint_text_field(&mut self, leaf: &mut paint::content::TextLeaf) {
        if let Some(h) = edit() {
            (h.paint_text_field)(self, leaf);
        }
    }
}
