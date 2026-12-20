//! Action-pass application for text selection drops (same-field, cross-field, OS move completion,
//! and external OS text drops into editable `text_input` fields).

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use super::super::click::{SavedEditOverrides, StateOverrideGuard, ViewEditOverrides};
use super::{RuntimeCore, TextDragDrop};
use crate::Tx;
use crate::runtime::AppDriver;

impl RuntimeCore {
    /// Runs an edit closure on `text_input` at `path` with full view-override guards, firing
    /// `on_input_change` and `on_input_selection` and updating caret-follow / blink / primary
    /// selection identically to focused keyboard edits.
    #[inline(never)]
    fn edit_input_at_path(
        &mut self,
        app: &mut dyn AppDriver,
        path: &str,
        f: &dyn Fn(&mut crate::edit::TextEdit) -> bool,
        tx: &mut Tx,
    ) -> bool {
        let Some(i) = self.node_index(path) else {
            return false;
        };
        if self.node_disabled(i) || self.is_node_read_only(i) {
            return false;
        }
        let Some((
            access,
            change,
            selection_change,
            animate_layout,
            single_line,
            secure,
            revealed_override,
            line_home_end_override,
            overrides,
        )) = self.tree.node(i).input.as_deref().map(|inp| {
            (
                inp.access.clone(),
                inp.change.clone(),
                inp.selection_change.clone(),
                inp.animate_layout,
                inp.single_line,
                inp.edit.is_secure() || self.tree.node_is_secure(i),
                inp.revealed_override,
                inp.line_home_end_override,
                ViewEditOverrides::from_input(inp),
            )
        })
        else {
            return false;
        };
        let Some(access) = access else {
            return false;
        };
        let Some((saved_overrides, before_fp, before_sel)) = access(app.states()).map(|edit| {
            edit.set_single_line(single_line);
            if secure && !edit.is_secure() {
                edit.set_secure(true);
            }
            if let Some(rev) = revealed_override {
                edit.set_revealed(rev);
            }
            if let Some(lhe) = line_home_end_override {
                edit.set_line_home_end(lhe);
            }
            let saved = SavedEditOverrides::apply(edit, overrides);
            let before_fp = change.as_ref().map(|_| edit.text_fingerprint());
            (saved, before_fp, edit.caret_stamp())
        }) else {
            return false;
        };
        let field_local = self.is_node_local_only(i);
        let guard = StateOverrideGuard::new(app, &access, saved_overrides);
        let changed = match (guard.access)(guard.app.states()) {
            Some(edit) => f(edit),
            None => false,
        };
        drop(guard);
        if !changed {
            return false;
        }
        tx.commit = tx.commit.snap(!animate_layout);
        self.edit.caret_follow = true;
        self.edit.caret_blink.activity();
        let mut ran_cb = false;
        if let Some(change) = change
            && access(app.states())
                .is_some_and(|e| before_fp != Some(e.text_fingerprint()))
        {
            tx.with_input_cause(crate::InputCause::Drop, |tx| change(app.states(), tx));
            if let Some(edit) = access(app.states()) {
                edit.mark_edited();
            }
            ran_cb = true;
        }
        let after = access(app.states()).map(|e| (e.caret_stamp(), e.has_any_selection()));
        if let Some((after_sel, _has_sel)) = after
            && !before_sel.same_carets(&after_sel)
        {
            if let Some(selection_change) = selection_change {
                if ran_cb {
                    tx.chain_step(|tx| selection_change(app.states(), tx));
                } else {
                    selection_change(app.states(), tx);
                }
            }
            #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
            if !secure && _has_sel {
                self.primary_selection_changed();
            }
        }
        if field_local {
            tx.local_only = true;
        }
        true
    }

    /// Executes a queued [`Action::TextDrag`] drop (same-field move/copy or cross-field
    /// move/copy).
    #[doc(hidden)] pub fn run_text_drag_drop_impl(
        &mut self,
        app: &mut dyn AppDriver,
        drop: TextDragDrop,
        tx: &mut Tx,
    ) -> bool {
        if let Some(plain) = drop.plain_text {
            if plain.is_empty() {
                return false;
            }
            let Some(ti) = self.node_index(&drop.target_path) else {
                return false;
            };
            if !self.can_drop_text_into_input(ti) {
                return false;
            }
            self.set_focus(app, Some(drop.target_path.clone()), false);
            self.finish_ime_before_edit(app, tx);
            let dst = drop.drop_offset;
            return self.edit_input_at_path(
                app,
                &drop.target_path,
                &|target_edit: &mut crate::edit::TextEdit| target_edit.insert_text_at(dst, &plain),
                tx,
            );
        }
        if drop.source_path == drop.target_path {
            if drop.source_read_only {
                return false;
            }
            let Some(i) = self.node_index(&drop.target_path) else {
                return false;
            };
            if self.tree.node_is_secure(i)
                || self.tree.node(i)
                    .input
                    .as_deref()
                    .is_some_and(|inp| inp.edit.is_secure() || !inp.accepts_text_drop)
            {
                return false;
            }
            self.finish_ime_before_edit(app, tx);
            let expected = drop.source_range;
            let dst = drop.drop_offset;
            let copy = drop.copy;
            return self.edit_input_at_path(
                app,
                &drop.target_path,
                &|edit: &mut crate::edit::TextEdit| {
                    if edit.is_secure() || edit.range() != expected {
                        return false;
                    }
                    edit.drag_selection_to(dst, copy)
                },
                tx,
            );
        }

        let Some(si) = self.node_index(&drop.source_path) else {
            return false;
        };
        let Some(ti) = self.node_index(&drop.target_path) else {
            return false;
        };
        if self.tree.node_is_secure(si) || !self.can_drop_text_into_input(ti) {
            return false;
        }
        let src_access = self.tree.node(si)
            .input
            .as_deref()
            .and_then(|inp| inp.access.clone());
        let slice = match src_access {
            Some(access) => match access(app.states()) {
                Some(edit) if !edit.is_secure() && edit.range() == drop.source_range => {
                    edit.extract_drag_slice()
                }
                _ => None,
            },
            None => self.tree.node(si)
                .input
                .as_deref()
                .filter(|inp| !inp.edit.is_secure() && inp.edit.range() == drop.source_range)
                .and_then(|inp| inp.edit.extract_drag_slice()),
        };
        let Some(slice) = slice else {
            return false;
        };

        let dst = drop.drop_offset;
        let require_full = !drop.copy && !drop.source_read_only;
        if require_full && !self.target_can_accept_full_drag_slice(app, ti, dst, &slice) {
            return false;
        }
        self.set_focus(app, Some(drop.target_path.clone()), false);
        self.finish_ime_before_edit(app, tx);
        let inserted = self.edit_input_at_path(
            app,
            &drop.target_path,
            &|target_edit: &mut crate::edit::TextEdit| {
                if require_full && !target_edit.can_insert_full_drag_slice_at(dst, &slice) {
                    return false;
                }
                target_edit.insert_drag_slice_at(dst, &slice).is_some()
            },
            tx,
        );
        if !inserted {
            return false;
        }
        if require_full {
            let expected = drop.source_range;
            self.edit_input_at_path(
                app,
                &drop.source_path,
                &|src_edit: &mut crate::edit::TextEdit| src_edit.delete_drag_source(expected),
                tx,
            );
        }
        true
    }

    /// Whether `text_input` node `ti` can accept the entire `slice` at byte offset `dst` without
    /// length-budget truncation (accounting for view-level `single_line`, `secure`,
    /// `revealed_override`, and `El::max_len` / `El::input_budget`).
    fn target_can_accept_full_drag_slice(
        &self,
        app: &mut dyn AppDriver,
        ti: usize,
        dst: usize,
        slice: &crate::edit::DraggedSlice,
    ) -> bool {
        let Some(inp) = self.tree.node(ti).input.as_deref() else {
            return false;
        };
        let Some(access) = inp.access.clone() else {
            return false;
        };
        let single_line = inp.single_line;
        let secure = inp.edit.is_secure() || self.tree.node_is_secure(ti);
        let revealed_override = inp.revealed_override;
        let budget_override = inp.input_budget;
        access(app.states()).is_some_and(|edit| {
            edit.can_insert_full_drag_slice_with(
                dst,
                slice,
                single_line,
                secure,
                revealed_override,
                budget_override,
            )
        })
    }

    /// Finishes an OS `drag_out` session that started from a text field: deletes the source
    /// selection when the external drop target completed a [`DragOutcome::Moved`].
    #[doc(hidden)] pub fn run_text_drag_os_end_impl(
        &mut self,
        app: &mut dyn AppDriver,
        path: &str,
        outcome: crate::DragOutcome,
        tx: &mut Tx,
    ) -> bool {
        let Some(pending) = self.edit.text_drag.take_os_move(path) else {
            return false;
        };
        if outcome != crate::DragOutcome::Moved {
            return false;
        }
        let Some(si) = self.node_index(path) else {
            return false;
        };
        if self.node_disabled(si) || self.is_node_read_only(si) || self.tree.node_is_secure(si) {
            return false;
        }
        self.edit_input_at_path(
            app,
            path,
            &|edit: &mut crate::edit::TextEdit| {
                if edit.is_secure()
                    || edit.range() != pending.range
                    || edit.selected() != pending.plain
                {
                    return false;
                }
                edit.delete_drag_source(pending.range)
            },
            tx,
        )
    }

    /// Inserts external dropped plain `text` into editable `text_input` node `ji` at window point
    /// `at` (or at the field's current caret when `at` is `None`).
    #[doc(hidden)] pub fn run_external_text_drop_into_input(
        &mut self,
        app: &mut dyn AppDriver,
        ji: usize,
        text: &str,
        at: Option<(f32, f32)>,
        tx: &mut Tx,
    ) -> bool {
        if !self.can_drop_text_into_input(ji) || text.is_empty() {
            return false;
        }
        let path = self.tree.node(ji).path.to_string();
        let drop_byte = at
            .and_then(|(x, y)| self.input_drop_caret_at(ji, x, y).map(|(b, _)| b))
            .or_else(|| {
                self.tree.node(ji)
                    .input
                    .as_deref()
                    .map(|inp| inp.edit.focus)
            })
            .unwrap_or(0);
        self.set_focus(app, Some(path.clone()), false);
        self.finish_ime_before_edit(app, tx);
        self.edit_input_at_path(
            app,
            &path,
            &|edit: &mut crate::edit::TextEdit| edit.insert_text_at(drop_byte, text),
            tx,
        )
    }
}