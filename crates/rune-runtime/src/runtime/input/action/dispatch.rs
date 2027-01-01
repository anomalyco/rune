//! Routes one queued [`Action`] to the handler or runtime step that runs it.
use super::*;

impl RuntimeCore {
    #[doc(hidden)] pub fn dispatch_action_inner(
        &mut self,
        app: &mut dyn AppDriver,
        action: Action,
        one: &mut Tx,
    ) -> bool {
        macro_rules! node_tx {
            ($path:expr, $field:ident $(, $arg:expr)*) => {{
                let Some(f) = self.node(&$path).and_then(|n| n.handlers.$field.clone()) else { return false };
                f(app.states(), $($arg,)* one);
                true
            }};
        }
        macro_rules! edit_cb {
            ($take:ident, $id:expr, $arg:expr) => {{
                let Some(f) = self.edit.$take($id) else {
                    return false;
                };
                f(app.states(), $arg, one);
                true
            }};
        }
        if matches!(
            action,
            Action::WindowFocus(false) | Action::FocusControl(_) | Action::HoverFocus(_)
                | Action::Dismiss(_) | Action::ScrimWheelDismiss(_) | Action::PressingChange(..)
                | Action::Press(..) | Action::DoublePress(..) | Action::MiddlePress(..)
                | Action::ModifiedPress(..) | Action::AnyPress(..) | Action::PressWithin(..) | Action::Link(..)
                | Action::LinkSecondary(_, _, _, true, _) | Action::SecondaryPress(..)
                | Action::PrimaryRepost(_) | Action::SecondaryRepost { .. } | Action::Drag(..) | Action::DragRepeat(..)
                | Action::EdgeDrag(..) | Action::LongPress(_, _, false) | Action::LongPressDrag(..)
                | Action::DragStart(_) | Action::DragAction(..) | Action::DragEnd(..) | Action::Wheel(_)
                | Action::WheelRepost(_) | Action::Gesture(..) | Action::Touch(_)
                | Action::GestureArena(_) | Action::Focus(..) | Action::FieldMenu(..)
                | Action::HandleDrag(..) | Action::TextDrag(_) | Action::Blur | Action::HostBlur(_)
        ) {
            self.kbd.pending_nav_key = false;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let action = if self.shared_popup_owns_focus() && app.has_shared_popup_sync() {
            match self.try_forward_action_to_shared_popup(app, action, one) {
                Ok(ran) => return ran,
                Err(action) => action,
            }
        } else {
            action
        };
        match action {
            Action::WindowFocus(focused) => {
                let mut cues_changed = false;
                if !focused {
                    self.kbd.clear_held();
                    self.cancel_pending_pastes();
                    cues_changed = self.kbd.access_keys.clear_transient();
                    if cues_changed {
                        self.commit.dirty = true;
                    }
                }
                let Some(f) = self
                    .tree
                    .get_node(self.app_root())
                    .and_then(|n| n.handlers.on_window_focus.clone())
                else {
                    return cues_changed;
                };
                f(app.states(), focused, one);
                true
            }
            Action::Physical(event, fallback, logical_modifier) => {
                // The window lost key focus (an internal focus move also notifies handlers).
                if matches!(event, crate::PhysicalInput::FocusLost) {
                    self.kbd.clear_held();
                    self.cancel_pending_pastes();
                }
                let ran = self.dispatch_physical(app, event, fallback, logical_modifier, one);
                self.kbd.tick_pending_disarms();
                ran
            }
            Action::FocusControl(path) => {
                // An earlier commit in the same drain (such as a routed key flushing pending
                // state) may have removed, disabled, hidden, or covered the pressed control.
                if !self.node_index(&path).is_some_and(|i| self.can_focus(i)) {
                    return false;
                }
                let changed = self.set_focus(app, Some(path), false);
                one.local_only = true;
                changed
            }
            Action::HoverFocus(path) => match path {
                Some(path) => {
                    self.set_focus(app, Some(path.into()), false);
                    self.kbd.focus.step(focus_machine::FocusEvent::Hover(true));
                    one.commit = one.commit.instant();
                    one.local_only = true;
                    true
                }
                None => {
                    let lit = self.kbd.focus.hovered();
                    self.kbd.focus.step(focus_machine::FocusEvent::Hover(false));
                    one.local_only = true;
                    lit
                }
            },
            Action::Dismiss(path) => {
                let Some(f) = self
                    .node(&path)
                    .and_then(|n| n.handlers.modal.as_ref().and_then(|m| m.dismiss.clone()))
                else {
                    return false;
                };
                self.set_focus(app, None, self.kbd.focus.keyboard());
                f(app.states(), one);
                true
            }
            Action::ScrimWheelDismiss(path) => node_tx!(path, on_press),
            Action::PointerMove(path, point) => node_tx!(path, on_pointer_move, point),
            Action::PointerLockMotion(path, delta) => {
                let Some(i) = self
                    .live_index(&path)
                    .filter(|&i| self.allowed(i) && !self.node_disabled(i))
                else {
                    return false;
                };
                let Some(f) = self.tree.node(i).handlers.pointer_lock.clone() else {
                    return false;
                };
                f(app.states(), delta, one);
                true
            }
            Action::AtBottom(path, at) => self
                .node(&path)
                .and_then(|n| n.handlers.on_at_bottom.clone())
                .is_some_and(|f| f(app.states(), at)),
            Action::ScrollSnap(path, key) => self
                .node(&path)
                .and_then(|n| n.handlers.on_scroll_snap.clone())
                .is_some_and(|f| f(app.states(), key.as_deref())),
            Action::GrowthSettled(path) => node_tx!(path, on_growth_settled),
            Action::AnimComplete {
                path,
                token,
                finished,
            } => self.run_anim_complete(app, path, token, finished, one),
            Action::SequenceEnd(path, id) => self.run_sequence_end(app, &path, id, one),
            Action::FarFromBottom(path, far) => self
                .node(&path)
                .and_then(|n| n.handlers.on_far_from_bottom.clone())
                .is_some_and(|(_, _, f)| f(app.states(), far)),
            Action::NearTop(path, near) => self
                .node(&path)
                .and_then(|n| n.handlers.on_near_top.clone())
                .is_some_and(|(_, f)| f(app.states(), near)),
            Action::VisibleRows(path, range) => self
                .node(&path)
                .and_then(|n| n.handlers.on_visible_rows.clone())
                .is_some_and(|f| f(app.states(), range)),
            Action::FullyVisibleRows(path, range) => self
                .node(&path)
                .and_then(|n| n.handlers.on_fully_visible_rows.clone())
                .is_some_and(|f| f(app.states(), range)),
            Action::VisibleRowsDetail(path, visible) => self
                .node(&path)
                .and_then(|n| n.handlers.on_visible_rows_detail.clone())
                .is_some_and(|f| f(app.states(), visible)),
            Action::Layout(path, rect) => node_tx!(path, on_layout, rect),
            Action::ScreenLayout(path, rect) => node_tx!(path, on_screen_layout, rect),
            Action::LayoutBounds(path, rect, bounds) => {
                let Some(i) = self.live_index(&path) else { return false };
                let Some(f) = self.tree.node(i).handlers.on_layout_bounds.clone() else { return false };
                f(app.states(), rect, bounds, one);
                true
            }
            Action::DrawnLayout(path, rect, _) => node_tx!(path, on_drawn_layout, rect),
            Action::Visible(path, on) => node_tx!(path, on_visible, on),
            Action::VisibleGone(_, f) => {
                f(app.states(), false, one);
                true
            }
            Action::Intersection(path, entry) => {
                let Some(f) = self.node(&path).and_then(|n| {
                    n.handlers
                        .on_intersection
                        .as_ref()
                        .map(|o| o.handler.clone())
                }) else {
                    return false;
                };
                f(app.states(), entry, one);
                true
            }
            Action::Hover(path) => node_tx!(path, on_hover),
            Action::HoverChange(path, inside) => {
                let gone = self.pointer.take_hover_gone(&path);
                // A leave still reaches an element on its way out.
                let exiting = || {
                    (!inside)
                        .then(|| self.tree.find_path(&path, |_| true))
                        .flatten()
                        .and_then(|i| self.tree.node(i).handlers.on_hover_change.clone())
                };
                let Some(f) = self
                    .node(&path)
                    .and_then(|n| n.handlers.on_hover_change.clone())
                    .or(gone)
                    .or_else(exiting)
                else {
                    return false;
                };
                f(app.states(), inside, one);
                if inside && let Some(delay) = one.take_cold(|cold| &mut cold.defer_hover_enter) {
                    self.defer_hover_enter(&path, delay);
                }
                true
            }
            Action::PressingChange(_, pressing, id) => {
                let more_queued = self.pointer.consume_pressing_queued(id) > 0;
                if pressing {
                    let Some(path) = self.pointer.pressing_path_for(id).map(str::to_owned) else {
                        return false;
                    };
                    let Some(i) = self
                        .node_index(&path)
                        .filter(|&i| self.allowed(i) && !self.node_disabled(i))
                    else {
                        self.pointer.discard_pressing_id(id);
                        return false;
                    };
                    let Some(f) = self.tree.node(i).handlers.on_pressing_change.clone() else {
                        self.pointer.discard_pressing_id(id);
                        return false;
                    };
                    self.pointer.mark_pressing_delivered(id);
                    f(app.states(), true, one);
                    true
                } else if self.pointer.has_pressing_gone(id) {
                    let Some((path, fallback, was_delivered)) = (if more_queued {
                        self.pointer.peek_pressing_gone_mut(id).map(|g| {
                            let was = g.delivered;
                            g.delivered = false;
                            (g.path.clone(), g.handler.clone(), was)
                        })
                    } else {
                        self.pointer
                            .take_pressing_gone(id)
                            .map(|g| (g.path, g.handler, g.delivered))
                    }) else {
                        return false;
                    };
                    if !was_delivered {
                        return false;
                    }
                    let f = self
                        .node(&path)
                        .and_then(|n| n.handlers.on_pressing_change.clone())
                        .unwrap_or(fallback);
                    f(app.states(), false, one);
                    true
                } else if let Some((path, fallback)) = self.pointer.take_active_pressing_drag_out(id) {
                    let f = self
                        .node(&path)
                        .and_then(|n| n.handlers.on_pressing_change.clone())
                        .unwrap_or(fallback);
                    f(app.states(), false, one);
                    true
                } else {
                    false
                }
            }
            Action::SelectionChange(path, change) => {
                let Some(f) = self
                    .node(&path)
                    .and_then(|n| n.handlers.on_selection_change.clone())
                else {
                    return false;
                };
                f(app.states(), &change, one);
                if let Some(cold) = one.cold.as_deref_mut() {
                    cold.select_from_change = cold.select.is_some();
                }
                true
            }
            Action::Press(path, button, touch, point, clicks) => {
                let Some(f) = self.node(&path).and_then(|n| n.handlers.on_press.clone()) else {
                    return false;
                };
                log_event!(self, "press {path}");
                one.button = button;
                one.touch_tap = touch;
                one.press_point = point.map(Box::new);
                one.press_clicks = clicks;
                f(app.states(), one);
                true
            }
            Action::DoublePress(path, touch, point, clicks) => {
                let Some(f) = self
                    .node(&path)
                    .and_then(|n| n.handlers.on_double_press.clone())
                else {
                    return false;
                };
                log_event!(self, "double press {path}");
                one.touch_tap = touch;
                one.press_point = point.map(Box::new);
                one.press_clicks = clicks;
                f(app.states(), one);
                true
            }
            Action::MiddlePress(path, point, clicks) => {
                let Some(f) = self
                    .node(&path)
                    .and_then(|n| n.handlers.on_middle_press.clone())
                else {
                    return false;
                };
                log_event!(self, "middle press {path}");
                one.button = crate::PointerButton::Middle;
                one.press_point = point.map(Box::new);
                one.press_clicks = clicks;
                f(app.states(), one);
                true
            }
            Action::ModifiedPress(path, mods, touch, point, clicks) => {
                let Some(i) = self
                    .live_index(&path)
                    .filter(|&i| self.allowed(i) && !self.node_disabled(i))
                else {
                    return false;
                };
                let Some(f) = self.tree.node(i)
                    .handlers
                    .get()
                    .and_then(|h| h.matching_modified_press(mods, self.kbd.key_platform))
                else {
                    return false;
                };
                log_event!(self, "modified press {path}");
                one.button = crate::PointerButton::Primary;
                one.touch_tap = touch;
                one.press_point = point.map(Box::new);
                one.press_clicks = clicks;
                f(app.states(), one);
                true
            }
            Action::AnyPress(path, button, point) => {
                let Some(i) = self.live_index(&path).filter(|&i| self.allowed(i)) else {
                    return false;
                };
                let Some(f) = self.tree.node(i).handlers.on_any_press.clone() else {
                    return false;
                };
                log_event!(self, "any press {path}");
                one.button = button;
                f(app.states(), button, point, one);
                true
            }
            Action::PressWithin(path, button) => {
                let Some(i) = self.live_index(&path).filter(|&i| self.allowed(i)) else {
                    return false;
                };
                let Some(f) = self.tree.node(i).handlers.on_press_within.clone() else {
                    return false;
                };
                log_event!(self, "press within {path}");
                one.button = button;
                f(app.states(), one);
                true
            }
            Action::Link(path, k, button, touch, point, clicks) => {
                one.button = button;
                one.touch_tap = touch;
                one.press_point = point.map(Box::new);
                one.press_clicks = clicks;
                self.press_link(app, &path, k, one)
            }
            Action::LinkSecondary(path, k, point, from_pointer, clicks) => {
                if from_pointer {
                    one.button = crate::PointerButton::Secondary;
                    one.touch_tap = point.touch();
                    one.press_point = Some(Box::new(point));
                    one.press_clicks = clicks;
                }
                self.secondary_press_link_or_menu(app, &path, k, point, one)
            }
            Action::LinkHover(path, url, rect, pressing) => {
                one.pressing = pressing;
                self.dispatch_link_hover(app, &path, url.as_deref(), rect, one)
            }
            Action::TextHoverOffset(path, offset, pressing) => {
                one.pressing = pressing;
                self.dispatch_text_hover_offset(app, &path, offset, one)
            }
            Action::SecondaryPress(path, point, clicks) => {
                let Some(i) = self
                    .node_index(&path)
                    .filter(|&i| !self.is_exiting(self.tree.node(i).id) && !self.node_disabled(i))
                else {
                    return false;
                };
                if let Some(f) = self.tree.node(i).handlers.on_secondary_press.clone() {
                    log_event!(self, "secondary press {path}");
                    one.press_clicks = clicks;
                    f(app.states(), point, one);
                    true
                } else {
                    self.open_image_menu_at(app, &path, point.window_x, point.window_y)
                }
            }
            Action::PrimaryRepost(repost) => self.run_primary_repost(app, *repost),
            Action::SecondaryRepost { inner } => self.run_secondary_repost(app, *inner, one),
            Action::Drag(path, d, button) => self.dispatch_drag(app, &path, d, button, false, one),
            Action::DragRepeat(path, d, button) => {
                self.dispatch_drag(app, &path, d, button, true, one)
            }
            Action::EdgeDrag(path, mut d) => {
                let gone = (d.phase == Phase::Up && d.cancelled)
                    .then(|| self.pointer.touch.take_edge_gone(&path))
                    .flatten();
                let Some(f) = gone.or_else(|| {
                    let edge = d.edge?;
                    self.node(&path).and_then(|n| {
                        n.handlers
                            .edge_drags
                            .as_deref()
                            .and_then(|e| e.get(edge))
                            .map(|(_, f)| f.clone())
                    })
                }) else {
                    return false;
                };
                let saved = (
                    self.pointer.touch.edge_data,
                    self.pointer.touch.edge_data_xy,
                    self.pointer.touch.edge_data_rect,
                );
                (
                    self.pointer.touch.edge_data,
                    self.pointer.touch.edge_data_xy,
                    self.pointer.touch.edge_data_rect,
                ) = invoke_drag(app, &mut d, saved, |s, d, tx| f(s, d, tx), one);
                if d.phase != Phase::Move {
                    log_event!(self, "edge drag {:?} {path}", d.phase);
                }
                true
            }
            Action::LongPress(path, point, by_keys) => self.run_long_press(app, &path, point, by_keys, one),
            Action::LongPressDrag(path, d) => self.run_long_press_drag(app, &path, d, one),
            Action::DragStart(path) => {
                let fallback = self.pointer.app_drag.take_handoff_drag_start(&path);
                let Some(f) = self
                    .node(&path)
                    .and_then(|n| n.handlers.on_drag_start.clone())
                    .or(fallback)
                else {
                    return false;
                };
                f(app.states(), one);
                true
            }
            Action::DragAction(path, action) => {
                log_event!(self, "drag-action {action:?} {path}");
                let Some(f) = self.node(&path).and_then(|n| n.handlers.on_drag_action.clone()) else {
                    return false;
                };
                f(app.states(), action, one);
                true
            }
            Action::DragEnd(path, outcome) => {
                log_event!(self, "drag-end {outcome:?} {path}");
                if self.pointer.drags_open == 0 {
                    self.pointer.active_drag_bounds = None;
                    self.pointer.drag_image_request = None;
                }
                let moved_text = self.run_text_drag_os_end(app, &path, outcome, one);
                let fallback = self.pointer.app_drag.take_handoff_drag_end(&path);
                let Some(f) = self
                    .node(&path)
                    .and_then(|n| n.handlers.on_drag_end.clone())
                    .or(fallback)
                else {
                    return moved_text;
                };
                if moved_text {
                    one.chain_step(|one| f(app.states(), outcome, one));
                } else {
                    f(app.states(), outcome, one);
                }
                true
            }
            Action::Files(event) => self.run_files(app, event, one),
            Action::AppDrag(event) => self.run_app_drag(app, *event, one),
            Action::Key { ev, repeat, stage, ime_commit } => {
                if self.kbd.held_gate(None, Some(&ev.key), repeat) {
                    self.kbd.note_key_consumed(false);
                    return false;
                }
                if !matches!(ev.key, crate::Key::Modifier { .. }) {
                    self.note_key_down(app, None, Some(&ev.key), repeat);
                }
                let outcome = if stage {
                    self.route_stage_key(app, &ev, one)
                } else if ime_commit {
                    self.route_key_with_cause(app, &ev, repeat, crate::InputCause::ImeCommit, one)
                } else {
                    self.route_key(app, &ev, repeat, one)
                };
                self.kbd.note_key_consumed(outcome.consumed());
                outcome.commits()
            }
            Action::KeyUp(ev) => self.route_key_up(app, &ev, one),
            Action::Keymap(act) => self.run_keymap_action(app, act, one),
            Action::Wheel(wheel) => {
                let WheelAction {
                    gesture,
                    chain,
                    ev,
                    phased,
                    sub_detent,
                } = *wheel;
                self.run_wheel(app, gesture, chain, ev, phased, sub_detent, one)
            }
            Action::WheelRepost(repost) => self.run_wheel_repost(app, *repost, one),
            Action::Gesture(chain, gesture) => self.run_gesture(app, chain, gesture, one),
            Action::Touch(ev) => self.run_raw_touch(app, ev, one),
            Action::GestureArena(ev) => self.run_gesture_arena(app, ev, one),
            Action::Ime(ev) => self.run_ime(app, ev, one),
            Action::EditCommands(commands) => {
                let outcome = self.route_commands_only(app, &commands, one);
                self.kbd.note_key_consumed(outcome.consumed());
                outcome.commits()
            }
            Action::FinishIme { reset_ime } => self.finish_ime(app, one, reset_ime),
            Action::KeyboardEdit { target, edit } => self.run_keyboard_edit(app, target, edit, one),
            Action::KeyboardClosed(target) => self.run_keyboard_closed(app, target, one),
            Action::Paste(mut content, target) => {
                #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
                let commit_content = matches!(&target, PasteTarget::CommitContent(_));
                let target_mismatch = match target {
                    PasteTarget::Any => false,
                    PasteTarget::Targeted(expected) => expected != self.paste_target(),
                    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
                    PasteTarget::CommitContent(expected) => {
                        expected != self.paste_target()
                            || self.has_secure_focus()
                            || !self.accepts_commit_content()
                    }
                };
                if target_mismatch {
                    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
                    {
                        self.edit.last_paste_accepted = false;
                    }
                    return false;
                }
                #[cfg(not(any(target_os = "android", any(test, feature = "test-helpers"))))]
                let commit_content = false;
                self.mark_wasm_own_pills(&mut content);
                let (pasted, _field_accepted) =
                    self.paste_into_focused_field(app, &content, commit_content, one);
                if pasted {
                    log_event!(self, "paste field");
                    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
                    {
                        self.edit.last_paste_accepted = _field_accepted;
                    }
                    true
                } else {
                    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
                    let block_window_paste = commit_content && self.focused_input().is_some();
                    #[cfg(not(any(target_os = "android", any(test, feature = "test-helpers"))))]
                    let block_window_paste = false;
                    if !block_window_paste
                        && let Some(f) = self.app_paste_handler()
                        && (f.call)(app.states(), &content, one)
                    {
                        log_event!(self, "paste window");
                        #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
                        {
                            self.edit.last_paste_accepted = true;
                        }
                        true
                    } else {
                        #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
                        {
                            self.edit.last_paste_accepted = false;
                        }
                        false
                    }
                }
            }
            Action::ClipboardRead(id, mut content) => {
                self.mark_wasm_own_pills(&mut content);
                edit_cb!(take_clipboard_read, id, &content)
            }
            Action::PrimarySelectionRead(id, text) => edit_cb!(take_primary_read, id, text),
            Action::ClipboardFormats(id, formats) => {
                edit_cb!(take_clipboard_formats_read, id, formats)
            }
            Action::ClipboardFormatRead(id, data) => edit_cb!(take_clipboard_format_read, id, data),
            Action::DropFormatRead(f, result) => {
                f(app.states(), result, one);
                true
            }
            Action::FileDialog(id, result) => self.run_file_dialog(app, id, result, one),
            Action::UserPresence(id, result) => self.run_user_presence(app, id, result, one),
            Action::Payment(id, result) => self.run_payment(app, id, result, one),
            Action::SubtreeCapture(id, result) => self.run_subtree_capture(app, id, result, one),
            Action::CopyImageDone(f, result) => {
                f(app.states(), result, one);
                true
            }
            Action::Shared(f, result) => {
                f(app.states(), result, one);
                true
            }
            Action::AuthSession(f, result) => {
                f(app.states(), result, one);
                true
            }
            Action::UrlOpened(f, result) => {
                f(app.states(), result, one);
                true
            }
            Action::OpenWithDone(f, result) => {
                f(app.states(), result, one);
                true
            }
            Action::Trashed(f, result) => {
                f(app.states(), result, one);
                true
            }
            Action::FrameCaptured(id, result) => self.run_frame_capture(app, id, result, one),
            Action::AfterPresented(id, outcome) => self.run_after_presented(app, id, outcome, one),
            Action::FrameLanded(landed) => {
                if !app.has_on_frame_landed() {
                    return false;
                }
                app.on_frame_landed(landed, one);
                true
            }
            Action::Focus(path, x, y) => self.focus_input(app, path, x, y, one),
            Action::FieldMenu(path, at, local, from_touch) => self.field_menu(app, path, at, local, from_touch, one),
            Action::HandleDrag(x, y) => self.drag_field_handle_view(app, x, y),
            Action::TextDrag(drop) => self.run_text_drag_drop(app, *drop, one),
            Action::Blur => {
                if self.kbd.focus.path().is_none() {
                    return false;
                }
                self.set_focus(app, None, self.kbd.focus.keyboard());
                one.local_only = true;
                true
            }
            Action::HostBlur(exit) => self.host_blur(app, exit, one),
            Action::A11y(path, act) => self.run_a11y(app, path, act, one),
        }
    }

    fn dispatch_drag(
        &mut self,
        app: &mut dyn AppDriver,
        path: &types::NodePath,
        mut d: Drag,
        button: crate::PointerButton,
        repeat: bool,
        one: &mut Tx,
    ) -> bool {
        let gone = (d.phase == Phase::Up)
            .then(|| self.pointer.take_drag_gone(path))
            .flatten();
        let Some(f) = gone
            .or_else(|| self.node(path).and_then(|n| n.handlers.on_drag.clone()))
            .or_else(|| {
                self.pointer
                    .press_held()
                    .filter(|h| h.path == path.as_str() && self.virtual_drag_alive(path))
                    .and_then(|h| h.drag_handler.clone())
            })
            .or_else(|| {
                (d.phase == Phase::Move)
                    .then(|| self.pointer.peek_drag_gone(path))
                    .flatten()
            })
        else {
            return false;
        };
        one.button = button;
        one.drag_repeat = repeat;
        let saved = (
            self.pointer.drag_data(),
            self.pointer.drag_data_xy(),
            self.pointer.drag_data_rect(),
        );
        let (data, data_xy, data_rect) =
            invoke_drag(app, &mut d, saved, |s, d, tx| f(s, d, tx), one);
        self.pointer.set_drag_data(data);
        self.pointer.set_drag_data_xy(data_xy);
        self.pointer.set_drag_data_rect(data_rect);
        if let Some(after) = one.take_cold(|cold| &mut cold.drag_repeat_after) {
            self.arm_press_repeat(path, after);
        }
        if d.phase != Phase::Move {
            log_event!(self, "drag {:?} {path}", d.phase);
        }
        true
    }
}
