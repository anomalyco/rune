//! Keyboard, IME, focused-field editing and clipboard paste routing.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use super::*;
#[doc(hidden)] pub mod focused;
#[doc(hidden)] pub mod scroll;
#[doc(hidden)] pub mod smart_period; mod ime_hints;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommandDispatch {
    NormalKey,
    RunCommands,
    SuppressText,
}

fn classify_command_dispatch(ev: &KeyEvent, commands: &crate::edit::KeyCommands) -> CommandDispatch {
    use crate::edit::{EditCmd, Key};
    if !commands.from_selector {
        return CommandDispatch::NormalKey;
    }
    match &ev.key {
        Key::Text(_) => {
            if commands.cmds.is_empty() { CommandDispatch::SuppressText } else { CommandDispatch::RunCommands }
        }
        Key::Enter => match commands.cmds.as_slice() {
            [] | [EditCmd::InsertNewline] | [EditCmd::InsertNewlineIgnoringFieldEditor] | [EditCmd::InsertLineBreak] => {
                CommandDispatch::NormalKey
            }
            _ => CommandDispatch::RunCommands,
        },
        Key::Tab => match commands.cmds.as_slice() {
            [] | [EditCmd::InsertTab] | [EditCmd::InsertBacktab] => CommandDispatch::NormalKey,
            _ => CommandDispatch::RunCommands,
        },
        Key::Home | Key::End => match commands.cmds.as_slice() {
            [] | [EditCmd::MoveToBeginningOfDocument { .. }] | [EditCmd::MoveToEndOfDocument { .. }] => {
                CommandDispatch::NormalKey
            }
            _ => CommandDispatch::RunCommands,
        },
        _ => if commands.cmds.is_empty() { CommandDispatch::NormalKey } else { CommandDispatch::RunCommands },
    }
}

fn read_only_allows_key(ev: &KeyEvent, platform: crate::KeyPlatform) -> bool {
    if ev.edit_command_on(platform) == Some('a') {
        return true;
    }
    match &ev.key {
        crate::edit::Key::Left | crate::edit::Key::Right | crate::edit::Key::Up | crate::edit::Key::Down
        | crate::edit::Key::Home | crate::edit::Key::End | crate::edit::Key::Escape => true,
        _ => matches!(ev.control_binding_on(platform), Some('a' | 'e' | 'b' | 'f' | 'p' | 'n')),
    }
}

impl RuntimeCore {
    /// Offer a logical key that already passed `held_gate` to the app, the focused
    /// input's handler, focus traversal and the focused editor, in that order.
    #[doc(hidden)] pub fn route_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, repeat: bool, one: &mut Tx) -> input::KeyOutcome {
        self.route_key_with_commands(app, ev, repeat, &crate::edit::KeyCommands::default(), one)
    }

    /// [`Self::route_key`] carrying platform text-editing selector commands (macOS AppKit
    /// `doCommandBySelector:`).
    #[doc(hidden)] pub fn route_key_with_commands(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        commands: &crate::edit::KeyCommands,
        one: &mut Tx,
    ) -> input::KeyOutcome {
        let visual_guard = crate::Tx::scope_input_visual(self.focused_input_visual_for(None));
        let before_period = self.edit.pending_period_space;
        let outcome = self.route_key_inner(app, ev, repeat, commands, one);
        smart_period::clear_if_unconsumed(&mut self.edit.pending_period_space, before_period);
        drop(visual_guard);
        outcome
    }

    /// Queues follow-up platform selector commands (such as `("insertText:", "()", "moveBackward:")`)
    /// behind a preceding `Ime::Commit` so they execute in strict FIFO order.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn queue_edit_commands(&mut self, commands: crate::edit::KeyCommands) {
        if !commands.cmds.is_empty() {
            self.frame.queue.push(Action::EditCommands(commands));
        }
    }

    /// Dispatches platform selector commands when a key press had no logical `KeyEvent` (for
    /// example a dead key rebound to a selector in macOS `DefaultKeyBinding.dict`).
    #[doc(hidden)] pub fn route_commands_only(
        &mut self,
        app: &mut dyn AppDriver,
        commands: &crate::edit::KeyCommands,
        one: &mut Tx,
    ) -> input::KeyOutcome {
        use input::KeyOutcome::{Handled, Ignored};
        one.by_keys = true;
        self.refresh_tx_focus(one);
        if self.composing(app) || self.focused_input().is_none() || commands.cmds.is_empty() {
            return Ignored;
        }
        self.edit.pending_period_space = None;
        let read_only = self.focused_input_read_only();
        if self.run_focused_edit_commands(app, &commands.cmds, read_only, one) { Handled } else { Ignored }
    }

    fn route_key_inner(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        commands: &crate::edit::KeyCommands,
        one: &mut Tx,
    ) -> input::KeyOutcome {
        use input::KeyOutcome::{Handled, Ignored};
        one.by_keys = true;
        self.refresh_tx_focus(one);
        if matches!(ev.key, crate::Key::Modifier { .. }) { return if !repeat && self.route_modifier(app, ev, one) { Handled } else { Ignored }; }
        if matches!(ev.key, crate::Key::Media(_)) && !self.kbd.media_keys { return Ignored; }
        // Any other key while Ctrl and Shift are down makes them a shortcut, not a direction.
        self.kbd.disarm_direction_chord();
        one.key_repeat = repeat;
        let shown = self.kbd.focus.keyboard() || self.kbd.focus.hovered();
        self.note_nav_key(ev, one.key_modifier_state.hyper() || one.key_modifier_state.xkb_meta());
        // With no focused element, app-owned navigation (e.g. a toolbar)
        // gets first refusal before Rune starts a new Tab traversal.
        let app_first = self.kbd.focus.path().is_none();
        // Return and Escape that reach a field mid-composition belong to the input method: they
        // confirm or cancel it, and submit, blur and press nothing.
        let composing = self.composing(app);
        if key_releases::is_ime_key(&ev.key) && composing { return Handled; }
        if let Some(outcome) = self.cancel_armed_space_on_escape(app, ev, one) {
            self.cancel_pending_keymap();
            return outcome;
        }
        // The window's keymap, before anything that has focus (`App::on_key_capture`).
        if app.has_on_key_capture() && !composing && !app.playground_typing() && Tx::took(app.on_key_capture(ev, one), one) {
            self.cancel_pending_keymap();
            return Handled;
        }
        if !repeat && !composing && !app.playground_typing() && !self.focus_claims_menu_keys() && self.dispatch_menu_shortcut(app, ev, one, false) { self.cancel_pending_keymap(); return Handled; }
        let active_layer = self.active_key_layer();
        let layer_scope = active_layer.filter(|&l| self.focus_inside_layer(l));
        if let Some(layer) = active_layer && layer_scope.is_none() && self.run_key_layer(app, layer, ev, one) {
            self.cancel_pending_keymap();
            return Handled;
        }
        if self.element_key_preview(app, ev, one, layer_scope) { self.cancel_pending_keymap(); return Handled; }
        let mut tried_actions = keymap::TriedKeymapHandlers::new();
        if !composing
            && !app.playground_typing()
            && let Some(outcome) =
                self.route_keymap_key(app, ev, repeat, one, layer_scope, &mut tried_actions)
        {
            return outcome;
        }
        let allow_fallback = !composing && !app.playground_typing();
        self.route_key_after_keymap_with_commands(
            app,
            ev,
            repeat,
            commands,
            one,
            layer_scope,
            shown,
            app_first,
            allow_fallback,
            &mut tried_actions,
        )
    }

    /// Remainder of `route_key_inner` after the opt-in [`crate::Keymap`] engine, also called when
    /// replaying buffered multi-keystroke prefix keys on mismatch or timeout (skipping keymap).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn route_key_after_keymap(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        layer_scope: Option<usize>,
        shown: bool,
        app_first: bool,
    ) -> input::KeyOutcome {
        let mut tried = keymap::TriedKeymapHandlers::new();
        self.route_key_after_keymap_with_fallback(
            app, ev, repeat, one, layer_scope, shown, app_first, false, &mut tried,
        )
    }

    /// Like [`Self::route_key_after_keymap`], controlling whether opt-in
    /// [`crate::ActionScope::WindowFallback`] bindings may run if focus-local handlers decline.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn route_key_after_keymap_with_fallback(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        layer_scope: Option<usize>,
        shown: bool,
        app_first: bool,
        allow_window_fallback: bool,
        tried_actions: &mut keymap::TriedKeymapHandlers,
    ) -> input::KeyOutcome {
        self.route_key_after_keymap_with_commands(
            app,
            ev,
            repeat,
            &crate::edit::KeyCommands::default(),
            one,
            layer_scope,
            shown,
            app_first,
            allow_window_fallback,
            tried_actions,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn route_key_after_keymap_with_commands(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        commands: &crate::edit::KeyCommands,
        one: &mut Tx,
        layer_scope: Option<usize>,
        shown: bool,
        app_first: bool,
        allow_window_fallback: bool,
        tried_actions: &mut keymap::TriedKeymapHandlers,
    ) -> input::KeyOutcome {
        use input::KeyOutcome::Handled;
        let physical_key = one.physical_key;
        if self.element_key(app, ev, one, layer_scope) { let _ = one.take_cold(|c| &mut c.defer_to_menu); return Handled; }
        if one.take_cold(|c| &mut c.defer_to_menu) { return self.finish_deferred_menu_key(app, ev, repeat, one); }
        if self.default_button_key(app, ev, one, layer_scope) { return Handled; }
        if self.playground_nav(app, ev, one) { return Handled; }
        if self.focused_input().is_some() {
            self.edit.input_click.clear_last();
        }
        if self.run_input_key(app, ev, one) {
            return Handled;
        }
        // Escape the focused element passed on closes the topmost open surface that asks
        // (`El::on_escape`), wherever focus is, before a field's blur, a modal's dismissal or
        // the window's `on_key`.
        if ev.key == crate::Key::Escape && ev.mods == crate::Mods::default() && self.escape_surface(app, one, layer_scope) { return Handled; }
        if app_first && !app.playground_typing() && app.has_on_key() && Tx::took(app.on_key(ev, one), one) { return Handled; }
        let mut layer_tried = false;
        if let Some(layer) = layer_scope && ev.key == crate::Key::Escape {
            layer_tried = true;
            if self.run_key_layer(app, layer, ev, one) { return Handled; }
        }
        one.physical_key = None;
        let read_only = self.focused_input_read_only();
        let key_platform = self.kbd.key_platform;
        let ext_mod = one.key_modifier_state.hyper() || one.key_modifier_state.xkb_meta();
        // Inside a list item or code block, Tab (and Shift+Tab in nested lists) edits unless
        // the field opts out via `El::indent_with_tab(false)`.
        if !ext_mod && self.try_focused_tab_edit(app, ev, read_only, key_platform, one) {
            return Handled;
        }
        if !ext_mod {
            match self.focus_key(app, ev, shown, layer_scope, physical_key, one) {
                focus::FocusKeyOutcome::Local => {
                    return if !self.commit.dirty && !one.cold().is_some_and(|c| c.non_reveal_frame_work()) {
                        input::KeyOutcome::Local
                    } else {
                        Handled
                    };
                }
                focus::FocusKeyOutcome::Handled => return Handled,
                focus::FocusKeyOutcome::FocusExited => return input::KeyOutcome::FocusExited,
                focus::FocusKeyOutcome::Ignored => {}
            }
        }
        if !ext_mod && ev.edit_command_on(key_platform) == Some('v') && (self.kbd.shift_insert_pastes || !matches!(ev.key, crate::edit::Key::Insert)) && let Some(target) = self.paste_target() {
            // Capture the target in event order, before another queued click can
            // change focus. An empty/image clipboard still consumes the command.
            self.queue_paste_request(Some(target));
            one.local_only = true;
            return Handled;
        }
        if !ext_mod
            && let Some(cmd) = ev.edit_command_on(key_platform).filter(|c| matches!(c, 'c' | 'x'))
            && self.copy_or_cut_focused(app, cmd == 'x', one)
        {
            if cmd == 'c' { one.local_only = true; }
            return Handled;
        }
        if one.with_physical_key(physical_key, |one| self.try_focused_key_edit(app, ev, commands, read_only, key_platform, ext_mod, one)) {
            return Handled;
        }
        if self.focused_input().is_none() && self.caret_browse_key(app, ev, one) {
            return Handled;
        }
        one.physical_key = physical_key;
        if let Some(layer) = layer_scope && !layer_tried && self.run_key_layer(app, layer, ev, one) {
            return Handled;
        }
        if allow_window_fallback
            && let Some(outcome) =
                self.route_keymap_window_fallback(app, ev, repeat, one, layer_scope, tried_actions)
        {
            return outcome;
        }
        self.route_key_after_window_fallback(app, ev, repeat, one, app_first)
    }

    /// Post-fallback tail of `route_key_after_keymap_with_commands`, also used when replaying a
    /// buffered [`crate::ActionScope::WindowFallback`] prefix stroke that already passed through
    /// focus-local handlers before buffering.
    #[doc(hidden)] pub fn route_key_after_window_fallback(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        app_first: bool,
    ) -> input::KeyOutcome {
        use input::KeyOutcome::{Handled, Ignored, Local, Scrolled};
        let key_platform = self.kbd.key_platform;
        let ext_mod = one.key_modifier_state.hyper() || one.key_modifier_state.xkb_meta();
        if !app_first && !app.playground_typing() && app.has_on_key() && Tx::took(app.on_key(ev, one), one) {
            if self.has_secure_focus() { log_event!(self, "key [redacted]"); } else { log_event!(self, "key {:?}", ev.key); }
            return Handled;
        }
        if !repeat && !self.composing(app) && !app.playground_typing() && self.dispatch_fallback_menu_shortcut(app, ev, one) { return Handled; }
        one.physical_key = None;
        if !ext_mod && ev.edit_command_on(key_platform) == Some('v') && (self.kbd.shift_insert_pastes || !matches!(ev.key, crate::edit::Key::Insert)) && self.app_paste_handler().is_some() {
            self.queue_paste_request(None);
            one.local_only = true;
            return Handled;
        }
        // Selected text takes the Cmd+A and Cmd+C nothing else took, as AppKit's responder chain
        // gives a key equivalent to the menu bar before the text view: an app's shortcut wins.
        if !repeat && self.selection_key(app, ev, one) { one.local_only = true; return Local; }
        if self.selection_extend_key(app, ev, one) { one.local_only = true; return Handled; }
        if !repeat && self.context_menu_key(app, ev, one) { return Handled; }
        if self.page_scroll(app, ev) { return Scrolled; }
        if self.playground_key(app, ev, one) { Handled } else { Ignored }
    }

    /// Copy or cut the focused text field's selection, shared by keyboard `Cmd/Ctrl+C/X` and
    /// the field's context menu (`field_menu_pick`).
    ///
    /// Runs `El::on_input_copy` first when the field is not secure and has a non-empty selection.
    /// Returning `Some(content)` writes that `ClipboardContent` via `Tx::copy_rich`; returning
    /// `None` (or with no hook) builds plain text via `El::pill_copy_text` (when set) or
    /// `TextEdit::selected`, and attaches `TextEdit::selected_html` for rich fields. Cut deletes
    /// the selection and records undo after reading what to copy.
    #[doc(hidden)] pub fn try_focused_tab_edit_impl(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        read_only: bool,
        key_platform: crate::KeyPlatform,
        one: &mut Tx,
    ) -> bool {
        if ev.key != crate::edit::Key::Tab || ev.mods.cmd || ev.mods.alt || ev.mods.ctrl || read_only || self.focused_input_disabled() {
            return false;
        }
        let Some(i) = self.focused_input().filter(|i| i.indent_with_tab && !i.single_line && !i.edit.is_secure()) else {
            return false;
        };
        #[cfg(feature = "text-edit")]
        let handles = i.access.as_ref().and_then(|a| a(app.states())).is_some_and(|e| {
            !e.is_secure() && !e.is_plain()
                && if ev.mods.shift { e.can_outdent_list() } else { e.selection_in_list() || e.active_block() == crate::edit::Block::Code }
        });
        #[cfg(not(feature = "text-edit"))]
        let handles = { let _ = i; false };
        if !handles { return false; }
        let layout = self.focused_layout();
        self.with_focused(app, crate::InputCause::Typed, |e| { let v = layout.as_ref().map(TextLayout::view); e.key_in_on(ev, v.as_ref().map(|f| crate::text::EditFlowRef(f)), key_platform) }, one)
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn try_focused_key_edit_impl(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        commands: &crate::edit::KeyCommands,
        read_only: bool,
        key_platform: crate::KeyPlatform,
        ext_mod: bool,
        one: &mut Tx,
    ) -> bool {
        let mac = key_platform == crate::KeyPlatform::Mac;
        let cmd_dispatch = classify_command_dispatch(ev, commands);
        if cmd_dispatch == CommandDispatch::RunCommands
            && self.run_focused_edit_commands_impl(app, &commands.cmds, read_only, one)
        {
            return true;
        }
        let edit_cmd = ev.edit_command_on(key_platform);
        let input_handles = if cmd_dispatch == CommandDispatch::SuppressText
            || (ext_mod && (matches!(&ev.key, crate::edit::Key::Text(_) | crate::edit::Key::Command(_)) || edit_cmd.is_some()))
        {
            false
        } else if !ext_mod && ev.control_binding_on(key_platform).is_some() {
            true
        } else if !ext_mod && (matches!(&ev.key, crate::edit::Key::Command(_)) || edit_cmd.is_some()) {
            match edit_cmd {
                Some('a') => true,
                Some('z') => !read_only,
                Some('y') => !read_only && !mac,
                Some('b' | 'i' | 'u') => !read_only && self.focused_input().is_some_and(|i| i.edit.format_chord_on(ev, key_platform).is_some()),
                _ => false,
            }
        } else {
            match &ev.key {
                crate::edit::Key::Function(_) | crate::edit::Key::ContextMenu | crate::edit::Key::Tab | crate::edit::Key::PageUp | crate::edit::Key::PageDown
                | crate::edit::Key::Insert | crate::edit::Key::PrintScreen | crate::edit::Key::CapsLock | crate::edit::Key::NumLock | crate::edit::Key::ScrollLock | crate::edit::Key::ModeChange | crate::edit::Key::GroupNext | crate::edit::Key::Pause
                | crate::edit::Key::Media(_) | crate::edit::Key::BrowserBack | crate::edit::Key::BrowserForward | crate::edit::Key::Dead(_) => false,
                // Alt+Space is the window menu's, so a field leaves it to the shell.
                _ if ev.is_window_menu_chord_on(key_platform) => false,
                _ => !ev.is_command_chord_on(key_platform),
            }
        };
        if input_handles && (!read_only || self.focused_input().is_some_and(|i| i.access.is_some())) {
            if read_only && !read_only_allows_key(ev, key_platform) {
                one.live_only();
                return true;
            }
            let single_line = self.focused_input().is_some_and(|i| i.single_line);
            let cause = self.edit.key_cause_override.unwrap_or_else(|| focused::key_input_cause(ev, key_platform, single_line));
            if self.dispatch_focused_key_with_period(app, ev, read_only, key_platform, ext_mod, cause, one) {
                #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
                if ev.edit_command_on(key_platform) == Some('a') {
                    self.primary_selection_changed();
                }
                return true;
            }
        }
        false
    }

    #[doc(hidden)] pub fn paste_into_focused_field_impl(
        &mut self,
        app: &mut dyn AppDriver,
        content: &crate::ClipboardContent,
        commit_content: bool,
        one: &mut Tx,
    ) -> (bool, bool) {
        self.edit.pending_period_space = None;
        let hook = self.focused_input().and_then(|i| i.paste.clone());
        let own_pills = content.has_own_pills();
        let mut field_accepted = false;
        let into_field = |mut state: crate::states::States<'_>,
                          access: &crate::el::EditFn,
                          tx: &mut Tx| {
            if commit_content && access(state.reborrow()).is_none_or(|e| e.is_secure()) {
                return EditOutcome::default();
            }
            if hook.is_some_and(|hook| hook(state.reborrow(), content, tx)) {
                field_accepted = true;
                return EditOutcome::default();
            }
            let Some(edit) = access(state) else {
                return EditOutcome::default();
            };
            // A rich field keeps the paste's formatting. The HTML was sanitised when it
            // was read, and `from_html` keeps only its own safe subset anyway.
            if let Some(html) = content.html()
                && edit.is_rich()
                && !edit.is_secure()
            {
                field_accepted = true;
                return if own_pills {
                    edit.paste_html_with_pills(html, content.text())
                } else {
                    edit.paste_html(html, content.text())
                };
            }
            if !content.has_plain() {
                return EditOutcome::default();
            }
            field_accepted = true;
            edit.paste(content.text())
        };
        let pasted = !self.focused_input_read_only() && self.with_focused_state(app, crate::InputCause::Paste, into_field, one);
        (pasted, field_accepted)
    }

    #[doc(hidden)] pub fn copy_or_cut_focused_impl(&mut self, app: &mut dyn AppDriver, cut: bool, one: &mut Tx) -> bool {
        if cut && self.focused_input_read_only() {
            return false;
        }
        let Some((copy_hook, pill_copy_text)) = self
            .focused_input()
            .map(|i| (i.copy.clone(), i.pill_copy_text.clone()))
        else {
            return false;
        };
        let focused_secure = self.focused_index().is_some_and(|i| {
            std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
                .any(|k| self.tree.node(k).is_secure())
        });
        let cause = if cut { crate::InputCause::Cut } else { crate::InputCause::Other };
        self.with_focused_state(app, cause, |mut state, access, tx| {
            let (secure, has_selection) = {
                let Some(edit) = access(state.reborrow()) else { return EditOutcome::default(); };
                edit.sync_invariants();
                (focused_secure || edit.is_secure(), edit.has_any_selection())
            };
            if secure || !has_selection {
                return EditOutcome::default();
            }
            let before_writes = tx.copy_write_count();
            let custom = copy_hook
                .as_ref()
                .and_then(|hook| hook(state.reborrow(), cut, tx));
            let took_via_tx = tx.copy_write_count() != before_writes && tx.has_pending_copy();
            if let Some(content) = custom {
                tx.copy_rich(content);
            } else if !took_via_tx {
                let Some(edit) = access(state.reborrow()) else { return EditOutcome::default(); };
                edit.sync_invariants();
                if focused_secure || edit.is_secure() {
                    return EditOutcome::default();
                }
                if edit.has_extra_carets() {
                    if edit.has_any_selection() {
                        tx.copy(edit.selected_all());
                    }
                } else {
                    let (a, b) = edit.range();
                    if a != b {
                        let text = match &pill_copy_text {
                            Some(f) => edit.selected_with_pills(|id| f(id)),
                            None => edit.selected().to_owned(),
                        };
                        let html = edit
                            .is_rich()
                            .then(|| edit.selected_html())
                            .filter(|h| !h.is_empty());
                        tx.copy_text_or_html(text, html);
                    }
                }
            }
            if cut && let Some(edit) = access(state) && !focused_secure && !edit.is_secure() {
                edit.insert("");
            }
            EditOutcome::default()
        }, one)
    }

    /// Offer `ev` to the focused text field's `El::on_input_key` handler. If it consumes the key
    /// and changes the field's text or caret, keep the caret in view after the commit, as an
    /// editor-handled edit does.
    #[doc(hidden)] pub fn run_input_key_impl(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, one: &mut Tx) -> bool {
        if self.focused_input_disabled() { return false; }
        let Some((f, access, input_budget)) = self.focused_input().and_then(|input| Some((input.key.clone()?, input.access.clone(), input.input_budget))) else {
            return false;
        };
        let need_before = !self.edit.caret_follow && self.edit.caret_follow_check.is_none();
        let can_read_live = self.edit.caret_follow_check.is_none()
            && (need_before || self.focused_index().is_some());
        let (before, visual) = match (&access, can_read_live) {
            (Some(access), true) => {
                let Some(edit) = access(app.states()) else { return false };
                let before = (need_before && self.kbd.focus.path().is_some())
                    .then(|| selection::caret::CaretFollowCheck::new(String::new(), edit));
                (before, self.focused_input_visual_for(Some(edit)))
            }
            _ => {
                let before = (need_before && self.kbd.focus.path().is_some())
                    .then(|| self.focused_input().map(|inp| selection::caret::CaretFollowCheck::new(String::new(), &inp.edit)))
                    .flatten();
                (before, self.focused_input_visual_for(None))
            }
        };
        let visual_guard = crate::Tx::scope_input_visual(visual);
        let took = if let Some((access, budget)) = access.as_ref().zip(input_budget) {
            let Some(edit) = access(app.states()) else { return false; };
            let overrides = selection::click::ViewEditOverrides { input_budget: Some(budget), ..Default::default() };
            let saved = selection::click::SavedEditOverrides::apply(edit, overrides);
            let guard = selection::click::StateOverrideGuard::new(app, access, saved);
            Tx::took(f(guard.app.states(), ev, one), one)
        } else {
            Tx::took(f(app.states(), ev, one), one)
        };
        drop(visual_guard);
        if !took {
            return false;
        }
        if self.focused_input_local_only() { one.local_only = true; }
        if !one.live_only
            && let Some(mut check) = before
            && let Some(path) = self.kbd.focus.owned()
        {
            check.path = path;
            self.edit.caret_follow_check = Some(check);
        }
        self.edit.caret_blink.activity();
        true
    }

    fn focused_page_lines(&self, layout: Option<&TextLayout>) -> usize {
        const DEFAULT_PAGE_LINES: usize = 10;
        let Some(i) = self.focused_index() else { return DEFAULT_PAGE_LINES };
        let view_h = std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
            .find(|&k| self.tree.node(k).scroll.is_some())
            .map(|k| self.node_h(self.tree.node(k)))
            .unwrap_or_else(|| self.node_h(self.tree.node(i)));
        if !view_h.is_finite() || view_h <= 1.0 {
            return DEFAULT_PAGE_LINES;
        }
        let line_h = layout
            .and_then(|l| {
                let flow = l.view();
                let (_, total) = flow.visual_line(0, crate::text::Affinity::Downstream);
                let h = flow.height() / self.env.scale.max(1.0);
                (total > 0 && h.is_finite() && h > 0.0).then_some(h / total as f32)
            })
            .unwrap_or(20.0)
            .max(1.0);
        ((view_h * 0.9 / line_h).floor() as usize).clamp(1, 200)
    }

    #[doc(hidden)] pub fn run_focused_edit_commands_impl(
        &mut self,
        app: &mut dyn AppDriver,
        cmds: &[crate::edit::EditCmd],
        read_only: bool,
        one: &mut Tx,
    ) -> bool {
        if cmds.is_empty() || self.focused_input().is_none() {
            return false;
        }
        if read_only {
            if !self.focused_input().is_some_and(|i| i.access.is_some()) {
                return false;
            }
            if !cmds.iter().any(|c| c.is_read_only_safe()) {
                one.live_only();
                return true;
            }
        }
        let layout = self.focused_layout();
        let page_lines = self.focused_page_lines(layout.as_ref());
        let mut kill = std::mem::take(&mut self.edit.kill_buffer);
        let ok = self.with_focused_resolved(
            app,
            |e| focused::apply_commands_with_cause(e, cmds, layout.as_ref().map(TextLayout::view), read_only, Some(&mut kill), page_lines),
            one,
        );
        self.edit.kill_buffer = kill;
        #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
        if ok && cmds.contains(&crate::edit::EditCmd::SelectAll) {
            self.primary_selection_changed();
        }
        ok
    }

    #[inline]
    #[doc(hidden)] pub fn with_focused(&mut self, app: &mut dyn AppDriver, cause: crate::InputCause, f: impl FnOnce(&mut crate::edit::TextEdit) -> EditOutcome, tx: &mut Tx) -> bool {
        let mut f = Some(f);
        self.with_focused_state_dyn(app, &mut |state, access, _| (access(state).map_or_else(EditOutcome::default, f.take().expect("focused edit runs once")), cause), false, tx)
    }

    #[inline]
    fn with_focused_resolved(&mut self, app: &mut dyn AppDriver, f: impl FnOnce(&mut crate::edit::TextEdit) -> (EditOutcome, crate::InputCause), tx: &mut Tx) -> bool {
        let mut f = Some(f);
        self.with_focused_state_dyn(app, &mut |state, access, _| access(state).map_or_else(|| (EditOutcome::default(), crate::InputCause::Other), f.take().expect("focused edit runs once")), false, tx)
    }

    /// [`Self::with_focused`] for an edit that needs the app state (an app's paste hook).
    #[inline]
    #[doc(hidden)] pub fn with_focused_state(&mut self, app: &mut dyn AppDriver, cause: crate::InputCause, f: impl FnOnce(crate::states::States<'_>, &crate::el::EditFn, &mut Tx) -> EditOutcome, tx: &mut Tx) -> bool {
        let mut f = Some(f);
        self.with_focused_state_dyn(app, &mut |state, access, tx| (f.take().expect("focused edit runs once")(state, access, tx), cause), true, tx)
    }

    #[doc(hidden)] pub fn with_focused_state_dyn_impl(
        &mut self,
        app: &mut dyn AppDriver,
        f: &mut dyn FnMut(crate::states::States<'_>, &crate::el::EditFn, &mut Tx) -> (EditOutcome, crate::InputCause),
        app_closure: bool,
        tx: &mut Tx,
    ) -> bool {
        let submit_key = tx.physical_key.take();
        if self.focused_input_disabled() { return false; }
        if self.kbd.focus.path().is_none() { return false; }
        let Some((access, submit, change, selection_change, animate_layout, single_line, secure, revealed_override, line_home_end_override, overrides)) =
            self.focused_input().map(|i| (
                i.access.clone(),
                i.submit.clone(),
                i.change.clone(),
                i.selection_change.clone(),
                i.animate_layout,
                i.single_line,
                i.edit.is_secure(),
                i.revealed_override,
                i.line_home_end_override,
                crate::runtime::selection::click::ViewEditOverrides::from_input(i),
            ))
        else {
            return false;
        };
        let Some(access) = access else { return false };
        let use_rev_change = !app_closure && !secure;
        let Some((saved_overrides, before_fp, before_rev, before_sel, before_composing)) = access(app.states()).map(|edit| {
            edit.set_single_line(single_line);
            if secure && !edit.is_secure() { edit.set_secure(true); }
            if let Some(rev) = revealed_override { edit.set_revealed(rev); }
            if let Some(line_home_end) = line_home_end_override { edit.set_line_home_end(line_home_end); }
            let saved = crate::runtime::selection::click::SavedEditOverrides::apply(edit, overrides);
            let before_fp = (change.is_some() && !use_rev_change).then(|| edit.text_fingerprint());
            let before_rev = edit.content_revision();
            (saved, before_fp, before_rev, edit.caret_stamp(), edit.is_composing())
        }) else { return false };
        let field_local = self.focused_input_local_only();
        self.edit.input_click.clear_last();
        let guard = crate::runtime::selection::click::StateOverrideGuard::new(app, &access, saved_overrides);
        let prev_commit = tx.commit;
        let (mut out, cause) = f(guard.app.states(), guard.access, tx);
        drop(guard);
        // Submit and Escape's blur act once per press; held keys still type, move and delete.
        if tx.key_repeat { out.submit = false; out.blur = false; }
        // Typing is the user's own hand: no animation.
        tx.commit = tx.commit.snap(!animate_layout);
        self.edit.caret_follow = true;
        self.edit.caret_blink.activity();
        let mut ran_cb = false;
        if let Some(change) = change
            && access(app.states()).is_some_and(|e| {
                if use_rev_change {
                    e.content_revision() != before_rev
                } else {
                    before_fp != Some(e.text_fingerprint())
                }
            })
        {
            tx.with_input_cause(cause, |tx| change(app.states(), tx));
            if let Some(edit) = access(app.states()) { edit.mark_edited(); }
            ran_cb = true;
        }
        let after = access(app.states()).map(|e| (e.caret_stamp(), e.has_any_selection(), e.is_composing()));
        let after_composing = after.as_ref().is_none_or(|(_, _, c)| *c);
        // Preedit skips `on_input_change`, so keep pinned edges riding animated multi-line wraps.
        if animate_layout && !single_line && !ran_cb && !out.submit && after.is_some() && (before_composing || after_composing) {
            tx.follow_edge();
        }
        if let Some((after_sel, _has_sel, _)) = after && !before_sel.same_carets(&after_sel) {
            if let Some(selection_change) = selection_change {
                if ran_cb { tx.chain_step(|tx| selection_change(app.states(), tx)); } else { selection_change(app.states(), tx); }
                ran_cb = true;
            }
            #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
            if !secure && _has_sel {
                self.primary_selection_changed();
            }
        }
        let had_copy = out.copy.is_some();
        if let Some(c) = out.copy {
            tx.copy(c);
        }
        if out.blur {
            if let Some(c) = tx.cold.as_deref_mut() { c.retained_only = false; }
            ran_cb = true;
            if self.kbd.preserve_host_focus {
                let _ = self.exit_host_focus(app, crate::FocusExit::Escape, tx);
            } else {
                self.set_focus(app, None, self.kbd.focus.keyboard());
            }
        }
        let mut delegated_default = false;
        if out.submit
            && let Some(sub) = submit
        {
            log_event!(self, "submit {}", self.kbd.focus.path().unwrap_or_default());
            tx.commit = tx.commit.animated();
            let mut run = |tx: &mut Tx| tx.with_physical_key(submit_key, |tx| sub(app.states(), tx));
            if ran_cb { tx.chain_step(run); } else { run(tx); }
        } else if out.submit {
            // A field with nothing to submit passes Return to the default button, as in a sheet.
            let layer_scope = self.active_key_layer().filter(|&l| self.focus_inside_layer(l));
            let prev = ran_cb.then(|| crate::el::take_chain_flags(tx));
            delegated_default = tx.with_physical_key(submit_key, |tx| self.press_default_button_in(app, tx, layer_scope));
            if let Some(prev) = prev { if delegated_default { crate::el::merge_chain_flags(tx, prev); } else { crate::el::handlers::restore_chain_flags(tx, prev); } }
            if !delegated_default && layer_scope.is_some() {
                tx.commit = prev_commit;
                return false;
            }
        }
        self.kbd.pure_focused_edit = !app_closure && !ran_cb && !out.blur && !out.submit
            && !delegated_default && !had_copy && !before_composing && !after_composing;
        if field_local && !delegated_default {
            tx.local_only = true;
        }
        true
    }
}
