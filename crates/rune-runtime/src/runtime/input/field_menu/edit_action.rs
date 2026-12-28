//! Host responder editing actions (`copy:`, `cut:`, `paste:`, `selectAll:`, `undo:`, `redo:`)
//! run against the focused field or selection.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use super::*;

/// Standard host responder editing action (for example UIKit `copy:`, `cut:`, `paste:`,
/// `selectAll:`, `undo:`, `redo:`).
#[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum EditAction {
    Copy,
    Cut,
    Paste,
    SelectAll,
    Undo,
    Redo,
}

#[cfg_attr(not(any(target_os = "ios", target_os = "windows", any(test, feature = "test-helpers"))), allow(dead_code))]
impl RuntimeCore {
    fn focused_is_secure(&self) -> bool {
        self.focused_input().is_some_and(|i| i.edit.is_secure())
            || self.focused_index().is_some_and(|i| {
                std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
                    .any(|k| self.tree.node(k).is_secure())
            })
    }

    /// Inspects the live focused `TextEdit` through its accessor so availability queries stay
    /// accurate immediately after pure out-of-frame edits such as `selectAll:`, `cut:`, or `undo:`.
    /// Returns `None` without calling `on_edit` while uncommitted app-state changes leave the
    /// committed view out of date.
    fn focused_edit_flags(&self, app: &mut dyn AppDriver) -> Option<(bool, bool, bool)> {
        if self.focused_edit_state_stale() || self.focused_input_disabled() {
            return None;
        }
        let access = self.focused_input()?.access.clone()?;
        let secure_ancestor = self.focused_is_secure();
        let edit = access(app.states())?;
        edit.sync_invariants();
        Some((secure_ancestor || edit.is_secure(), edit.has_any_selection(), !edit.text.is_empty()))
    }

    /// Inspects `(can_undo, can_redo)` on the live focused editable `TextEdit`.
    /// Returns `None` when no editable field is focused or while uncommitted app-state changes
    /// leave the committed view out of date (avoiding calling a removed field's `on_edit`).
    #[doc(hidden)] pub fn focused_edit_history(&self, app: &mut dyn AppDriver) -> Option<(bool, bool)> {
        if self.focused_edit_state_stale()
            || self.focused_input_disabled()
            || self.focused_input_read_only()
        {
            return None;
        }
        let access = self.focused_input()?.access.clone()?;
        let secure_ancestor = self.focused_is_secure();
        let edit = access(app.states())?;
        edit.sync_invariants();
        if secure_ancestor || edit.is_secure() {
            return Some((false, false));
        }
        let (undo_len, redo_len) = edit.history_len();
        Some((undo_len > 0 || edit.preedit().is_some(), redo_len > 0))
    }

    /// Whether a host responder editing action can run right now without reading the OS clipboard.
    #[doc(hidden)] pub fn can_perform_edit_action_impl(&self, app: &mut dyn AppDriver, action: EditAction) -> bool {
        match action {
            EditAction::Copy => {
                if self.focused_input().is_some() {
                    self.focused_edit_flags(app)
                        .is_some_and(|(secure, has_sel, _)| !secure && has_sel)
                } else {
                    self.has_nonempty_selection()
                }
            }
            EditAction::Cut => {
                !self.focused_input_read_only()
                    && self
                        .focused_edit_flags(app)
                        .is_some_and(|(secure, has_sel, _)| !secure && has_sel)
            }
            EditAction::Paste => self.paste_target().is_some() || self.app_paste_handler().is_some(),
            EditAction::SelectAll => {
                if self.focused_input().is_some() {
                    self.focused_edit_flags(app).is_some_and(|(_, _, non_empty)| non_empty)
                } else {
                    self.can_select_all_text()
                }
            }
            EditAction::Undo => self.focused_edit_history(app).is_some_and(|(u, _)| u),
            EditAction::Redo => self.focused_edit_history(app).is_some_and(|(_, r)| r),
        }
    }

    /// Executes a host responder editing action directly against the focused field or selection,
    /// latching any resulting `copy_request` or `paste_request` immediately so the host can flush
    /// its clipboard client without waiting for the next frame tick.
    #[doc(hidden)] pub fn perform_edit_action_impl(&mut self, app: &mut dyn AppDriver, action: EditAction) -> bool {
        match action {
            EditAction::Copy => {
                if self.focused_input().is_some() {
                    if !self.can_perform_edit_action_impl(app, EditAction::Copy) {
                        return false;
                    }
                    let has_copy_hook = self.focused_input().is_some_and(|i| i.copy.is_some());
                    let mut tx = self.transaction(app);
                    let ok = self.copy_or_cut_focused(app, false, &mut tx);
                    self.latch_focus(&mut tx);
                    self.latch_requests(app, &mut tx);
                    if ok {
                        self.commit.dirty = true;
                        if has_copy_hook {
                            self.commit.note_state_mutated();
                        }
                    }
                    ok
                } else if let Some((text, html)) = self.copy_content(app) {
                    let mut tx = self.transaction(app);
                    tx.copy_text_or_html(text, html);
                    self.latch_requests(app, &mut tx);
                    true
                } else {
                    false
                }
            }
            EditAction::Cut => {
                if !self.can_perform_edit_action_impl(app, EditAction::Cut) {
                    return false;
                }
                let may_run_cb = self.focused_input().is_some_and(|i| {
                    i.copy.is_some() || i.change.is_some() || i.selection_change.is_some()
                });
                let mut tx = self.transaction(app);
                let ok = self.copy_or_cut_focused(app, true, &mut tx);
                self.latch_focus(&mut tx);
                self.latch_requests(app, &mut tx);
                if ok {
                    self.commit.dirty = true;
                    if may_run_cb {
                        self.commit.note_state_mutated();
                    }
                }
                ok
            }
            EditAction::Paste => {
                if let Some(target) = self.paste_target() {
                    self.queue_paste_request(Some(target));
                    true
                } else if self.app_paste_handler().is_some() {
                    self.queue_paste_request(None);
                    true
                } else {
                    false
                }
            }
            EditAction::SelectAll => {
                if self.focused_input().is_some() {
                    if !self.can_perform_edit_action_impl(app, EditAction::SelectAll) {
                        return false;
                    }
                    let ev = KeyEvent {
                        key: Key::Command('a'),
                        mods: Mods { cmd: true, ..Mods::default() },
                    };
                    let may_run_cb = self.focused_input().is_some_and(|i| {
                        i.change.is_some() || i.selection_change.is_some()
                    });
                    let layout = self.focused_layout();
                    let ro = self.focused_input_read_only();
                    let mut tx = self.transaction(app);
                    let key_platform = self.kbd.key_platform;
                    let ok = self.with_focused(
                        app,
                        crate::InputCause::Other,
                        |e| {
                            let view = layout.as_ref().map(TextLayout::view);
                            let flow = view.as_ref().map(|f| crate::text::EditFlowRef(f));
                            if ro {
                                e.key_in_read_only_on(&ev, flow, key_platform)
                            } else {
                                e.key_in_on(&ev, flow, key_platform)
                            }
                        },
                        &mut tx,
                    );
                    self.latch_focus(&mut tx);
                    self.latch_requests(app, &mut tx);
                    if ok {
                        self.commit.dirty = true;
                        if may_run_cb {
                            self.commit.note_state_mutated();
                        }
                    }
                    ok
                } else {
                    let ok = self.select_all_key(app);
                    if ok {
                        self.commit.dirty = true;
                    }
                    ok
                }
            }
            EditAction::Undo | EditAction::Redo => {
                if !self.can_perform_edit_action_impl(app, action) {
                    return false;
                }
                let may_run_cb = self.focused_input().is_some_and(|i| {
                    i.change.is_some() || i.selection_change.is_some()
                });
                let mut tx = self.transaction(app);
                let mut changed = false;
                let cause = if action == EditAction::Undo { crate::InputCause::Undo } else { crate::InputCause::Redo };
                let _ = self.with_focused(
                    app,
                    cause,
                    |e| {
                        let before_hist = e.history_len();
                        let before_preedit = e.preedit().is_some();
                        if action == EditAction::Undo {
                            e.undo();
                        } else {
                            e.redo();
                        }
                        changed = e.history_len() != before_hist
                            || (before_preedit && e.preedit().is_none());
                        crate::edit::EditOutcome::default()
                    },
                    &mut tx,
                );
                self.latch_focus(&mut tx);
                self.latch_requests(app, &mut tx);
                if changed {
                    self.commit.dirty = true;
                    if may_run_cb {
                        self.commit.note_state_mutated();
                    }
                }
                changed
            }
        }
    }
}
