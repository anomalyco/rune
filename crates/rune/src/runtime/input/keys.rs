//! Keyboard, IME, focused-field editing and clipboard paste routing.
use super::*;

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
        if !composing && !app.playground_typing() && let Some(outcome) = self.route_keymap_key(app, ev, repeat, one, layer_scope) {
            return outcome;
        }
        self.route_key_after_keymap_with_commands(app, ev, repeat, commands, one, layer_scope, shown, app_first)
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
        self.route_key_after_keymap_with_commands(
            app, ev, repeat, &crate::edit::KeyCommands::default(), one, layer_scope, shown, app_first,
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
    ) -> input::KeyOutcome {
        use input::KeyOutcome::{Handled, Ignored, Local, Scrolled};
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
            if self.with_focused(app, |e| e.key_in(ev, layout.as_ref().map(TextLayout::view)), one) {
                return Handled;
            }
        }
        if self.focus_key(app, ev, shown, layer_scope, one) { return Handled; }
        if ev.edit_command() == Some('v') && let Some(target) = self.paste_target() {
            // Capture the target in event order, before another queued click can
            // change focus. An empty/image clipboard still consumes the command.
            self.queue_paste_request(Some(target));
            one.local_only = true;
            return Handled;
        }
        if let Some(cmd) = ev.edit_command().filter(|c| matches!(c, 'c' | 'x'))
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
        } else {
            match &ev.key {
                crate::edit::Key::Function(_) | crate::edit::Key::ContextMenu | crate::edit::Key::Tab | crate::edit::Key::PageUp | crate::edit::Key::PageDown
                | crate::edit::Key::Insert | crate::edit::Key::PrintScreen | crate::edit::Key::CapsLock | crate::edit::Key::NumLock | crate::edit::Key::ScrollLock | crate::edit::Key::ModeChange | crate::edit::Key::GroupNext | crate::edit::Key::Pause
                | crate::edit::Key::Media(_) | crate::edit::Key::BrowserBack | crate::edit::Key::BrowserForward => false,
                crate::edit::Key::Command(_) => match ev.edit_command() {
                    Some('a') => true,
                    Some('z') => !read_only,
                    Some('y') => !read_only && !cfg!(any(target_os = "macos", target_os = "ios")),
                    Some('b' | 'i' | 'u') => !read_only && self.focused_input().is_some_and(|i| i.edit.format_chord(ev).is_some()),
                    _ => false,
                },
                // Hyper / distinct XKB Meta chords never insert text and reach app key handlers.
                crate::edit::Key::Text(_) if one.key_modifier_state.hyper() || one.key_modifier_state.xkb_meta() => false,
                // Alt+Space is the window menu's, so a field leaves it to the shell.
                _ if ev.is_window_menu_chord() => false,
                _ => !ev.is_command_chord() || ev.control_binding().is_some(),
            }
        };
        if input_handles {
            if read_only {
                if self.focused_input().is_some_and(|i| i.access.is_some()) {
                    let allows_ro = match &ev.key {
                        crate::edit::Key::Left | crate::edit::Key::Right | crate::edit::Key::Up | crate::edit::Key::Down
                        | crate::edit::Key::Home | crate::edit::Key::End | crate::edit::Key::Escape => true,
                        crate::edit::Key::Command(_) => ev.edit_command() == Some('a'),
                        _ => matches!(ev.control_binding(), Some('a' | 'e' | 'b' | 'f' | 'p' | 'n')),
                    };
                    if !allows_ro {
                        one.live_only();
                        return Handled;
                    }
                    let layout = self.focused_layout();
                    if self.with_focused(app, |e| e.key_in_read_only(ev, layout.as_ref().map(TextLayout::view)), one) {
                        #[cfg(any(target_os = "linux", test))]
                        if ev.edit_command() == Some('a') {
                            self.primary_selection_changed();
                        }
                        return Handled;
                    }
                }
            } else {
                let layout = self.focused_layout();
                if self.with_focused(app, |e| e.key_in(ev, layout.as_ref().map(TextLayout::view)), one) {
                    #[cfg(any(target_os = "linux", test))]
                    if ev.edit_command() == Some('a') {
                        self.primary_selection_changed();
                    }
                    return Handled;
                }
            }
        }
        if self.focused_input().is_none() && self.caret_browse_key(app, ev, one) {
            return Handled;
        }
        one.physical_key = physical_key;
        if let Some(layer) = layer_scope && !layer_tried && self.run_key_layer(app, layer, ev, one) {
            return Handled;
        }
        if !app_first && !app.playground_typing() && app.has_on_key() && Tx::took(app.on_key(ev, one), one) {
            if self.has_secure_focus() { log_event!(self, "key [redacted]"); } else { log_event!(self, "key {:?}", ev.key); }
            return Handled;
        }
        one.physical_key = None;
        if ev.edit_command() == Some('v') && self.app_paste_handler().is_some() {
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
    /// Whether the currently focused element (if mounted) is marked disabled (`El::disabled`
    /// or `El::aria_disabled`) on itself or any ancestor.
    pub(in crate::runtime) fn focused_input_disabled(&self) -> bool {
        self.focused_index().is_some_and(|i| self.node_disabled(i))
    }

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
        if ev.mods.cmd || ev.mods.alt || ev.mods.ctrl { return false; }
        // A focused field in a virtual row that scrolled out has no node: page its list.
        let focused = self.kbd.focus.path().and_then(|path| {
            std::iter::successors(Some(path), |p| p.rsplit_once('/').map(|(head, _)| head))
                .find_map(|p| self.tree.find_path(p, |_| true))
        });
        if let Some(f) = focused && self.kbd.focus.is(&self.tree.nodes[f].path) && self.pageable(f) && self.scroller_key(f, ev) { return true; }
        if !matches!(ev.key, PageUp | PageDown | Home | End) { return false; }
        // A step's key (`Play::press`) pages only the stage, never the playground around it.
        let staged = app.playground().is_some_and(|p| p.pressing());
        let pageable = |i: usize| self.pageable(i) && (!staged || self.under(i, crate::playground::is_stage));
        let around = |from: usize| std::iter::successors(Some(from), |&i| self.tree.nodes[i].parent()).find(|&i| pageable(i));
        let i = focused.and_then(around)
            .or_else(|| self.pointer.pos.and_then(|(x, y)| self.scroll_at(x, y)).and_then(|id| self.tree.node_index.get(&id).copied()).and_then(around))
            .or_else(|| (0..self.tree.nodes.len()).find(|&i| pageable(i)));
        let Some(i) = i else { return false };
        let directional = matches!(ev.key, PageUp | PageDown);
        if !self.page_to_dyn_mode(i, crate::ScrollSource::Direct, directional, &mut |offset, max, page| match ev.key { PageUp => offset - page, PageDown => offset + page, Home => 0.0, _ => max }) { return false; }
        log_event!(self, "page {:?}", ev.key);
        true
    }

    /// Up and Down by a line of 40 points, and Space (Shift+Space back) by a page, on a scroll
    /// view that has focus itself, as a browser scrolls a focused scroller (`tabindex` on an
    /// `overflow: auto` region) when nothing in it took the key.
    fn scroller_key(&mut self, i: usize, ev: &KeyEvent) -> bool {
        use crate::Key::*;
        const LINE: f64 = 40.0;
        let space = ev.key == Text(" ".into());
        if ev.mods.shift && !space { return false; }
        let moved = match ev.key {
            Up => self.page_to(i, |offset, _, _| offset - LINE),
            Down => self.page_to(i, |offset, _, _| offset + LINE),
            _ if space && ev.mods.shift => self.page_to(i, |offset, _, page| offset - page),
            _ if space => self.page_to(i, |offset, _, page| offset + page),
            _ => return false,
        };
        if moved { log_event!(self, "scroll {:?}", ev.key); }
        moved
    }

    /// A focused scroll view that presses nothing passes Space on to scroll itself.
    pub(in crate::runtime) fn scrolls_on_space(&self, i: usize) -> bool {
        self.tree.nodes[i].handlers.on_press.is_none() && self.pageable(i)
    }

    /// Whether node `i` is a live scroll view whose content overflows it.
    pub(in crate::runtime) fn pageable(&self, i: usize) -> bool {
        self.tree.nodes[i].scroll.is_some() && !self.subtree_exiting(i) && self.allowed(i)
            && self.scroll.scrolls.get(&self.tree.nodes[i].id).is_some_and(|st| st.max > 0.5)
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
        self.page_to_dyn(i, source, &mut |offset, max, page| to.take().expect("page_to runs once")(offset, max, page))
    }

    fn page_to_dyn(&mut self, i: usize, source: crate::ScrollSource, to: &mut dyn FnMut(f64, f64, f64) -> f64) -> bool {
        self.page_to_dyn_mode(i, source, true, to)
    }
    fn page_to_dyn_mode(&mut self, i: usize, source: crate::ScrollSource, directional: bool, to: &mut dyn FnMut(f64, f64, f64) -> f64) -> bool {
        self.release_hover_hold();
        self.drop_scroll_holds();
        let (id, page, stick) = (self.tree.nodes[i].id, f64::from(self.tree.nodes[i].local.h * 0.9), self.tree.nodes[i].scroll.is_some_and(|s| s.stick_bottom));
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
        let (mut spec, w) = (n.text().cloned()?, n.target[2] - n.target[0] - n.inset[0] - n.inset[2]);
        spec.replace_content(n.input.as_ref()?.edit.display().0);
        let input = spec.as_text_input(s, false);
        if self.text.has_measurer() {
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

    /// Whether the focused field has an input method composition (preedit) open.
    pub(in crate::runtime) fn composing(&mut self, app: &mut dyn AppDriver) -> bool {
        let Some(access) = self.focused_input().map(|i| i.access.clone()) else { return self.app_ime_composing(app) };
        match access {
            Some(access) => access(app.states()).is_some_and(|e| e.preedit().is_some()),
            None => self.focused_input().is_some_and(|i| i.edit.preedit().is_some()),
        }
    }

    pub(crate) fn node_index(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| !self.subtree_exiting(i) && !self.subtree_unmounted(i))
    }

    pub(crate) fn node(&self, path: &str) -> Option<&Node> {
        self.node_index(path).map(|i| &self.tree.nodes[i])
    }

    pub(in crate::runtime) fn focused_input(&self) -> Option<&InputSpec> {
        let path = self.kbd.focus.path()?;
        self.node(path).and_then(|n| n.input.as_deref()).or_else(|| self.commit.virtual_inputs.get(path).map(Box::as_ref))
    }

    /// Whether node `i` or any of its ancestors marks it read-only (`El::read_only(true)`),
    /// or its `InputSpec` carries `read_only`.
    pub(crate) fn is_node_read_only(&self, i: usize) -> bool {
        if self.tree.nodes[i].input.as_ref().is_some_and(|inp| inp.read_only) {
            return true;
        }
        std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent())
            .any(|k| self.tree.nodes[k].a11y.more.as_ref().is_some_and(|m| m.read_only))
    }

    /// Whether the currently focused text input is read-only (`El::read_only(true)` on the field
    /// or an ancestor, including a focused field scrolled out of a virtual list).
    pub(crate) fn focused_input_read_only(&self) -> bool {
        match self.focused_index() {
            Some(i) => self.is_node_read_only(i),
            None => self.focused_input().is_some_and(|inp| inp.read_only),
        }
    }

    /// Whether a text field that takes typing currently has focus (not a read-only or disabled one).
    pub(in crate::runtime) fn text_focused(&self) -> bool {
        self.focused_input().is_some() && !self.focused_input_read_only() && !self.focused_input_disabled()
    }

    /// What [`Tx::focused`] reports: the focused link's id, else the focused element's key,
    /// else its path's last segment (a field in a virtual row that scrolled out has no node).
    pub(in crate::runtime) fn focused_key(&self) -> Option<String> {
        self.focused_key_at(self.focused_index())
    }

    /// [`Self::focused_key`], given [`Self::focused_index`].
    pub(in crate::runtime) fn focused_key_at(&self, focused: Option<usize>) -> Option<String> {
        let path = self.kbd.focus.path()?;
        if let Some(id) = focused.and_then(|i| self.edit.focused_link_id(&self.tree.nodes[i])) { return Some(id); }
        Some(focused.and_then(|i| self.tree.nodes[i].key.as_deref().map(str::to_owned))
            .unwrap_or_else(|| {
                let last = path.rsplit('/').next().unwrap_or(path);
                element_path::decode_key_segment(last).map_or_else(|| last.to_owned(), std::borrow::Cow::into_owned)
            }))
    }

    /// The focused element's index. Unlike [`Runtime::node`], this finds it while it exits.
    #[inline]
    pub(crate) fn focused_index(&self) -> Option<usize> {
        self.kbd.focused_index(&self.tree)
    }

    pub fn key(&mut self, ev: KeyEvent) {
        self.queue_key(ev, false);
    }

    /// Opt into hardware media transport keys (`Key::Media`). Off by default.
    #[inline]
    pub(crate) fn set_media_keys(&mut self, enabled: bool) { self.kbd.media_keys = enabled; }

    /// Whether this runtime accepts hardware media transport keys (`Key::Media`).
    #[inline]
    pub(crate) fn media_keys(&self) -> bool { self.kbd.media_keys }

    /// [`Runtime::key`]; `stage` routes it to the open playground's stage, for `Play::press`.
    pub(in crate::runtime) fn queue_key(&mut self, ev: KeyEvent, stage: bool) {
        if matches!(ev.key, crate::Key::Media(_)) && !self.kbd.media_keys { return; }
        self.dismiss_help();
        // A key ends a middle-click autoscroll, and does nothing else.
        if self.pointer.autoscroll_key() { self.kbd.note_key_consumed(true); return; }
        // Escape cancels a held drag first, or releases an active pointer lock, and goes no further.
        if ev.key == crate::Key::Escape && (self.escape_drag() || self.release_pointer_lock()) {
            self.kbd.note_key_consumed(true);
            return;
        }
        self.frame.queue.push(Action::Key { ev, repeat: false, stage });
    }

    /// Queue an auto-repeat of a held key, as the OS sends after the first press. Handlers see
    /// `Tx::key_repeat` true for it.
    pub fn repeat_key(&mut self, ev: KeyEvent) {
        if matches!(ev.key, crate::Key::Media(_)) && !self.kbd.media_keys { return; }
        self.frame.queue.push(Action::Key { ev, repeat: true, stage: false });
    }

    pub fn ime(&mut self, ev: Ime) {
        self.frame.queue.push(Action::Ime(ev));
    }

    /// The window went inactive mid-composition: what the composition shows becomes text, in
    /// event order, as a browser keeps it, and the field keeps focus. The platform's input
    /// method is told to drop its own copy (`ime_reset`), so it doesn't come back in the next
    /// field.
    pub fn finish_composition(&mut self) {
        self.frame.queue.push(Action::FinishIme { reset_ime: true });
        self.edit.ime_reset = true;
    }

    /// Commits any open composition at the input method's own request (for example Android's
    /// `InputConnection.finishComposingText`) without requesting a platform IME restart.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn finish_composition_from_ime(&mut self) {
        self.frame.queue.push(Action::FinishIme { reset_ime: false });
    }

    pub fn paste(&mut self, text: String) {
        self.frame.queue.push(Action::Paste(crate::ClipboardContent::new(text), None));
    }
    /// [`Runtime::paste`] with several forms, as from another app's clipboard: its HTML is
    /// sanitised as a real paste's is. For tests and scripts.
    pub fn paste_content(&mut self, content: crate::ClipboardContent) {
        self.frame.queue.push(Action::Paste(content.untrusted(), None));
    }

    pub(in crate::runtime) fn app_paste_handler(&self) -> Option<crate::el::PasteFn> {
        self.tree.nodes.get(self.modal_tab_scope().unwrap_or_else(|| self.app_root()))?.handlers.on_paste.clone()
    }
    #[cfg(test)]
    pub(crate) fn accepts_paste(&self) -> bool {
        self.paste_target().is_some() || self.app_paste_handler().is_some()
    }
    pub(crate) fn paste_target(&self) -> Option<String> {
        if self.focused_input_read_only() || self.focused_input_disabled() { return None; }
        self.focused_input().filter(|i| i.access.is_some()).and(self.kbd.focus.owned())
    }
    /// What the paste target hears: every form, images too, for a field with
    /// `on_input_paste` or a root `on_paste_content` handler; text, HTML and RTF for a rich
    /// [`TextEdit`](crate::TextEdit); only the clipboard's text for anything else (including a
    /// plain field or a plain `on_paste`).
    pub(crate) fn paste_forms(&self, target: Option<&str>) -> crate::clipboard::Forms {
        use crate::clipboard::Forms;
        match target {
            Some(path) => match self.node(path).and_then(|n| n.input.as_deref()).or_else(|| self.commit.virtual_inputs.get(path).map(Box::as_ref)) {
                Some(input) if input.paste.is_some() => Forms::All,
                Some(input) if input.edit.is_rich() && !input.edit.is_secure() => Forms::Rich,
                _ => Forms::Text,
            },
            None if self.app_paste_handler().is_some_and(|p| p.rich) => Forms::All,
            None => Forms::Text,
        }
    }
    pub(crate) fn paste_result(&mut self, target: Option<String>, content: crate::ClipboardContent) {
        self.frame.queue.push(Action::Paste(content, Some(target)));
    }
    pub(crate) fn read_result(&mut self, id: u64, content: crate::ClipboardContent) {
        self.frame.queue.push(Action::ClipboardRead(id, content));
    }
    pub(crate) fn primary_read_result(&mut self, id: u64, text: Option<String>) {
        self.frame.queue.push(Action::PrimarySelectionRead(id, text));
    }
    pub(crate) fn formats_result(&mut self, id: u64, formats: Vec<String>) {
        self.frame.queue.push(Action::ClipboardFormats(id, formats));
    }
    pub(crate) fn format_read_result(&mut self, id: u64, data: Option<Vec<u8>>) {
        self.frame.queue.push(Action::ClipboardFormatRead(id, data));
    }
    pub(crate) fn copy_image_result(&mut self, id: u64, result: Result<(), crate::CopyImageError>) {
        self.frame.queue.push(Action::CopyImageDone(id, result));
    }
    /// Queues a `Tx::open_url_then` callback with what came of its open.
    pub(crate) fn url_opened(&mut self, f: crate::open_url::OpenedFn, result: Result<(), crate::open_url::OpenUrlError>) {
        self.frame.queue.push(Action::UrlOpened(f, result));
    }

    /// The focused field's text around its selection, for the platform's input method.
    pub(crate) fn ime_text(&self) -> Option<crate::edit::ImeText> {
        if self.focused_input_read_only() || self.focused_input_disabled() { return None; }
        self.focused_input().and_then(|i| i.edit.ime_text())
    }

    /// The focused field's bounded multi-line text window around its selection, keeping
    /// `prev_start` steady while the selection stays comfortably inside `IME_WINDOW_BYTES`.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn ime_text_window(&self, prev_start: Option<usize>) -> Option<crate::edit::ImeText> {
        if self.focused_input_read_only() || self.focused_input_disabled() { return None; }
        self.focused_input().and_then(|i| i.edit.ime_text_window(prev_start, crate::edit::IME_WINDOW_BYTES))
    }

    /// The focused field's open composition and its cursor range, for a script's tree.
    pub(crate) fn focused_preedit(&self) -> Option<(&str, Option<(usize, usize)>)> {
        self.focused_input().filter(|i| !i.edit.is_secure()).and_then(|i| i.edit.preedit())
    }

    /// Whether the focused editor requires secure native keyboard input.
    pub fn has_secure_focus(&self) -> bool {
        self.focused_input().is_some_and(|i| i.edit.is_secure())
    }

    /// Whether the focused secure field currently contains non-empty text (without revealing it).
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn focused_secure_nonempty(&self) -> bool {
        self.focused_input()
            .is_some_and(|i| i.edit.is_secure() && !i.edit.text.is_empty())
    }

    /// Editing metadata of the currently focused editable text field (plain or secure), for
    /// mobile hosts that configure a soft keyboard (`InputMode`, `single_line`, `secure`).
    /// Returns `None` when no editable field is focused, or when the focused field is read-only,
    /// disabled, authored-hidden, or exiting.
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn focused_editable_input(&self) -> Option<(crate::InputMode, bool, bool)> {
        let input = self.focused_input()?;
        if input.access.is_none() || self.focused_input_read_only() || self.focused_input_disabled() {
            return None;
        }
        if let Some(i) = self.focused_index()
            && !self.can_focus(i)
        {
            return None;
        }
        Some((input.input_mode, input.single_line, input.edit.is_secure()))
    }

    /// Routes committed soft-keyboard text into the focused secure field as `Key::Text`,
    /// keeping `TextEdit::ime` closed to composition on passwords (matching `web_secure`).
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn commit_secure_text(&mut self, text: String) -> bool {
        if text.is_empty()
            || !self.has_secure_focus()
            || self.focused_input_read_only()
            || self.focused_input_disabled()
        {
            return false;
        }
        self.key(crate::KeyEvent {
            key: crate::Key::Text(text),
            mods: crate::Mods::default(),
        });
        true
    }

    /// Returns and clears whether a finger tap focused or re-tapped an editable text field since
    /// the last check, so mobile hosts can re-show a soft keyboard hidden by Back while the field
    /// kept focus.
    #[inline]
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn take_field_tap(&mut self) -> bool {
        std::mem::take(&mut self.edit.field_tap)
    }

    #[inline]
    pub fn has_focus(&self) -> bool {
        self.kbd.has_focus()
    }

    /// Returns and clears whether the most recently dispatched key press was consumed by Rune.
    #[inline]
    #[cfg_attr(not(any(target_arch = "wasm32", target_os = "android", test)), allow(dead_code))]
    pub(crate) fn take_key_consumed(&mut self) -> bool {
        self.kbd.take_key_consumed()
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
