//! Input method events for an editor the app draws itself (`App::on_ime` while an
//! `El::ime_cursor` caret has the input method and no text field has focus), and
//! per-target soft-keyboard session routing (`KeyboardTarget`, `KeyboardEdit`).

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use super::*;

/// One logical soft-keyboard editing target for one uninterrupted input session.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum KeyboardTarget {
    /// A focused editable `text_input` at `path`, scoped to one focus instance (`focus_gen`)
    /// and invalidated when Rune itself finishes its composition (`composition_gen`).
    Field {
        path: String,
        focus_gen: u64,
        composition_gen: u64,
    },
    /// An app-owned `El::ime_cursor` element at `path` (when no focused editable field owns the
    /// keyboard), invalidated when Rune itself finishes an open composition (`composition_gen`).
    App {
        path: String,
        composition_gen: u64,
    },
}

/// One edit emitted by an active platform soft-keyboard input session.
#[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum KeyboardEdit {
    /// A logical key press (`Key::Text`, `Key::Backspace`, `Key::Enter`, `Key::Tab`, etc.).
    Key(crate::KeyEvent),
    /// An input-method composition, commit, or selection event routed to this target alone.
    Ime(Ime),
    /// The platform input method itself ended composition (`unmarkText`), committing any open
    /// composition on this target without requesting a session reset.
    FinishComposition,
    /// An inline adaptive image glyph (such as an iOS 18.0+ Genmoji) delivered to the focused
    /// field's `El::on_adaptive_glyph` callback. Boxed to keep `KeyboardEdit` and `Action` small.
    ///
    /// When `expected_window` is `Some((offset, len, hash))`, dispatch verifies that the live
    /// `TextEdit::text` slice at `offset..offset + len` still exists on UTF-8 char boundaries with
    /// matching `TextEdit::hash_bytes` (and covers any `replacement_range`) before invoking the
    /// callback, dropping stale offsets if a queued edit or composition commit was rejected or
    /// transformed (for example by `El::max_len`).
    AdaptiveGlyph {
        glyph: Box<crate::AdaptiveGlyph>,
        expected_window: Option<(usize, usize, u64)>,
    },
}

/// What the app's editor was last told the input method shows.
#[derive(Default)]
#[doc(hidden)] pub enum AppComposition {
    #[default]
    Idle,
    Composing(String),
}

/// What stepping [`AppComposition`] asks the runtime to do before delivering the event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum AppImeEffect {
    /// The input method turned off mid-composition: clear the app's drawn preedit before
    /// delivering `Ime::Disabled`, and stop suppressing key releases for that composition.
    ClearPreedit,
}

impl AppComposition {
    /// Whether an app-level composition is open.
    #[doc(hidden)] pub fn composing(&self) -> bool {
        matches!(self, AppComposition::Composing(_))
    }

    /// Current app-level preedit string, if composing.
    #[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn preedit(&self) -> Option<&str> {
        match self {
            AppComposition::Composing(text) => Some(text.as_str()),
            AppComposition::Idle => None,
        }
    }

    /// Steps the composition with what the app is about to hear.
    #[doc(hidden)] pub fn step(&mut self, ev: &Ime) -> crate::machine::Effects<AppImeEffect> {
        match ev {
            Ime::Preedit(s, ..) => {
                self.replace(if s.is_empty() { AppComposition::Idle } else { AppComposition::Composing(s.clone()) });
                crate::machine::Effects::none()
            }
            Ime::Commit(_) => {
                self.replace(AppComposition::Idle);
                crate::machine::Effects::none()
            }
            Ime::Disabled => {
                let was = self.composing();
                self.replace(AppComposition::Idle);
                if was { crate::machine::Effects::one(AppImeEffect::ClearPreedit) } else { crate::machine::Effects::none() }
            }
            Ime::Select(_) | Ime::Enabled => crate::machine::Effects::none(),
        }
    }

    #[doc(hidden)] pub fn take_composing(&mut self) -> Option<String> {
        match self {
            AppComposition::Composing(text) => {
                let out = std::mem::take(text);
                *self = AppComposition::Idle;
                Some(out)
            }
            AppComposition::Idle => None,
        }
    }

    fn replace(&mut self, next: AppComposition) {
        if let AppComposition::Composing(old) = self { crate::el::wipe_string(old); }
        *self = next;
    }
}

impl Drop for AppComposition {
    fn drop(&mut self) {
        if let AppComposition::Composing(old) = self { crate::el::wipe_string(old); }
    }
}

/// An `El::ime_cursor` element's drawn rect, device pixels, as the window's IME area in points.
#[doc(hidden)] pub fn area(r: [f32; 4], s: f32) -> [f32; 4] {
    [r[0] / s, r[1] / s, (r[2] - r[0]) / s, (r[3] - r[1]) / s]
}

fn adaptive_glyph_matches_edit(
    edit: &crate::edit::TextEdit,
    replacement_range: Option<&std::ops::Range<usize>>,
    expected_window: Option<(usize, usize, u64)>,
) -> bool {
    if let Some(range) = replacement_range
        && (edit.is_composing() || edit.text.get(range.clone()).is_none())
    {
        return false;
    }
    if let Some((offset, len, hash)) = expected_window {
        let Some(end) = offset.checked_add(len) else {
            return false;
        };
        let Some(window) = edit.text.get(offset..end) else {
            return false;
        };
        if crate::edit::TextEdit::hash_bytes(window.as_bytes()) != hash {
            return false;
        }
        if let Some(range) = replacement_range
            && (range.start < offset || range.end > end)
        {
            return false;
        }
    }
    true
}

impl RuntimeCore {
    /// Whether the app's own editor currently holds an open composition.
    #[doc(hidden)] pub fn app_ime_composing(&self, app: &dyn AppDriver) -> bool {
        app.has_on_ime() && self.edit.app_ime_composing()
    }

    /// Autofill hint of the currently focused editable text field (if any).
    /// Returns `None` when no editable field is focused, when it is read-only / disabled / hidden /
    /// exiting, or when no [`El::autofill`](crate::El::autofill) hint was set.
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn focused_editable_autofill(&self) -> Option<crate::Autofill> {
        self.focused_editable_input()?;
        self.focused_input()?.autofill
    }

    /// Explicit auto-capitalization override of the currently focused editable text field.
    /// Returns `None` when no editable field is focused, when it is read-only / disabled / hidden /
    /// exiting, or when [`El::autocapitalize`](crate::El::autocapitalize) was not set.
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn focused_editable_autocapitalize(&self) -> Option<crate::Autocapitalize> {
        self.focused_editable_input()?;
        self.focused_input()?.autocapitalize
    }

    /// Explicit autocorrection override of the currently focused editable text field.
    /// Returns `None` when no editable field is focused, when it is read-only / disabled / hidden /
    /// exiting, or when [`El::autocorrect`](crate::El::autocorrect) was not set.
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn focused_editable_autocorrect(&self) -> Option<bool> {
        self.focused_editable_input()?;
        self.focused_input()?.autocorrect
    }

    /// Effective Writing Tools policy of the currently focused editable text field.
    /// Returns `None` when no editable field is focused or when it is read-only / disabled /
    /// hidden / exiting. Always returns [`WritingTools::None`](crate::WritingTools::None) when the
    /// field is secure (including inherited [`El::secure`](crate::El::secure) ancestry) or uses a
    /// non-prose [`InputMode`](crate::InputMode).
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn focused_editable_writing_tools(&self) -> Option<crate::WritingTools> {
        self.focused_editable_input()?;
        if self.focused_ime_is_secure() {
            return Some(crate::WritingTools::None);
        }
        Some(self.focused_input()?.effective_writing_tools())
    }

    /// Whether the currently focused editable text field accepts inline adaptive image glyphs
    /// (registers [`El::on_adaptive_glyph`](crate::El::on_adaptive_glyph) and is not read-only,
    /// disabled, hidden, exiting, or secure directly or via an enclosing
    /// [`El::secure`](crate::El::secure) subtree).
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn focused_editable_accepts_adaptive_glyph(&self) -> bool {
        if self.focused_editable_input().is_none() || self.focused_ime_is_secure() {
            return false;
        }
        self.focused_input()
            .is_some_and(crate::el::InputSpec::accepts_adaptive_glyph)
    }

    /// Whether a plain Return key inserts a newline in the currently focused editable field.
    ///
    /// Matches `rune-edit`'s `Key::Enter` rule: `false` on single-line fields; `true` on
    /// multi-line secure fields; otherwise the view's `El::return_inserts_newline` override or
    /// the app-owned `TextEdit::return_inserts_newline()` flag.
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn focused_editable_return_inserts_newline(&self) -> bool {
        if self.focused_editable_input().is_none() {
            return false;
        }
        self.focused_input().is_some_and(|i| {
            !i.single_line
                && (i.edit.is_secure()
                    || i.return_inserts_newline_override
                        .unwrap_or_else(|| i.edit.return_inserts_newline()))
        })
    }

    /// Explicit virtual-keyboard Enter/Return action hint of the currently focused editable field.
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn focused_editable_enter_key_hint(&self) -> Option<crate::EnterKeyHint> {
        self.focused_editable_input()?;
        self.focused_input()?.enter_key_hint
    }

    /// Physical-pixel bounding box `[left, top, right, bottom]` of the currently focused editable
    /// text field relative to the window origin, for anchoring Android's virtual autofill popup.
    /// Returns `None` when no editable field is focused or layout has empty/non-finite bounds.
    #[cfg_attr(not(any(target_os = "android", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn focused_editable_bounds_px(&self) -> Option<[i32; 4]> {
        let i = self.focused_index()?;
        self.focused_editable_input()?;
        let valid = self.tree.built && self.paint.drawn.len() == self.tree.slot_cap();
        let [x0, y0, x1, y1] = if valid {
            self.drawn_box(i)
        } else {
            self.target_box_in_window(i)
        };
        let scale = if self.env.scale.is_finite() && self.env.scale > 0.0 {
            self.env.scale
        } else {
            1.0
        };
        let left = x0 * scale;
        let top = y0 * scale;
        let right = x1 * scale;
        let bottom = y1 * scale;
        if !(left.is_finite() && top.is_finite() && right.is_finite() && bottom.is_finite()) {
            return None;
        }
        let l = left.round() as i32;
        let t = top.round() as i32;
        let r = right.round() as i32;
        let b = bottom.round() as i32;
        (r > l && b > t).then_some([l, t, r, b])
    }

    /// The current soft-keyboard target, if any:
    /// - the focused editable `text_input` (unless `InputMode::None` suppresses the soft keyboard),
    ///   scoped to its focus generation and Rune-finished composition count;
    /// - otherwise the first live, allowed, non-exiting `El::ime_cursor` node, matching the rule
    ///   painting uses for `ime_area`.
    #[doc(hidden)] pub fn keyboard_target(&self) -> Option<KeyboardTarget> {
        if let Some((mode, _, _)) = self.focused_editable_input() {
            if matches!(mode, crate::InputMode::None) {
                return None;
            }
            let path = self.kbd.focus.path()?.to_owned();
            return Some(KeyboardTarget::Field {
                path,
                focus_gen: self.kbd.focus_gen,
                composition_gen: self.edit.composition_gen,
            });
        }
        let i = self.active_app_ime_cursor()?;
        Some(KeyboardTarget::App {
            path: self.tree.node(i).path.to_string(),
            composition_gen: self.edit.composition_gen,
        })
    }

    /// Node index of the active `El::ime_cursor` when no focused editable field owns the keyboard.
    fn active_app_ime_cursor(&self) -> Option<usize> {
        if self.focused_editable_input().is_some() { return None; }
        self.tree.walk_present().find(|&i| {
            self.tree.node(i).ime_cursor()
                && self.allowed(i)
                && !self.subtree_exiting(i)
                && !is_elided_inline_child_tree(&self.tree, self.geom(), i)
        })
    }

    /// Marks a touch tap on `ti` as a field tap when it hits the active `El::ime_cursor` surface,
    /// so platforms reopen a dismissed soft keyboard without requiring a refocus.
    pub(super) fn note_app_ime_tap(&mut self, ti: usize) {
        if !self.node_disabled(ti)
            && self.active_app_ime_cursor().is_some_and(|c| self.node_holds(ti, c) || self.node_holds(c, ti))
        {
            self.edit.field_tap = true;
        }
    }

    /// Queues one edit from an active platform soft-keyboard session scoped to `target`.
    #[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn queue_keyboard_edit(&mut self, target: KeyboardTarget, edit: KeyboardEdit) {
        self.dismiss_help();
        self.frame.queue.push(Action::KeyboardEdit { target, edit });
    }

    /// Queues notification that the platform soft-keyboard session for `target` closed.
    #[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn queue_keyboard_closed(&mut self, target: KeyboardTarget) {
        self.frame.queue.push(Action::KeyboardClosed(target));
    }

    /// Whether an input method event targets `App::on_ime` rather than a focused text field.
    #[doc(hidden)] pub fn ime_targets_app(&self, app: &dyn AppDriver, ev: &Ime) -> bool {
        self.app_ime_composing(app)
            || matches!(ev, Ime::Enabled | Ime::Disabled)
            || self.focused_input().is_none()
    }

    /// Whether `action` targets `App::on_ime` rather than a focused text field.
    #[doc(hidden)] pub fn action_targets_app_ime(
        &self,
        app: &dyn AppDriver,
        action: &Action,
    ) -> bool {
        match action {
            Action::Ime(ev) => self.ime_targets_app(app, ev),
            Action::FinishIme { .. } => self.app_ime_composing(app),
            Action::KeyboardEdit {
                target: KeyboardTarget::App { .. },
                edit: KeyboardEdit::Ime(_) | KeyboardEdit::FinishComposition,
            }
            | Action::KeyboardClosed(KeyboardTarget::App { .. }) => true,
            _ => false,
        }
    }

    /// An input method event goes to the focused text field, else to `App::on_ime`. A
    /// composition the app has open ends there even after a field took focus, and the input
    /// method turning on or off is only the app's to hear.
    #[doc(hidden)] pub fn run_ime_impl(&mut self, app: &mut dyn AppDriver, ev: Ime, one: &mut Tx) -> bool {
        let app_target = self.ime_targets_app(app, &ev);
        self.run_ime_for(app, app_target, None, ev, one)
    }

    /// Routes an input method event directly to either the focused text field (`!app_target`) or
    /// `App::on_ime` (`app_target`), without letting an unrelated open app composition hijack a
    /// field-targeted edit.
    #[doc(hidden)] pub fn run_ime_for(
        &mut self,
        app: &mut dyn AppDriver,
        app_target: bool,
        app_path: Option<&str>,
        ev: Ime,
        one: &mut Tx,
    ) -> bool {
        self.edit.pending_period_space = None;
        if !app_target && self.focused_input_read_only() {
            return false;
        }
        let composing = if app_target {
            self.app_ime_composing(app)
        } else {
            self.focused_input().is_some_and(|i| i.edit.is_composing())
        };
        // Generic `Runtime::ime` never interprets `Preedit("", Some((0, 0)))` as an X11 Start
        // marker; only the explicit X11 host event path arms `ime_empty_preedit`.
        if matches!(&ev, Ime::Preedit(..) | Ime::Commit(_) | Ime::Disabled) {
            self.edit.ime_empty_preedit = false;
        }
        // An empty preedit or commit while the focused field has no open composition changes
        // nothing (`TextEdit::commit_composed` returns early on an empty string). Routing it
        // through `with_focused` would clear the last input click (breaking a double-click) and
        // set `caret_follow` (pulling a scrolled viewport back to the caret, as with Wayland's
        // empty preedit replies to cursor-area updates).
        if !app_target && !composing && matches!(&ev, Ime::Preedit(s, ..) | Ime::Commit(s) if s.is_empty()) {
            return false;
        }
        let active = !matches!(ev, Ime::Enabled | Ime::Disabled)
            && (composing || matches!(&ev, Ime::Preedit(s, ..) | Ime::Commit(s) if !s.is_empty()));
        if active { self.cancel_pending_keymap(); }
        let ran = if app_target {
            let r = self.app_ime_event(app, &ev, one);
            if self.edit.app_ime_composing() {
                if let Some(p) = app_path {
                    self.edit.app_ime_owner = Some(p.to_owned());
                }
            } else {
                self.edit.app_ime_owner = None;
            }
            r
        } else {
            self.with_focused(app, crate::InputCause::ImeCommit, |e| e.ime(&ev), one)
        };
        // The key that confirmed or cancelled a composition comes back up unheard.
        if ran && active { self.kbd.ime_took_key(); }
        ran
    }

    /// Executes `Action::KeyboardEdit`, dropping it unless `target` is still current.
    #[doc(hidden)] pub fn run_keyboard_edit_impl(
        &mut self,
        app: &mut dyn AppDriver,
        target: KeyboardTarget,
        edit: KeyboardEdit,
        one: &mut Tx,
    ) -> bool {
        if self.keyboard_target().as_ref() != Some(&target) {
            return false;
        }
        match edit {
            KeyboardEdit::Key(ev) => {
                if matches!(ev.key, crate::Key::Media(_)) && !self.kbd.media_keys {
                    return false;
                }
                if !matches!(ev.key, crate::Key::Modifier { .. }) {
                    self.note_key_down(app, None, Some(&ev.key), false);
                }
                let outcome = self.route_key(app, &ev, false, one);
                self.kbd.note_key_consumed(outcome.consumed());
                outcome.commits()
            }
            KeyboardEdit::Ime(mut ev) => match target {
                KeyboardTarget::Field { .. } => {
                    if self.has_secure_focus() {
                        return match &mut ev {
                            Ime::Commit(text) if !text.is_empty() => {
                                let text = std::mem::take(text);
                                let ev = crate::KeyEvent {
                                    key: crate::Key::Text(text),
                                    mods: crate::Mods::default(),
                                };
                                self.note_key_down(app, None, Some(&ev.key), false);
                                let outcome = self.route_key_with_cause(
                                    app,
                                    &ev,
                                    false,
                                    crate::InputCause::ImeCommit,
                                    one,
                                );
                                self.kbd.note_key_consumed(outcome.consumed());
                                outcome.commits()
                            }
                            _ => false,
                        };
                    }
                    self.run_ime_for(app, false, None, ev, one)
                }
                KeyboardTarget::App { path, .. } => {
                    self.run_ime_for(app, true, Some(path.as_str()), ev, one)
                }
            },
            KeyboardEdit::FinishComposition => match target {
                KeyboardTarget::Field { .. } => {
                    if self.has_secure_focus() {
                        return false;
                    }
                    self.finish_field_composition_inner(app, one, false)
                }
                KeyboardTarget::App { path, .. } => {
                    if self.app_ime_composing(app)
                        && self.edit.app_ime_owner.as_deref().is_none_or(|o| o == path)
                    {
                        let Some(text) = self.edit.take_app_ime_composing() else { return false };
                        self.edit.app_ime_owner = None;
                        return self.app_ime_event(app, &Ime::Commit(text), one);
                    }
                    false
                }
            },
            KeyboardEdit::AdaptiveGlyph {
                glyph,
                expected_window,
            } => match target {
                KeyboardTarget::Field { .. } => {
                    if self.focused_input_read_only()
                        || self.focused_ime_is_secure()
                        || glyph.image_bytes.is_empty()
                        || glyph.image_bytes.len() > crate::AdaptiveGlyph::MAX_IMAGE_BYTES
                    {
                        return false;
                    }
                    let Some((hook, access)) = self
                        .focused_input()
                        .filter(|i| i.accepts_adaptive_glyph())
                        .and_then(|i| i.adaptive_glyph.clone().zip(i.access.clone()))
                    else {
                        return false;
                    };
                    if access(app.states()).is_none_or(|edit| {
                        edit.is_secure()
                            || !adaptive_glyph_matches_edit(
                                edit,
                                glyph.replacement_range.as_ref(),
                                expected_window,
                            )
                    }) {
                        return false;
                    }
                    self.edit.pending_period_space = None;
                    let payload = *glyph;
                    let mut delivered = false;
                    let _ = self.with_focused_state(
                        app,
                        crate::InputCause::ImeCommit,
                        |mut state, access, tx| {
                            if access(state.reborrow()).is_none_or(|e| e.is_secure()) {
                                return EditOutcome::default();
                            }
                            hook(state, payload, tx);
                            delivered = true;
                            EditOutcome::default()
                        },
                        one,
                    );
                    delivered
                }
                KeyboardTarget::App { .. } => false,
            },
        }
    }

    /// Executes `Action::KeyboardClosed`: commits an open composition only if `target` is still
    /// current, and for a current `App` target also delivers `Ime::Disabled` to `App::on_ime`
    /// even when idle. If an `App` target lost its `El::ime_cursor` caret while composing, drops
    /// its abandoned preedit without writing it into the next editor.
    #[doc(hidden)] pub fn run_keyboard_closed_impl(
        &mut self,
        app: &mut dyn AppDriver,
        target: KeyboardTarget,
        one: &mut Tx,
    ) -> bool {
        if self.keyboard_target().as_ref() == Some(&target) {
            return match target {
                KeyboardTarget::Field { .. } => {
                    if self.has_secure_focus() {
                        return false;
                    }
                    self.finish_field_composition_inner(app, one, false)
                }
                KeyboardTarget::App { path, .. } => {
                    if !app.has_on_ime() {
                        return false;
                    }
                    let mut live = None;
                    let mut local = None;
                    let mut retained = None;
                    let mut ran = false;
                    if self.app_ime_composing(app)
                        && self.edit.app_ime_owner.as_deref().is_none_or(|o| o == path)
                        && let Some(text) = self.edit.take_app_ime_composing()
                    {
                        self.edit.app_ime_owner = None;
                        let mut commit_tx = self.transaction(app);
                        let took = self.app_ime_event(app, &Ime::Commit(text), &mut commit_tx);
                        crate::runtime::fold_live(&mut live, took, &commit_tx);
                        crate::runtime::fold_local(&mut local, took, &commit_tx);
                        crate::runtime::motion::live_check::fold_retained(&mut retained, took, &commit_tx);
                        if took && commit_tx.live_only {
                            commit_tx.strip_live_only_motion();
                        }
                        merge(one, commit_tx);
                        ran |= took;
                    }
                    let mut disabled_tx = self.transaction(app);
                    let took = self.app_ime_event(app, &Ime::Disabled, &mut disabled_tx);
                    crate::runtime::fold_live(&mut live, took, &disabled_tx);
                    crate::runtime::fold_local(&mut local, took, &disabled_tx);
                    crate::runtime::motion::live_check::fold_retained(&mut retained, took, &disabled_tx);
                    if took && disabled_tx.live_only {
                        disabled_tx.strip_live_only_motion();
                    }
                    merge(one, disabled_tx);
                    ran |= took;
                    one.live_only = ran && live == Some(true);
                    one.local_only = ran && !one.live_only && local == Some(true);
                    if ran && !one.live_only && retained == Some(true) {
                        one.cold_mut().retained_only = true;
                    } else {
                        let _ = one.take_cold(|cold| &mut cold.retained_only);
                    }
                    ran
                }
            };
        }
        if let KeyboardTarget::App { path, .. } = target
            && self.app_ime_composing(app)
            && self.edit.app_ime_owner.as_deref() == Some(path.as_str())
        {
            self.edit.app_ime_owner = None;
            return self.app_ime_event(app, &Ime::Preedit(String::new(), None, Vec::new()), one);
        }
        false
    }

    /// `Runtime::finish_composition`: the focused field's composition becomes its text, or the
    /// app's editor hears its last preedit committed. When `reset_ime` is false (the input method
    /// itself ended its composition), `ime_reset` is left clear so the host does not restart it.
    /// Records that a mouse press occurred so host IME sync clears any pending dead key
    /// (for example Linux XKB `Key::Dead` compose state) even when focus stays on the same field.
    #[doc(hidden)] pub fn note_press_dead_key_reset(&mut self) {
        self.edit.dead_key_reset = true;
    }

    pub(crate) fn queued_ime_composition_state(&self, mut visible: bool, mut empty_start: bool) -> (bool, bool) {
        for action in self.frame.queue.iter() {
            match action {
                Action::Ime(ev) | Action::KeyboardEdit { edit: KeyboardEdit::Ime(ev), .. } => match ev {
                    Ime::Preedit(s, ..) => {
                        visible = !s.is_empty();
                        empty_start = false;
                    }
                    Ime::Commit(_) | Ime::Disabled => {
                        visible = false;
                        empty_start = false;
                    }
                    Ime::Enabled | Ime::Select(_) => {}
                },
                Action::FinishIme { .. }
                | Action::KeyboardEdit { edit: KeyboardEdit::FinishComposition, .. }
                | Action::KeyboardClosed(_) => {
                    visible = false;
                    empty_start = false;
                }
                _ => {}
            }
        }
        (visible, empty_start)
    }

    /// Whether a visible (non-empty) IME preedit is currently open in `App::on_ime` or the
    /// focused `text_input` after accounting for queued IME actions in this turn.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn has_visible_or_queued_ime_composition(&self) -> bool {
        let visible = self.edit.app_ime_composing()
            || self.focused_input().is_some_and(|i| i.edit.is_composing()) || self.shared_popup_ime_composing();
        self.queued_ime_composition_state(visible, self.edit.ime_empty_preedit).0
    }

    /// Whether an IME composition (including an empty-preedit `Start` session before the first
    /// non-empty update) is currently open in `App::on_ime` or the focused `text_input` after
    /// accounting for any IME actions already queued ahead of this event in the same turn.
    #[doc(hidden)] pub fn has_active_or_queued_ime_composition(&self) -> bool {
        let visible = self.edit.app_ime_composing()
            || self.focused_input().is_some_and(|i| i.edit.is_composing()) || self.shared_popup_ime_composing();
        let (visible, empty_start) =
            self.queued_ime_composition_state(visible, self.edit.ime_empty_preedit);
        visible || empty_start
    }

    /// Like [`Self::has_active_or_queued_ime_composition`], also checking bound `text_input`
    /// fields via `app` state accessors so pre-commit edits to a bound `TextEdit` are observed.
    #[doc(hidden)] pub fn has_active_or_queued_ime_composition_for(&mut self, app: &mut dyn AppDriver) -> bool {
        let visible = self.app_ime_composing(app) || self.composing(app) || self.shared_popup_ime_composing();
        let (visible, empty_start) =
            self.queued_ime_composition_state(visible, self.edit.ime_empty_preedit);
        visible || empty_start
    }

    /// Records a pointer press for host dead-key reset and, when an `App::on_ime` or focused
    /// `text_input` composition is active (or queued ahead of this press), queues
    /// `Action::FinishIme { reset_ime: true }` ahead of the press's own actions.
    #[doc(hidden)] pub fn queue_press_finish_ime(&mut self) {
        self.note_press_dead_key_reset();
        if self.has_active_or_queued_ime_composition() {
            self.frame.queue.push(Action::FinishIme { reset_ime: true });
        }
    }

    #[doc(hidden)] pub fn finish_ime_impl(&mut self, app: &mut dyn AppDriver, one: &mut Tx, reset_ime: bool) -> bool {
        self.edit.pending_period_space = None;
        let had_empty = std::mem::take(&mut self.edit.ime_empty_preedit);
        if self.app_ime_composing(app) {
            let Some(text) = self.edit.take_app_ime_composing() else { return false };
            self.edit.app_ime_owner = None;
            self.kbd.clear_ime_key_up();
            if reset_ime {
                self.edit.ime_reset = true;
                self.edit.composition_gen = self.edit.composition_gen.wrapping_add(1);
            }
            return self.app_ime_event(app, &Ime::Commit(text), one);
        }
        if self.finish_field_composition_inner(app, one, reset_ime) {
            return true;
        }
        if had_empty {
            self.kbd.clear_ime_key_up();
            if reset_ime {
                self.edit.ime_reset = true;
                self.edit.composition_gen = self.edit.composition_gen.wrapping_add(1);
            }
            return true;
        }
        false
    }

    /// The focused field's composition becomes its text, its change handler hearing it, before
    /// focus or the caret moves away from it.
    #[doc(hidden)] pub fn finish_field_composition(&mut self, app: &mut dyn AppDriver, one: &mut Tx) -> bool {
        self.finish_field_composition_inner(app, one, true)
    }

    fn finish_field_composition_inner(&mut self, app: &mut dyn AppDriver, one: &mut Tx, reset_ime: bool) -> bool {
        self.edit.pending_period_space = None;
        if self.focused_input_read_only() || !self.focused_input().is_some_and(|i| i.access.is_some()) || !self.composing(app) { return false; }
        let mut finished = false;
        self.with_focused(app, crate::InputCause::ImeCommit, |e| { finished = e.finish_composition(); EditOutcome::default() }, one);
        if finished {
            self.edit.ime_empty_preedit = false;
            self.kbd.clear_ime_key_up();
            if reset_ime {
                self.edit.ime_reset = true;
                self.edit.composition_gen = self.edit.composition_gen.wrapping_add(1);
            }
        }
        finished
    }

    /// Finishes any open IME composition before a press or drag edits a text field, on its own
    /// `Tx` so an `App::on_ime` `Tx::live_only` request cannot leak onto the surrounding action.
    #[doc(hidden)] pub fn finish_ime_before_edit(&mut self, app: &mut dyn AppDriver, one: &mut Tx) {
        let mut ime_tx = self.transaction(app);
        let finished = self.finish_ime(app, &mut ime_tx, true);
        if finished && std::mem::take(&mut ime_tx.live_only) {
            ime_tx.strip_live_only_motion();
        }
        merge(one, ime_tx);
    }

    fn app_ime_event(&mut self, app: &mut dyn AppDriver, ev: &Ime, one: &mut Tx) -> bool {
        if !app.has_on_ime() { return false; }
        let mut live = None;
        let mut local = None;
        let mut retained = None;
        let mut cleared = false;
        for effect in self.edit.step_app_ime(ev) {
            match effect {
                AppImeEffect::ClearPreedit => {
                    self.kbd.clear_ime_key_up();
                    let mut clear_tx = self.transaction(app);
                    let took = app.on_ime(&Ime::Preedit(String::new(), None, Vec::new()), &mut clear_tx);
                    crate::runtime::fold_live(&mut live, took, &clear_tx);
                    crate::runtime::fold_local(&mut local, took, &clear_tx);
                    crate::runtime::motion::live_check::fold_retained(&mut retained, took, &clear_tx);
                    if took && clear_tx.live_only {
                        clear_tx.strip_live_only_motion();
                    }
                    merge(one, clear_tx);
                    cleared |= took;
                }
            }
        }
        if !self.edit.app_ime_composing() {
            self.edit.app_ime_owner = None;
        }
        let mut ev_tx = self.transaction(app);
        let took = app.on_ime(ev, &mut ev_tx);
        crate::runtime::fold_live(&mut live, took, &ev_tx);
        crate::runtime::fold_local(&mut local, took, &ev_tx);
        crate::runtime::motion::live_check::fold_retained(&mut retained, took, &ev_tx);
        if took && ev_tx.live_only {
            ev_tx.strip_live_only_motion();
        }
        merge(one, ev_tx);
        let ran = cleared | took;
        one.live_only = ran && live == Some(true);
        one.local_only = ran && !one.live_only && local == Some(true);
        if ran && !one.live_only && retained == Some(true) {
            one.cold_mut().retained_only = true;
        } else {
            let _ = one.take_cold(|cold| &mut cold.retained_only);
        }
        ran
    }
}
