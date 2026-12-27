//! Host-side tests for Android keycode mapping, modifier translation, editor actions,
//! and end-to-end `InputConnection` text editing through `Runtime` and `ImeSync`.

use crate::edit::{Ime, TextEdit};
use crate::app::shared_runtime::HostRuntime;
use crate::{
    Cx, El, Env, Key, KeyEvent, KeyPlatform, Keybind, MediaKey, Mods, PhysicalKeyCode, Runtime,
    TextStyle, col, el, row, text_input,
};

use super::editor::{EditorConfig, sample_editor};
use super::input::*;
use super::machine::{self, Effect, Event, State};

const KEYCODE_BACK: i32 = 4;
const KEYCODE_HOME: i32 = 3;
const KEYCODE_VOLUME_UP: i32 = 24;
const KEYCODE_SHIFT_LEFT: i32 = 59;

#[test]
fn modifier_bits_map_ctrl_as_primary_and_meta_as_logo() {
    assert_eq!(map_mods(0), Mods::default());

    let shift = map_mods(0x01);
    assert!(shift.shift && !shift.cmd && !shift.ctrl && !shift.alt && !shift.logo);

    let ctrl_left = map_mods(0x2000);
    assert!(ctrl_left.ctrl && ctrl_left.cmd && !ctrl_left.logo && !ctrl_left.shift && !ctrl_left.alt);

    let alt_right = map_mods(0x20);
    assert!(alt_right.alt && !alt_right.cmd && !alt_right.ctrl);

    let meta = map_mods(0x10000);
    assert!(meta.logo && !meta.cmd && !meta.ctrl);

    let all = map_mods(META_SHIFT_MASK | META_ALT_MASK | META_CTRL_MASK | META_META_MASK);
    assert!(all.shift && all.alt && all.ctrl && all.cmd && all.logo);
}

#[test]
fn named_navigation_editing_function_and_media_keycodes_map_accurately() {
    let cases = [
        (KEYCODE_DPAD_UP, Key::Up),
        (KEYCODE_DPAD_DOWN, Key::Down),
        (KEYCODE_DPAD_LEFT, Key::Left),
        (KEYCODE_DPAD_RIGHT, Key::Right),
        (KEYCODE_DPAD_CENTER, Key::Enter),
        (KEYCODE_TAB, Key::Tab),
        (KEYCODE_ENTER, Key::Enter),
        (KEYCODE_NUMPAD_ENTER, Key::Enter),
        (KEYCODE_DEL, Key::Backspace),
        (KEYCODE_FORWARD_DEL, Key::Delete),
        (KEYCODE_MOVE_HOME, Key::Home),
        (KEYCODE_MOVE_END, Key::End),
        (KEYCODE_PAGE_UP, Key::PageUp),
        (KEYCODE_PAGE_DOWN, Key::PageDown),
        (KEYCODE_ESCAPE, Key::Escape),
        (KEYCODE_INSERT, Key::Insert),
        (KEYCODE_FORWARD, Key::BrowserForward),
        (KEYCODE_MENU, Key::ContextMenu),
        (KEYCODE_SYSRQ, Key::PrintScreen),
        (KEYCODE_CAPS_LOCK, Key::CapsLock),
        (KEYCODE_NUM_LOCK, Key::NumLock),
        (KEYCODE_SCROLL_LOCK, Key::ScrollLock),
        (KEYCODE_BREAK, Key::Pause),
        (KEYCODE_F1, Key::Function(1)),
        (KEYCODE_F1 + 4, Key::Function(5)),
        (KEYCODE_F12, Key::Function(12)),
        (KEYCODE_MEDIA_PLAY_PAUSE, Key::Media(MediaKey::PlayPause)),
        (KEYCODE_MEDIA_PLAY, Key::Media(MediaKey::Play)),
        (KEYCODE_MEDIA_PAUSE, Key::Media(MediaKey::Pause)),
        (KEYCODE_MEDIA_NEXT, Key::Media(MediaKey::Next)),
        (KEYCODE_MEDIA_PREVIOUS, Key::Media(MediaKey::Previous)),
        (KEYCODE_MEDIA_STOP, Key::Media(MediaKey::Stop)),
        (KEYCODE_MEDIA_FAST_FORWARD, Key::Media(MediaKey::FastForward)),
        (KEYCODE_MEDIA_REWIND, Key::Media(MediaKey::Rewind)),
    ];
    for (code, expected) in cases {
        let ev = map_key_event(code, 0, 0, 0).unwrap_or_else(|| panic!("keycode {code} unmapped"));
        assert_eq!(ev.key, expected, "keycode {code}");
        assert_eq!(ev.mods, Mods::default());
    }
}

#[test]
fn system_keys_modifiers_and_dead_keys_return_none() {
    assert_eq!(map_key_event(KEYCODE_BACK, 0, 0, 0), None);
    assert_eq!(map_key_event(KEYCODE_HOME, 0, 0, 0), None);
    assert_eq!(map_key_event(KEYCODE_VOLUME_UP, 0, 0, 0), None);
    assert_eq!(map_key_event(KEYCODE_SHIFT_LEFT, 0x01, 0, 0), None);

    // Dead key (combining accent bit set): must not emit a character yet.
    let dead_grave = (COMBINING_ACCENT | ('`' as u32)) as i32;
    assert_eq!(map_key_event(KEYCODE_GRAVE, 0, dead_grave, '`' as i32), None);
}

#[test]
fn printable_unicode_space_and_synthetic_key_fallbacks() {
    // Direct Unicode character (including accented and supplementary emoji).
    let ev = map_key_event(KEYCODE_A, 0x01, 'É' as i32, 'é' as i32).unwrap();
    assert_eq!(ev.key, Key::Text("É".into()));
    assert!(ev.mods.shift);

    let emoji = map_key_event(0, 0, '😀' as i32, 0).unwrap();
    assert_eq!(emoji.key, Key::Text("😀".into()));

    // Plain space and layout-overridden Shift+Space (ZWNJ U+200C).
    let space = map_key_event(KEYCODE_SPACE, 0, ' ' as i32, ' ' as i32).unwrap();
    assert_eq!(space.key, Key::Text(" ".into()));

    let zwnj = map_key_event(KEYCODE_SPACE, 0x01, 0x200C, ' ' as i32).unwrap();
    assert_eq!(zwnj.key, Key::Text("‌".into()));

    // Alt chord where Android reports unicodeChar == 0 falls back to unmodifiedChar.
    let alt_d = map_key_event(KEYCODE_A + 3, 0x02, 0, 'd' as i32).unwrap();
    assert_eq!(alt_d.key, Key::Text("d".into()));
    assert!(alt_d.mods.alt);

    // Synthetic KeyEvent with unicodeChar == 0 falls back to US keycode table.
    let synth_a = map_key_event(KEYCODE_A, 0, 0, 0).unwrap();
    assert_eq!(synth_a.key, Key::Text("a".into()));
    let synth_shift_a = map_key_event(KEYCODE_A, 0x01, 0, 0).unwrap();
    assert_eq!(synth_shift_a.key, Key::Text("A".into()));
}

#[test]
fn ctrl_chords_map_to_command_with_layout_and_non_ascii_remapping() {
    // Ctrl+C on QWERTY (Android returns unicodeChar == 0 under Ctrl).
    let ctrl_c = map_key_event(KEYCODE_A + 2, 0x1000, 0, 'c' as i32).unwrap();
    assert_eq!(ctrl_c.key, Key::Command('c'));
    assert!(ctrl_c.mods.cmd && ctrl_c.mods.ctrl);

    // Ctrl+Shift+Z on QWERTZ where Z lives on KEYCODE_Y: honors unmodified ASCII 'z'.
    let qwertz_z = map_key_event(KEYCODE_A + 24, 0x1000 | 0x01, 0, 'z' as i32).unwrap();
    assert_eq!(qwertz_z.key, Key::Command('z'));
    assert!(qwertz_z.mods.cmd && qwertz_z.mods.shift);

    // Ctrl+М on Cyrillic at KEYCODE_V: non-ASCII unmodified falls back to US 'v'.
    let cyrillic_v = map_key_event(KEYCODE_A + 21, 0x1000, 0, 'м' as i32).unwrap();
    assert_eq!(cyrillic_v.key, Key::Command('v'));

    // Ctrl+Space stays Key::Text(" ") with cmd set (matching KeyEvent::is_command(' ')).
    let ctrl_space = map_key_event(KEYCODE_SPACE, 0x1000, 0, ' ' as i32).unwrap();
    assert_eq!(ctrl_space.key, Key::Text(" ".into()));
    assert!(ctrl_space.is_command(' '));
}

#[test]
fn editor_actions_map_to_enter_and_tab_navigation() {
    assert_eq!(map_editor_action(IME_ACTION_NONE), None);
    assert_eq!(map_editor_action(99), None);
    for code in [
        IME_ACTION_UNSPECIFIED,
        IME_ACTION_GO,
        IME_ACTION_SEARCH,
        IME_ACTION_SEND,
        IME_ACTION_DONE,
    ] {
        assert_eq!(map_editor_action(code), Some(KeyEvent::from(Key::Enter)));
    }
    assert_eq!(map_editor_action(IME_ACTION_NEXT), Some(KeyEvent::from(Key::Tab)));
    assert_eq!(
        map_editor_action(IME_ACTION_PREVIOUS),
        Some(KeyEvent {
            key: Key::Tab,
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        }),
    );
}

#[test]
fn composing_commit_and_delete_helpers_handle_boundaries() {
    assert_eq!(
        composing_text_event("hello".into(), 1),
        Ime::Preedit("hello".into(), Some((5, 5)), Vec::new()),
    );
    assert_eq!(
        composing_text_event("hello".into(), 0),
        Ime::Preedit("hello".into(), Some((0, 0)), Vec::new()),
    );
    assert_eq!(
        composing_text_event("hello".into(), -3),
        Ime::Preedit("hello".into(), Some((0, 0)), Vec::new()),
    );
    assert_eq!(
        composing_text_event(String::new(), 1),
        Ime::Preedit(String::new(), None, Vec::new()),
    );
    assert_eq!(commit_text_event("👋".into()), Ime::Commit("👋".into()));

    assert_eq!(clamp_delete_count(-5), 0);
    assert_eq!(clamp_delete_count(0), 0);
    assert_eq!(clamp_delete_count(3), 3);
    assert_eq!(clamp_delete_count(100_000), MAX_DELETE_SURROUNDING);
}

struct FormState {
    first: TextEdit,
    second: TextEdit,
    submitted: Vec<String>,
    media_seen: Vec<MediaKey>,
}

fn form_view(s: &FormState, _: &mut Cx<FormState>) -> El {
    col()
        .size(320.0, 200.0)
        .child(
            text_input(&s.first, TextStyle::new(14.0, 400.0))
                .key("first")
                .on_edit(|st: &mut FormState| &mut st.first)
                .on_submit(|st: &mut FormState, _| st.submitted.push(st.first.text.clone()))
                .size(240.0, 36.0),
        )
        .child(
            text_input(&s.second, TextStyle::new(14.0, 400.0))
                .key("second")
                .on_edit(|st: &mut FormState| &mut st.second)
                .size(240.0, 36.0),
        )
}

fn make_form_runtime() -> Runtime<FormState> {
    let mut first = TextEdit::new("");
    first.set_single_line(true);
    let mut second = TextEdit::new("");
    second.set_single_line(true);
    let state = FormState {
        first,
        second,
        submitted: Vec::new(),
        media_seen: Vec::new(),
    };
    let mut rt = Runtime::new(state, form_view, (320.0, 200.0), Env::new(true, 2.0));
    rt.on_key = Some(|st, ev, _| {
        if let Key::Media(m) = ev.key {
            st.media_seen.push(m);
            return true;
        }
        false
    });
    rt.frame(0.016);
    rt
}

#[test]
fn end_to_end_input_connection_flow_and_ime_sync_on_host() {
    let mut rt = make_form_runtime();
    let mut host = State::default();
    let _ = machine::step(&mut host, Event::Resumed);
    let _ = machine::step(
        &mut host,
        Event::SurfaceCreated {
            width_px: 640,
            height_px: 400,
            scale: 2.0,
            dark: true,
        },
    );
    let _ = machine::step(&mut host, Event::Frame);

    // Before focusing a field, editor sampling keeps IME disabled.
    let snap = sample_editor(rt.core_mut());
    assert_eq!(snap.config, None);
    assert_eq!(host.ime_editor, None);

    // Focus the first text field -> host state machine shows keyboard.
    rt.pointer_down(20.0, 18.0);
    rt.pointer_up(20.0, 18.0);
    rt.frame(0.016);
    let snap = sample_editor(rt.core_mut());
    assert_eq!(snap.config, Some(EditorConfig::default_multiline()));
    let effects: Vec<_> = machine::step(
        &mut host,
        Event::FrameDone {
            drew: true,
            animating: false,
            wake_after_secs: None,
            editor: snap.config,
            ime_restart: snap.reset,
            field_tap: snap.field_tap,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        effects,
        [Effect::SetIme {
            editor: Some(EditorConfig::default_multiline()),
            restart: true,
        }],
    );
    assert!(host.ime_editor.is_some());

    // 1. setComposingText -> preedit appears without committing yet.
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::Ime(composing_text_event("hel".into(), 1)),
    ));
    rt.frame(0.016);
    assert_eq!(rt.state.first.text, "");
    assert_eq!(rt.state.first.preedit(), Some(("hel", Some((3, 3)))));

    // 2. commitText replaces active preedit with committed text (including emoji).
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::Ime(commit_text_event("hello 👋".into())),
    ));
    rt.frame(0.016);
    assert_eq!(rt.state.first.text, "hello 👋");
    assert_eq!(rt.state.first.preedit(), None);

    // 3. Same-frame batch: setComposingText followed by finishComposingText commits in order
    //    WITHOUT setting ime_reset (so no spurious restartInput fires).
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::Ime(composing_text_event("!".into(), 1)),
    ));
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::FinishCompositionFromIme,
    ));
    rt.frame(0.016);
    assert_eq!(rt.state.first.text, "hello 👋!");
    assert_eq!(rt.state.first.preedit(), None);
    let snap = sample_editor(rt.core_mut());
    assert!(!snap.reset, "finishComposingText from IME must not request restartInput");
    assert_eq!(snap.config, Some(EditorConfig::default_multiline()));

    // 4. deleteSurroundingText removes characters before and after the caret.
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::DeleteSurrounding { before: 2, after: 0 },
    ));
    rt.frame(0.016);
    assert_eq!(rt.state.first.text, "hello ");

    // Move caret left twice then delete 1 before and 1 after.
    let left = map_key_event(KEYCODE_DPAD_LEFT, 0, 0, 0).unwrap();
    assert!(apply_text_input(rt.core_mut(), TextInputAction::key_down(left.clone(), false)));
    assert!(apply_text_input(rt.core_mut(), TextInputAction::key_down(left, false)));
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::DeleteSurrounding { before: 1, after: 1 },
    ));
    rt.frame(0.016);
    assert_eq!(rt.state.first.text, "hel ");

    // 5. sendKeyEvent Backspace (KEYCODE_DEL) deletes one more character.
    let del = map_key_event(KEYCODE_DEL, 0, 0, 0).unwrap();
    assert!(apply_text_input(rt.core_mut(), TextInputAction::key_down(del, false)));
    rt.frame(0.016);
    assert_eq!(rt.state.first.text, "he ");

    // 6. Editor action DONE submits the single-line field.
    let done = map_editor_action(IME_ACTION_DONE).unwrap();
    assert!(apply_text_input(rt.core_mut(), TextInputAction::key_down(done, false)));
    rt.frame(0.016);
    assert_eq!(rt.state.submitted, ["he "]);

    // 7. Editor action NEXT tabs focus to the second field, where commitText lands.
    let next = map_editor_action(IME_ACTION_NEXT).unwrap();
    assert!(apply_text_input(rt.core_mut(), TextInputAction::key_down(next, false)));
    rt.frame(0.016);
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::Ime(commit_text_event("second".into())),
    ));
    rt.frame(0.016);
    assert_eq!(rt.state.second.text, "second");

    // 8. Blurring (Escape or tapping outside) closes the keyboard.
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.016);
    let snap = sample_editor(rt.core_mut());
    assert_eq!(snap.config, None);
    let effects: Vec<_> = machine::step(
        &mut host,
        Event::FrameDone {
            drew: true,
            animating: false,
            wake_after_secs: None,
            editor: snap.config,
            ime_restart: snap.reset,
            field_tap: snap.field_tap,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(effects, [Effect::SetIme { editor: None, restart: true }]);
    assert_eq!(host.ime_editor, None);
}

#[test]
fn media_keys_respect_runtime_opt_in() {
    let mut rt = make_form_runtime();
    let play_pause = map_key_event(KEYCODE_MEDIA_PLAY_PAUSE, 0, 0, 0).unwrap();

    // Off by default: unconsumed so Android system media controls still receive it.
    assert!(!apply_text_input(
        rt.core_mut(),
        TextInputAction::key_down(play_pause.clone(), false),
    ));
    rt.frame(0.016);
    assert!(rt.state.media_seen.is_empty());

    // Opted in: delivered to on_key.
    rt.set_media_keys(true);
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::key_down(play_pause, false),
    ));
    rt.frame(0.016);
    assert_eq!(rt.state.media_seen, [MediaKey::PlayPause]);
}

#[test]
fn android_tv_dpad_arrows_and_center_navigate_and_activate_from_cold_launch() {
    struct TvState {
        activated: Vec<&'static str>,
    }
    fn card(key: &'static str) -> El {
        el().key(key)
            .size(120.0, 60.0)
            .role("button")
            .label(key)
            .focusable(true)
            .on_press(move |s: &mut TvState| s.activated.push(key))
    }
    fn view(_: &TvState, cx: &mut Cx<TvState>) -> El {
        cx.press_on_return();
        col().size(400.0, 240.0).gap(16.0).directional_focus()
            .child(row().gap(16.0).child(card("movie-a")).child(card("movie-b")))
            .child(row().gap(16.0).child(card("movie-c")).child(card("movie-d")))
    }

    let focused = |rt: &Runtime<TvState>| {
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
    };
    let send = |rt: &mut Runtime<TvState>, key_code: i32, repeat: bool| {
        let event = map_key_event(key_code, 0, 0, 0).expect("mapped d-pad key");
        assert!(apply_text_input(rt.core_mut(), TextInputAction::key_down(event, repeat)));
        rt.frame(0.016);
    };

    let mut rt = Runtime::new(
        TvState { activated: Vec::new() },
        view,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.016);
    assert_eq!(focused(&rt), None);

    // Cold launch: D-pad Down enters first focusable card with focus ring visible.
    send(&mut rt, KEYCODE_DPAD_DOWN, false);
    assert_eq!(focused(&rt).as_deref(), Some("movie-a"));
    assert!(rt.elements().into_iter().find(|e| e.focused).is_some_and(|e| e.focus_visible));

    // Move Right -> Down -> activate via KEYCODE_DPAD_CENTER (remote Select/OK).
    send(&mut rt, KEYCODE_DPAD_RIGHT, false);
    assert_eq!(focused(&rt).as_deref(), Some("movie-b"));
    send(&mut rt, KEYCODE_DPAD_DOWN, false);
    assert_eq!(focused(&rt).as_deref(), Some("movie-d"));
    send(&mut rt, KEYCODE_DPAD_CENTER, false);
    send(&mut rt, KEYCODE_DPAD_CENTER, true); // Held repeat must not double-activate.
    assert_eq!(rt.state.activated, ["movie-d"]);

    // KEYCODE_BACK stays unmapped in map_key_event (routed via RuneActivity -> nativeBack -> Escape).
    assert_eq!(map_key_event(KEYCODE_BACK, 0, 0, 0), None);
}

#[test]
fn ctrl_shift_punctuation_maps_shifted_command_and_preserves_key_base() {
    let ctrl = 0x1000;
    let ctrl_shift = 0x1000 | 0x01;

    // US Ctrl+Shift+, / = / - report the shifted command character both when Android omits
    // unicodeChar (0) or returns a control byte and when the shifted character is supplied.
    for (code, unmod, unicode, want_cmd, want_phys) in [
        (KEYCODE_COMMA, ',', 0, '<', PhysicalKeyCode::Comma),
        (KEYCODE_COMMA, ',', '<' as i32, '<', PhysicalKeyCode::Comma),
        (KEYCODE_EQUALS, '=', 0, '+', PhysicalKeyCode::Equal),
        (KEYCODE_EQUALS, '=', '+' as i32, '+', PhysicalKeyCode::Equal),
        (KEYCODE_MINUS, '-', 0, '_', PhysicalKeyCode::Minus),
        (KEYCODE_MINUS, '-', '_' as i32, '_', PhysicalKeyCode::Minus),
        (KEYCODE_MINUS, '-', 0x1F, '_', PhysicalKeyCode::Minus),
        (KEYCODE_LEFT_BRACKET, '[', 0, '{', PhysicalKeyCode::BracketLeft),
        (KEYCODE_RIGHT_BRACKET, ']', 0, '}', PhysicalKeyCode::BracketRight),
        (KEYCODE_PERIOD, '.', 0, '>', PhysicalKeyCode::Period),
        (KEYCODE_SLASH, '/', 0, '?', PhysicalKeyCode::Slash),
        (KEYCODE_SEMICOLON, ';', 0, ':', PhysicalKeyCode::Semicolon),
        (KEYCODE_APOSTROPHE, '\'', 0, '"', PhysicalKeyCode::Quote),
        (KEYCODE_BACKSLASH, '\\', 0, '|', PhysicalKeyCode::Backslash),
        (KEYCODE_GRAVE, '`', 0, '~', PhysicalKeyCode::Backquote),
    ] {
        let mapped = map_key(code, ctrl_shift, unicode, unmod as i32)
            .unwrap_or_else(|| panic!("unmapped keycode {code}"));
        assert_eq!(mapped.event.key, Key::Command(want_cmd), "keycode {code} unicode {unicode}");
        assert!(mapped.event.mods.cmd && mapped.event.mods.ctrl && mapped.event.mods.shift);
        assert_eq!(mapped.base, Some(unmod), "base for keycode {code}");
        assert_eq!(mapped.physical, Some(want_phys), "physical for keycode {code}");
    }

    // Synthetic Ctrl+Shift+= (unicodeChar == 0, unmodifiedChar == 0) still yields '+' and base '='.
    let synth_plus = map_key(KEYCODE_EQUALS, ctrl_shift, 0, 0).expect("synthetic ctrl+shift+=");
    assert_eq!(synth_plus.event.key, Key::Command('+'));
    assert_eq!(synth_plus.base, Some('='));
    assert_eq!(synth_plus.physical, Some(PhysicalKeyCode::Equal));

    // Unshifted Ctrl punctuation keeps its unmodified character and base.
    let ctrl_comma = map_key(KEYCODE_COMMA, ctrl, 0, ',' as i32).expect("ctrl+,");
    assert_eq!(ctrl_comma.event.key, Key::Command(','));
    assert_eq!(ctrl_comma.base, Some(','));

    // Non-US layout supplying the shifted ASCII character honors it while preserving base.
    let de_comma = map_key(KEYCODE_COMMA, ctrl_shift, ';' as i32, ',' as i32).expect("de ctrl+shift+,");
    assert_eq!(de_comma.event.key, Key::Command(';'));
    assert_eq!(de_comma.base, Some(','));

    // Non-US layout with unicodeChar == 0 where unmodified differs from US base keeps its own
    // character instead of fabricating a US shifted symbol (German '+' on KEYCODE_RIGHT_BRACKET).
    let de_plus = map_key(KEYCODE_RIGHT_BRACKET, ctrl_shift, 0, '+' as i32).expect("de ctrl+shift++");
    assert_eq!(de_plus.event.key, Key::Command('+'));
    assert_eq!(de_plus.base, Some('+'));

    // Non-ASCII shifted character on an ASCII base key (German Shift+3 -> '§') keeps '3'.
    let de_section = map_key(KEYCODE_0 + 3, ctrl_shift, '§' as i32, '3' as i32).expect("de ctrl+shift+3");
    assert_eq!(de_section.event.key, Key::Command('3'));
    assert_eq!(de_section.base, Some('3'));

    // Non-ASCII layout punctuation key (Cyrillic 'б' on KEYCODE_COMMA) uses US shifted '<' so it
    // never collides with unshifted mod+comma when base is 'б'.
    let ru_comma = map_key(KEYCODE_COMMA, ctrl_shift, 'Б' as i32, 'б' as i32).expect("ru ctrl+shift+comma");
    assert_eq!(ru_comma.event.key, Key::Command('<'));
    assert_eq!(ru_comma.base, Some('б'));

    // Ctrl+Shift+Space keeps Text(" ") and carries base Some(' ').
    let ctrl_shift_space = map_key(KEYCODE_SPACE, ctrl_shift, 0, ' ' as i32).expect("ctrl+shift+space");
    assert_eq!(ctrl_shift_space.event.key, Key::Text(" ".into()));
    assert_eq!(ctrl_shift_space.base, Some(' '));
    assert_eq!(ctrl_shift_space.physical, Some(PhysicalKeyCode::Space));
}

#[test]
fn ctrl_shift_punctuation_through_driver_does_not_match_unshifted_bindings() {
    #[derive(Default)]
    struct ChordLog {
        downs: Vec<(Key, Option<PhysicalKeyCode>, Option<char>, bool, Vec<&'static str>)>,
        ups: Vec<(Key, Option<PhysicalKeyCode>, Option<char>)>,
    }

    const SPECS: &[&str] = &[
        "mod+comma",
        "mod+shift+comma",
        "mod+plus",
        "mod+shift+plus",
        "mod+=",
        "mod+shift+=",
        "mod+minus",
        "mod+shift+minus",
        "mod+space",
        "mod+shift+space",
    ];

    fn view(_: &ChordLog, _: &mut Cx<ChordLog>) -> El {
        col().size(320.0, 200.0).on_key_up(|s: &mut ChordLog, ev, tx| {
            s.ups.push((ev.key.clone(), tx.physical_key(), tx.key_base()));
            true
        })
    }

    let mut rt = Runtime::new(ChordLog::default(), view, (320.0, 200.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, tx| {
        assert!(ev.mods.ctrl && ev.mods.cmd);
        let android_ev = if cfg!(any(target_os = "macos", target_os = "ios")) {
            // On Apple builds `held()` folds `Mods::cmd` into `Super`; Android uses Ctrl as primary.
            KeyEvent { key: ev.key.clone(), mods: Mods { cmd: false, ..ev.mods } }
        } else {
            ev.clone()
        };
        let matched = SPECS
            .iter()
            .copied()
            .filter(|spec| Keybind::new(spec).matches_tx_on(&android_ev, tx, KeyPlatform::Linux))
            .collect();
        s.downs.push((ev.key.clone(), tx.physical_key(), tx.key_base(), tx.key_repeat(), matched));
        true
    });
    rt.frame(0.016);

    let mut host = HostRuntime::from(rt);
    let ctrl = 0x1000;
    let ctrl_shift = 0x1000 | 0x01;

    let send_down = |host: &mut HostRuntime<ChordLog>, code: i32, meta: i32, unicode: i32, unmod: i32, repeat: bool| {
        let mapped = map_key(code, meta, unicode, unmod).expect("mapped key");
        let mut action = Some(TextInputAction::mapped_key_down(mapped, repeat));
        let mut accepted = false;
        host.with_driver(&mut |core, app| {
            if let Some(a) = action.take() {
                accepted = apply_text_input_with_driver(core, app, a);
            }
        });
        assert!(accepted);
        let HostRuntime::Owned(rt) = host else { unreachable!() };
        rt.frame(0.016);
    };

    // Ctrl+Shift+, (both unicode=0 and unicode='<') matches only mod+shift+comma, not mod+comma.
    send_down(&mut host, KEYCODE_COMMA, ctrl_shift, 0, ',' as i32, false);
    send_down(&mut host, KEYCODE_COMMA, ctrl_shift, '<' as i32, ',' as i32, true);
    // Plain Ctrl+, matches only mod+comma.
    send_down(&mut host, KEYCODE_COMMA, ctrl, 0, ',' as i32, false);
    // Ctrl+Shift+= (both unicode=0 and unicode='+') matches mod+plus and mod+shift+=, not mod+=.
    send_down(&mut host, KEYCODE_EQUALS, ctrl_shift, 0, '=' as i32, false);
    send_down(&mut host, KEYCODE_EQUALS, ctrl_shift, '+' as i32, '=' as i32, false);
    // Ctrl+Shift+- matches only mod+shift+minus, not mod+minus.
    send_down(&mut host, KEYCODE_MINUS, ctrl_shift, 0, '-' as i32, false);
    // German Ctrl+Shift++ with unicode=0 keeps base '+' so mod+plus does not match.
    send_down(&mut host, KEYCODE_RIGHT_BRACKET, ctrl_shift, 0, '+' as i32, false);
    // Ctrl+Shift+Space carries base ' ' so mod+space does not match.
    send_down(&mut host, KEYCODE_SPACE, ctrl_shift, 0, ' ' as i32, false);

    // Key release carries matching physical_key and key_base to on_key_up.
    let mut up = Some(map_key(KEYCODE_COMMA, ctrl_shift, 0, ',' as i32).expect("mapped up"));
    let mut took_up = false;
    host.with_driver(&mut |core, app| {
        if let Some(m) = up.take() {
            took_up = apply_key_up(core, app, m);
        }
    });
    assert!(took_up);

    // Media key release stays ignored while media_keys opt-in is off.
    let mut media_up = Some(map_key(KEYCODE_MEDIA_PLAY_PAUSE, 0, 0, 0).expect("media up"));
    let mut took_media = true;
    host.with_driver(&mut |core, app| {
        if let Some(m) = media_up.take() {
            took_media = apply_key_up(core, app, m);
        }
    });
    assert!(!took_media);

    let HostRuntime::Owned(rt) = &mut host else { unreachable!() };
    rt.frame(0.016);

    assert_eq!(
        rt.state.downs,
        vec![
            (Key::Command('<'), Some(PhysicalKeyCode::Comma), Some(','), false, vec!["mod+shift+comma"]),
            (Key::Command('<'), Some(PhysicalKeyCode::Comma), Some(','), true, vec!["mod+shift+comma"]),
            (Key::Command(','), Some(PhysicalKeyCode::Comma), Some(','), false, vec!["mod+comma"]),
            (Key::Command('+'), Some(PhysicalKeyCode::Equal), Some('='), false, vec!["mod+plus", "mod+shift+plus", "mod+shift+="]),
            (Key::Command('+'), Some(PhysicalKeyCode::Equal), Some('='), false, vec!["mod+plus", "mod+shift+plus", "mod+shift+="]),
            (Key::Command('_'), Some(PhysicalKeyCode::Minus), Some('-'), false, vec!["mod+shift+minus"]),
            (Key::Command('+'), Some(PhysicalKeyCode::BracketRight), Some('+'), false, vec!["mod+shift+plus"]),
            (Key::Text(" ".into()), Some(PhysicalKeyCode::Space), Some(' '), false, vec!["mod+shift+space"]),
        ],
    );
    assert_eq!(
        rt.state.ups,
        vec![(Key::Command('<'), Some(PhysicalKeyCode::Comma), Some(','))],
    );
}
#[test]
fn editor_action_and_hardware_enter_finish_active_composition_before_submit() {
    let mut rt = make_form_runtime();
    rt.pointer_down(20.0, 18.0);
    rt.pointer_up(20.0, 18.0);
    rt.frame(0.016);

    // Active composition is committed before IME_ACTION_DONE submits.
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::Ime(composing_text_event("adele".into(), 1)),
    ));
    rt.frame(0.016);
    assert_eq!(rt.state.first.text, "");
    let done = map_editor_action(IME_ACTION_DONE).unwrap();
    assert!(apply_text_input(rt.core_mut(), TextInputAction::EditorAction(done)));
    rt.frame(0.016);
    assert_eq!(rt.state.first.text, "adele");
    assert_eq!(rt.state.submitted, ["adele"]);
    assert!(!rt.state.first.is_composing());
    assert!(sample_editor(rt.core_mut()).reset);

    // A composition queued in the same turn is also committed before hardware Enter submits.
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::Ime(composing_text_event(" live".into(), 1)),
    ));
    let enter = map_key_event(KEYCODE_ENTER, 0, 0, 0).unwrap();
    assert!(apply_text_input(rt.core_mut(), TextInputAction::key_down(enter, false)));
    rt.frame(0.016);
    assert_eq!(rt.state.first.text, "adele live");
    assert_eq!(rt.state.submitted, ["adele", "adele live"]);
    assert!(!rt.state.first.is_composing());

    // IME_ACTION_NEXT commits the composing text and advances focus to the second field.
    assert!(apply_text_input(
        rt.core_mut(),
        TextInputAction::Ime(composing_text_event("!".into(), 1)),
    ));
    rt.frame(0.016);
    let next = map_editor_action(IME_ACTION_NEXT).unwrap();
    assert!(apply_text_input(rt.core_mut(), TextInputAction::EditorAction(next)));
    rt.frame(0.016);
    assert_eq!(rt.state.first.text, "adele live!");
    assert!(rt.state.second.focused);
}
