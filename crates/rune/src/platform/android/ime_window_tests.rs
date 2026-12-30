//! Host-side tests for Android `InputConnection` paragraph-window queries, UTF-16 surrogate-pair
//! conversions, mid-composition queries, `setComposingRegion`, `setSelection`, range-based
//! `deleteSurroundingText` / `deleteSurroundingTextInCodePoints`, `updateSelection`, and
//! paragraph-change `restartInput`.

use crate::edit::{IME_WINDOW_BYTES, ImeText, TextEdit};
use crate::{Cx, El, Env, Key, KeyEvent, Runtime, TextStyle, col, text_input};

use super::editor;
use super::ime_window::{
    ImeEdit, ImeWindow, SelectionState, WindowSync, apply_ime_edit, byte_to_utf16,
    finish_before_text_input, utf16_len, utf16_to_byte_ceil, utf16_to_byte_floor,
};
use super::input::{
    IME_ACTION_UNSPECIFIED, KEYCODE_A, KEYCODE_DEL, KEYCODE_DPAD_DOWN, KEYCODE_DPAD_LEFT,
    KEYCODE_DPAD_RIGHT, KEYCODE_DPAD_UP, KEYCODE_ENTER, KEYCODE_FORWARD_DEL, KEYCODE_INSERT,
    KEYCODE_MOVE_END, KEYCODE_MOVE_HOME, KEYCODE_TAB, META_CTRL_MASK, TextInputAction,
    apply_text_input, apply_text_input_with_driver, map_editor_action, map_key, map_key_event,
};
use super::machine::{self, Effect, Event, State};

#[test]
fn utf16_conversions_handle_accents_cjk_and_surrogate_pairs_without_splitting() {
    // 'a' (1B, 1u16), 'é' (2B, 1u16), '日' (3B, 1u16), '😀' (4B, 2u16), 'b' (1B, 1u16)
    let s = "aé日😀b";
    assert_eq!(utf16_len(s), 6);

    let b_a = 0;
    let b_e = 1;
    let b_cjk = 3;
    let b_emoji = 6;
    let b_b = 10;
    let b_end = 11;

    assert_eq!(byte_to_utf16(s, b_a), 0);
    assert_eq!(byte_to_utf16(s, b_e), 1);
    assert_eq!(byte_to_utf16(s, b_cjk), 2);
    assert_eq!(byte_to_utf16(s, b_emoji), 3);
    assert_eq!(byte_to_utf16(s, b_b), 5);
    assert_eq!(byte_to_utf16(s, b_end), 6);

    // Exact boundaries round-trip for both floor and ceil.
    for (u16_off, byte_off) in [(0, b_a), (1, b_e), (2, b_cjk), (3, b_emoji), (5, b_b), (6, b_end)]
    {
        assert_eq!(utf16_to_byte_floor(s, u16_off), byte_off, "floor({u16_off})");
        assert_eq!(utf16_to_byte_ceil(s, u16_off), byte_off, "ceil({u16_off})");
    }

    // UTF-16 offset 4 falls right between the high and low surrogates of '😀':
    // floor snaps to start of '😀' (byte 6), ceil snaps to end of '😀' (byte 10).
    assert_eq!(utf16_to_byte_floor(s, 4), b_emoji);
    assert_eq!(utf16_to_byte_ceil(s, 4), b_b);

    // Out-of-bounds clamps to s.len().
    assert_eq!(utf16_to_byte_floor(s, 99), b_end);
    assert_eq!(utf16_to_byte_ceil(s, 99), b_end);

    // ZWJ family emoji: 4 supplementary scalars + 3 ZWJs = 11 UTF-16 code units.
    let family = "👨‍👩‍👧‍👦";
    assert_eq!(utf16_len(family), 11);
    for u in 0..=12 {
        assert!(family.is_char_boundary(utf16_to_byte_floor(family, u)));
        assert!(family.is_char_boundary(utf16_to_byte_ceil(family, u)));
        assert!(utf16_to_byte_floor(family, u) <= utf16_to_byte_ceil(family, u));
    }
}

#[test]
fn cursor_queries_never_split_surrogate_pairs_and_respect_selection() {
    let mut w = ImeWindow::default();
    // "a😀b👋c": bytes a=0..1, 😀=1..5, b=5..6, 👋=6..10, c=10..11
    let text = "a😀b👋c".to_owned();
    let _ = w.sync_after_frame(
        true,
        Some(ImeText {
            text,
            start: 0,
            selection: 5..6, // "b" selected
        }),
        None,
        true,
    );

    assert_eq!(w.selected_text().as_deref(), Some("b"));
    assert_eq!(w.window_text().as_deref(), Some("a😀b👋c"));
    let sel = SelectionState {
        sel_start: 3,
        sel_end: 4,
        composing_start: -1,
        composing_end: -1,
    };
    assert_eq!(w.selection_state(), Some(sel));
    assert_eq!(sel.to_array(), [3, 4, -1, -1]);

    // Before "b" is "a😀" (3 UTF-16 units; 😀 is 2 units).
    assert_eq!(w.text_before_cursor(-1), None);
    assert_eq!(w.text_before_cursor(0).as_deref(), Some(""));
    // Requesting 1 UTF-16 unit before '😀' must NOT split its surrogate pair or exceed 1 unit.
    assert_eq!(w.text_before_cursor(1).as_deref(), Some(""));
    assert_eq!(w.text_before_cursor(2).as_deref(), Some("😀"));
    assert_eq!(w.text_before_cursor(3).as_deref(), Some("a😀"));
    assert_eq!(w.text_before_cursor(100).as_deref(), Some("a😀"));

    // After "b" is "👋c" (3 UTF-16 units; 👋 is 2 units).
    assert_eq!(w.text_after_cursor(-1), None);
    assert_eq!(w.text_after_cursor(0).as_deref(), Some(""));
    assert_eq!(w.text_after_cursor(1).as_deref(), Some(""));
    assert_eq!(w.text_after_cursor(2).as_deref(), Some("👋"));
    assert_eq!(w.text_after_cursor(3).as_deref(), Some("👋c"));
    assert_eq!(w.text_after_cursor(100).as_deref(), Some("👋c"));
}

#[test]
fn mid_composition_queries_answer_from_pre_composition_window() {
    let mut w = ImeWindow::default();
    // Pre-composition snapshot: "hello " with caret at end.
    let sync = w.sync_after_frame(
        true,
        Some(ImeText {
            text: "hello ".into(),
            start: 0,
            selection: 6..6,
        }),
        None,
        true,
    );
    assert_eq!(sync, WindowSync::NONE);

    // Next frame: composition opens with "😀x"; RuntimeCore::ime_text() is None while composing!
    let sync = w.sync_after_frame(true, None, Some(("😀x", Some((5, 5)))), false);
    assert!(w.is_composing());
    assert_eq!(
        sync,
        WindowSync {
            restart_input: false,
            update_selection: Some(SelectionState {
                sel_start: 9,       // 6 + 2 + 1
                sel_end: 9,
                composing_start: 6,
                composing_end: 9,
            }),
        }
    );
    assert_eq!(w.window_text().as_deref(), Some("hello 😀x"));
    assert_eq!(w.text_before_cursor(100).as_deref(), Some("hello 😀x"));
    assert_eq!(w.text_after_cursor(100).as_deref(), Some(""));
    assert_eq!(w.selected_text(), None);

    // Idle frame with same preedit emits no redundant updateSelection.
    let idle = w.sync_after_frame(true, None, Some(("😀x", Some((5, 5)))), false);
    assert_eq!(idle, WindowSync::NONE);
}

struct EditorState {
    edit: TextEdit,
    secret: TextEdit,
    readonly: TextEdit,
}

fn editor_view(s: &EditorState, _: &mut Cx<EditorState>) -> El {
    col()
        .size(320.0, 240.0)
        .child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("edit")
                .label("Editor")
                .on_edit(|st: &mut EditorState| &mut st.edit)
                .on_submit(|st: &mut EditorState, _| {
                    st.edit.insert("\n");
                })
                .size(280.0, 100.0),
        )
        .child(
            text_input(&s.secret, TextStyle::new(14.0, 400.0))
                .key("secret")
                .label("Password")
                .on_edit(|st: &mut EditorState| &mut st.secret)
                .size(280.0, 40.0),
        )
        .child(
            text_input(&s.readonly, TextStyle::new(14.0, 400.0))
                .key("readonly")
                .label("Read only")
                .read_only(true)
                .size(280.0, 40.0),
        )
}

struct TestHost {
    rt: Runtime<EditorState>,
    ime_window: ImeWindow,
    machine: State,
}

impl TestHost {
    fn new(initial: &str) -> Self {
        let edit = TextEdit::new(initial);
        let mut secret = TextEdit::new("top-secret");
        secret.set_secure(true);
        let readonly = TextEdit::new("read-only");
        let state = EditorState {
            edit,
            secret,
            readonly,
        };
        let mut rt = Runtime::new(state, editor_view, (320.0, 240.0), Env::new(true, 2.0));
        rt.frame(0.016);
        let mut host = State::default();
        let _ = machine::step(&mut host, Event::Resumed);
        let _ = machine::step(
            &mut host,
            Event::SurfaceCreated {
                width_px: 640,
                height_px: 480,
                scale: 2.0,
                dark: true,
            },
        );
        Self {
            rt,
            ime_window: ImeWindow::default(),
            machine: host,
        }
    }

    fn focused(initial: &str) -> Self {
        let mut h = Self::new(initial);
        let _ = h.focus_at(20.0);
        h
    }

    fn focus_at(&mut self, y: f32) -> (Vec<Effect>, WindowSync) {
        self.rt.pointer_down(260.0, y);
        self.rt.pointer_up(260.0, y);
        self.step_frame()
    }

    fn step_frame(&mut self) -> (Vec<Effect>, WindowSync) {
        let _ = machine::step(&mut self.machine, Event::Frame);
        self.rt.frame(0.016);
        let core = self.rt.core_mut();
        let ed = editor::sample_editor(core);
        let ime_allowed = ed.config.is_some();
        let prev_start = if ed.reset { None } else { self.ime_window.origin() };
        let ime_text = if ime_allowed { core.ime_text_window(prev_start) } else { None };
        let preedit = if ime_allowed { core.focused_preedit() } else { None };
        let window_sync =
            self.ime_window
                .sync_after_frame(ime_allowed, ime_text, preedit, ed.reset);
        let effects: Vec<_> = machine::step(
            &mut self.machine,
            Event::FrameDone {
                drew: true,
                animating: false,
                wake_after_secs: None,
                editor: ed.config,
                ime_restart: ed.reset || window_sync.restart_input,
                field_tap: ed.field_tap,
            },
        )
        .into_iter()
        .collect();
        (effects, window_sync)
    }

    fn ime_edit(&mut self, edit: ImeEdit) -> bool {
        apply_ime_edit(self.rt.core_mut(), &mut self.ime_window, edit)
    }

    fn set_selection(&mut self, a: usize, b: usize) {
        self.rt.state.edit.set_selection(a, b);
        self.rt.invalidate();
        let _ = self.step_frame();
    }

    fn compose_at(&mut self, caret: i32, start: i32, end: i32) {
        assert!(self.ime_edit(ImeEdit::SetSelection { start: caret, end: caret }));
        let _ = self.step_frame();
        assert!(self.ime_edit(ImeEdit::SetComposingRegion { start, end }));
        let _ = self.step_frame();
        assert!(self.ime_window.is_composing());
    }

    fn edit_state(&self) -> (&str, (usize, usize), Option<(&str, Option<(usize, usize)>)>) {
        (&self.rt.state.edit.text, self.rt.state.edit.range(), self.rt.state.edit.preedit())
    }

    fn send_text_input(&mut self, action: TextInputAction) -> bool {
        let ime_window = &mut self.ime_window;
        self.rt.with_scoped_driver(|core, app| {
            let mut ok = finish_before_text_input(core, ime_window, &action);
            ok |= apply_text_input_with_driver(core, app, action);
            ok
        })
    }
}

#[test]
fn gboard_suggestion_pick_replaces_composing_word_without_duplication() {
    let mut h = TestHost::new("hi ");
    let (effects, _sync) = h.focus_at(20.0);
    assert!(matches!(effects.as_slice(), [Effect::SetIme { editor: Some(_), restart: true }]));
    assert_eq!(h.ime_window.text_before_cursor(100).as_deref(), Some("hi "));

    // Type 'w', 'o' via setComposingText.
    assert!(h.ime_edit(ImeEdit::SetComposingText {
        text: "w".into(),
        new_cursor_position: 1,
    }));
    // Optimistic query before next frame already sees "hi w".
    assert_eq!(h.ime_window.text_before_cursor(100).as_deref(), Some("hi w"));
    let (effects, sync) = h.step_frame();
    assert!(effects.is_empty());
    assert_eq!(
        sync.update_selection,
        Some(SelectionState {
            sel_start: 4,
            sel_end: 4,
            composing_start: 3,
            composing_end: 4,
        })
    );

    assert!(h.ime_edit(ImeEdit::SetComposingText {
        text: "wo".into(),
        new_cursor_position: 1,
    }));
    let (_, sync) = h.step_frame();
    assert_eq!(
        sync.update_selection,
        Some(SelectionState {
            sel_start: 5,
            sel_end: 5,
            composing_start: 3,
            composing_end: 5,
        })
    );

    // Pick Gboard suggestion "world ": replaces preedit with zero duplication.
    assert!(h.ime_edit(ImeEdit::CommitText("world ".into())));
    assert_eq!(h.ime_window.text_before_cursor(100).as_deref(), Some("hi world "));
    let (effects, sync) = h.step_frame();
    assert!(effects.is_empty());
    assert_eq!(h.rt.state.edit.text, "hi world ");
    assert_eq!(h.rt.state.edit.preedit(), None);
    assert_eq!(
        sync.update_selection,
        Some(SelectionState {
            sel_start: 9,
            sel_end: 9,
            composing_start: -1,
            composing_end: -1,
        })
    );

    // Same-frame batch: setComposingText + finishComposingText updates shadow and commits cleanly
    // without triggering restartInput.
    assert!(h.ime_edit(ImeEdit::SetComposingText {
        text: "ok".into(),
        new_cursor_position: 1,
    }));
    assert!(h.ime_edit(ImeEdit::FinishComposingText));
    assert!(!h.ime_window.is_composing());
    assert_eq!(h.ime_window.text_before_cursor(100).as_deref(), Some("hi world ok"));
    let (effects, sync) = h.step_frame();
    assert!(effects.is_empty(), "finishComposingText must not restartInput");
    assert!(!sync.restart_input);
    assert_eq!(h.rt.state.edit.text, "hi world ok");
    assert_eq!(
        sync.update_selection,
        Some(SelectionState {
            sel_start: 11,
            sel_end: 11,
            composing_start: -1,
            composing_end: -1,
        })
    );
}

#[test]
fn backspace_into_word_recompose_and_replace_keeps_caret_in_place() {
    let mut h = TestHost::new("hello ");
    let _ = h.focus_at(20.0);

    // Batch: Gboard deletes trailing space, reads word before cursor, marks it composing.
    assert!(h.ime_edit(ImeEdit::DeleteSurrounding {
        before: 1,
        after: 0,
        in_code_points: false,
    }));
    assert_eq!(h.ime_window.text_before_cursor(100).as_deref(), Some("hello"));
    assert!(h.ime_edit(ImeEdit::SetComposingRegion { start: 0, end: 5 }));
    let (_, sync) = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "hello");
    assert_eq!(h.rt.state.edit.preedit(), Some(("hello", Some((5, 5)))));
    assert_eq!(
        sync.update_selection,
        Some(SelectionState {
            sel_start: 5,
            sel_end: 5,
            composing_start: 0,
            composing_end: 5,
        })
    );

    // User types 'p' -> Gboard updates composing text to "hellop" then picks "help".
    assert!(h.ime_edit(ImeEdit::SetComposingText {
        text: "hellop".into(),
        new_cursor_position: 1,
    }));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.display().0, "hellop");

    assert!(h.ime_edit(ImeEdit::CommitText("help".into())));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "help");
    assert_eq!(h.rt.state.edit.preedit(), None);
}

#[test]
fn set_composing_region_mid_word_keeps_caret_and_empty_edit_deletes_region() {
    let mut h = TestHost::new("café 😀 world");
    let _ = h.focus_at(20.0);

    // Move caret inside "😀" -> right after "😀" (UTF-16 offset: c=0,a=1,f=2,é=3,' '=4,😀=5..7).
    assert!(h.ime_edit(ImeEdit::SetSelection { start: 7, end: 7 }));
    let _ = h.step_frame();
    assert_eq!(h.ime_window.text_before_cursor(100).as_deref(), Some("café 😀"));
    assert_eq!(h.ime_window.text_after_cursor(100).as_deref(), Some(" world"));

    // Mark "😀" (UTF-16 5..7) as composing region; caret stays at end of "😀".
    assert!(h.ime_edit(ImeEdit::SetComposingRegion { start: 5, end: 7 }));
    let (_, sync) = h.step_frame();
    assert_eq!(h.rt.state.edit.preedit(), Some(("😀", Some((4, 4)))));
    assert_eq!(
        sync.update_selection,
        Some(SelectionState {
            sel_start: 7,
            sel_end: 7,
            composing_start: 5,
            composing_end: 7,
        })
    );

    // Backspacing the last char of a recomposed region sends empty setComposingText: must delete "😀"!
    assert!(h.ime_edit(ImeEdit::SetComposingText {
        text: String::new(),
        new_cursor_position: 1,
    }));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "café  world");
    assert_eq!(h.rt.state.edit.preedit(), None);

    // Move caret into the middle of "café" (UTF-16 offset 2: "ca|fé"), then setComposingRegion(0, 4).
    assert!(h.ime_edit(ImeEdit::SetSelection { start: 2, end: 2 }));
    let _ = h.step_frame();
    assert!(h.ime_edit(ImeEdit::SetComposingRegion { start: 0, end: 4 }));
    let (_, sync) = h.step_frame();
    assert_eq!(h.rt.state.edit.preedit(), Some(("café", Some((2, 2)))));
    assert_eq!(
        sync.update_selection,
        Some(SelectionState {
            sel_start: 2,
            sel_end: 2,
            composing_start: 0,
            composing_end: 4,
        })
    );

    // Back-to-back setComposingRegion(0, 2) finishes previous region first so Ime::Select runs cleanly.
    assert!(h.ime_edit(ImeEdit::SetComposingRegion { start: 0, end: 2 }));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.preedit(), Some(("ca", Some((2, 2)))));

    // Empty commitText deletes the recomposed region "ca".
    assert!(h.ime_edit(ImeEdit::CommitText(String::new())));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "fé  world");
}

#[test]
fn delete_surrounding_handles_utf16_emoji_code_points_and_selection_exclusion() {
    let mut h = TestHost::new("a😀b👋c");
    let _ = h.focus_at(20.0);

    // Caret after "a😀" (UTF-16 offset 3): deleteSurroundingText(1, 0) tries to split surrogate ->
    // expands to take whole "😀" cleanly instead of getting stuck.
    assert!(h.ime_edit(ImeEdit::SetSelection { start: 3, end: 3 }));
    let _ = h.step_frame();
    assert!(h.ime_edit(ImeEdit::DeleteSurrounding {
        before: 1,
        after: 0,
        in_code_points: false,
    }));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "ab👋c");

    // Caret after "ab" (UTF-16 offset 2): deleteSurroundingTextInCodePoints(0, 1) deletes "👋" (1 scalar).
    assert!(h.ime_edit(ImeEdit::SetSelection { start: 2, end: 2 }));
    let _ = h.step_frame();
    assert!(h.ime_edit(ImeEdit::DeleteSurrounding {
        before: 0,
        after: 1,
        in_code_points: true,
    }));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "abc");

    // Non-empty selection "b" (1..2) in "abc": deleteSurroundingText(1, 1) deletes "a" and "c",
    // preserving the selected "b" per Android's InputConnection contract.
    assert!(h.ime_edit(ImeEdit::SetSelection { start: 1, end: 2 }));
    let _ = h.step_frame();
    assert_eq!(h.ime_window.selected_text().as_deref(), Some("b"));
    assert!(h.ime_edit(ImeEdit::DeleteSurrounding {
        before: 1,
        after: 1,
        in_code_points: false,
    }));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "b");
    assert_eq!(h.ime_window.selected_text().as_deref(), Some("b"));
}

#[test]
fn newline_edit_keeps_origin_inside_budget_and_col0_delete_merges_lines() {
    let mut h = TestHost::new("line1");
    let _ = h.focus_at(20.0);
    assert_eq!(h.ime_window.window_text().as_deref(), Some("line1"));

    // Press Enter inside the 4 KiB window -> origin stays at 0 (no restartInput).
    let enter = map_key_event(KEYCODE_ENTER, 0, 0, 0).unwrap();
    assert!(apply_text_input(
        h.rt.core_mut(),
        TextInputAction::key_down(enter, false),
    ));
    let (effects, sync) = h.step_frame();
    assert!(effects.is_empty());
    assert!(!sync.restart_input, "staying inside the 4 KiB window must not restartInput");
    assert_eq!(h.ime_window.origin(), Some(0));
    assert_eq!(h.ime_window.window_text().as_deref(), Some("line1\n"));
    assert_eq!(
        sync.update_selection,
        Some(SelectionState { sel_start: 6, sel_end: 6, composing_start: -1, composing_end: -1 })
    );

    // Type "line2" on line 2 -> offsets stay in the same window basis, no restartInput.
    assert!(h.ime_edit(ImeEdit::CommitText("line2".into())));
    let (effects, sync) = h.step_frame();
    assert!(effects.is_empty());
    assert!(!sync.restart_input);
    assert_eq!(h.ime_window.window_text().as_deref(), Some("line1\nline2"));
    assert_eq!(
        sync.update_selection,
        Some(SelectionState { sel_start: 11, sel_end: 11, composing_start: -1, composing_end: -1 })
    );

    // Move to column 0 of line 2 (UTF-16 offset 6) and deleteSurroundingText(1, 0): removes '\n'
    // cleanly inside the window without restarting input.
    assert!(h.ime_edit(ImeEdit::SetSelection { start: 6, end: 6 }));
    let _ = h.step_frame();
    assert!(h.ime_edit(ImeEdit::DeleteSurrounding { before: 1, after: 0, in_code_points: false }));
    let (effects, sync) = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "line1line2");
    assert!(effects.is_empty());
    assert!(!sync.restart_input);
    assert_eq!(h.ime_window.window_text().as_deref(), Some("line1line2"));
    assert_eq!(
        sync.update_selection,
        Some(SelectionState { sel_start: 5, sel_end: 5, composing_start: -1, composing_end: -1 })
    );
}

#[test]
fn secure_and_read_only_fields_never_expose_ime_window_text() {
    let mut h = TestHost::new("plain");
    let _ = h.focus_at(20.0);
    assert!(h.ime_window.is_active());

    // Focus secure password field (second child, y = 120).
    let _ = h.focus_at(120.0);
    assert!(!h.ime_window.is_active());
    assert_eq!(h.ime_window.window_text(), None);
    assert_eq!(h.ime_window.text_before_cursor(100), None);
    assert_eq!(h.ime_window.text_after_cursor(100), None);
    assert_eq!(h.ime_window.selected_text(), None);
    assert_eq!(h.ime_window.selection_state(), None);

    // Focus read-only field (third child, y = 160).
    let _ = h.focus_at(160.0);
    assert!(!h.ime_window.is_active());
    assert_eq!(h.ime_window.window_text(), None);

    // Blurring clears window state cleanly.
    h.rt.key(KeyEvent::from(Key::Escape));
    let _ = h.step_frame();
    assert!(!h.ime_window.is_active());
}

#[test]
fn finish_composing_on_committed_window_preserves_anchor_for_same_batch_autocorrect() {
    // Reproduces Android API 34+ InputConnection.replaceText / Gboard suggestion chip pick:
    // finishComposingText -> setSelection -> commitText in one batch when no composition is open.
    let mut h = TestHost::new("helo");
    let _ = h.focus_at(20.0);
    assert!(h.ime_window.is_active());
    assert!(!h.ime_window.is_composing());
    assert_eq!(h.ime_window.window_text().as_deref(), Some("helo"));

    // 1. finishComposingText on a Committed window must NOT drop the window to Inactive.
    assert!(h.ime_edit(ImeEdit::FinishComposingText));
    assert!(h.ime_window.is_active());
    assert_eq!(h.ime_window.window_text().as_deref(), Some("helo"));

    // 2. Same-batch setSelection(3, 4) selects "o".
    assert!(h.ime_edit(ImeEdit::SetSelection { start: 3, end: 4 }));
    assert_eq!(h.ime_window.selected_text().as_deref(), Some("o"));

    // 3. Same-batch commitText("lo ") replaces "o" -> "hello " (not "helolo ").
    assert!(h.ime_edit(ImeEdit::CommitText("lo ".into())));
    assert_eq!(h.ime_window.window_text().as_deref(), Some("hello "));

    let (effects, sync) = h.step_frame();
    assert!(effects.is_empty());
    assert!(!sync.restart_input);
    assert_eq!(h.rt.state.edit.text, "hello ");
    assert_eq!(h.rt.state.edit.preedit(), None);
    assert_eq!(
        sync.update_selection,
        Some(SelectionState {
            sel_start: 6,
            sel_end: 6,
            composing_start: -1,
            composing_end: -1,
        })
    );
}

#[test]
fn finish_composing_preserves_nonzero_window_anchor_and_composing_replace_batch() {
    // Prefix > IME_WINDOW_BYTES so the active window has a non-zero byte origin.
    let prefix = format!("{}\n", "a".repeat(IME_WINDOW_BYTES + 200));
    let mut h = TestHost::new(&prefix);
    let _ = h.focus_at(20.0);
    h.set_selection(prefix.len(), prefix.len());
    let origin = h.ime_window.origin().expect("active window");
    assert!(origin > 0);
    let base_u16 = h.ime_window.selection_state().unwrap().sel_start;

    // Compose "😀helo" (UTF-16 delta: 😀=0..2, h=2, e=3, l=4, o=5), then in one batch:
    // finishComposingText -> redundant finishComposingText -> setSelection -> commitText("lo ").
    assert!(h.ime_edit(ImeEdit::SetComposingText {
        text: "😀helo".into(),
        new_cursor_position: 1,
    }));
    assert!(h.ime_window.is_composing());
    assert!(h.ime_edit(ImeEdit::FinishComposingText));
    assert!(h.ime_window.is_active());
    assert!(!h.ime_window.is_composing());

    // Second finishComposingText while already Committed must keep the non-zero origin intact.
    assert!(h.ime_edit(ImeEdit::FinishComposingText));
    assert_eq!(h.ime_window.origin(), Some(origin));

    assert!(h.ime_edit(ImeEdit::SetSelection { start: base_u16 + 5, end: base_u16 + 6 }));
    assert_eq!(h.ime_window.selected_text().as_deref(), Some("o"));
    assert!(h.ime_edit(ImeEdit::CommitText("lo ".into())));

    let (effects, sync) = h.step_frame();
    assert!(effects.is_empty());
    assert!(!sync.restart_input);
    assert_eq!(h.rt.state.edit.text, format!("{prefix}😀hello "));
    assert_eq!(h.rt.state.edit.preedit(), None);
    assert_eq!(
        sync.update_selection,
        Some(SelectionState {
            sel_start: base_u16 + 8, // 😀(2) + "hello "(6)
            sel_end: base_u16 + 8,
            composing_start: -1,
            composing_end: -1,
        })
    );
}

#[test]
fn finish_composing_on_inactive_window_stays_inactive_and_still_emits_finish() {
    let mut w = ImeWindow::default();
    assert!(!w.is_active());
    let actions = w.apply_edit(ImeEdit::FinishComposingText);
    assert_eq!(actions, vec![TextInputAction::FinishCompositionFromIme]);
    assert!(!w.is_active());
}

#[test]
fn spacebar_cursor_gesture_crosses_newline_both_directions_including_emoji_and_crlf() {
    // Reproduces anomalyco/rune#4360: "dagk\nhell", caret at end of line 1 (offset 4).
    let mut h = TestHost::new("dagk\nhell");
    let _ = h.focus_at(20.0);
    h.set_selection(4, 4);
    assert_eq!(h.ime_window.window_text().as_deref(), Some("dagk\nhell"));
    assert_eq!(h.ime_window.selection_state().unwrap().sel_start, 4);

    // Swipe right past '\n' into line 2: setSelection(5, 5) then (6, 6), zero restartInput.
    for target in [5, 6] {
        assert!(h.ime_edit(ImeEdit::SetSelection { start: target, end: target }));
        let (effects, sync) = h.step_frame();
        assert!(effects.is_empty());
        assert!(!sync.restart_input);
        assert_eq!(h.rt.state.edit.range(), (target as usize, target as usize));
    }

    // Swipe left from start of line 2 (offset 5) back past '\n' onto line 1 (offset 4, then 3).
    for target in [5, 4, 3] {
        assert!(h.ime_edit(ImeEdit::SetSelection { start: target, end: target }));
        let (effects, sync) = h.step_frame();
        assert!(effects.is_empty());
        assert!(!sync.restart_input);
        assert_eq!(h.rt.state.edit.range(), (target as usize, target as usize));
    }

    // Surrogate-pair emoji flanking '\n': "a😀\n👋b"
    // UTF-16: a=0, 😀=1..3, '\n'=3, 👋=4..6, b=6 | bytes: a=0, 😀=1..5, '\n'=5, 👋=6..10, b=10
    let mut e = TestHost::new("a😀\n👋b");
    let _ = e.focus_at(20.0);
    e.set_selection(5, 5); // end of line 1, right before '\n'
    assert_eq!(e.ime_window.selection_state().unwrap().sel_start, 3);
    assert!(e.ime_edit(ImeEdit::SetSelection { start: 4, end: 4 }));
    let (_, sync) = e.step_frame();
    assert!(!sync.restart_input);
    assert_eq!(e.rt.state.edit.range(), (6, 6)); // start of '👋' on line 2
    assert!(e.ime_edit(ImeEdit::SetSelection { start: 3, end: 3 }));
    let _ = e.step_frame();
    assert_eq!(e.rt.state.edit.range(), (5, 5)); // back before '\n'
    // Mid-surrogate offset 2 snaps cleanly to start of '😀' (byte 1).
    assert!(e.ime_edit(ImeEdit::SetSelection { start: 2, end: 2 }));
    let _ = e.step_frame();
    assert_eq!(e.rt.state.edit.range(), (1, 1));

    // CRLF: "dagk\r\nhell" (bytes/UTF-16: dagk=0..4, \r=4, \n=5, hell=6..10).
    let mut crlf = TestHost::new("dagk\r\nhell");
    let _ = crlf.focus_at(20.0);
    crlf.set_selection(4, 4);
    assert!(crlf.ime_edit(ImeEdit::SetSelection { start: 6, end: 6 }));
    let (_, sync) = crlf.step_frame();
    assert!(!sync.restart_input);
    assert_eq!(crlf.rt.state.edit.range(), (6, 6));
    assert!(crlf.ime_edit(ImeEdit::SetSelection { start: 4, end: 4 }));
    let _ = crlf.step_frame();
    assert_eq!(crlf.rt.state.edit.range(), (4, 4));
}

#[test]
fn window_origin_holds_across_lines_inside_budget_and_slides_on_long_doc() {
    let doc = "line123456\n".repeat(1000); // 11,000 bytes
    let mut h = TestHost::new(&doc);
    let _ = h.focus_at(20.0);
    h.set_selection(0, 0);
    assert_eq!(h.ime_window.origin(), Some(0));

    // Move across lines inside the budget margin without triggering restartInput.
    let margin = IME_WINDOW_BYTES / 8;
    let comfortable = IME_WINDOW_BYTES - margin;
    for pos in [11, 55, 550, 1650, comfortable] {
        assert!(h.ime_edit(ImeEdit::SetSelection { start: pos as i32, end: pos as i32 }));
        let (effects, sync) = h.step_frame();
        assert!(effects.is_empty(), "unexpected restart at pos={pos}");
        assert!(!sync.restart_input, "origin must hold at pos={pos}");
        assert_eq!(h.ime_window.origin(), Some(0));
    }

    // Stepping past the margin slides the window origin and triggers restartInput once.
    let past = comfortable + 1;
    assert!(h.ime_edit(ImeEdit::SetSelection { start: past as i32, end: past as i32 }));
    let (effects, sync) = h.step_frame();
    assert!(sync.restart_input, "leaving the budget margin must request restartInput");
    assert_eq!(sync.update_selection, None);
    assert!(matches!(effects.as_slice(), [Effect::SetIme { editor: Some(_), restart: true }]));
    let new_origin = h.ime_window.origin().unwrap();
    assert!(new_origin > 0);
    assert_eq!(h.rt.state.edit.range(), (past, past));

    // Stepping back 1 byte immediately stays anchored to the new origin (hysteresis).
    let back_u16 = (comfortable - new_origin) as i32;
    assert!(h.ime_edit(ImeEdit::SetSelection { start: back_u16, end: back_u16 }));
    let (effects, sync) = h.step_frame();
    assert!(effects.is_empty());
    assert!(!sync.restart_input);
    assert_eq!(h.ime_window.origin(), Some(new_origin));

    // Deleting before offset 0 of a non-zero window falls back to Key::Backspace across the edge.
    assert!(h.ime_edit(ImeEdit::SetSelection { start: 0, end: 0 }));
    assert!(h.ime_edit(ImeEdit::DeleteSurrounding { before: 1, after: 0, in_code_points: false }));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.text.len(), doc.len() - 1);
}

#[test]
fn active_composition_near_and_across_newlines_stays_consistent() {
    let mut h = TestHost::new("dagk\nhell");
    let _ = h.focus_at(20.0);
    h.set_selection(4, 4);

    // Open composition at end of line 1: text_after_cursor still exposes "\nhell".
    assert!(h.ime_edit(ImeEdit::SetComposingText { text: "x".into(), new_cursor_position: 1 }));
    let (_, sync) = h.step_frame();
    assert!(!sync.restart_input);
    assert_eq!(h.ime_window.text_before_cursor(20).as_deref(), Some("dagkx"));
    assert_eq!(h.ime_window.text_after_cursor(20).as_deref(), Some("\nhell"));

    // Swipe past '\n' while composing finishes the preedit and lands on line 2 with no restart.
    assert!(h.ime_edit(ImeEdit::SetSelection { start: 6, end: 6 }));
    let (effects, sync) = h.step_frame();
    assert!(effects.is_empty());
    assert!(!sync.restart_input);
    assert_eq!(h.rt.state.edit.text, "dagkx\nhell");
    assert_eq!(h.rt.state.edit.range(), (6, 6));

    // setComposingRegion spanning '\n' ("kx\nhe", UTF-16 3..8) preserves offsets across lines.
    assert!(h.ime_edit(ImeEdit::SetComposingRegion { start: 3, end: 8 }));
    let (_, sync) = h.step_frame();
    assert!(!sync.restart_input);
    assert_eq!(h.rt.state.edit.preedit(), Some(("kx\nhe", Some((3, 3)))));
    assert_eq!(
        sync.update_selection,
        Some(SelectionState { sel_start: 6, sel_end: 6, composing_start: 3, composing_end: 8 })
    );
}

#[test]
fn huge_document_stays_bounded_and_oversized_selection_degrades_cleanly() {
    let doc = "😀line\r\n".repeat(7000); // 70,000 bytes (> 64 KiB)
    let mut h = TestHost::new(&doc);
    let _ = h.focus_at(20.0);
    let mid = doc.floor_char_boundary(doc.len() / 2);
    h.set_selection(mid, mid);
    let wt = h.ime_window.window_text().unwrap();
    assert!(wt.len() <= IME_WINDOW_BYTES);
    assert!(wt.contains("\r\n"));

    // Select All (> 64 KiB) never clones the whole document; commitText still replaces all text.
    h.set_selection(0, doc.len());
    assert!(!h.ime_window.is_active());
    assert!(h.ime_edit(ImeEdit::CommitText("fresh".into())));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "fresh");
    assert_eq!(h.ime_window.window_text().as_deref(), Some("fresh"));
}

#[test]
fn navigation_keys_finish_composing_region_at_visible_cursor() {
    let send_key = |h: &mut TestHost, code: i32| {
        let mapped = map_key(code, 0, 0, 0).expect("mapped key");
        assert!(h.send_text_input(TextInputAction::mapped_key_down(mapped, false)));
    };

    let text = "hello wonderful world of cursors";
    let mut h = TestHost::focused(text);

    // Three Left presses from "hello w|onderful" cross out of the composed word without
    // duplicating or misplacing "wonderful".
    h.compose_at(7, 6, 15);
    assert_eq!(h.rt.state.edit.preedit(), Some(("wonderful", Some((1, 1)))));
    let non_edit = TextInputAction::key_down(KeyEvent::from(Key::Function(5)), false);
    assert!(!finish_before_text_input(h.rt.core_mut(), &mut h.ime_window, &non_edit));
    assert!(h.ime_window.is_composing());

    for _ in 0..3 { send_key(&mut h, KEYCODE_DPAD_LEFT); }
    let (_, sync) = h.step_frame();
    assert_eq!(h.edit_state(), (text, (4, 4), None));
    assert!(!h.ime_window.is_composing() && !sync.restart_input);
    assert_eq!(sync.update_selection, Some(SelectionState { sel_start: 4, sel_end: 4, composing_start: -1, composing_end: -1 }));

    // Right, Home, and End commit at the visible cursor before moving (single line so Home/End
    // agree across host key platforms).
    let single = "hello wonderful";
    let mut s = TestHost::focused(single);
    for (code, expected) in [(KEYCODE_DPAD_RIGHT, 10), (KEYCODE_MOVE_HOME, 0), (KEYCODE_MOVE_END, 15)] {
        s.compose_at(9, 6, 15);
        send_key(&mut s, code);
        let _ = s.step_frame();
        assert_eq!(s.edit_state(), (single, (expected, expected), None));
    }

    // Down and Up likewise commit at the visible cursor before moving between lines.
    let multi = "hello wonderful\nsecond line";
    let mut m = TestHost::focused(multi);
    m.compose_at(9, 6, 15);
    send_key(&mut m, KEYCODE_DPAD_DOWN);
    let _ = m.step_frame();
    assert_eq!((m.rt.state.edit.text.as_str(), m.rt.state.edit.preedit()), (multi, None));
    assert!(m.rt.state.edit.range().0 >= 16);

    m.compose_at(19, 16, 22);
    send_key(&mut m, KEYCODE_DPAD_UP);
    let _ = m.step_frame();
    assert_eq!((m.rt.state.edit.text.as_str(), m.rt.state.edit.preedit()), (multi, None));
    assert!(m.rt.state.edit.range().0 <= 15);
}

#[test]
fn finish_composing_and_empty_region_keep_interior_caret_for_onscreen_edits() {
    let base = "hello wonderful day";

    // On-screen letter: finishComposingText -> commitText("t") at interior, start, and end.
    for (caret, expected, pos) in [(10, "hello wondterful day", 11), (6, "hello twonderful day", 7), (15, "hello wonderfult day", 16)] {
        let mut h = TestHost::focused(base);
        h.compose_at(caret, 6, 15);
        assert!(h.ime_edit(ImeEdit::FinishComposingText) && h.ime_edit(ImeEdit::CommitText("t".into())));
        let (_, sync) = h.step_frame();
        assert_eq!(h.edit_state(), (expected, (pos, pos), None));
        assert!(!sync.restart_input);
    }

    // On-screen Backspace (and repeat): finishComposingText -> deleteSurroundingText stays in sync.
    let mut h = TestHost::focused(base);
    h.compose_at(10, 6, 15);
    assert!(h.ime_edit(ImeEdit::FinishComposingText));
    for (expected, pos) in [("hello wonerful day", 9), ("hello woerful day", 8)] {
        assert!(h.ime_edit(ImeEdit::DeleteSurrounding { before: 1, after: 0, in_code_points: false }));
        let _ = h.step_frame();
        assert_eq!(h.edit_state(), (expected, (pos, pos), None));
    }

    // Empty setComposingRegion removes the composing span without moving the interior caret.
    let mut h = TestHost::focused(base);
    h.compose_at(10, 6, 15);
    assert!(h.ime_edit(ImeEdit::SetComposingRegion { start: 0, end: 0 }));
    let _ = h.step_frame();
    assert_eq!(h.edit_state(), (base, (10, 10), None));

    // Suggestions, autocorrect, and replaceText still replace the whole tapped word.
    h.compose_at(10, 6, 15);
    assert!(h.ime_edit(ImeEdit::CommitText("great".into())));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "hello great day");

    h.compose_at(8, 6, 11);
    assert!(h.ime_edit(ImeEdit::FinishComposingText)
        && h.ime_edit(ImeEdit::SetSelection { start: 6, end: 11 })
        && h.ime_edit(ImeEdit::CommitText("fine".into())));
    let _ = h.step_frame();
    assert_eq!(h.rt.state.edit.text, "hello fine day");

    // Non-zero window origin translates restored caret offsets against the paragraph anchor.
    let prefix = format!("{}\n", "a".repeat(IME_WINDOW_BYTES + 200));
    let mut long = TestHost::focused(&format!("{prefix}{base}"));
    long.set_selection(prefix.len() + 10, prefix.len() + 10);
    let origin = long.ime_window.origin().expect("active window");
    assert!(origin > 0);
    assert!(long.ime_edit(ImeEdit::SetComposingRegion { start: (prefix.len() + 6 - origin) as i32, end: (prefix.len() + 15 - origin) as i32 }));
    let _ = long.step_frame();
    assert!(long.ime_edit(ImeEdit::FinishComposingText) && long.ime_edit(ImeEdit::CommitText("t".into())));
    let _ = long.step_frame();
    assert_eq!(long.rt.state.edit.text, format!("{prefix}hello wondterful day"));
}

#[test]
fn hardware_keys_and_editor_actions_edit_at_visible_cursor_during_composition() {
    let base = "hello wonderful day";

    for (mapped, expected, range) in [
        (map_key(KEYCODE_A + 23, 0, 'x' as i32, 'x' as i32).unwrap(), "hello wondxerful day", (11, 11)),
        (map_key(KEYCODE_DEL, 0, 0, 0).unwrap(), "hello wonerful day", (9, 9)),
        (map_key(KEYCODE_FORWARD_DEL, 0, 0, 0).unwrap(), "hello wondrful day", (10, 10)),
        (map_key(KEYCODE_A + 2, META_CTRL_MASK, 0, 'c' as i32).unwrap(), base, (10, 10)),
        (map_key(KEYCODE_TAB, 0, 0, 0).unwrap(), base, (10, 10)),
        (map_key(KEYCODE_INSERT, 0, 0, 0).unwrap(), base, (10, 10)),
    ] {
        let mut h = TestHost::focused(base);
        h.compose_at(10, 6, 15);
        assert!(h.send_text_input(TextInputAction::mapped_key_down(mapped, false)));
        let (_, sync) = h.step_frame();
        assert_eq!(h.edit_state(), (expected, range, None));
        assert!(!sync.restart_input && h.rt.core_mut().take_copy_request().is_none());
    }

    // On-screen Enter (EditorAction) and hardware Enter break at the visible cursor and restart IME.
    for action in [
        TextInputAction::EditorAction(map_editor_action(IME_ACTION_UNSPECIFIED).unwrap()),
        TextInputAction::mapped_key_down(map_key(KEYCODE_ENTER, 0, 0, 0).unwrap(), false),
    ] {
        let mut h = TestHost::focused(base);
        h.compose_at(10, 6, 15);
        assert!(h.send_text_input(action));
        let (effects, _) = h.step_frame();
        assert_eq!(h.edit_state(), ("hello wond\nerful day", (11, 11), None));
        assert!(effects.iter().any(|e| matches!(e, Effect::SetIme { restart: true, .. })));
    }
}

