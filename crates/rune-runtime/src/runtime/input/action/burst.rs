//! Single-borrow exclusive execution of contiguous coalesced plain-text edit bursts.
//!
//! Because `TextEdit::text` is a public `String` and `El::on_edit` is an arbitrary
//! `Fn(&mut S) -> &mut TextEdit`, invoking `on_edit` between queued keys would relinquish exclusive
//! ownership and permit same-length in-place mutations outside the spliced range that cannot be
//! detected in sub-linear time. On `El::coalesce_edits(true)` fields without `on_change` or
//! `on_selection_change`, this helper therefore invokes `on_edit` once and holds its
//! `&mut TextEdit` borrow continuously across the entire contiguous burst of plain `Key::Text` and
//! non-empty `Ime::Commit` events inside one `begin_edit_burst` / `finish_edit_burst` pair.

#![forbid(unsafe_code)]

use std::collections::VecDeque;

use crate::time::Instant;

use super::*;

struct BurstEditGuard<'a> {
    edit: &'a mut crate::edit::TextEdit,
    saved: crate::runtime::selection::click::SavedEditOverrides,
    token: Option<std::num::NonZeroU64>,
}

impl Drop for BurstEditGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            crate::edit::TextEdit::cancel_edit_burst(token);
        }
        self.saved.restore(self.edit);
    }
}

struct BurstEntry {
    action: Action,
    at: Option<Instant>,
    input: bool,
    space_suppressed: bool,
    mods_snapshot: Option<ModifiersSnapshot>,
}

fn is_plain_burst_key(ev: &KeyEvent, key_platform: crate::KeyPlatform) -> bool {
    is_plain_text_key(ev, false)
        && !focus::navigates(ev)
        && ev.control_binding_on(key_platform).is_none()
        && ev.edit_command_on(key_platform).is_none()
        && !ev.is_command_chord_on(key_platform)
        && !ev.is_window_menu_chord_on(key_platform)
}

fn action_burst_kind(
    action: &Action,
    ext_mod: bool,
    key_platform: crate::KeyPlatform,
    token: DeferredTextEdit,
) -> Option<TextActionKind> {
    if ext_mod {
        return None;
    }
    match action {
        Action::Key {
            ev,
            repeat: false,
            stage: false,
            ..
        } if token.allows(TextActionKind::TextKey) && is_plain_burst_key(ev, key_platform) => {
            Some(TextActionKind::TextKey)
        }
        Action::Ime(crate::Ime::Commit(s))
            if token.allows(TextActionKind::ImeCommit)
                && !s.is_empty()
                && !s.contains(['\r', '\n']) =>
        {
            Some(TextActionKind::ImeCommit)
        }
        _ => None,
    }
}

fn push_entries_front(
    entries: Vec<BurstEntry>,
    from: usize,
    pending: &mut VecDeque<queue::Queued>,
) {
    for entry in entries.into_iter().skip(from).rev() {
        pending.push_front(queue::Queued {
            action: entry.action,
            at: entry.at,
            input: entry.input,
            space_suppressed: entry.space_suppressed,
            press_activation: None,
            a11y_fence: None,
            mods_snapshot: entry.mods_snapshot,
        });
    }
}

/// Outcome of [`RuntimeCore::try_run_exclusive_text_edit_burst`].
struct BurstRun {
    applied: usize,
    any_key: bool,
    last_kind: TextActionKind,
    last_out: crate::edit::EditOutcome,
    after_composing: bool,
    after_has_sel: bool,
    sel_changed: bool,
    pending_period: Option<keys::smart_period::PendingPeriodSpace>,
}

impl RuntimeCore {
    /// Runs `first` together with all immediately following eligible plain-text `Key::Text` and
    /// `Ime::Commit` actions under one exclusive `&mut TextEdit` borrow when at least two eligible
    /// actions are queued. Returns `Err(first)` without mutating `pending` or `self` when the
    /// burst preconditions do not hold or when only a single action is queued.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_run_exclusive_text_edit_burst(
        &mut self,
        app: &mut dyn AppDriver,
        first: Action,
        first_at: Option<Instant>,
        first_input: bool,
        first_space_suppressed: bool,
        first_mods: Option<ModifiersSnapshot>,
        first_ext_mod: bool,
        pending: &mut VecDeque<queue::Queued>,
        tx: &mut Tx,
        input_out: &mut bool,
    ) -> Result<(ActionResult, TextActionKind), Action> {
        let key_platform = self.kbd.key_platform;
        if pending.is_empty()
            || app.playground().is_some()
            || self.tracing()
            || self.has_secure_focus()
            || self.edit.key_cause_override.is_some()
        {
            return Err(first);
        }
        let Some(token) = self.deferred_text_edit_token(app) else {
            return Err(first);
        };
        let Some(first_kind) = action_burst_kind(&first, first_ext_mod, key_platform, token) else {
            return Err(first);
        };
        let default_ext = self.kbd.key_modifier_state;
        let next_matches = |q: &queue::Queued| {
            let ext = q
                .mods_snapshot
                .map_or(default_ext, |s| s.key_modifier_state);
            q.a11y_fence.is_none()
                && q.press_activation.is_none()
                && !self
                    .edit
                    .paste_queue
                    .should_buffer(&q.action, key_platform, ext)
                && action_burst_kind(
                    &q.action,
                    ext.hyper() || ext.xkb_meta(),
                    key_platform,
                    token,
                )
                .is_some()
        };
        if !pending.front().is_some_and(&next_matches) {
            return Err(first);
        }
        let Some((
            access,
            animate_layout,
            single_line,
            revealed_override,
            line_home_end_override,
            overrides,
        )) = self.focused_input().and_then(|i| {
            if i.change.is_some()
                || i.selection_change.is_some()
                || i.edit.is_secure()
                || i.edit.is_composing()
            {
                return None;
            }
            Some((
                i.access.clone()?,
                i.animate_layout,
                i.single_line,
                i.revealed_override,
                i.line_home_end_override,
                crate::runtime::selection::click::ViewEditOverrides::from_input(i),
            ))
        })
        else {
            return Err(first);
        };
        let mut entries = Vec::with_capacity(pending.len().min(32) + 1);
        entries.push(BurstEntry {
            action: first,
            at: first_at,
            input: first_input,
            space_suppressed: first_space_suppressed,
            mods_snapshot: first_mods,
        });
        while pending.front().is_some_and(&next_matches) {
            let q = pending.pop_front().expect("checked front");
            entries.push(BurstEntry {
                action: q.action,
                at: q.at,
                input: q.input,
                space_suppressed: q.space_suppressed,
                mods_snapshot: q.mods_snapshot,
            });
        }
        let layout = self.focused_layout();
        let wall_start = self.wall_start;
        let fallback_clock = self.now_clock();
        let initial_period = self.edit.pending_period_space.take();
        let panic_enabled = self.panic_recovery_enabled();
        let panic_el = panic_enabled.then(|| self.kbd.focus.owned()).flatten();
        let _panic_loc = panic_enabled.then(|| {
            panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled())
        });
        let run_body = || -> Option<BurstRun> {
            let edit = access(app.states())?;
            if edit.is_secure() || edit.is_composing() || edit.has_extra_carets() {
                return None;
            }
            edit.set_single_line(single_line);
            if let Some(rev) = revealed_override {
                edit.set_revealed(rev);
            }
            if let Some(lhe) = line_home_end_override {
                edit.set_line_home_end(lhe);
            }
            let before_sel = edit.caret_stamp();
            let saved =
                crate::runtime::selection::click::SavedEditOverrides::apply(edit, overrides);
            let token = edit.begin_edit_burst();
            let mut guard = BurstEditGuard { edit, saved, token };
            guard.token?;
            let view = layout.as_ref().map(TextLayout::view);
            let mut pending_period = initial_period;
            let mut applied = 0usize;
            let mut any_key = false;
            let mut last_kind = first_kind;
            let mut last_out = crate::edit::EditOutcome::default();
            for entry in &entries {
                let _input = crate::input::time::scope(entry.at);
                let out = match &entry.action {
                    Action::Key { ev, ime_commit, .. } => {
                        let cause = if *ime_commit {
                            crate::InputCause::ImeCommit
                        } else {
                            crate::InputCause::Typed
                        };
                        let plain_space = cause == crate::InputCause::Typed
                            && keys::smart_period::is_plain_space_key(ev, false, false);
                        let now = match (wall_start, entry.at) {
                            (Some(start), Some(at)) => {
                                at.saturating_duration_since(start).as_secs_f64()
                            }
                            _ => fallback_clock,
                        };
                        let flow = view.as_ref().map(|f| crate::text::EditFlowRef(f));
                        any_key = true;
                        last_kind = TextActionKind::TextKey;
                        keys::smart_period::apply_focused_key_with_smart_period(
                            guard.edit,
                            ev,
                            flow,
                            key_platform,
                            false,
                            plain_space,
                            now,
                            &mut pending_period,
                        )
                    }
                    Action::Ime(ev) => {
                        pending_period = None;
                        last_kind = TextActionKind::ImeCommit;
                        guard.edit.ime(ev)
                    }
                    _ => break,
                };
                applied += 1;
                last_out = out;
                if last_out.blur
                    || last_out.submit
                    || last_out.copy.is_some()
                    || guard.edit.is_composing()
                    || guard.edit.is_secure()
                {
                    break;
                }
            }
            if let Some(tok) = guard.token.take() {
                guard.edit.finish_edit_burst(tok);
            }
            let after_sel = guard.edit.caret_stamp();
            let after_has_sel = guard.edit.has_any_selection();
            let after_composing = guard.edit.is_composing();
            drop(guard);
            Some(BurstRun {
                applied,
                any_key,
                last_kind,
                last_out,
                after_composing,
                after_has_sel,
                sel_changed: !before_sel.same_carets(&after_sel),
                pending_period,
            })
        };
        let caught = if panic_enabled {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_body))
        } else {
            Ok(run_body())
        };
        let run = match caught {
            Ok(Some(run)) if run.applied > 0 => run,
            Ok(_) => {
                self.edit.pending_period_space = initial_period;
                let mut iter = entries.into_iter();
                let first_entry = iter.next().expect("non-empty entries");
                for entry in iter.rev() {
                    pending.push_front(queue::Queued {
                        action: entry.action,
                        at: entry.at,
                        input: entry.input,
                        space_suppressed: entry.space_suppressed,
                        press_activation: None,
                        a11y_fence: None,
                        mods_snapshot: entry.mods_snapshot,
                    });
                }
                return Err(first_entry.action);
            }
            Err(payload) => {
                self.edit.pending_period_space = None;
                push_entries_front(entries, 1, pending);
                self.handle_caught_panic_in(
                    app,
                    panic_recovery::PanicPhase::Handler,
                    panic_el.as_deref(),
                    payload,
                );
                return Ok((
                    ActionResult {
                        ran: true,
                        shared: true,
                        retained_only: false,
                        pure_focused_edit: false,
                    },
                    first_kind,
                ));
            }
        };
        self.edit.pending_period_space = run.pending_period;
        self.edit.input_click.clear_last();
        self.edit.caret_follow = true;
        self.edit.caret_blink.activity();
        let mut any_input = false;
        for entry in &entries[..run.applied] {
            any_input |= entry.input;
            match &entry.action {
                Action::Key { ev, .. } => {
                    crate::marks::input_handled(true);
                    self.kbd.focus_owed = None;
                    self.kbd.pending_virtual_focus = None;
                    self.kbd.disarm_direction_chord();
                    let _ = self.kbd.held_gate(None, Some(&ev.key), false);
                    // Burst entry rejects composing edits and the loop breaks once any event starts
                    // composition, so every applied key began non-composing.
                    self.note_key_down_with_composing(false, None, Some(&ev.key), false);
                    self.kbd.note_key_consumed(true);
                }
                Action::Ime(_) => {
                    self.edit.ime_empty_preedit = false;
                    self.cancel_pending_keymap();
                    self.kbd.ime_took_key();
                }
                _ => {}
            }
        }
        *input_out |= any_input;
        push_entries_front(entries, run.applied, pending);
        let field_local = self.focused_input_local_only();
        tx.commit = tx.commit.snap(!animate_layout);
        if run.any_key {
            tx.by_keys = true;
            tx.key_repeat = false;
        }
        if field_local {
            tx.local_only = true;
        }
        #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
        if run.sel_changed && run.after_has_sel {
            self.primary_selection_changed();
        }
        #[cfg(not(any(target_os = "linux", any(test, feature = "test-helpers"))))]
        let _ = (run.sel_changed, run.after_has_sel);
        if run.any_key {
            self.refresh_tx_focus(tx);
        }
        let had_copy = run.last_out.copy.is_some();
        if let Some(c) = run.last_out.copy {
            tx.copy(c);
        }
        if run.last_out.blur {
            if self.kbd.preserve_host_focus {
                let _ = self.exit_host_focus(app, crate::FocusExit::Escape, tx);
            } else {
                self.set_focus(app, None, self.kbd.focus.keyboard());
            }
        }
        let pure_focused_edit = !run.last_out.blur
            && !run.last_out.submit
            && !had_copy
            && !run.after_composing
            && !self.commit.dirty
            && tx.is_clean_for_text_coalesce();
        Ok((
            ActionResult {
                ran: true,
                shared: !field_local,
                retained_only: false,
                pure_focused_edit,
            },
            run.last_kind,
        ))
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn run_with_burst_guard_for_test<R>(
    edit: &mut crate::edit::TextEdit,
    return_inserts_newline: bool,
    byte_order: bool,
    f: impl FnOnce(&mut crate::edit::TextEdit) -> R,
) -> R {
    let overrides = crate::runtime::selection::click::ViewEditOverrides {
        return_inserts_newline: Some(return_inserts_newline),
        byte_order: Some(byte_order),
        ..Default::default()
    };
    let saved = crate::runtime::selection::click::SavedEditOverrides::apply(edit, overrides);
    let token = edit.begin_edit_burst();
    let mut guard = BurstEditGuard { edit, saved, token };
    f(guard.edit)
}
