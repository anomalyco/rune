//! Integration and structural parity tests for macOS AppKit `doCommandBySelector:` /
//! `~/Library/KeyBindings/DefaultKeyBinding.dict` command dispatch to focused text inputs.

use super::{KeyInput, keyboard_core_with_commands};
use crate::edit::{EditCmd, KeyCommands};
use crate::{
    Cx, El, Env, Key, KeyEvent, Mods, PhysicalKeyCode, Runtime, TextEdit, TextStyle, col, el,
    text_input,
};

fn send_key_with_selectors<S: 'static>(
    rt: &mut Runtime<S>,
    physical: PhysicalKeyCode,
    logical: Option<KeyEvent>,
    base: Option<char>,
    mods: Mods,
    text: Option<&str>,
    selectors: &[&str],
) {
    let commands = KeyCommands::from_macos_selectors(selectors);
    let (core, mut app) = rt.split_mut();
    let _redraw = keyboard_core_with_commands(
        core,
        &mut app,
        KeyInput {
            physical: Some(physical),
            logical,
            base,
            mods,
            pressed: true,
            repeat: false,
            unhandled: None,
            text: text.map(str::to_owned),
            consumed_mods: Default::default(),
        },
        None,
        commands,
    );
    rt.frame(0.0);
}

#[test]
fn option_f_b_d_and_ctrl_w_selectors_edit_focused_text_input_without_inserting_option_chars() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
        app_keys: Vec<Key>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(280.0, 80.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("input")
                .label("Input")
                .size(260.0, 36.0)
                .on_edit(|s: &mut State| &mut s.edit),
        )
    }

    let mut edit = TextEdit::new("alpha beta gamma");
    edit.focused = true;
    edit.set_caret(0);
    let mut rt = Runtime::new(
        State { edit, app_keys: Vec::new() },
        view,
        (280.0, 80.0),
        Env::default(),
    );
    rt.on_key = Some(|s, ev, _| {
        s.app_keys.push(ev.key.clone());
        true
    });
    rt.frame(0.0);

    let alt = Mods { alt: true, ..Mods::default() };
    let ctrl = Mods { ctrl: true, ..Mods::default() };

    // Option+F bound to moveWordForward: moves caret forward and must NOT insert "ƒ".
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyF,
        Some(KeyEvent { key: Key::Text("ƒ".into()), mods: alt }),
        Some('f'),
        alt,
        Some("ƒ"),
        &["moveWordForward:"],
    );
    assert_eq!(rt.state.edit.text, "alpha beta gamma");
    assert!(rt.state.edit.focus > 0, "Option+F moveWordForward: must advance caret");
    assert!(rt.state.app_keys.is_empty());

    let after_first_word = rt.state.edit.focus;

    // Option+B bound to moveWordBackward: moves caret back to 0 and must NOT insert "∫".
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyB,
        Some(KeyEvent { key: Key::Text("∫".into()), mods: alt }),
        Some('b'),
        alt,
        Some("∫"),
        &["moveWordBackward:"],
    );
    assert_eq!(rt.state.edit.text, "alpha beta gamma");
    assert_eq!(rt.state.edit.focus, 0);

    // Move back after first word, then Option+D bound to deleteWordForward: deletes next word
    // and must NOT insert "∂".
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyF,
        Some(KeyEvent { key: Key::Text("ƒ".into()), mods: alt }),
        Some('f'),
        alt,
        Some("ƒ"),
        &["moveWordForward:"],
    );
    assert_eq!(rt.state.edit.focus, after_first_word);
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyD,
        Some(KeyEvent { key: Key::Text("∂".into()), mods: alt }),
        Some('d'),
        alt,
        Some("∂"),
        &["deleteWordForward:"],
    );
    assert!(!rt.state.edit.text.contains('∂'), "Option+D must never insert ∂");
    assert_ne!(rt.state.edit.text, "alpha beta gamma");

    // Ctrl+W bound to deleteWordBackward: from end of text removes "gamma".
    rt.update(|s, _| {
        s.edit.replace_text("one two three");
        s.edit.set_caret(s.edit.text.len());
    });
    rt.frame(0.0);
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyW,
        Some(KeyEvent { key: Key::Text("w".into()), mods: ctrl }),
        Some('w'),
        ctrl,
        Some("w"),
        &["deleteWordBackward:"],
    );
    assert_eq!(rt.state.edit.text, "one two ");

    // Even when modifiers would normally allow text insertion (e.g. plain Text("ƒ") on every
    // platform), an explicit selector command suppresses text insertion and executes the command.
    rt.update(|s, _| s.edit.set_caret(0));
    rt.frame(0.0);
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyF,
        Some(KeyEvent { key: Key::Text("ƒ".into()), mods: Mods::default() }),
        Some('f'),
        Mods::default(),
        Some("ƒ"),
        &["moveWordForward:"],
    );
    assert_eq!(rt.state.edit.text, "one two ");
    assert!(rt.state.edit.focus > 0);
}

#[test]
fn unbound_option_character_inserts_text_while_unrecognized_selector_suppresses_text() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(240.0, 80.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("input")
                .label("Input")
                .size(220.0, 36.0)
                .on_edit(|s: &mut State| &mut s.edit),
        )
    }

    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(State { edit }, view, (240.0, 80.0), Env::default());
    rt.frame(0.0);

    // Unbound character (no selector called by AppKit) inserts normally.
    // On macOS Option+3 produces "£" with alt=true; off macOS alt-alone is a command chord so
    // test with platform-appropriate modifiers.
    let insert_mods = if cfg!(any(target_os = "macos", target_os = "ios")) {
        Mods { alt: true, ..Mods::default() }
    } else {
        Mods::default()
    };
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::Digit3,
        Some(KeyEvent { key: Key::Text("£".into()), mods: insert_mods }),
        Some('3'),
        insert_mods,
        Some("£"),
        &[],
    );
    assert_eq!(rt.state.edit.text, "£");

    // A keystroke that AppKit resolved to an unrecognized non-noop selector must NOT insert its
    // bogus Option character ("Ω") into the focused text input.
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyZ,
        Some(KeyEvent { key: Key::Text("Ω".into()), mods: insert_mods }),
        Some('z'),
        insert_mods,
        Some("Ω"),
        &["centerSelectionInVisibleArea:"],
    );
    assert_eq!(rt.state.edit.text, "£", "unrecognized doCommandBySelector: must not insert text");
}

#[test]
fn app_input_key_and_capture_precede_selectors_and_non_text_focus_keeps_shortcuts() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
        intercepted: usize,
        app_keys: usize,
        intercept_input: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("input")
            .label("Input")
            .size(220.0, 36.0)
            .on_edit(|s: &mut State| &mut s.edit);
        if s.intercept_input {
            field = field.on_input_key(|s: &mut State, ev, tx| {
                if ev.mods.alt && tx.key_base() == Some('f') {
                    s.intercepted += 1;
                    return true;
                }
                false
            });
        }
        col().size(240.0, 100.0)
            .child(field)
            .child(el().key("btn").focusable(true).size(80.0, 28.0))
    }

    let mut edit = TextEdit::new("hello world");
    edit.focused = true;
    edit.set_caret(0);
    let mut rt = Runtime::new(
        State { edit, intercepted: 0, app_keys: 0, intercept_input: true },
        view,
        (240.0, 100.0),
        Env::default(),
    );
    rt.on_key = Some(|s, _, _| {
        s.app_keys += 1;
        true
    });
    rt.frame(0.0);

    let alt = Mods { alt: true, ..Mods::default() };

    // App/field on_input_key wins over DefaultKeyBinding.dict selector when it consumes the key.
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyF,
        Some(KeyEvent { key: Key::Text("ƒ".into()), mods: alt }),
        Some('f'),
        alt,
        Some("ƒ"),
        &["moveWordForward:"],
    );
    assert_eq!(rt.state.intercepted, 1);
    assert_eq!(rt.state.edit.focus, 0);

    // When focus leaves the text input (to a non-text element), app on_key receives the shortcut.
    rt.update(|s, tx| {
        s.intercept_input = false;
        tx.focus("btn", false);
    });
    rt.frame(0.0);
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyF,
        Some(KeyEvent { key: Key::Text("ƒ".into()), mods: alt }),
        Some('f'),
        alt,
        Some("ƒ"),
        &["moveWordForward:"],
    );
    assert_eq!(rt.state.app_keys, 1);
    assert_eq!(rt.state.edit.focus, 0);
}

#[test]
fn kill_yank_across_fields_dead_key_selector_and_read_only_field() {
    #[derive(Default)]
    struct State {
        a: TextEdit,
        b: TextEdit,
        ro: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(280.0, 160.0)
            .child(
                text_input(&s.a, TextStyle::new(14.0, 400.0))
                    .key("a")
                    .label("A")
                    .size(260.0, 36.0)
                    .on_edit(|s: &mut State| &mut s.a),
            )
            .child(
                text_input(&s.b, TextStyle::new(14.0, 400.0))
                    .key("b")
                    .label("B")
                    .size(260.0, 36.0)
                    .on_edit(|s: &mut State| &mut s.b),
            )
            .child(
                text_input(&s.ro, TextStyle::new(14.0, 400.0))
                    .key("ro")
                    .label("RO")
                    .read_only(true)
                    .size(260.0, 36.0)
                    .on_edit(|s: &mut State| &mut s.ro),
            )
    }

    let mut a = TextEdit::new("hello world");
    a.focused = true;
    a.set_caret(6);
    let b = TextEdit::new("say: ");
    let mut ro = TextEdit::new("readonly text");
    ro.set_caret(0);
    let mut rt = Runtime::new(State { a, b, ro }, view, (280.0, 160.0), Env::default());
    rt.frame(0.0);

    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let alt = Mods { alt: true, ..Mods::default() };

    // Kill to end of line in field A ("world"), then focus field B and yank it.
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyK,
        Some(KeyEvent { key: Key::Text("k".into()), mods: ctrl }),
        Some('k'),
        ctrl,
        Some("k"),
        &["deleteToEndOfParagraph:"],
    );
    assert_eq!(rt.state.a.text, "hello ");

    rt.update(|s, tx| {
        s.b.set_caret(s.b.text.len());
        tx.focus("b", false);
    });
    rt.frame(0.0);
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyY,
        Some(KeyEvent { key: Key::Text("y".into()), mods: ctrl }),
        Some('y'),
        ctrl,
        Some("y"),
        &["yank:"],
    );
    assert_eq!(rt.state.b.text, "say: world");

    // Rebound dead key with no logical KeyEvent still dispatches its selector to the focused field.
    rt.update(|s, _| s.b.set_caret(0));
    rt.frame(0.0);
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyE,
        None,
        Some('e'),
        alt,
        None,
        &["moveToEndOfLine:"],
    );
    assert_eq!(rt.state.b.focus, rt.state.b.text.len());

    // Read-only field allows movement selectors and swallows mutating selectors without text change.
    rt.update(|_, tx| tx.focus("ro", false));
    rt.frame(0.0);
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyF,
        Some(KeyEvent { key: Key::Text("ƒ".into()), mods: alt }),
        Some('f'),
        alt,
        Some("ƒ"),
        &["moveWordForward:"],
    );
    assert!(rt.state.ro.focus > 0);
    send_key_with_selectors(
        &mut rt,
        PhysicalKeyCode::KeyD,
        Some(KeyEvent { key: Key::Text("∂".into()), mods: alt }),
        Some('d'),
        alt,
        Some("∂"),
        &["deleteWordForward:"],
    );
    assert_eq!(rt.state.ro.text, "readonly text");
}

#[test]
fn direct_commit_followed_by_selector_macro_executes_in_fifo_order() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(240.0, 80.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("input")
                .label("Input")
                .size(220.0, 36.0)
                .on_edit(|s: &mut State| &mut s.edit),
        )
    }

    let mut edit = TextEdit::new("fn");
    edit.focused = true;
    edit.set_caret(2);
    let mut rt = Runtime::new(State { edit }, view, (240.0, 80.0), Env::default());
    rt.frame(0.0);

    // Simulates a DefaultKeyBinding.dict macro `("insertText:", "()", "moveBackward:")`:
    // Ime::Commit("()") runs first, followed by queued EditCommands([MoveBackward]).
    super::ime_core(rt.core_mut(), None, crate::edit::Ime::Commit("()".into()));
    rt.core_mut().queue_edit_commands(KeyCommands::from_macos_selectors(&["moveBackward:"]));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "fn()");
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), (3, 3));
}

/// Structural seam guard for `anomalyco/opencode-rune#3134`: vendored winit's macOS `WinitView`
/// must capture non-`noop:` `doCommandBySelector:` selectors during `keyDown:`, expose them via
/// `winit::platform::macos::take_key_commands`, and record every hunk in `vendor/winit.patch`.
#[test]
fn vendored_winit_macos_captures_do_command_by_selector_and_syncs_patch() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let view_rs = std::fs::read_to_string(root.join("vendor/winit/src/platform_impl/macos/view.rs"))
        .expect("read vendor/winit view.rs");
    let ime_text_rs = std::fs::read_to_string(root.join("vendor/winit/src/platform_impl/macos/ime_text.rs"))
        .expect("read vendor/winit ime_text.rs");
    let macos_rs = std::fs::read_to_string(root.join("vendor/winit/src/platform/macos.rs"))
        .expect("read vendor/winit platform/macos.rs");
    let patch = std::fs::read_to_string(root.join("vendor/winit.patch"))
        .expect("read vendor/winit.patch");

    assert!(view_rs.contains("key_commands: RefCell<Vec<String>>"));
    assert!(view_rs.contains("self.ivars().key_commands.borrow_mut().push(command.name().to_owned())"));
    assert!(view_rs.contains("super::ime_text::KEY_COMMANDS"));
    assert!(ime_text_rs.contains("pub(crate) static KEY_COMMANDS"));
    assert!(macos_rs.contains("pub fn take_key_commands(window_id: crate::window::WindowId) -> Vec<String>"));

    for needle in [
        "pub(crate) static KEY_COMMANDS",
        "pub fn take_key_commands(window_id: crate::window::WindowId) -> Vec<String>",
        "key_commands: RefCell<Vec<String>>",
        "self.ivars().key_commands.borrow_mut().push(command.name().to_owned())",
        "pub(crate) fn do_command_by_selector(&mut self, has_marked_text: bool, is_noop: bool) -> bool",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves macOS DefaultKeyBinding.dict command capture"
        );
    }

    // Smoke-check selector mapping stays wired into rune's edit crate.
    assert_eq!(EditCmd::from_macos_selector("moveWordForward:"), Some(EditCmd::MoveWordForward { extend: false }));
}