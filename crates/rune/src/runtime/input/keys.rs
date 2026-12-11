//! Keyboard, IME, focused-field editing and clipboard paste routing.
use super::*;
mod focused;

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
    pub(in crate::runtime) fn route_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, repeat: bool, one: &mut Tx) -> input::KeyOutcome {
        self.route_key_with_commands(app, ev, repeat, &crate::edit::KeyCommands::default(), one)
    }

    /// [`Self::route_key`] carrying platform text-editing selector commands (macOS AppKit
    /// `doCommandBySelector:`).
    pub(in crate::runtime) fn route_key_with_commands(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        commands: &crate::edit::KeyCommands,
        one: &mut Tx,
    ) -> input::KeyOutcome {
        let prev_visual = one.replace_input_visual(self.focused_input_visual_for(None));
        let outcome = self.route_key_inner(app, ev, repeat, commands, one);
        one.replace_input_visual(prev_visual);
        outcome
    }

    /// Queues follow-up platform selector commands (such as `("insertText:", "()", "moveBackward:")`)
    /// behind a preceding `Ime::Commit` so they execute in strict FIFO order.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn queue_edit_commands(&mut self, commands: crate::edit::KeyCommands) {
        if !commands.cmds.is_empty() {
            self.frame.queue.push(Action::EditCommands(commands));
        }
    }

    /// Dispatches platform selector commands when a key press had no logical `KeyEvent` (for
    /// example a dead key rebound to a selector in macOS `DefaultKeyBinding.dict`).
    pub(in crate::runtime) fn route_commands_only(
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
        if focus::navigates(ev) { self.kbd.focus.step(focus_machine::FocusEvent::Navigated); }
        // With no focused element, app-owned navigation (e.g. a toolbar)
        // gets first refusal before Rune starts a new Tab traversal.
        let app_first = self.kbd.focus.path().is_none();
        // Return and Escape that reach a field mid-composition belong to the input method: they
        // confirm or cancel it, and submit, blur and press nothing.
        let composing = self.composing(app);
        if key_releases::is_ime_key(&ev.key) && composing { return Handled; }
        // The window's keymap, before anything that has focus (`App::on_key_capture`).
        if app.has_on_key_capture() && !composing && !app.playground_typing() && Tx::took(app.on_key_capture(ev, one), one) {
            self.cancel_pending_keymap();
            return Handled;
        }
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
    pub(in crate::runtime) fn route_key_after_keymap(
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
    pub(in crate::runtime) fn route_key_after_keymap_with_fallback(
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
        if self.element_key(app, ev, one, layer_scope) { return Handled; }
        one.physical_key = None;
        if self.default_button_key(app, ev, one, layer_scope) { return Handled; }
        one.physical_key = physical_key;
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
        let mac = key_platform == crate::KeyPlatform::Mac;
        // Inside a list item or code block, Tab (and Shift+Tab in lists) edits the document by default.
        if ev.key == crate::edit::Key::Tab
            && !ev.mods.cmd
            && !ev.mods.alt
            && !ev.mods.ctrl
            && !read_only
            && self.focused_input().is_some_and(|i| {
                !i.single_line
                    && !i.edit.is_secure()
                    && (i.edit.selection_in_list() || (!ev.mods.shift && i.edit.active_block() == crate::edit::Block::Code))
            })
        {
            let layout = self.focused_layout();
            if self.with_focused(app, |e| e.key_in_on(ev, layout.as_ref().map(TextLayout::view), key_platform), one) {
                return Handled;
            }
        }
        if self.focus_key(app, ev, shown, layer_scope, one) { return Handled; }
        if ev.edit_command_on(key_platform) == Some('v') && let Some(target) = self.paste_target() {
            // Capture the target in event order, before another queued click can
            // change focus. An empty/image clipboard still consumes the command.
            self.queue_paste_request(Some(target));
            one.local_only = true;
            return Handled;
        }
        if let Some(cmd) = ev.edit_command_on(key_platform).filter(|c| matches!(c, 'c' | 'x'))
            && self.copy_or_cut_focused(app, cmd == 'x', one)
        {
            if cmd == 'c' { one.local_only = true; }
            return Handled;
        }
        let cmd_dispatch = classify_command_dispatch(ev, commands);
        if cmd_dispatch == CommandDispatch::RunCommands
            && self.run_focused_edit_commands(app, &commands.cmds, read_only, one)
        {
            return Handled;
        }
        let input_handles = if cmd_dispatch == CommandDispatch::SuppressText {
            false
        } else if matches!(&ev.key, crate::edit::Key::Text(_))
            && (one.key_modifier_state.hyper() || one.key_modifier_state.xkb_meta())
        {
            false
        } else if ev.control_binding_on(key_platform).is_some() {
            true
        } else if matches!(&ev.key, crate::edit::Key::Command(_))
            || (matches!(&ev.key, crate::edit::Key::Text(_)) && ev.edit_command_on(key_platform).is_some())
        {
            match ev.edit_command_on(key_platform) {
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
                | crate::edit::Key::Media(_) | crate::edit::Key::BrowserBack | crate::edit::Key::BrowserForward => false,
                // Alt+Space is the window menu's, so a field leaves it to the shell.
                _ if ev.is_window_menu_chord_on(key_platform) => false,
                _ => !ev.is_command_chord_on(key_platform),
            }
        };
        if input_handles && (!read_only || self.focused_input().is_some_and(|i| i.access.is_some())) {
            if read_only && !read_only_allows_key(ev, key_platform) {
                one.live_only();
                return Handled;
            }
            let layout = self.focused_layout();
            if self.with_focused(
                app,
                |e| {
                    let view = layout.as_ref().map(TextLayout::view);
                    if read_only { e.key_in_read_only_on(ev, view, key_platform) } else { e.key_in_on(ev, view, key_platform) }
                },
                one,
            ) {
                #[cfg(any(target_os = "linux", test))]
                if ev.edit_command_on(key_platform) == Some('a') {
                    self.primary_selection_changed();
                }
                return Handled;
            }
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
    pub(in crate::runtime) fn route_key_after_window_fallback(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        app_first: bool,
    ) -> input::KeyOutcome {
        use input::KeyOutcome::{Handled, Ignored, Local, Scrolled};
        let key_platform = self.kbd.key_platform;
        if !app_first && !app.playground_typing() && app.has_on_key() && Tx::took(app.on_key(ev, one), one) {
            if self.has_secure_focus() { log_event!(self, "key [redacted]"); } else { log_event!(self, "key {:?}", ev.key); }
            return Handled;
        }
        one.physical_key = None;
        if ev.edit_command_on(key_platform) == Some('v') && self.app_paste_handler().is_some() {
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
    pub(in crate::runtime) fn copy_or_cut_focused(&mut self, app: &mut dyn AppDriver, cut: bool, one: &mut Tx) -> bool {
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
            std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent())
                .any(|k| self.tree.nodes[k].is_secure())
        });
        self.with_focused_state(app, |mut state, access, tx| {
            let (secure, has_selection) = {
                let Some(edit) = access(state.reborrow()) else { return EditOutcome::default(); };
                edit.sync_invariants();
                (focused_secure || edit.is_secure(), edit.has_any_selection())
            };
            if secure || !has_selection {
                return EditOutcome::default();
            }
            let custom = copy_hook
                .as_ref()
                .and_then(|hook| hook(state.reborrow(), cut, tx));
            if let Some(content) = custom {
                tx.copy_rich(content);
            } else {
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
    pub(in crate::runtime) fn run_input_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, one: &mut Tx) -> bool {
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
                let before = need_before
                    .then(|| self.kbd.focus.owned().map(|path| selection::caret::CaretFollowCheck::new(path, edit)))
                    .flatten();
                (before, self.focused_input_visual_for(Some(edit)))
            }
            _ => {
                let before = need_before
                    .then(|| Some(selection::caret::CaretFollowCheck::new(self.kbd.focus.owned()?, &self.focused_input()?.edit)))
                    .flatten();
                (before, self.focused_input_visual_for(None))
            }
        };
        let prev_visual = one.replace_input_visual(visual);
        let took = if let Some((access, budget)) = access.as_ref().zip(input_budget) {
            let Some(edit) = access(app.states()) else { one.replace_input_visual(prev_visual); return false; };
            let overrides = selection::click::ViewEditOverrides { input_budget: Some(budget), ..Default::default() };
            let saved = selection::click::SavedEditOverrides::apply(edit, overrides);
            let guard = selection::click::StateOverrideGuard::new(app, access, saved);
            Tx::took(f(guard.app.states(), ev, one), one)
        } else {
            Tx::took(f(app.states(), ev, one), one)
        };
        one.replace_input_visual(prev_visual);
        if !took {
            return false;
        }
        if self.focused_input_local_only() { one.local_only = true; }
        if !one.live_only && let Some(check) = before {
            self.edit.caret_follow_check = Some(check);
        }
        self.edit.caret_blink.activity();
        true
    }

    /// Page Up and Page Down scroll by most of a viewport, and Home and End to the top and
    /// bottom, as an NSScrollView does, when nothing else took the key. The scroll view is the
    /// nearest one around the focused element, else around the pointer, else the first in the
    /// tree, skipping any whose content fits (nothing to scroll): a chat's short composer passes
    /// the keys to the message list beside it. A view that overflows keeps them even at the edge
    /// a key moves toward, where it does nothing, as an NSTextView does; an app that wants
    /// another view paged there routes the key itself with `Tx::scroll_page`.
    pub(in crate::runtime) fn page_scroll(&mut self, app: &dyn AppDriver, ev: &KeyEvent) -> bool {
        use crate::Key::*;
        if ev.mods.cmd || ev.mods.alt || ev.mods.ctrl || ev.mods.logo { return false; }
        // A step's key (`Play::press`) pages only the stage, never the playground around it.
        let staged = app.playground().is_some_and(|p| p.pressing());
        // A focused field in a virtual row that scrolled out has no node: page its list.
        let focused = self.kbd.focus.path().and_then(|path| {
            std::iter::successors(Some(path), |p| p.rsplit_once('/').map(|(head, _)| head))
                .find_map(|p| self.tree.find_path(p, |_| true))
        });
        if let Some(f) = focused
            && self.kbd.focus.is(&self.tree.nodes[f].path)
            && (!staged || self.under(f, crate::playground::is_stage))
            && self.scroller_key(f, ev)
        {
            return true;
        }
        if !matches!(ev.key, PageUp | PageDown | Home | End) { return false; }
        let pageable = |i: usize| self.pageable(i) && (!staged || self.under(i, crate::playground::is_stage));
        let around = |from: usize| std::iter::successors(Some(from), |&i| self.tree.nodes[i].parent()).find(|&i| pageable(i));
        let i = focused.and_then(around)
            .or_else(|| self.pointer.pos.and_then(|(x, y)| self.scroll_at(x, y)).and_then(|id| self.tree.node_index.get(&id).copied()).and_then(around))
            .or_else(|| (0..self.tree.nodes.len()).find(|&i| pageable(i)));
        let Some(i) = i else { return false };
        let directional = matches!(ev.key, PageUp | PageDown);
        if !self.page_to_axis_dyn_mode(i, false, crate::ScrollSource::Direct, directional, &mut |offset, max, page| match ev.key { PageUp => offset - page, PageDown => offset + page, Home => 0.0, _ => max }) { return false; }
        log_event!(self, "page {:?}", ev.key);
        true
    }

    /// Up and Down by a line of 40 points and Space (Shift+Space back) by a page on a focused
    /// vertical scroll view, Left and Right by a line of 40 points (following `Flow` direction)
    /// on a focused horizontal (`scroll_x` / `scroll_xy`) scroll view, and Page Up/Down/Home/End
    /// on x when a focused scroll view overflows only horizontally.
    fn scroller_key(&mut self, i: usize, ev: &KeyEvent) -> bool {
        use crate::Key::*;
        const LINE: f64 = 40.0;
        let can_y = self.pageable_axis(i, false);
        let can_x = self.pageable_axis(i, true);
        if !can_y && !can_x { return false; }
        let space = ev.key == Text(" ".into());
        let page_x = !can_y && can_x && matches!(ev.key, PageUp | PageDown | Home | End);
        if ev.mods.shift && !space && !page_x { return false; }
        let moved = match &ev.key {
            Up if can_y => self.page_to(i, |offset, _, _| offset - LINE),
            Down if can_y => self.page_to(i, |offset, _, _| offset + LINE),
            _ if can_y && space && ev.mods.shift => self.page_to(i, |offset, _, page| offset - page),
            _ if can_y && space => self.page_to(i, |offset, _, page| offset + page),
            Left | Right if can_x => {
                let id = self.tree.nodes[i].id;
                let phys = if ev.key == Left { LINE } else { -LINE };
                let Some(delta) = self.scroll.scrolls.get(&id).map(|st| st.x.toward(phys)) else {
                    return false;
                };
                self.page_to_x(i, true, |offset, _, _| offset + delta)
            }
            PageUp | PageDown | Home | End if page_x => {
                let directional = matches!(ev.key, PageUp | PageDown);
                self.page_to_x(i, directional, |offset, max, page| match ev.key {
                    PageUp => offset - page,
                    PageDown => offset + page,
                    Home => 0.0,
                    _ => max,
                })
            }
            _ => return false,
        };
        if moved { log_event!(self, "scroll {:?}", ev.key); }
        moved
    }

    /// A focused scroll view that presses nothing passes Space on to scroll itself.
    pub(in crate::runtime) fn scrolls_on_space(&self, i: usize) -> bool {
        self.tree.nodes[i].handlers.on_press.is_none() && self.pageable(i)
    }

    /// Whether focused scroll viewport `i` uses arrow `key` to scroll itself rather than
    /// yielding it to enclosing directional focus navigation.
    pub(in crate::runtime) fn scroller_owns_arrow(&self, i: usize, key: &crate::Key) -> bool {
        match key {
            crate::Key::Up | crate::Key::Down => self.pageable_axis(i, false),
            crate::Key::Left | crate::Key::Right => self.pageable_axis(i, true),
            _ => false,
        }
    }

    /// Whether node `i` is a live scroll view whose content overflows it vertically.
    pub(in crate::runtime) fn pageable(&self, i: usize) -> bool {
        self.pageable_axis(i, false)
    }

    /// Whether node `i` is a live scroll view whose content overflows it on `horizontal` (or vertical).
    pub(in crate::runtime) fn pageable_axis(&self, i: usize, horizontal: bool) -> bool {
        self.is_scroll_viewport(i, horizontal)
            && self.scroll.scrolls.get(&self.tree.nodes[i].id).is_some_and(|st| {
                (if horizontal { st.x.max } else { st.max }) > 0.5
            })
    }

    /// Moves scroll view `i` to `to(offset, max, page)`, clamped, a page being 90% of its
    /// height. The hand moved it: any fling or glide stops, and a `stick_bottom` view that
    /// lands on its end follows it again.
    #[inline]
    pub(in crate::runtime) fn page_to(&mut self, i: usize, to: impl FnOnce(f64, f64, f64) -> f64) -> bool {
        self.page_to_with(i, crate::ScrollSource::Direct, to)
    }

    #[inline]
    pub(in crate::runtime) fn page_to_with(&mut self, i: usize, source: crate::ScrollSource, to: impl FnOnce(f64, f64, f64) -> f64) -> bool {
        let mut to = Some(to);
        self.page_to_axis_dyn_mode(i, false, source, true, &mut |offset, max, page| to.take().expect("page_to runs once")(offset, max, page))
    }

    #[inline]
    fn page_to_x(&mut self, i: usize, directional: bool, to: impl FnOnce(f64, f64, f64) -> f64) -> bool {
        let mut to = Some(to);
        self.page_to_axis_dyn_mode(i, true, crate::ScrollSource::Direct, directional, &mut |offset, max, page| to.take().expect("page_to_x runs once")(offset, max, page))
    }

    fn page_to_axis_dyn_mode(&mut self, i: usize, horizontal: bool, source: crate::ScrollSource, directional: bool, to: &mut dyn FnMut(f64, f64, f64) -> f64) -> bool {
        self.release_hover_hold();
        self.drop_scroll_holds();
        let id = self.tree.nodes[i].id;
        self.interrupt_scroll_coast(Some((id, horizontal)));
        if horizontal {
            let page = f64::from(self.tree.nodes[i].local.w * 0.9);
            let Some((before, max, raw)) = self.scroll.scrolls.get(&id).map(|st| (st.x.offset, st.x.max, to(st.x.offset, st.x.max, page).clamp(0.0, st.x.max))) else { return false };
            let snapped = self.snap_step_target(i, true, before, raw, max, (raw - before).signum(), directional && raw != before);
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { return false };
            st.x.offset = snapped;
            st.x.motion = XMotion::Rest;
            st.moved();
            if (st.x.offset - before).abs() > 1e-6 { st.note_source(source); }
            return true;
        }
        let (page, stick) = (f64::from(self.tree.nodes[i].local.h * 0.9), self.tree.nodes[i].scroll.is_some_and(|s| s.stick_bottom));
        self.cancel_glide_reveal_for(id);
        let Some((before, max, raw)) = self.scroll.scrolls.get_mut(&id).map(|st| { st.fold_slack(); (st.offset, st.max, to(st.offset, st.max, page).clamp(0.0, st.max)) }) else { return false };
        let snapped = self.snap_step_target(i, false, before, raw, max, (raw - before).signum(), directional && raw != before);
        let Some(st) = self.scroll.scrolls.get_mut(&id) else { return false };
        st.offset = snapped;
        st.moved();
        if (st.offset - before).abs() > 1e-6 { st.note_source(source); }
        st.land(stick);
        true
    }

    fn focused_page_lines(&self, layout: Option<&TextLayout>) -> usize {
        const DEFAULT_PAGE_LINES: usize = 10;
        let Some(i) = self.focused_index() else { return DEFAULT_PAGE_LINES };
        let view_h = std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent())
            .find(|&k| self.tree.nodes[k].scroll.is_some())
            .map(|k| self.tree.nodes[k].local.h)
            .unwrap_or_else(|| self.tree.nodes[i].local.h);
        if !view_h.is_finite() || view_h <= 1.0 {
            return DEFAULT_PAGE_LINES;
        }
        let line_h = layout
            .and_then(|l| {
                let flow = l.view();
                let (_, total) = flow.visual_line(0, crate::text::parley::Affinity::Downstream);
                let h = flow.height() / self.env.scale.max(1.0);
                (total > 0 && h.is_finite() && h > 0.0).then_some(h / total as f32)
            })
            .unwrap_or(20.0)
            .max(1.0);
        ((view_h * 0.9 / line_h).floor() as usize).clamp(1, 200)
    }

    fn run_focused_edit_commands(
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
        let ok = self.with_focused(
            app,
            |e| e.apply_commands(cmds, layout.as_ref().map(TextLayout::view), read_only, Some(&mut kill), page_lines),
            one,
        );
        self.edit.kill_buffer = kill;
        #[cfg(any(target_os = "linux", test))]
        if ok && cmds.contains(&crate::edit::EditCmd::SelectAll) {
            self.primary_selection_changed();
        }
        ok
    }

    pub(in crate::runtime) fn focused_layout(&mut self) -> Option<TextLayout> {
        let path = self.kbd.focus.owned()?;
        let s = self.env.scale;
        let n = self.node(&path)?;
        // The field shows its edit's display text: the layout it drew is that text's. A secret
        // draws its mask, so the keys move through a layout of what it holds.
        if let Some(l) = n.text_layout().cloned().filter(|_| n.text().is_some_and(|t| !t.redacted)) {
            return Some(l);
        }
        let allow_custom = !n.has_unmasked_secret();
        let ins = self.tree.tables.node_inset(n);
        let (mut spec, w) = (n.text().cloned()?, n.target[2] - n.target[0] - ins[0] - ins[2]);
        let inp = n.input.as_ref()?;
        let is_masked = inp.edit.is_masked();
        spec.replace_content(inp.edit.display().0.into());
        let mut input = spec.as_text_input(s, false);
        input.masked_display = is_masked;
        if allow_custom && self.text.has_measurer() && spec.spans.is_empty() {
            let tw = if spec.wrap { crate::text::TextWidth::AtMost(w.max(0.0)) } else { crate::text::TextWidth::MaxContent };
            let pw = crate::runtime::commit::text_layout::plain_wrap(&spec);
            if let Some(custom) = self.text.try_layout_custom(&input, tw, pw, line_alignment(&spec), spec.exact_lines, s) {
                return Some(custom);
            }
        }
        Some(TextLayout::Single(self.text.layout_for_spec(&input, s, spec.wrap.then_some(w * s), line_alignment(&spec))))
    }

    #[inline]
    pub(crate) fn with_focused(&mut self, app: &mut dyn AppDriver, f: impl FnOnce(&mut crate::edit::TextEdit) -> EditOutcome, tx: &mut Tx) -> bool {
        let mut f = Some(f);
        self.with_focused_state_dyn(app, &mut |state, access, _| access(state).map_or_else(EditOutcome::default, f.take().expect("focused edit runs once")), tx)
    }

    /// [`Self::with_focused`] for an edit that needs the app state (an app's paste hook).
    #[inline]
    pub(in crate::runtime) fn with_focused_state(&mut self, app: &mut dyn AppDriver, f: impl FnOnce(crate::states::States<'_>, &crate::el::EditFn, &mut Tx) -> EditOutcome, tx: &mut Tx) -> bool {
        let mut f = Some(f);
        self.with_focused_state_dyn(app, &mut |state, access, tx| f.take().expect("focused edit runs once")(state, access, tx), tx)
    }

    fn with_focused_state_dyn(
        &mut self,
        app: &mut dyn AppDriver,
        f: &mut dyn FnMut(crate::states::States<'_>, &crate::el::EditFn, &mut Tx) -> EditOutcome,
        tx: &mut Tx,
    ) -> bool {
        if self.focused_input_disabled() { return false; }
        let Some(path) = self.kbd.focus.owned() else { return false };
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
        let Some((saved_overrides, before, before_sel)) = access(app.states()).map(|edit| {
            edit.set_single_line(single_line);
            if secure && !edit.is_secure() { edit.set_secure(true); }
            if let Some(rev) = revealed_override { edit.set_revealed(rev); }
            if let Some(line_home_end) = line_home_end_override { edit.set_line_home_end(line_home_end); }
            let saved = crate::runtime::selection::click::SavedEditOverrides::apply(edit, overrides);
            let before = change.as_ref().map(|_| zeroize::Zeroizing::new(edit.text.clone()));
            (saved, before, edit.carets())
        }) else { return false };
        let field_local = self.focused_input_local_only();
        self.edit.input_click.clear_last();
        let guard = crate::runtime::selection::click::StateOverrideGuard::new(app, &access, saved_overrides);
        let prev_commit = tx.commit;
        let mut out = f(guard.app.states(), guard.access, tx);
        drop(guard);
        // Submit and Escape's blur act once per press; held keys still type, move and delete.
        if tx.key_repeat { out.submit = false; out.blur = false; }
        // Typing is the user's own hand: no animation.
        tx.commit = tx.commit.snap(!animate_layout);
        self.edit.caret_follow = true;
        self.edit.caret_blink.activity();
        if let Some(change) = change
            && access(app.states()).is_some_and(|e| before.as_ref().map(|s| s.as_str()) != Some(e.text.as_str()))
        {
            change(app.states(), tx);
            if let Some(edit) = access(app.states()) { edit.mark_edited(); }
        }
        let after = access(app.states()).map(|e| (e.carets(), e.has_any_selection()));
        if let Some((after_sel, _has_sel)) = after && before_sel != after_sel {
            if let Some(selection_change) = selection_change {
                selection_change(app.states(), tx);
            }
            #[cfg(any(target_os = "linux", test))]
            if !secure && _has_sel {
                self.primary_selection_changed();
            }
        }
        if let Some(c) = out.copy {
            tx.copy(c);
        }
        if out.blur {
            self.set_focus(app, None, self.kbd.focus.keyboard());
        }
        let mut delegated_default = false;
        if out.submit
            && let Some(sub) = submit
        {
            log_event!(self, "submit {path}");
            tx.commit = tx.commit.animated();
            sub(app.states(), tx);
        } else if out.submit {
            // A field with nothing to submit passes Return to the default button, as in a sheet.
            let layer_scope = self.active_key_layer().filter(|&l| self.focus_inside_layer(l));
            delegated_default = self.press_default_button_in(app, tx, layer_scope);
            if !delegated_default && layer_scope.is_some() {
                tx.commit = prev_commit;
                return false;
            }
        }
        if field_local && !delegated_default {
            tx.local_only = true;
        }
        true
    }
}

#[cfg(test)]
#[path = "key_layer_tests.rs"]
mod key_layer_tests;

#[cfg(test)]
#[path = "key_preview_tests.rs"]
mod key_preview_tests;

#[cfg(test)]
#[path = "key_scroll_tests.rs"]
mod key_scroll_tests;

#[cfg(test)]
#[path = "key_platform_tests.rs"]
mod key_platform_tests;
