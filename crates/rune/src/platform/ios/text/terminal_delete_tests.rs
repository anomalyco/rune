//! Host-runnable unit and end-to-end tests for the iOS `ImePurpose::Terminal` delete sentinel
//! on `DocKind::AppEditor` (held-Delete repeat, word-step `Alt+Backspace`, composition guards,
//! and sentinel non-leakage; #8406).

use crate::edit::{Ime, ImeText};
use crate::runtime::{KeyboardEdit, KeyboardTarget};
use crate::{App, AppSpec, Cx, El, Env, ImePurpose, Key, KeyEvent, Mods, Runtime, col, el};

use super::doc::{DocKind, TERMINAL_DELETE_SENTINEL, TERMINAL_SENTINEL_MIN_LEN, TextDoc};
use super::session::{ResponderOutcome, SessionEffect, SessionId, SessionManager, sample_runtime};
use super::traits::TextTraits;

const SENTINEL_LEN: usize = TERMINAL_DELETE_SENTINEL.len();

fn terminal_doc() -> TextDoc {
    let mut doc = TextDoc::new(DocKind::AppEditor, false, false, None, None, false);
    assert!(doc.set_delete_sentinel(true));
    doc
}

fn plain_backspace() -> KeyboardEdit {
    KeyboardEdit::Key(KeyEvent::from(Key::Backspace))
}

fn word_backspace() -> KeyboardEdit {
    KeyboardEdit::Key(KeyEvent {
        key: Key::Backspace,
        mods: Mods::ALT,
    })
}

fn empty_preedit() -> KeyboardEdit {
    KeyboardEdit::Ime(Ime::Preedit(String::new(), None, Vec::new()))
}

// ── Scope & trait gating ────────────────────────────────────────────────────────────────────

#[test]
fn sentinel_traits_enable_only_for_terminal_app_editor() {
    assert!(TERMINAL_DELETE_SENTINEL.is_ascii());
    assert!(TERMINAL_DELETE_SENTINEL.ends_with(' '));
    assert!(SENTINEL_LEN > TERMINAL_SENTINEL_MIN_LEN);

    assert!(TextTraits::for_app(ImePurpose::Terminal).delete_sentinel);
    assert!(!TextTraits::for_app(ImePurpose::Normal).delete_sentinel);
    assert!(!TextTraits::for_app(ImePurpose::Password).delete_sentinel);

    let mut plain = TextDoc::new(
        DocKind::PlainField,
        false,
        true,
        Some(&ImeText {
            text: "hi".into(),
            start: 0,
            selection: 2..2,
        }),
        None,
        false,
    );
    assert!(!plain.set_delete_sentinel(true));
    assert_eq!(plain.text_in_range(0, plain.utf16_len()), "hi");

    let mut secure = TextDoc::new(DocKind::SecureField, true, false, None, None, true);
    assert!(!secure.set_delete_sentinel(true));
    assert_eq!(secure.utf16_len(), 0);
    assert_eq!(secure.text_in_range(0, 10), "");
}

#[test]
fn non_terminal_app_editor_remains_empty_and_drops_empty_replace() {
    let mut doc = TextDoc::new(DocKind::AppEditor, false, false, None, None, false);
    assert!(doc.has_text());
    assert_eq!(doc.utf16_len(), 0);
    assert_eq!(doc.selected_range_utf16(), (0, 0));
    assert_eq!(doc.position_from_offset(0, -1), None);
    assert_eq!(doc.text_in_range(0, 10), "");
    assert_eq!(doc.replace_range(0, 0, ""), Vec::new());
    assert_eq!(doc.delete_backward(), vec![plain_backspace()]);
    assert_eq!(doc.utf16_len(), 0);
    assert!(!doc.reconcile(false, false, None, None, false));
}

// ── Initial state, single delete, and repeated held-Delete re-arming ────────────────────────

#[test]
fn terminal_doc_initial_state_and_repeated_delete_backward_rearm_without_churn() {
    let mut doc = terminal_doc();
    assert!(!doc.set_delete_sentinel(true));
    assert!(doc.has_text());
    assert_eq!(doc.utf16_len(), SENTINEL_LEN);
    assert_eq!(doc.selected_range_utf16(), (SENTINEL_LEN, SENTINEL_LEN));
    assert_eq!(doc.marked_range_utf16(), None);
    assert_eq!(
        doc.position_from_offset(SENTINEL_LEN, -1),
        Some(SENTINEL_LEN - 1)
    );
    assert_eq!(doc.position_from_offset(SENTINEL_LEN, 1), None);
    assert_eq!(doc.text_in_range(0, SENTINEL_LEN), TERMINAL_DELETE_SENTINEL);
    assert_eq!(doc.text_in_range(SENTINEL_LEN, SENTINEL_LEN), "");
    assert_eq!(doc.field_byte(0), None);
    assert_eq!(doc.field_byte_ceil(SENTINEL_LEN), None);
    assert_eq!(doc.offset_of_clamped(0), None);
    assert!(!doc.reconcile(false, false, None, None, false));

    // Single delete shrinks the sentinel by 1 so UIKit observes forward progress.
    assert_eq!(doc.delete_backward(), vec![plain_backspace()]);
    assert_eq!(doc.utf16_len(), SENTINEL_LEN - 1);
    assert_eq!(
        doc.selected_range_utf16(),
        (SENTINEL_LEN - 1, SENTINEL_LEN - 1)
    );
    assert!(!doc.reconcile(false, false, None, None, false));

    // Repeated held Delete walks down to `TERMINAL_SENTINEL_MIN_LEN`, then silently re-arms
    // without ever hitting offset 0 or triggering `NotifyDocumentChanged`.
    let mut saw_rearm = 0usize;
    let mut prev_len = doc.utf16_len();
    for _ in 0..(SENTINEL_LEN * 3) {
        assert_eq!(doc.delete_backward(), vec![plain_backspace()]);
        let len = doc.utf16_len();
        assert!(doc.has_text());
        assert!((TERMINAL_SENTINEL_MIN_LEN..=SENTINEL_LEN).contains(&len));
        assert_eq!(doc.selected_range_utf16(), (len, len));
        assert_eq!(doc.position_from_offset(len, -1), Some(len - 1));
        assert!(TERMINAL_DELETE_SENTINEL.starts_with(&doc.text_in_range(0, len)));
        assert!(!doc.reconcile(false, false, None, None, false));
        if len > prev_len {
            assert_eq!(len, SENTINEL_LEN);
            saw_rearm += 1;
        }
        prev_len = len;
    }
    assert!(
        saw_rearm >= 3,
        "expected repeated deletes to re-arm sentinel multiple times"
    );
}

// ── Word-step deletes via `replace_range` and `set_selected_range` + `delete_backward` ──────

#[test]
fn terminal_replace_range_maps_single_vs_word_step_and_rearms() {
    let mut doc = terminal_doc();

    // 5-char word step (`"aaaa "`) -> Alt+Backspace.
    assert_eq!(
        doc.replace_range(SENTINEL_LEN - 5, SENTINEL_LEN, ""),
        vec![word_backspace()]
    );
    assert_eq!(doc.utf16_len(), SENTINEL_LEN - 5);
    assert_eq!(
        doc.selected_range_utf16(),
        (SENTINEL_LEN - 5, SENTINEL_LEN - 5)
    );
    assert!(!doc.reconcile(false, false, None, None, false));

    // 2-char range -> Alt+Backspace.
    let len = doc.utf16_len();
    assert_eq!(doc.replace_range(len - 2, len, ""), vec![word_backspace()]);
    assert_eq!(doc.utf16_len(), len - 2);

    // 1-char range -> plain Backspace (no Alt).
    let len = doc.utf16_len();
    assert_eq!(doc.replace_range(len - 1, len, ""), vec![plain_backspace()]);
    assert_eq!(doc.utf16_len(), len - 1);

    // Empty and out-of-bounds ranges emit nothing.
    let len = doc.utf16_len();
    assert_eq!(doc.replace_range(len, len, ""), Vec::new());
    assert_eq!(doc.replace_range(len + 10, len + 20, ""), Vec::new());
    assert_eq!(doc.utf16_len(), len);

    // Reversed range normalizes cleanly.
    assert_eq!(doc.replace_range(len, len - 4, ""), vec![word_backspace()]);
    assert_eq!(doc.utf16_len(), len - 4);

    // Partially out-of-bounds clamping to 1 char -> plain Backspace; >1 -> Alt+Backspace.
    let len = doc.utf16_len();
    assert_eq!(
        doc.replace_range(len - 1, len + 50, ""),
        vec![plain_backspace()]
    );
    let len = doc.utf16_len();
    assert_eq!(
        doc.replace_range(len - 3, len + 50, ""),
        vec![word_backspace()]
    );

    // Mid-sentinel deletion re-arms immediately so no trailing sentinel remains after the caret.
    assert_eq!(doc.replace_range(20, 25, ""), vec![word_backspace()]);
    assert_eq!(doc.utf16_len(), SENTINEL_LEN);
    assert_eq!(doc.selected_range_utf16(), (SENTINEL_LEN, SENTINEL_LEN));

    // Deleting below `TERMINAL_SENTINEL_MIN_LEN` or wiping the whole sentinel re-arms.
    assert_eq!(
        doc.replace_range(TERMINAL_SENTINEL_MIN_LEN - 2, SENTINEL_LEN, ""),
        vec![word_backspace()]
    );
    assert_eq!(doc.utf16_len(), SENTINEL_LEN);
    assert_eq!(
        doc.replace_range(0, SENTINEL_LEN, ""),
        vec![word_backspace()]
    );
    assert_eq!(doc.utf16_len(), SENTINEL_LEN);
    assert!(!doc.reconcile(false, false, None, None, false));
}

#[test]
fn terminal_set_selected_range_supports_word_delete_and_recovers_stray_selection() {
    let mut doc = terminal_doc();

    // Multi-char selection followed by `delete_backward` emits Alt+Backspace and no `Ime::Select`.
    assert_eq!(
        doc.set_selected_range(SENTINEL_LEN - 5, SENTINEL_LEN),
        Vec::new()
    );
    assert_eq!(doc.selected_range_utf16(), (SENTINEL_LEN - 5, SENTINEL_LEN));
    assert_eq!(doc.delete_backward(), vec![word_backspace()]);
    assert_eq!(doc.utf16_len(), SENTINEL_LEN - 5);
    assert_eq!(
        doc.selected_range_utf16(),
        (SENTINEL_LEN - 5, SENTINEL_LEN - 5)
    );
    assert!(!doc.reconcile(false, false, None, None, false));

    // Single-char selection -> plain Backspace; reversed multi-char selection -> Alt+Backspace.
    let len = doc.utf16_len();
    assert_eq!(doc.set_selected_range(len - 1, len), Vec::new());
    assert_eq!(doc.delete_backward(), vec![plain_backspace()]);
    let len = doc.utf16_len();
    assert_eq!(doc.set_selected_range(len, len - 3), Vec::new());
    assert_eq!(doc.delete_backward(), vec![word_backspace()]);

    // Stray non-empty selection left open across a frame is collapsed and re-armed by `reconcile`.
    let len = doc.utf16_len();
    assert_eq!(doc.set_selected_range(len - 5, len), Vec::new());
    assert!(doc.reconcile(false, false, None, None, false));
    assert_eq!(doc.utf16_len(), SENTINEL_LEN);
    assert_eq!(doc.selected_range_utf16(), (SENTINEL_LEN, SENTINEL_LEN));
    assert_eq!(doc.text_in_range(SENTINEL_LEN, SENTINEL_LEN), "");
}

// ── Composition guards, UTF-16 surrogate math, and sentinel non-leakage ─────────────────────

#[test]
fn terminal_composition_utf16_offsets_and_delete_guards_never_leak_sentinel() {
    let mut doc = terminal_doc();
    // Deplete by 5 first so marked text sits at offset `prefix = SENTINEL_LEN - 5`.
    assert_eq!(
        doc.replace_range(SENTINEL_LEN - 5, SENTINEL_LEN, ""),
        vec![word_backspace()]
    );
    let prefix = SENTINEL_LEN - 5;

    // `"a😀"` is 5 UTF-8 bytes and 3 UTF-16 code units.
    assert_eq!(
        doc.set_marked_text("a😀", (3, 0)),
        vec![KeyboardEdit::Ime(Ime::Preedit(
            "a😀".into(),
            Some((5, 5)),
            Vec::new(),
        ))]
    );
    assert_eq!(doc.utf16_len(), prefix + 3);
    assert_eq!(doc.marked_range_utf16(), Some((prefix, prefix + 3)));
    assert_eq!(doc.selected_range_utf16(), (prefix + 3, prefix + 3));
    assert_eq!(doc.text_in_range(prefix, prefix + 3), "a😀");
    assert!(!doc.reconcile(false, false, None, Some(("a😀", Some((5, 5)))), false));

    // Selection changes and sentinel-only empty deletes are ignored while composing.
    assert_eq!(doc.set_selected_range(0, 5), Vec::new());
    assert_eq!(doc.selected_range_utf16(), (prefix + 3, prefix + 3));
    assert_eq!(doc.replace_range(prefix - 5, prefix, ""), Vec::new());
    assert_eq!(doc.replace_range(prefix, prefix, ""), Vec::new());
    assert_eq!(doc.marked_range_utf16(), Some((prefix, prefix + 3)));

    // `delete_backward` removes the emoji cluster whole without touching the sentinel.
    assert_eq!(
        doc.delete_backward(),
        vec![KeyboardEdit::Ime(Ime::Preedit(
            "a".into(),
            Some((1, 1)),
            Vec::new()
        ))]
    );
    assert_eq!(doc.marked_range_utf16(), Some((prefix, prefix + 1)));

    // Deleting the last marked character clears preedit without emitting `Key::Backspace`.
    assert_eq!(doc.delete_backward(), vec![empty_preedit()]);
    assert_eq!(doc.marked_range_utf16(), None);
    assert_eq!(doc.utf16_len(), prefix);
    assert_eq!(doc.selected_range_utf16(), (prefix, prefix));

    // Deleting at the start of marked text cancels preedit and backspaces once (no Alt).
    let _ = doc.set_marked_text("に", (0, 0));
    assert_eq!(
        doc.delete_backward(),
        vec![empty_preedit(), plain_backspace()]
    );
    assert_eq!(doc.marked_range_utf16(), None);
    assert_eq!(doc.utf16_len(), prefix - 1);

    // Overlapping sentinel + marked empty `replace_range` cancels composition without `Alt+Backspace`.
    let cur = doc.utf16_len();
    let _ = doc.set_marked_text("にほん", (3, 0));
    assert_eq!(
        doc.replace_range(cur - 5, cur + 3, ""),
        vec![empty_preedit()]
    );
    assert_eq!(doc.marked_range_utf16(), None);
    assert_eq!(doc.utf16_len(), SENTINEL_LEN);

    // Surrogate-splitting `replace_range` commits replacement text without leaking sentinel.
    let _ = doc.set_marked_text("a😀", (3, 0));
    assert_eq!(
        doc.replace_range(SENTINEL_LEN, SENTINEL_LEN + 2, "ok"),
        vec![KeyboardEdit::Ime(Ime::Commit("ok".into()))]
    );
    assert_eq!(doc.utf16_len(), SENTINEL_LEN);

    // Non-empty `replace_range` strictly before marked text commits composition first, then emits text.
    let _ = doc.set_marked_text("日本", (2, 0));
    assert_eq!(
        doc.replace_range(SENTINEL_LEN - 5, SENTINEL_LEN, "x"),
        vec![
            KeyboardEdit::FinishComposition,
            KeyboardEdit::Key(KeyEvent::from(Key::Text("x".into()))),
        ]
    );
    assert_eq!(doc.marked_range_utf16(), None);
    assert_eq!(doc.utf16_len(), SENTINEL_LEN);

    // `insert_text` (text, empty cancel, Enter, Tab) and dictation `replace_range` never leak sentinel.
    assert_eq!(doc.delete_backward(), vec![plain_backspace()]);
    assert_eq!(
        doc.insert_text("ls"),
        vec![KeyboardEdit::Key(KeyEvent::from(Key::Text("ls".into())))]
    );
    assert_eq!(doc.utf16_len(), SENTINEL_LEN);
    assert_eq!(
        doc.insert_text("\n"),
        vec![KeyboardEdit::Key(KeyEvent::from(Key::Enter))]
    );
    assert_eq!(
        doc.insert_text("\t"),
        vec![KeyboardEdit::Key(KeyEvent::from(Key::Tab))]
    );
    assert_eq!(
        doc.replace_range(SENTINEL_LEN - 5, SENTINEL_LEN, "dictated"),
        vec![KeyboardEdit::Key(KeyEvent::from(Key::Text(
            "dictated".into()
        )))]
    );
    let _ = doc.set_marked_text("か", (1, 0));
    assert_eq!(
        doc.insert_text("蚊"),
        vec![KeyboardEdit::Ime(Ime::Commit("蚊".into()))]
    );
    assert_eq!(doc.utf16_len(), SENTINEL_LEN);
}

#[test]
fn set_delete_sentinel_shifts_initial_marked_text_and_strips_cleanly() {
    let mut doc = TextDoc::new(
        DocKind::AppEditor,
        false,
        false,
        None,
        Some(("にほん", Some((9, 9)))),
        false,
    );
    assert!(doc.set_delete_sentinel(true));
    assert_eq!(
        doc.marked_range_utf16(),
        Some((SENTINEL_LEN, SENTINEL_LEN + 3))
    );
    assert_eq!(
        doc.selected_range_utf16(),
        (SENTINEL_LEN + 3, SENTINEL_LEN + 3)
    );
    assert_eq!(doc.text_in_range(SENTINEL_LEN, SENTINEL_LEN + 3), "にほん");

    assert!(doc.set_delete_sentinel(false));
    assert_eq!(doc.marked_range_utf16(), Some((0, 3)));
    assert_eq!(doc.selected_range_utf16(), (3, 3));
    assert_eq!(doc.text_in_range(0, 3), "にほん");
}

// ── End-to-end Runtime + SessionManager integration ─────────────────────────────────────────

#[derive(Default)]
struct TermState {
    purpose: ImePurpose,
    ime_log: Vec<String>,
    key_log: Vec<(Key, Mods)>,
}

fn term_view(s: &TermState, _: &mut Cx<TermState>) -> El {
    col().w_full().h_full().child(
        el().key("term")
            .ime_cursor()
            .ime_purpose(s.purpose)
            .size(2.0, 18.0),
    )
}

struct TermHarness {
    rt: Runtime<TermState>,
    sessions: SessionManager,
}

impl TermHarness {
    fn new(purpose: ImePurpose) -> Self {
        let spec = AppSpec::new(
            "TermSentinel",
            (393.0, 852.0),
            TermState::default,
            term_view,
        );
        let app = App::new(spec).on_ime(|s, ev, _| {
            match ev {
                Ime::Preedit(t, ..) => s.ime_log.push(format!("preedit:{t}")),
                Ime::Commit(t) => s.ime_log.push(format!("commit:{t}")),
                _ => {}
            }
            true
        });
        let (spec, _, _, cfg) = app.into_parts(None);
        let mut rt = Runtime::new(
            TermState {
                purpose,
                ..Default::default()
            },
            spec.view,
            (393.0, 852.0),
            Env::new(true, 3.0),
        );
        rt.configure(cfg);
        rt.window_focus(true);
        rt.on_key = Some(|s, ev, _| {
            s.key_log.push((ev.key.clone(), ev.mods));
            true
        });
        let mut h = Self {
            rt,
            sessions: SessionManager::default(),
        };
        h.step();
        h
    }

    fn step(&mut self) -> Vec<SessionEffect> {
        self.rt.frame(1.0 / 60.0);
        let out = self.sessions.sync(sample_runtime(self.rt.core_mut()));
        if let Some(closed) = out.closed_target {
            self.rt.core_mut().queue_keyboard_closed(closed);
        }
        out.effects
    }

    fn active_id(&self) -> SessionId {
        self.sessions.active().expect("active session").id
    }

    fn send(&mut self, f: impl FnOnce(&mut TextDoc) -> Vec<KeyboardEdit>) -> ResponderOutcome {
        let id = self.active_id();
        let out = self.sessions.mutate(id, f).expect("live session");
        for edit in &out.edits {
            self.rt
                .core_mut()
                .queue_keyboard_edit(out.target.clone(), edit.clone());
        }
        out
    }
}

#[test]
fn runtime_terminal_session_delivers_backspace_and_alt_backspace_and_defers_toggle() {
    let mut h = TermHarness::new(ImePurpose::Terminal);
    let id = h.active_id();
    assert!(matches!(
        h.sessions.active().unwrap().target,
        KeyboardTarget::App { .. }
    ));
    assert_eq!(h.sessions.active().unwrap().doc.utf16_len(), SENTINEL_LEN);

    h.send(|d| d.delete_backward());
    h.send(|d| {
        let end = d.utf16_len();
        d.replace_range(end - 5, end, "")
    });
    h.send(|d| d.insert_text("hi"));
    let fx = h.step();
    assert!(
        fx.is_empty(),
        "expected no spurious UIKit effects, got {fx:?}"
    );
    assert_eq!(
        h.rt.state.key_log,
        vec![
            (Key::Backspace, Mods::NONE),
            (Key::Backspace, Mods::ALT),
            (Key::Text("hi".into()), Mods::NONE),
        ]
    );
    assert!(h.rt.state.ime_log.is_empty());

    // Switching Terminal -> Normal while unmarked clears the sentinel and notifies UIKit.
    h.rt.update(|s, _| s.purpose = ImePurpose::Normal);
    let fx = h.step();
    assert_eq!(h.active_id(), id);
    assert_eq!(h.sessions.active().unwrap().doc.utf16_len(), 0);
    assert!(
        fx.iter()
            .any(|e| matches!(e, SessionEffect::NotifyDocumentChanged { id: n } if *n == id))
    );
    assert!(
        fx.iter()
            .any(|e| matches!(e, SessionEffect::ReloadTraits { id: n, .. } if *n == id))
    );

    // Switching Normal -> Terminal while composing defers arming until composition finishes.
    h.send(|d| d.set_marked_text("にほん", (3, 0)));
    h.step();
    h.rt.update(|s, _| s.purpose = ImePurpose::Terminal);
    let fx = h.step();
    assert!(
        fx.is_empty(),
        "sentinel and trait update must wait for composition to finish"
    );
    assert_eq!(
        h.sessions.active().unwrap().doc.marked_range_utf16(),
        Some((0, 3))
    );

    let out = h.send(|d| d.unmark_text());
    assert!(
        out.reload_traits
            .is_some_and(|(n, t)| n == id && t.delete_sentinel)
    );
    let fx = h.step();
    assert!(
        fx.iter()
            .any(|e| matches!(e, SessionEffect::NotifyDocumentChanged { id: n } if *n == id))
    );
    assert_eq!(h.sessions.active().unwrap().doc.utf16_len(), SENTINEL_LEN);
    assert_eq!(h.rt.state.ime_log, vec!["preedit:にほん", "commit:にほん"]);
}
