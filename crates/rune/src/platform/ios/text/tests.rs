//! Host-runnable tests for `platform::ios::text` (`doc`, `traits`, `session`) and end-to-end
//! typing, composition, autocorrection, dictation, passwords, `El::ime_cursor`, and focus/target
//! race guards through a real `Runtime`.

use crate::edit::{Ime, ImeText, TextEdit};
use crate::runtime::{KeyboardEdit, KeyboardTarget};
use crate::{
    App, AppSpec, Cx, El, Env, ImePurpose, InputMode, Key, KeyEvent, Runtime, TextStyle,
    TouchPhase, Tx, col, el, text_input,
};

use super::doc::{DocKind, TextDoc, byte_to_utf16, utf16_len, utf16_to_byte_ceil, utf16_to_byte_floor};
use super::session::{SessionEffect, SessionId, SessionManager, sample_runtime};
use super::traits::{
    TextTraits, UI_KEYBOARD_TYPE_DECIMAL_PAD, UI_KEYBOARD_TYPE_DEFAULT,
    UI_KEYBOARD_TYPE_EMAIL_ADDRESS, UI_KEYBOARD_TYPE_NUMBER_PAD, UI_KEYBOARD_TYPE_PHONE_PAD,
    UI_KEYBOARD_TYPE_URL, UI_RETURN_KEY_DEFAULT, UI_RETURN_KEY_DONE, UI_RETURN_KEY_GO,
    UI_RETURN_KEY_SEARCH, UI_RETURN_KEY_SEND, UI_TEXT_AUTOCAPITALIZATION_NONE,
    UI_TEXT_AUTOCAPITALIZATION_SENTENCES, UI_TEXT_AUTOCORRECTION_DEFAULT,
    UI_TEXT_AUTOCORRECTION_NO,
};

fn plain_doc(text: &str, sel: std::ops::Range<usize>, single_line: bool) -> TextDoc {
    let ime = ImeText {
        text: text.to_owned(),
        start: 0,
        selection: sel,
    };
    TextDoc::new(DocKind::PlainField, single_line, !single_line, Some(&ime), None, false)
}

// ── UTF-16 conversion & TextDoc unit tests ──────────────────────────────────────────────────

#[test]
fn utf16_conversions_handle_ascii_cjk_and_surrogate_pairs() {
    let s = "a日😀b";
    // 'a' = 1 u16 (1 byte), '日' = 1 u16 (3 bytes), '😀' = 2 u16 (4 bytes), 'b' = 1 u16 (1 byte)
    assert_eq!(utf16_len(s), 5);
    assert_eq!(byte_to_utf16(s, 0), 0);
    assert_eq!(byte_to_utf16(s, 1), 1);
    assert_eq!(byte_to_utf16(s, 4), 2);
    assert_eq!(byte_to_utf16(s, 8), 4);
    assert_eq!(byte_to_utf16(s, 9), 5);

    // Splitting inside the surrogate pair at UTF-16 index 3 snaps cleanly.
    assert_eq!(utf16_to_byte_floor(s, 3), 4);
    assert_eq!(utf16_to_byte_ceil(s, 3), 8);
    assert_eq!(utf16_to_byte_floor(s, 99), s.len());
    assert_eq!(utf16_to_byte_ceil(s, 99), s.len());
}

#[test]
fn doc_insert_delete_and_newlines_respect_single_line() {
    let mut single = plain_doc("", 0..0, true);
    assert!(!single.has_text());
    let edits = single.insert_text("Hi");
    assert_eq!(edits, vec![KeyboardEdit::Key(KeyEvent::from(Key::Text("Hi".into())))]);
    assert!(single.has_text());
    assert_eq!(single.text_in_range(0, 2), "Hi");
    assert_eq!(single.selected_range_utf16(), (2, 2));

    // Return on single-line field emits Key::Enter (submit) without inserting "\n".
    let ret = single.insert_text("\n");
    assert_eq!(ret, vec![KeyboardEdit::Key(KeyEvent::from(Key::Enter))]);
    assert_eq!(single.text_in_range(0, 2), "Hi");

    // Multi-line field with return_inserts_newline updates the shadow copy and emits Key::Enter.
    let mut multi = plain_doc("Hi", 2..2, false);
    let nl = multi.insert_text("\n");
    assert_eq!(nl, vec![KeyboardEdit::Key(KeyEvent::from(Key::Enter))]);
    assert_eq!(multi.text_in_range(0, 3), "Hi\n");
    assert_eq!(multi.selected_range_utf16(), (3, 3));

    // Delete backward updates shadow copy immediately.
    let del = multi.delete_backward();
    assert_eq!(del, vec![KeyboardEdit::Key(KeyEvent::from(Key::Backspace))]);
    assert_eq!(multi.text_in_range(0, 2), "Hi");
}

#[test]
fn doc_delete_backward_removes_emoji_cluster_whole() {
    let mut doc = plain_doc("a😀", 5..5, false);
    assert_eq!(doc.utf16_len(), 3);
    let edits = doc.delete_backward();
    assert_eq!(edits, vec![KeyboardEdit::Key(KeyEvent::from(Key::Backspace))]);
    assert_eq!(doc.text_in_range(0, doc.utf16_len()), "a");
    assert_eq!(doc.selected_range_utf16(), (1, 1));
}

#[test]
fn doc_marked_text_composition_and_unmark() {
    let mut doc = plain_doc("Rune ", 5..5, false);
    let e1 = doc.set_marked_text("にほん", (3, 0));
    assert_eq!(
        e1,
        vec![KeyboardEdit::Ime(Ime::Preedit(
            "にほん".into(),
            Some((9, 9)),
            Vec::new()
        ))]
    );
    assert_eq!(doc.marked_range_utf16(), Some((5, 8)));
    assert_eq!(doc.selected_range_utf16(), (8, 8));
    assert_eq!(doc.text_in_range(0, doc.utf16_len()), "Rune にほん");

    // Convert to kanji in place.
    let e2 = doc.set_marked_text("日本", (2, 0));
    assert_eq!(
        e2,
        vec![KeyboardEdit::Ime(Ime::Preedit(
            "日本".into(),
            Some((6, 6)),
            Vec::new()
        ))]
    );
    assert_eq!(doc.marked_range_utf16(), Some((5, 7)));
    assert_eq!(doc.text_in_range(0, doc.utf16_len()), "Rune 日本");

    // Unmark commits without resetting the session.
    let e3 = doc.unmark_text();
    assert_eq!(e3, vec![KeyboardEdit::FinishComposition]);
    assert_eq!(doc.marked_range_utf16(), None);
    assert_eq!(doc.selected_range_utf16(), (7, 7));

    // Delete backward removes '本'.
    let _ = doc.delete_backward();
    assert_eq!(doc.text_in_range(0, doc.utf16_len()), "Rune 日");
}

#[test]
fn doc_replace_range_autocorrect_and_empty_collapsed_noop() {
    let ime = ImeText {
        text: "teh cat".into(),
        start: 10, // non-zero paragraph offset in the full field
        selection: 3..3,
    };
    let mut doc = TextDoc::new(DocKind::PlainField, false, true, Some(&ime), None, false);

    // Collapsed empty replacement is a no-op (never spuriously backspaces).
    assert!(doc.replace_range(3, 3, "").is_empty());
    assert_eq!(doc.text_in_range(0, doc.utf16_len()), "teh cat");

    // Autocorrection replaces "teh" (0..3 in window -> 10..13 in field) with "the".
    let edits = doc.replace_range(0, 3, "the");
    assert_eq!(
        edits,
        vec![
            KeyboardEdit::Ime(Ime::Select(10..13)),
            KeyboardEdit::Ime(Ime::Commit("the".into())),
        ]
    );
    assert_eq!(doc.text_in_range(0, doc.utf16_len()), "the cat");
    assert_eq!(doc.selected_range_utf16(), (3, 3));

    // Deleting a non-empty range selects and backspaces.
    let del = doc.replace_range(3, 7, "");
    assert_eq!(
        del,
        vec![
            KeyboardEdit::Ime(Ime::Select(13..17)),
            KeyboardEdit::Key(KeyEvent::from(Key::Backspace)),
        ]
    );
    assert_eq!(doc.text_in_range(0, doc.utf16_len()), "the");
}

#[test]
fn doc_position_bounds_and_selection_move() {
    let mut doc = plain_doc("hello", 5..5, true);
    assert_eq!(doc.position_from_offset(5, -2), Some(3));
    assert_eq!(doc.position_from_offset(5, 1), None);
    assert_eq!(doc.position_from_offset(0, -1), None);

    // Setting same selection is a no-op.
    assert!(doc.set_selected_range(5, 5).is_empty());
    // Moving selection emits Ime::Select.
    assert_eq!(
        doc.set_selected_range(1, 4),
        vec![KeyboardEdit::Ime(Ime::Select(1..4))]
    );
    assert_eq!(doc.selected_range_utf16(), (1, 4));
}

#[test]
fn doc_secure_field_never_exposes_text_or_opens_composition() {
    let mut doc = TextDoc::new(DocKind::SecureField, true, false, None, None, false);
    assert!(!doc.has_text());
    let edits = doc.insert_text("secret");
    assert_eq!(
        edits,
        vec![KeyboardEdit::Key(KeyEvent::from(Key::Text("secret".into())))]
    );
    assert!(doc.has_text());
    assert_eq!(doc.utf16_len(), 0);
    assert_eq!(doc.text_in_range(0, 10), "");
    assert!(doc.set_marked_text("abc", (3, 0)).is_empty());
    assert!(!doc.is_composing());
    assert!(doc.unmark_text().is_empty());
}

#[test]
fn doc_reconcile_avoids_spurious_notifications_and_detects_external_changes() {
    let mut doc = plain_doc("ab", 2..2, false);
    let _ = doc.insert_text("c");
    // Runtime applied "c": shadow copy already matches -> no delegate churn.
    let synced = ImeText {
        text: "abc".into(),
        start: 0,
        selection: 3..3,
    };
    assert!(!doc.reconcile(false, true, Some(&synced), None, false));

    // External edit (e.g. app cleared the field) -> notifies delegate and updates shadow copy.
    let cleared = ImeText {
        text: String::new(),
        start: 0,
        selection: 0..0,
    };
    assert!(doc.reconcile(false, true, Some(&cleared), None, false));
    assert_eq!(doc.text_in_range(0, doc.utf16_len()), "");
}

// ── Traits unit tests ───────────────────────────────────────────────────────────────────────

#[test]
fn traits_map_all_input_modes_single_line_and_secure() {
    assert_eq!(TextTraits::from_field(InputMode::None, true, false, false, None, None), None);
    assert_eq!(TextTraits::from_field(InputMode::None, false, true, false, None, None), None);

    let text_multi_submit =
        TextTraits::from_field(InputMode::Text, false, false, false, None, None).unwrap();
    assert_eq!(text_multi_submit.keyboard_type, UI_KEYBOARD_TYPE_DEFAULT);
    assert_eq!(text_multi_submit.return_key_type, UI_RETURN_KEY_SEND);
    assert!(!text_multi_submit.return_inserts_newline);
    assert_eq!(text_multi_submit.autocorrection_type, UI_TEXT_AUTOCORRECTION_DEFAULT);
    assert_eq!(text_multi_submit.autocapitalization_type, UI_TEXT_AUTOCAPITALIZATION_SENTENCES);
    assert!(!text_multi_submit.secure_text_entry);
    assert_eq!(text_multi_submit.autofill, None);

    let text_multi_nl =
        TextTraits::from_field(InputMode::Text, false, false, true, None, None).unwrap();
    assert_eq!(text_multi_nl.return_key_type, UI_RETURN_KEY_DEFAULT);
    assert!(text_multi_nl.return_inserts_newline);

    let text_single =
        TextTraits::from_field(InputMode::Text, true, false, false, None, None).unwrap();
    assert_eq!(text_single.return_key_type, UI_RETURN_KEY_DONE);

    let email = TextTraits::from_field(InputMode::Email, true, false, false, None, None).unwrap();
    assert_eq!(email.keyboard_type, UI_KEYBOARD_TYPE_EMAIL_ADDRESS);
    assert_eq!(email.autocorrection_type, UI_TEXT_AUTOCORRECTION_NO);
    assert_eq!(email.autocapitalization_type, UI_TEXT_AUTOCAPITALIZATION_NONE);

    let url = TextTraits::from_field(InputMode::Url, true, false, false, None, None).unwrap();
    assert_eq!(url.keyboard_type, UI_KEYBOARD_TYPE_URL);
    assert_eq!(url.return_key_type, UI_RETURN_KEY_GO);

    let search = TextTraits::from_field(InputMode::Search, false, false, false, None, None).unwrap();
    assert_eq!(search.return_key_type, UI_RETURN_KEY_SEARCH);

    let num = TextTraits::from_field(InputMode::Numeric, true, false, false, None, None).unwrap();
    assert_eq!(num.keyboard_type, UI_KEYBOARD_TYPE_NUMBER_PAD);

    let dec = TextTraits::from_field(InputMode::Decimal, true, false, false, None, None).unwrap();
    assert_eq!(dec.keyboard_type, UI_KEYBOARD_TYPE_DECIMAL_PAD);

    let tel = TextTraits::from_field(InputMode::Tel, true, false, false, None, None).unwrap();
    assert_eq!(tel.keyboard_type, UI_KEYBOARD_TYPE_PHONE_PAD);

    let pw = TextTraits::from_field(InputMode::Text, true, true, false, None, None).unwrap();
    assert!(pw.secure_text_entry);
    assert_eq!(pw.autocorrection_type, UI_TEXT_AUTOCORRECTION_NO);
    assert_eq!(pw.autocapitalization_type, UI_TEXT_AUTOCAPITALIZATION_NONE);
    assert_eq!(pw.autofill, None);

    let pin = TextTraits::from_field(InputMode::Numeric, true, true, false, None, None).unwrap();
    assert!(pin.secure_text_entry);
    assert_eq!(pin.keyboard_type, UI_KEYBOARD_TYPE_NUMBER_PAD);

    let term = TextTraits::for_app(ImePurpose::Terminal);
    assert_eq!(term.autocorrection_type, UI_TEXT_AUTOCORRECTION_NO);
    assert_eq!(term.autocapitalization_type, UI_TEXT_AUTOCAPITALIZATION_NONE);
    assert!(!term.return_inserts_newline);
    assert_eq!(term.autofill, None);
}

#[test]
fn session_ids_are_globally_unique() {
    let a = SessionId::next();
    let b = SessionId::next();
    let c = SessionId::next();
    assert_ne!(a, b);
    assert_ne!(b, c);
    assert_ne!(a, c);
}

// ── End-to-end Runtime + SessionManager harness ─────────────────────────────────────────────

struct TwoFieldState {
    a: TextEdit,
    b: TextEdit,
    a_read_only: bool,
    a_disabled: bool,
    a_mode: InputMode,
    a_single_line: bool,
    a_secure: bool,
    a_submitted: u32,
    show_modal: bool,
    focus_target: Option<&'static str>,
}

impl Default for TwoFieldState {
    fn default() -> Self {
        Self {
            a: TextEdit::new(""),
            b: TextEdit::new(""),
            a_read_only: false,
            a_disabled: false,
            a_mode: InputMode::Text,
            a_single_line: false,
            a_secure: false,
            a_submitted: 0,
            show_modal: false,
            focus_target: None,
        }
    }
}

fn two_field_view(s: &TwoFieldState, _cx: &mut Cx<TwoFieldState>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    let mut a = text_input(&s.a, style)
        .key("a")
        .on_edit(|st: &mut TwoFieldState| &mut st.a)
        .on_submit(|st: &mut TwoFieldState, _| st.a_submitted += 1)
        .input_mode(s.a_mode)
        .read_only(s.a_read_only)
        .disabled(s.a_disabled)
        .size(200.0, 40.0);
    if s.a_single_line {
        a = a.single_line();
    }
    if s.a_secure {
        a = a.secure();
    }
    let b = text_input(&s.b, style)
        .key("b")
        .on_edit(|st: &mut TwoFieldState| &mut st.b)
        .size(200.0, 40.0);
    let btn = el()
        .key("btn")
        .focusable(true)
        .size(80.0, 32.0)
        .on_press(|st: &mut TwoFieldState, tx: &mut Tx| {
            if let Some(target) = st.focus_target {
                tx.focus(target, false);
            } else {
                tx.blur();
            }
        });
    let mut root = col().w_full().h_full().gap(8.0).child(a).child(b).child(btn);
    if s.show_modal {
        let modal = el()
            .key("modal")
            .modal(false, |_: &mut TwoFieldState| {})
            .focusable(true)
            .size(150.0, 100.0);
        root = root.child(modal);
    }
    root
}

struct IosHarness<S: 'static> {
    rt: Runtime<S>,
    sessions: SessionManager,
}

impl<S: 'static> IosHarness<S> {
    fn new(state: S, view: fn(&S, &mut Cx<S>) -> El) -> Self {
        let mut rt = Runtime::new(state, view, (393.0, 852.0), Env::new(true, 3.0));
        rt.window_focus(true);
        let mut h = Self {
            rt,
            sessions: SessionManager::default(),
        };
        h.step();
        h
    }

    fn from_app(app: App<S>, initial: S) -> Self {
        let (spec, _state, _shared, cfg) = app.into_parts(None);
        let mut rt = Runtime::new(initial, spec.view, (393.0, 852.0), Env::new(true, 3.0));
        rt.configure(cfg);
        rt.window_focus(true);
        let mut h = Self {
            rt,
            sessions: SessionManager::default(),
        };
        h.step();
        h
    }

    fn step(&mut self) -> Vec<SessionEffect> {
        self.rt.frame(1.0 / 60.0);
        let snap = sample_runtime(self.rt.core_mut());
        let out = self.sessions.sync(snap);
        if let Some(closed) = out.closed_target {
            self.rt.core_mut().queue_keyboard_closed(closed);
        }
        out.effects
    }

    fn active_id(&self) -> Option<SessionId> {
        self.sessions.active().map(|s| s.id)
    }

    fn active_target(&self) -> Option<KeyboardTarget> {
        self.sessions.active().map(|s| s.target.clone())
    }

    fn focus_key(&mut self, key: &str) -> Vec<SessionEffect> {
        let (x, y) = self.rt.find(key).expect("key exists");
        self.rt.pointer_down(x, y);
        self.rt.pointer_up(x, y);
        self.step()
    }

    fn touch_key(&mut self, key: &str) -> Vec<SessionEffect> {
        let (x, y) = self.rt.find(key).expect("key exists");
        self.rt.touch(1, TouchPhase::Started, x, y, 0.0);
        self.rt.touch(1, TouchPhase::Ended, x, y, 0.01);
        self.step()
    }

    fn send_on(
        &mut self,
        id: SessionId,
        f: impl FnOnce(&mut TextDoc) -> Vec<KeyboardEdit>,
    ) -> Option<super::session::ResponderOutcome> {
        let out = self.sessions.mutate(id, f)?;
        for edit in &out.edits {
            self.rt
                .core_mut()
                .queue_keyboard_edit(out.target.clone(), edit.clone());
        }
        Some(out)
    }
}

#[test]
fn runtime_typing_composition_unmark_and_backspace_produce_expected_text() {
    let mut h = IosHarness::new(TwoFieldState::default(), two_field_view);
    let fx = h.focus_key("a");
    let id = h.active_id().expect("session opened");
    assert!(matches!(fx.as_slice(), [SessionEffect::OpenResponder { id: opened, .. }] if *opened == id));

    h.send_on(id, |d| d.insert_text("Rune "));
    h.send_on(id, |d| d.set_marked_text("にほん", (3, 0)));
    h.send_on(id, |d| d.set_marked_text("日本", (2, 0)));
    h.send_on(id, |d| d.unmark_text());
    h.send_on(id, |d| d.delete_backward());

    let fx2 = h.step();
    assert_eq!(h.rt.state.a.text, "Rune 日");
    // Shadow copy already matched Rune's authoritative state -> zero spurious delegate churn.
    assert!(fx2.is_empty(), "expected no spurious UIKit effects, got {fx2:?}");
}

#[test]
fn runtime_autocorrection_and_dictation() {
    let mut h = IosHarness::new(TwoFieldState::default(), two_field_view);
    h.focus_key("a");
    let id = h.active_id().unwrap();

    // Dictation inserts a phrase at once.
    h.send_on(id, |d| d.insert_text("teh quick fox"));
    h.step();
    assert_eq!(h.rt.state.a.text, "teh quick fox");

    // Autocorrection replaces "teh" (0..3) with "the".
    h.send_on(id, |d| d.replace_range(0, 3, "the"));
    h.step();
    assert_eq!(h.rt.state.a.text, "the quick fox");
}

#[test]
fn runtime_single_line_submit_and_password_input() {
    let mut h = IosHarness::new(
        TwoFieldState {
            a_single_line: true,
            a_secure: true,
            ..Default::default()
        },
        two_field_view,
    );
    h.focus_key("a");
    let id = h.active_id().unwrap();

    h.send_on(id, |d| d.insert_text("p@ss"));
    h.send_on(id, |d| d.delete_backward());
    h.send_on(id, |d| d.insert_text("w"));
    h.send_on(id, |d| d.insert_text("\n"));
    h.step();

    assert_eq!(h.rt.state.a.text, "p@sw");
    assert_eq!(h.rt.state.a_submitted, 1);
    // Secret bytes are never exposed through the shadow doc.
    assert_eq!(h.sessions.active().unwrap().doc.text_in_range(0, 10), "");
    assert!(h.sessions.active().unwrap().doc.has_text());
}

// ── Focus & target race guards (each fails without its guard) ───────────────────────────────

#[test]
fn race_1_same_frame_focus_move_drops_queued_edit_for_old_field() {
    let mut h = IosHarness::new(TwoFieldState::default(), two_field_view);
    h.focus_key("a");
    let id_a = h.active_id().unwrap();
    let target_a = h.active_target().unwrap();

    // Queue tap on field B BEFORE stale keyboard edit for field A in the same frame!
    let (bx, by) = h.rt.find("b").unwrap();
    h.rt.pointer_down(bx, by);
    h.rt.pointer_up(bx, by);
    h.rt.core_mut().queue_keyboard_edit(
        target_a,
        KeyboardEdit::Key(KeyEvent::from(Key::Text("stale".into()))),
    );
    let fx = h.step();

    assert_eq!(h.rt.state.a.text, "");
    assert_eq!(h.rt.state.b.text, "", "stale edit for A must never land in B");
    let id_b = h.active_id().unwrap();
    assert_ne!(id_a, id_b);
    assert!(matches!(
        fx.as_slice(),
        [
            SessionEffect::RetireResponder { id: r, resign: false },
            SessionEffect::OpenResponder { id: o, .. },
        ] if *r == id_a && *o == id_b
    ));
}

#[test]
fn race_2_blur_and_refocus_same_path_drops_old_focus_gen_edit() {
    let mut h = IosHarness::new(TwoFieldState::default(), two_field_view);
    h.focus_key("a");
    let old_target = h.active_target().unwrap();

    // Blur to btn, then refocus "a" (same path, new focus_gen!).
    h.focus_key("btn");
    assert!(h.active_id().is_none());
    h.focus_key("a");
    let new_target = h.active_target().unwrap();
    assert_ne!(old_target, new_target);

    // Late edit stamped with old_target must be dropped even though "a" is focused again!
    h.rt.core_mut().queue_keyboard_edit(
        old_target,
        KeyboardEdit::Key(KeyEvent::from(Key::Text("ghost".into()))),
    );
    h.step();
    assert_eq!(h.rt.state.a.text, "");
}

#[test]
fn race_3_read_only_disabled_and_input_mode_none_drop_queued_edits() {
    for case in 0..3 {
        let mut h = IosHarness::new(TwoFieldState::default(), two_field_view);
        h.focus_key("a");
        let target_a = h.active_target().unwrap();

        h.rt.update(|s, _| match case {
            0 => s.a_read_only = true,
            1 => s.a_disabled = true,
            _ => s.a_mode = InputMode::None,
        });
        h.rt.core_mut().queue_keyboard_edit(
            target_a,
            KeyboardEdit::Key(KeyEvent::from(Key::Text("blocked".into()))),
        );
        let id_before = h.active_id().unwrap();
        let fx = h.step();
        assert_eq!(h.rt.state.a.text, "", "case {case} must drop edit");
        assert_eq!(h.rt.state.b.text, "", "case {case} must not leak edit into b");
        assert!(
            h.sessions.active_for(id_before).is_none(),
            "case {case} must retire field A's session"
        );
        if case == 1 {
            // Disabling field A triggers focus rescue to field B, rotating cleanly from A to B.
            assert!(matches!(
                fx.as_slice(),
                [
                    SessionEffect::RetireResponder { id: r, resign: false },
                    SessionEffect::OpenResponder { .. },
                ] if *r == id_before
            ));
        } else {
            assert!(h.active_id().is_none(), "case {case} must close session");
            assert!(matches!(
                fx.as_slice(),
                [SessionEffect::RetireResponder { id: r, resign: true }] if *r == id_before
            ));
        }
    }
}

#[test]
fn race_4_rune_finished_composition_rotates_target_and_drops_stale_ime() {
    let mut h = IosHarness::new(TwoFieldState::default(), two_field_view);
    h.focus_key("a");
    let id1 = h.active_id().unwrap();
    let target1 = h.active_target().unwrap();

    h.send_on(id1, |d| d.set_marked_text("かな", (2, 0)));
    h.step();
    assert!(h.rt.state.a.is_composing());

    // Rune itself finishes composition (e.g. window lost focus / caret click).
    h.rt.finish_composition();
    // Stale unmark/commit from session 1 arrives right after in the same frame!
    h.rt.core_mut().queue_keyboard_edit(
        target1.clone(),
        KeyboardEdit::Ime(Ime::Commit("DUP".into())),
    );
    let fx = h.step();

    assert_eq!(h.rt.state.a.text, "かな", "stale commit must not duplicate text");
    let id2 = h.active_id().unwrap();
    let target2 = h.active_target().unwrap();
    assert_ne!(id1, id2);
    assert_ne!(target1, target2);
    assert!(matches!(
        fx.as_slice(),
        [
            SessionEffect::RetireResponder { id: r, resign: false },
            SessionEffect::OpenResponder { id: o, .. },
        ] if *r == id1 && *o == id2
    ));
}

#[test]
fn race_5_retired_responder_callbacks_reach_nothing() {
    let mut h = IosHarness::new(TwoFieldState::default(), two_field_view);
    h.focus_key("a");
    let id_a = h.active_id().unwrap();
    h.focus_key("b");
    let id_b = h.active_id().unwrap();
    assert_ne!(id_a, id_b);

    // Late UIKit callbacks targeting retired responder A are rejected immediately.
    assert!(h.send_on(id_a, |d| d.insert_text("late")).is_none());
    assert!(h.send_on(id_a, |d| d.delete_backward()).is_none());
    assert!(h.send_on(id_a, |d| d.unmark_text()).is_none());
    assert!(h.sessions.on_resigned(id_a).is_none());
    h.step();
    assert_eq!(h.rt.state.a.text, "");
    assert_eq!(h.rt.state.b.text, "");
}

#[test]
fn race_6_closed_old_session_does_not_finish_next_fields_composition() {
    let mut h = IosHarness::new(TwoFieldState::default(), two_field_view);
    h.focus_key("a");
    let target_a = h.active_target().unwrap();

    h.focus_key("b");
    let id_b = h.active_id().unwrap();
    h.send_on(id_b, |d| d.set_marked_text("にほん", (3, 0)));
    h.step();
    assert!(h.rt.state.b.is_composing());

    // Late KeyboardClosed for A must NOT commit B's composition.
    h.rt.core_mut().queue_keyboard_closed(target_a);
    h.step();
    assert!(h.rt.state.b.is_composing());
    assert_eq!(h.rt.state.b.text, "");
}

#[test]
fn race_7_modal_blocks_underlying_field_and_drops_queued_edit() {
    let mut h = IosHarness::new(TwoFieldState::default(), two_field_view);
    h.focus_key("a");
    let target_a = h.active_target().unwrap();

    h.rt.update(|s, _| s.show_modal = true);
    h.rt.core_mut().queue_keyboard_edit(
        target_a,
        KeyboardEdit::Key(KeyEvent::from(Key::Text("behind-modal".into()))),
    );
    h.step();
    assert_eq!(h.rt.state.a.text, "");
    assert!(h.active_id().is_none());
}

#[test]
fn race_8_traits_reload_waits_until_composition_ends() {
    let mut h = IosHarness::new(TwoFieldState::default(), two_field_view);
    h.focus_key("a");
    let id = h.active_id().unwrap();

    // Start composing.
    h.send_on(id, |d| d.set_marked_text("に", (1, 0)));
    h.step();

    // Change InputMode while composing -> ReloadTraits must be deferred!
    h.rt.update(|s, _| s.a_mode = InputMode::Email);
    let fx = h.step();
    assert!(
        !fx.iter().any(|e| matches!(e, SessionEffect::ReloadTraits { .. })),
        "traits must not reload mid-composition: {fx:?}"
    );

    // End composition -> deferred ReloadTraits fires immediately!
    let outcome = h.send_on(id, |d| d.unmark_text()).unwrap();
    assert!(matches!(
        outcome.reload_traits,
        Some((rid, traits)) if rid == id && traits.keyboard_type == UI_KEYBOARD_TYPE_EMAIL_ADDRESS
    ));
}

#[test]
fn race_9_external_resign_commits_composition_and_retap_reopens() {
    let mut h = IosHarness::new(TwoFieldState::default(), two_field_view);
    h.focus_key("a");
    let id = h.active_id().unwrap();

    h.send_on(id, |d| d.set_marked_text("かな", (2, 0)));
    h.step();
    assert!(h.rt.state.a.is_composing());

    // User taps iPad "Hide Keyboard" -> UIKit resigns first responder externally.
    let closed = h.sessions.on_resigned(id).expect("active session");
    h.rt.core_mut().queue_keyboard_closed(closed);
    let fx = h.step();
    assert!(!h.rt.state.a.is_composing());
    assert_eq!(h.rt.state.a.text, "かな");
    // Does not immediately re-pop the keyboard while dismissed.
    assert!(!fx.iter().any(|e| matches!(e, SessionEffect::ReopenResponder { .. })));

    // Re-tapping the already-focused field with a finger touch re-opens the keyboard.
    let fx2 = h.touch_key("a");
    assert!(
        fx2.iter().any(|e| matches!(e, SessionEffect::ReopenResponder { id: reopened } if *reopened == id)),
        "expected ReopenResponder for {id:?}, got {fx2:?}"
    );

    // Detaching/destroying the view closes the active session cleanly.
    let closed = h.sessions.close_all();
    assert!(matches!(
        closed.effects.as_slice(),
        [SessionEffect::RetireResponder { id: r, resign: true }] if *r == id
    ));
    assert!(h.sessions.active_for(id).is_none());
}

// ── App-owned El::ime_cursor editor + cross-target composition races ────────────────────────

#[derive(Default)]
struct AppImeState {
    active_editor: Option<&'static str>,
    field: TextEdit,
    show_field: bool,
    ime_log: Vec<String>,
    key_log: Vec<String>,
}

fn app_ime_view(s: &AppImeState, _cx: &mut Cx<AppImeState>) -> El {
    let mut root = col().w_full().h_full().gap(8.0);
    if let Some(name) = s.active_editor {
        root = root.child(el().key(name).ime_cursor().size(2.0, 18.0));
    }
    if s.show_field {
        root = root.child(
            text_input(&s.field, TextStyle::new(14.0, 400.0))
                .key("field")
                .on_edit(|st: &mut AppImeState| &mut st.field)
                .size(200.0, 40.0),
        );
    }
    root
}

fn app_ime_harness(initial: AppImeState) -> IosHarness<AppImeState> {
    let spec = AppSpec::new("AppIme", (393.0, 852.0), AppImeState::default, app_ime_view);
    let app = App::new(spec).on_ime(|s, ev, _| {
        match ev {
            Ime::Preedit(t, ..) => s.ime_log.push(format!("preedit:{t}")),
            Ime::Commit(t) => s.ime_log.push(format!("commit:{t}")),
            Ime::Disabled => s.ime_log.push("disabled".into()),
            _ => {}
        }
        true
    });
    let mut h = IosHarness::from_app(app, initial);
    h.rt.on_key = Some(|s, ev, _| {
        if let Key::Text(t) = &ev.key {
            s.key_log.push(t.clone());
            return true;
        }
        false
    });
    h
}

#[test]
fn race_10_app_editor_losing_caret_drops_composition_instead_of_committing_into_next_editor() {
    let mut h = app_ime_harness(AppImeState {
        active_editor: Some("ed1"),
        ..Default::default()
    });
    let id1 = h.active_id().expect("ed1 session opened");
    assert!(matches!(h.active_target(), Some(KeyboardTarget::App { ref path, .. }) if path.ends_with("ed1")));

    // Type and open composition in ed1.
    h.send_on(id1, |d| d.insert_text("x"));
    h.send_on(id1, |d| d.set_marked_text("にほん", (3, 0)));
    h.step();
    assert_eq!(h.rt.state.key_log, vec!["x"]);
    assert_eq!(h.rt.state.ime_log, vec!["preedit:にほん"]);
    // Frame reconciliation preserves UIKit's local marked text for app-owned editors!
    assert_eq!(h.sessions.active().unwrap().doc.marked_range_utf16(), Some((0, 3)));

    // Switch caret to ed2: ed1's session retires and queues KeyboardClosed(App("ed1")).
    h.rt.update(|s, _| s.active_editor = Some("ed2"));
    h.step();
    // Next frame drains KeyboardClosed(App("ed1")).
    h.step();

    // ed1's abandoned composition must be DROPPED (empty preedit), NOT committed into ed2!
    assert_eq!(
        h.rt.state.ime_log,
        vec!["preedit:にほん", "preedit:"],
        "abandoned app composition must be cleared, never committed into ed2"
    );
}

#[test]
fn race_11_field_ime_is_not_hijacked_by_dangling_app_composition() {
    let mut h = app_ime_harness(AppImeState {
        active_editor: Some("ed1"),
        show_field: true,
        ..Default::default()
    });
    let id_app = h.active_id().unwrap();
    h.send_on(id_app, |d| d.set_marked_text("app", (3, 0)));
    h.step();
    assert_eq!(h.rt.state.ime_log, vec!["preedit:app"]);

    // Focus the text_input field while app_ime_comp is still open!
    h.focus_key("field");
    let id_field = h.active_id().unwrap();
    assert!(matches!(h.active_target(), Some(KeyboardTarget::Field { .. })));

    // Field starts composing BEFORE any stale app KeyboardClosed drains:
    // run_ime_for routes directly to the field, NOT to App::on_ime!
    h.send_on(id_field, |d| d.set_marked_text("field", (5, 0)));
    h.send_on(id_field, |d| d.unmark_text());
    h.step();

    assert_eq!(h.rt.state.field.text, "field");
    assert!(
        !h.rt.state.ime_log.iter().any(|e| e.contains("field")),
        "field IME must never leak into App::on_ime: {:?}",
        h.rt.state.ime_log
    );
}

#[test]
fn race_12_terminal_caret_resign_while_idle_notifies_app_and_retap_reopens() {
    #[derive(Default)]
    struct TermState {
        keyboard_up: bool,
        disabled_count: u32,
    }
    fn term_view(s: &TermState, _: &mut Cx<TermState>) -> El {
        let mut root = col()
            .key("term")
            .w_full()
            .h_full()
            .on_press(|st: &mut TermState, _: &mut Tx| st.keyboard_up = true);
        if s.keyboard_up {
            root = root.child(el().key("caret").ime_cursor().size(2.0, 18.0));
        }
        root
    }
    let spec = AppSpec::new("Term", (393.0, 852.0), TermState::default, term_view);
    let app = App::new(spec).on_ime(|s, ev, _| {
        if matches!(ev, Ime::Disabled) {
            s.disabled_count += 1;
            s.keyboard_up = false;
            return true;
        }
        false
    });
    let mut h = IosHarness::from_app(app, TermState { keyboard_up: true, disabled_count: 0 });
    let id1 = h.active_id().expect("initial terminal caret session");
    assert!(matches!(h.active_target(), Some(KeyboardTarget::App { .. })));

    // UIKit hides the keyboard while idle; repeat resign and dismiss_active are ignored.
    let closed = h.sessions.on_resigned(id1).expect("active session");
    assert!(h.sessions.on_resigned(id1).is_none());
    assert!(h.sessions.dismiss_active().is_none());
    h.rt.core_mut().queue_keyboard_closed(closed);

    // Frame delivers Ime::Disabled, app unmounts caret, and sync retires without duplicate close.
    h.rt.frame(1.0 / 60.0);
    assert_eq!(h.rt.state.disabled_count, 1);
    assert!(!h.rt.state.keyboard_up);
    let out = h.sessions.sync(sample_runtime(h.rt.core_mut()));
    assert_eq!(out.closed_target, None);
    assert_eq!(out.effects, vec![SessionEffect::RetireResponder { id: id1, resign: false }]);
    assert!(h.active_id().is_none());

    // Subsequent tap re-mounts the caret and opens a fresh responder.
    let fx = h.touch_key("term");
    let id2 = h.active_id().expect("fresh terminal caret session");
    assert_ne!(id1, id2);
    assert!(matches!(fx.as_slice(), [SessionEffect::OpenResponder { id, .. }] if *id == id2));
    assert_eq!(h.rt.state.disabled_count, 1);

    // Dismissing (Active -> Dismissing) still emits one resign, and close_all does not duplicate.
    assert_eq!(h.sessions.dismiss_active(), Some(SessionEffect::DismissResponder { id: id2 }));
    assert_eq!(h.sessions.dismiss_active(), None);
    assert!(h.sessions.on_resigned(id2).is_some());
    assert!(h.sessions.on_resigned(id2).is_none());
    let detached = h.sessions.close_all();
    assert_eq!(detached.closed_target, None);
    assert_eq!(detached.effects, vec![SessionEffect::RetireResponder { id: id2, resign: false }]);
}