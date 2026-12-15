//! Host-runnable unit and end-to-end tests for iOS soft-keyboard Return submission,
//! `return_inserts_newline`, and `EnterKeyHint` -> `UIReturnKeyType` mapping (#7179).

use crate::edit::{Ime, ImeText, TextEdit};
use crate::runtime::KeyboardEdit;
use crate::{
    Cx, El, EnterKeyHint, Env, ImePurpose, InputMode, Key, KeyEvent, Runtime, TextStyle, col,
    text_input,
};

use super::doc::{DocKind, TextDoc};
use super::session::{SessionEffect, SessionId, SessionManager, sample_runtime};
use super::traits::{
    TextTraits, UI_RETURN_KEY_DEFAULT, UI_RETURN_KEY_DONE, UI_RETURN_KEY_GO, UI_RETURN_KEY_NEXT,
    UI_RETURN_KEY_SEARCH, UI_RETURN_KEY_SEND,
};

fn plain_doc(
    text: &str,
    sel: std::ops::Range<usize>,
    single_line: bool,
    return_inserts_newline: bool,
) -> TextDoc {
    let ime = ImeText {
        text: text.to_owned(),
        start: 0,
        selection: sel,
    };
    TextDoc::new(
        DocKind::PlainField,
        single_line,
        return_inserts_newline,
        Some(&ime),
        None,
        false,
    )
}

// ── 1. TextDoc Return matrix ────────────────────────────────────────────────────────────────

#[test]
fn doc_return_matrix_respects_return_inserts_newline_composition_and_kind() {
    // Plain multi-line with return_inserts_newline == false (default submit):
    // emits Key::Enter and leaves the shadow buffer untouched for both "\n" and "\r".
    for nl in ["\n", "\r"] {
        let mut doc = plain_doc("Hello", 5..5, false, false);
        let edits = doc.insert_text(nl);
        assert_eq!(edits, vec![KeyboardEdit::Key(KeyEvent::from(Key::Enter))]);
        assert_eq!(doc.text_in_range(0, doc.utf16_len()), "Hello");
        assert_eq!(doc.selected_range_utf16(), (5, 5));
    }

    // Plain multi-line with return_inserts_newline == true:
    // emits Key::Enter AND speculatively inserts "\n" into the shadow buffer.
    for nl in ["\n", "\r"] {
        let mut doc = plain_doc("Hi!", 2..2, false, true);
        let edits = doc.insert_text(nl);
        assert_eq!(edits, vec![KeyboardEdit::Key(KeyEvent::from(Key::Enter))]);
        assert_eq!(doc.text_in_range(0, doc.utf16_len()), "Hi\n!");
        assert_eq!(doc.selected_range_utf16(), (3, 3));
    }

    // Single-line field never mutates the shadow buffer even if return_inserts_newline is true.
    let mut single = plain_doc("One", 3..3, true, true);
    assert_eq!(
        single.insert_text("\n"),
        vec![KeyboardEdit::Key(KeyEvent::from(Key::Enter))]
    );
    assert_eq!(single.text_in_range(0, single.utf16_len()), "One");

    // Active marked composition commits before the newline check runs.
    let mut composing = plain_doc("Hi", 2..2, false, false);
    let _ = composing.set_marked_text("にほん", (3, 0));
    let commit = composing.insert_text("\n");
    assert_eq!(commit, vec![KeyboardEdit::Ime(Ime::Commit("\n".into()))]);
    assert!(!composing.is_composing());
    assert_eq!(composing.text_in_range(0, composing.utf16_len()), "Hi\n");

    // Secure fields always emit Key::Enter; multi-line marks secure_nonempty, single-line does not.
    let mut sec_single = TextDoc::new(DocKind::SecureField, true, false, None, None, false);
    assert_eq!(
        sec_single.insert_text("\n"),
        vec![KeyboardEdit::Key(KeyEvent::from(Key::Enter))]
    );
    assert!(!sec_single.has_text());

    let mut sec_multi = TextDoc::new(DocKind::SecureField, false, true, None, None, false);
    assert_eq!(
        sec_multi.insert_text("\r"),
        vec![KeyboardEdit::Key(KeyEvent::from(Key::Enter))]
    );
    assert!(sec_multi.has_text());

    // AppEditor emits Key::Enter without mutating the shadow doc.
    let mut app = TextDoc::new(DocKind::AppEditor, false, true, None, None, false);
    assert_eq!(
        app.insert_text("\n"),
        vec![KeyboardEdit::Key(KeyEvent::from(Key::Enter))]
    );
    assert_eq!(app.utf16_len(), 0);
}

// ── 2. TextTraits EnterKeyHint & default UIReturnKeyType matrix ─────────────────────────────

#[test]
fn traits_return_key_type_covers_all_enter_key_hints_and_defaults() {
    let hints = [
        (EnterKeyHint::Enter, UI_RETURN_KEY_DEFAULT),
        (EnterKeyHint::Done, UI_RETURN_KEY_DONE),
        (EnterKeyHint::Go, UI_RETURN_KEY_GO),
        (EnterKeyHint::Next, UI_RETURN_KEY_NEXT),
        (EnterKeyHint::Previous, UI_RETURN_KEY_DEFAULT),
        (EnterKeyHint::Search, UI_RETURN_KEY_SEARCH),
        (EnterKeyHint::Send, UI_RETURN_KEY_SEND),
    ];

    // Explicit EnterKeyHint wins on both plain (single/multi, newline/submit) and secure fields,
    // including overriding InputMode::Search.
    for (hint, expected) in hints {
        for (mode, single, secure, nl) in [
            (InputMode::Text, false, false, false),
            (InputMode::Text, false, false, true),
            (InputMode::Text, true, false, false),
            (InputMode::Search, true, false, false),
            (InputMode::Url, false, false, false),
            (InputMode::Text, true, true, false),
            (InputMode::Text, false, true, false),
        ] {
            let t = TextTraits::from_field(mode, single, secure, nl, Some(hint), None).unwrap();
            assert_eq!(
                t.return_key_type, expected,
                "hint={hint:?} mode={mode:?} single={single} secure={secure} nl={nl}"
            );
            assert_eq!(t.return_inserts_newline, !single && (secure || nl));
        }
    }

    // Defaults (enter_key_hint == None):
    let defaults = [
        // Search always defaults to SEARCH.
        (InputMode::Search, true, false, false, UI_RETURN_KEY_SEARCH),
        (InputMode::Search, false, false, false, UI_RETURN_KEY_SEARCH),
        (InputMode::Search, false, false, true, UI_RETURN_KEY_SEARCH),
        (InputMode::Search, false, true, false, UI_RETURN_KEY_SEARCH),
        // Secure fields: single -> DONE, multi -> DEFAULT.
        (InputMode::Text, true, true, false, UI_RETURN_KEY_DONE),
        (InputMode::Text, false, true, false, UI_RETURN_KEY_DEFAULT),
        (InputMode::Url, false, true, false, UI_RETURN_KEY_DEFAULT),
        // Multi-line newline mode -> DEFAULT (except Search above).
        (InputMode::Text, false, false, true, UI_RETURN_KEY_DEFAULT),
        (InputMode::Url, false, false, true, UI_RETURN_KEY_DEFAULT),
        (InputMode::Email, false, false, true, UI_RETURN_KEY_DEFAULT),
        // Plain submitting (single-line or multi-line submit):
        (InputMode::Text, false, false, false, UI_RETURN_KEY_SEND),
        (InputMode::Text, true, false, false, UI_RETURN_KEY_DONE),
        (InputMode::Url, false, false, false, UI_RETURN_KEY_GO),
        (InputMode::Url, true, false, false, UI_RETURN_KEY_GO),
        (InputMode::Email, false, false, false, UI_RETURN_KEY_DONE),
        (InputMode::Email, true, false, false, UI_RETURN_KEY_DONE),
        (InputMode::Numeric, false, false, false, UI_RETURN_KEY_DONE),
        (InputMode::Decimal, false, false, false, UI_RETURN_KEY_DONE),
        (InputMode::Tel, false, false, false, UI_RETURN_KEY_DONE),
    ];
    for (mode, single, secure, nl, expected) in defaults {
        let t = TextTraits::from_field(mode, single, secure, nl, None, None).unwrap();
        assert_eq!(
            t.return_key_type, expected,
            "default mode={mode:?} single={single} secure={secure} nl={nl}"
        );
    }

    // InputMode::None suppresses the keyboard even with an explicit hint.
    assert_eq!(
        TextTraits::from_field(
            InputMode::None,
            false,
            false,
            false,
            Some(EnterKeyHint::Send),
            None,
        ),
        None,
    );

    // App-owned editors keep return_inserts_newline == false.
    for purpose in [ImePurpose::Normal, ImePurpose::Password, ImePurpose::Terminal] {
        assert!(!TextTraits::for_app(purpose).return_inserts_newline);
    }
}

// ── 3. End-to-end Runtime + SessionManager tests ────────────────────────────────────────────

struct ReturnState {
    edit: TextEdit,
    view_nl_override: Option<bool>,
    hint: Option<EnterKeyHint>,
    intercept_enter: bool,
    preview_enters: u32,
    submits: u32,
}

impl Default for ReturnState {
    fn default() -> Self {
        Self {
            edit: TextEdit::new("Hi"),
            view_nl_override: None,
            hint: None,
            intercept_enter: false,
            preview_enters: 0,
            submits: 0,
        }
    }
}

fn return_view(s: &ReturnState, _cx: &mut Cx<ReturnState>) -> El {
    let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
        .key("composer")
        .on_edit(|st: &mut ReturnState| &mut st.edit)
        .on_submit(|st: &mut ReturnState, _| st.submits += 1)
        .size(260.0, 80.0);
    if let Some(on) = s.view_nl_override {
        field = field.return_inserts_newline(on);
    }
    if let Some(hint) = s.hint {
        field = field.enter_key_hint(hint);
    }
    col()
        .w_full()
        .h_full()
        .on_key_preview(|st: &mut ReturnState, ev, _| {
            if ev.key == Key::Enter {
                st.preview_enters += 1;
                return st.intercept_enter;
            }
            false
        })
        .child(field)
}

struct Harness {
    rt: Runtime<ReturnState>,
    sessions: SessionManager,
}

impl Harness {
    fn new(state: ReturnState) -> Self {
        let mut rt = Runtime::new(state, return_view, (393.0, 852.0), Env::new(true, 3.0));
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

    fn focus(&mut self) -> SessionId {
        let (x, y) = self.rt.find("composer").expect("composer exists");
        self.rt.pointer_down(x, y);
        self.rt.pointer_up(x, y);
        self.step();
        self.sessions.active().expect("session active").id
    }

    fn send(
        &mut self,
        id: SessionId,
        f: impl FnOnce(&mut TextDoc) -> Vec<KeyboardEdit>,
    ) -> super::session::ResponderOutcome {
        let out = self.sessions.mutate(id, f).expect("session active");
        for edit in &out.edits {
            self.rt
                .core_mut()
                .queue_keyboard_edit(out.target.clone(), edit.clone());
        }
        out
    }
}

#[test]
fn runtime_multiline_return_submits_by_default_and_honors_all_override_combinations() {
    // Default (model=false, view=None): soft Return submits with zero spurious delegate churn.
    let mut h = Harness::new(ReturnState::default());
    let id = h.focus();
    let traits = h.sessions.active().unwrap().traits;
    assert_eq!(traits.return_key_type, UI_RETURN_KEY_SEND);
    assert!(!traits.return_inserts_newline);

    h.send(id, |d| d.insert_text("\n"));
    let fx = h.step();
    assert_eq!(h.rt.state.edit.text, "Hi");
    assert_eq!(h.rt.state.submits, 1);
    assert_eq!(h.rt.state.preview_enters, 1);
    assert!(fx.is_empty(), "shadow doc stayed in sync on submit: {fx:?}");

    // Combo 1: model=false, view=Some(true) -> Return inserts newline + ReloadTraits -> DEFAULT.
    h.rt.update(|s, _| s.view_nl_override = Some(true));
    let fx = h.step();
    assert!(matches!(
        fx.as_slice(),
        [SessionEffect::ReloadTraits { id: rid, traits }]
            if *rid == id
                && traits.return_key_type == UI_RETURN_KEY_DEFAULT
                && traits.return_inserts_newline
    ));
    h.send(id, |d| d.insert_text("\n"));
    let fx = h.step();
    assert_eq!(h.rt.state.edit.text, "Hi\n");
    assert_eq!(h.rt.state.submits, 1);
    // `rune-edit`'s paragraph-local `ime_text` window advances past the inserted '\n'
    // (base_start = 3, text = ""), so reconcile shifts the shadow doc and notifies UIKit.
    assert_eq!(fx, vec![SessionEffect::NotifyDocumentChanged { id }]);
    assert_eq!(h.sessions.active().unwrap().doc.base_start(), 3);
    assert_eq!(h.sessions.active().unwrap().doc.text(), "");

    // Combo 2: model=true, view=None -> Return inserts newline via model flag.
    h.rt.update(|s, _| {
        s.edit.set_return_inserts_newline(true);
        s.view_nl_override = None;
    });
    h.step();
    assert!(h.sessions.active().unwrap().traits.return_inserts_newline);
    h.send(id, |d| d.insert_text("\n"));
    let fx = h.step();
    assert_eq!(h.rt.state.edit.text, "Hi\n\n");
    assert_eq!(h.rt.state.submits, 1);
    assert_eq!(fx, vec![SessionEffect::NotifyDocumentChanged { id }]);
    assert_eq!(h.sessions.active().unwrap().doc.base_start(), 4);
    assert_eq!(h.sessions.active().unwrap().doc.text(), "");

    // Combo 3: model=true, view=Some(false) -> view override forces submit without mutating model.
    h.rt.update(|s, _| s.view_nl_override = Some(false));
    let fx = h.step();
    assert!(matches!(
        fx.as_slice(),
        [SessionEffect::ReloadTraits { id: rid, traits }]
            if *rid == id
                && traits.return_key_type == UI_RETURN_KEY_SEND
                && !traits.return_inserts_newline
    ));
    h.send(id, |d| d.insert_text("\n"));
    let fx = h.step();
    assert_eq!(h.rt.state.edit.text, "Hi\n\n");
    assert_eq!(h.rt.state.submits, 2);
    assert!(h.rt.state.edit.return_inserts_newline());
    assert!(fx.is_empty());
}

#[test]
fn runtime_dynamic_enter_key_hint_composition_deferral_and_key_preview_interception() {
    let mut h = Harness::new(ReturnState::default());
    let id = h.focus();

    // Dynamic EnterKeyHint change while composing defers ReloadTraits until unmark_text.
    h.send(id, |d| d.set_marked_text("に", (1, 0)));
    h.step();
    h.rt.update(|s, _| s.hint = Some(EnterKeyHint::Go));
    let fx = h.step();
    assert!(
        !fx.iter().any(|e| matches!(e, SessionEffect::ReloadTraits { .. })),
        "ReloadTraits must defer during active composition: {fx:?}"
    );
    let outcome = h.send(id, |d| d.unmark_text());
    assert!(matches!(
        outcome.reload_traits,
        Some((rid, traits)) if rid == id && traits.return_key_type == UI_RETURN_KEY_GO
    ));
    h.step();
    assert_eq!(h.rt.state.edit.text, "Hiに");

    // Ancestor on_key_preview intercepts soft-keyboard Return before newline insertion or submit,
    // and reconcile corrects the speculative shadow newline back to authoritative text.
    h.rt.update(|s, _| {
        s.view_nl_override = Some(true);
        s.intercept_enter = true;
    });
    h.step();
    h.send(id, |d| d.insert_text("\n"));
    assert_eq!(
        h.sessions.active().unwrap().doc.text(),
        "Hiに\n",
        "shadow doc speculatively added newline"
    );
    let fx = h.step();
    assert_eq!(h.rt.state.edit.text, "Hiに", "on_key_preview consumed Key::Enter");
    assert_eq!(h.rt.state.submits, 0);
    assert_eq!(h.rt.state.preview_enters, 1);
    assert_eq!(h.sessions.active().unwrap().doc.text(), "Hiに");
    assert!(
        fx.contains(&SessionEffect::NotifyDocumentChanged { id }),
        "reconcile must notify UIKit when preview intercepted Return: {fx:?}"
    );
}

#[test]
fn runtime_composition_a_b_a_trait_toggle_clears_stale_pending_reload() {
    let mut h = Harness::new(ReturnState::default());
    let id = h.focus();
    assert_eq!(
        h.sessions.active().unwrap().traits.return_key_type,
        UI_RETURN_KEY_SEND
    );
    assert!(!h.sessions.active().unwrap().traits.return_inserts_newline);

    // Start composing, toggle traits A -> B -> A before unmarking:
    // both EnterKeyHint and return_inserts_newline change and revert to A.
    h.send(id, |d| d.set_marked_text("か", (1, 0)));
    h.step();

    // A -> B while composing (deferred).
    h.rt.update(|s, _| {
        s.hint = Some(EnterKeyHint::Done);
        s.view_nl_override = Some(true);
    });
    let fx_b = h.step();
    assert!(
        !fx_b.iter().any(|e| matches!(e, SessionEffect::ReloadTraits { .. })),
        "A -> B during composition must defer ReloadTraits: {fx_b:?}"
    );

    // B -> A while still composing: must cancel pending B instead of leaving it queued.
    h.rt.update(|s, _| {
        s.hint = None;
        s.view_nl_override = None;
    });
    let fx_a = h.step();
    assert!(
        !fx_a.iter().any(|e| matches!(e, SessionEffect::ReloadTraits { .. })),
        "B -> A during composition must not reload: {fx_a:?}"
    );

    // Unmarking must NOT reload stale B traits!
    let outcome = h.send(id, |d| d.unmark_text());
    assert_eq!(
        outcome.reload_traits, None,
        "A -> B -> A revert during composition must not emit stale reload for B"
    );
    let fx_done = h.step();
    assert!(
        !fx_done.iter().any(|e| matches!(e, SessionEffect::ReloadTraits { .. })),
        "post-unmark frame must not emit stale ReloadTraits: {fx_done:?}"
    );
    let traits = h.sessions.active().unwrap().traits;
    assert_eq!(traits.return_key_type, UI_RETURN_KEY_SEND);
    assert!(!traits.return_inserts_newline);
}
