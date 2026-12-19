//! Clean-room unit tests for per-`Runtime` `KeyPlatform` overrides (`Runtime::set_key_platform`,
//! `Runtime::key_platform`, `Tx::key_platform`).

use super::*;
use crate::{
    Chord, ClipboardContent, Cx, El, Env, Key, KeyContext, KeyEvent, KeyModifierState, KeyPlatform,
    Keybind, Keymap, Mods, StrokeRef, TextEdit, TextStyle, Tx, col, el, text, text_input,
};

fn ctrl_mods() -> Mods {
    Mods { ctrl: true, ..Mods::default() }
}

fn logo_mods() -> Mods {
    Mods { logo: true, ..Mods::default() }
}

fn alt_mods() -> Mods {
    Mods { alt: true, ..Mods::default() }
}

fn shift_mods() -> Mods {
    Mods { shift: true, ..Mods::default() }
}

fn key_ev(key: Key, mods: Mods) -> KeyEvent {
    KeyEvent { key, mods }
}

fn click<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

#[test]
fn default_key_platform_and_size_budgets() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must stay 160 bytes");
        assert!(std::mem::size_of::<Node>() <= 120, "Node must stay <= 120 bytes");
    }
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx must stay <= 400 bytes, got {}",
        std::mem::size_of::<Tx>()
    );
    let tx = Tx::default();
    assert_eq!(tx.key_platform(), KeyPlatform::current());
    assert!(tx.cold.is_none());

    let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 100.0), Env::default());
    assert_eq!(rt.key_platform(), KeyPlatform::current());
    rt.set_key_platform(KeyPlatform::Linux);
    assert_eq!(rt.key_platform(), KeyPlatform::Linux);
    rt.set_key_platform(KeyPlatform::Mac);
    assert_eq!(rt.key_platform(), KeyPlatform::Mac);
    rt.set_key_platform(KeyPlatform::Windows);
    assert_eq!(rt.key_platform(), KeyPlatform::Windows);
}

#[test]
fn chord_and_keybind_matches_tx_follow_runtime_key_platform_while_matches_stays_host() {
    #[derive(Default)]
    struct S {
        tx_platform: Option<KeyPlatform>,
        chord_hit: bool,
        keybind_hit: bool,
        stroke_hit: bool,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 100.0).child(
            el().key("box")
                .size(100.0, 40.0)
                .focusable(true)
                .autofocus()
                .on_key(|s: &mut S, ev, tx| {
                    let chord = Chord::parse("mod+k").unwrap();
                    let bind = Keybind::new("mod+k").on(KeyPlatform::Windows, "alt+k");
                    let km = Keymap::new().bind("mod+k", "cmd");
                    let ctx = KeyContext::new();
                    s.tx_platform = Some(tx.key_platform());
                    s.chord_hit = chord.matches_tx(ev, tx);
                    s.keybind_hit = bind.matches_tx(ev, tx);
                    s.stroke_hit = !km.match_strokes(&[StrokeRef::from_tx(ev, tx)], &ctx, &[&ctx]).exact.is_empty();
                    true
                }),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("box", true));
    rt.frame(0.0);

    let ctrl_k = key_ev(Key::Text("k".into()), ctrl_mods());
    let logo_k = key_ev(Key::Text("k".into()), logo_mods());
    let alt_k = key_ev(Key::Text("k".into()), alt_mods());

    // Under Linux override: Ctrl+K matches `mod+k`; Logo+K does not.
    rt.set_key_platform(KeyPlatform::Linux);
    rt.key(ctrl_k.clone());
    rt.frame(0.0);
    assert_eq!(rt.state.tx_platform, Some(KeyPlatform::Linux));
    assert!(rt.state.chord_hit);
    assert!(rt.state.keybind_hit);
    assert!(rt.state.stroke_hit);

    rt.key(logo_k.clone());
    rt.frame(0.0);
    assert!(!rt.state.chord_hit);
    assert!(!rt.state.keybind_hit);
    assert!(!rt.state.stroke_hit);

    // Under Mac override: Logo+K matches `mod+k`; Ctrl+K does not.
    rt.set_key_platform(KeyPlatform::Mac);
    rt.key(logo_k.clone());
    rt.frame(0.0);
    assert_eq!(rt.state.tx_platform, Some(KeyPlatform::Mac));
    assert!(rt.state.chord_hit);
    assert!(rt.state.keybind_hit);
    assert!(rt.state.stroke_hit);

    rt.key(ctrl_k.clone());
    rt.frame(0.0);
    assert!(!rt.state.chord_hit);
    assert!(!rt.state.keybind_hit);
    assert!(!rt.state.stroke_hit);

    // Under Windows override: Alt+K matches the Windows-specific keybind; Ctrl+K matches `mod+k`.
    rt.set_key_platform(KeyPlatform::Windows);
    rt.key(alt_k);
    rt.frame(0.0);
    assert_eq!(rt.state.tx_platform, Some(KeyPlatform::Windows));
    assert!(!rt.state.chord_hit);
    assert!(rt.state.keybind_hit);

    rt.key(ctrl_k.clone());
    rt.frame(0.0);
    assert!(rt.state.chord_hit);
    assert!(!rt.state.keybind_hit);

    // Backward compatibility: `Chord::matches` / `Keybind::matches` without `Tx` still resolve
    // against `KeyPlatform::current()`.
    let mod_k = Chord::parse("mod+k").unwrap();
    let bind_k = Keybind::new("mod+k");
    assert_eq!(mod_k.matches(&ctrl_k), KeyPlatform::current() != KeyPlatform::Mac);
    assert_eq!(mod_k.matches(&logo_k), KeyPlatform::current() == KeyPlatform::Mac);
    assert_eq!(bind_k.matches(&ctrl_k), KeyPlatform::current() != KeyPlatform::Mac);
    assert_eq!(bind_k.matches(&logo_k), KeyPlatform::current() == KeyPlatform::Mac);
}

#[test]
fn runtime_keymap_and_shortcut_labels_follow_key_platform_override() {
    #[derive(Default)]
    struct S {
        fired: u32,
        label: Option<String>,
    }

    fn view(_: &S, cx: &mut Cx<S>) -> El {
        let label = cx.shortcut_label("cmd.open").unwrap_or_default();
        col()
            .size(200.0, 100.0)
            .on_action_id("cmd.open", |s: &mut S, tx| {
                s.fired += 1;
                s.label = tx.shortcut_label("cmd.open");
                true
            })
            .child(el().key(label).size(100.0, 40.0).focusable(true).autofocus())
    }

    let km = Keymap::new().bind("mod+k", "cmd.open");
    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0)).with_keymap(km);

    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);
    assert!(rt.find("Ctrl+K").is_some());
    rt.key(key_ev(Key::Text("k".into()), logo_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, 0);
    rt.key(key_ev(Key::Text("k".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, 1);
    assert_eq!(rt.state.label.as_deref(), Some("Ctrl+K"));

    rt.set_key_platform(KeyPlatform::Mac);
    rt.frame(0.0);
    assert!(rt.find("⌘K").is_some());
    rt.key(key_ev(Key::Text("k".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, 1);
    rt.key(key_ev(Key::Text("k".into()), logo_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, 2);
    assert_eq!(rt.state.label.as_deref(), Some("⌘K"));

    // Explicit `Keymap::platform(...)` still takes precedence over `Runtime::set_key_platform`.
    rt.set_keymap(Keymap::new().platform(KeyPlatform::Windows).bind("mod+k", "cmd.open"));
    rt.frame(0.0);
    assert!(rt.find("Ctrl+K").is_some());
    rt.key(key_ev(Key::Text("k".into()), logo_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, 2);
    rt.key(key_ev(Key::Text("k".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, 3);
}

fn editor_runtime(initial: &str, platform: KeyPlatform) -> Runtime<TextEdit> {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(300.0, 120.0).child(
            text_input(edit, style)
                .single_line()
                .key("field")
                .size(260.0, 32.0)
                .on_edit(|e: &mut TextEdit| e),
        )
    }
    let mut rt = Runtime::new(TextEdit::new(initial), view, (300.0, 120.0), Env::new(true, 1.0));
    rt.set_system_caret_blink(None);
    rt.set_key_platform(platform);
    rt.frame(0.0);
    click(&mut rt, "field");
    rt
}

#[test]
fn text_field_edit_shortcuts_follow_linux_override_on_every_host_os() {
    let mut rt = editor_runtime("hello world", KeyPlatform::Linux);
    rt.state.set_caret(0);
    rt.frame(0.0);

    // Logo+A does not select all under Linux override.
    rt.key(key_ev(Key::Command('a'), logo_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.range(), (0, 0));

    // Ctrl+A (both Key::Text and Key::Command forms) selects all.
    rt.key(key_ev(Key::Text("a".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.range(), (0, 11));

    // Logo+C does not copy; Ctrl+C copies selection.
    rt.key(key_ev(Key::Command('c'), logo_mods()));
    rt.frame(0.0);
    assert!(rt.take_copy_request().is_none());

    rt.key(key_ev(Key::Text("c".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.take_copy_request().as_deref(), Some("hello world"));

    // Ctrl+X cuts, Ctrl+Z undoes, Ctrl+Y redoes, Ctrl+Z undoes, Ctrl+Shift+Z redoes.
    rt.key(key_ev(Key::Text("x".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.take_copy_request().as_deref(), Some("hello world"));
    assert_eq!(rt.state.text, "");

    rt.key(key_ev(Key::Text("z".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.text, "hello world");

    rt.key(key_ev(Key::Text("y".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.text, "");

    rt.key(key_ev(Key::Command('z'), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.text, "hello world");

    rt.key(key_ev(Key::Text("Z".into()), Mods { ctrl: true, shift: true, ..Mods::default() }));
    rt.frame(0.0);
    assert_eq!(rt.state.text, "");

    // Logo+V does not paste; Ctrl+V and Shift+Insert both queue outbound paste reads.
    rt.key(key_ev(Key::Command('v'), logo_mods()));
    rt.frame(0.0);
    assert!(rt.edit.paste_queue.pop_outbound().is_none());

    rt.key(key_ev(Key::Text("v".into()), ctrl_mods()));
    rt.frame(0.0);
    let req1 = rt.edit.paste_queue.pop_outbound().expect("Ctrl+V queues paste on Linux");
    assert!(rt.paste_result_queued(req1.id, Some(ClipboardContent::new("one "))));
    rt.frame(0.0);
    assert_eq!(rt.state.text, "one ");

    rt.key(key_ev(Key::Insert, shift_mods()));
    rt.frame(0.0);
    let req2 = rt.edit.paste_queue.pop_outbound().expect("Shift+Insert queues paste on Linux");
    assert!(rt.paste_result_queued(req2.id, Some(ClipboardContent::new("two"))));
    rt.frame(0.0);
    assert_eq!(rt.state.text, "one two");
}

#[test]
fn text_field_edit_shortcuts_follow_mac_override_on_every_host_os() {
    let mut rt = editor_runtime("hello world", KeyPlatform::Mac);
    rt.state.set_caret(5);
    rt.frame(0.0);

    // Ctrl+A is AppKit move-to-line-start (NOT select all) under Mac override.
    rt.key(key_ev(Key::Text("a".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.range(), (0, 0));

    // Logo+A selects all.
    rt.key(key_ev(Key::Text("a".into()), logo_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.range(), (0, 11));

    // Ctrl+C does not copy; Logo+C copies.
    rt.key(key_ev(Key::Text("c".into()), ctrl_mods()));
    rt.frame(0.0);
    assert!(rt.take_copy_request().is_none());

    rt.key(key_ev(Key::Text("c".into()), logo_mods()));
    rt.frame(0.0);
    assert_eq!(rt.take_copy_request().as_deref(), Some("hello world"));

    // Logo+X cuts, Logo+Z undoes, Logo+Y does NOT redo on Mac, Logo+Shift+Z redoes.
    rt.key(key_ev(Key::Text("x".into()), logo_mods()));
    rt.frame(0.0);
    assert_eq!(rt.take_copy_request().as_deref(), Some("hello world"));
    assert_eq!(rt.state.text, "");

    rt.key(key_ev(Key::Text("z".into()), logo_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.text, "hello world");

    rt.key(key_ev(Key::Text("y".into()), logo_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.text, "hello world");

    rt.key(key_ev(Key::Text("Z".into()), Mods { logo: true, shift: true, ..Mods::default() }));
    rt.frame(0.0);
    assert_eq!(rt.state.text, "");

    // Ctrl+V and Shift+Insert do NOT paste under Mac override; Logo+V queues paste.
    rt.key(key_ev(Key::Text("v".into()), ctrl_mods()));
    rt.key(key_ev(Key::Insert, shift_mods()));
    rt.frame(0.0);
    assert!(rt.edit.paste_queue.pop_outbound().is_none());

    rt.key(key_ev(Key::Text("v".into()), logo_mods()));
    rt.frame(0.0);
    let req = rt.edit.paste_queue.pop_outbound().expect("Logo+V queues paste on Mac");
    assert!(rt.paste_result_queued(req.id, Some(ClipboardContent::new("mac"))));
    rt.frame(0.0);
    assert_eq!(rt.state.text, "mac");
}

#[test]
fn word_navigation_word_backspace_and_control_bindings_follow_overridden_platform() {
    // Mac override: Alt+Right lands on word end (5), Ctrl+Right steps 1 char (6),
    // Logo+Right jumps to line end (11), Alt+Backspace deletes previous word.
    let mut mac = editor_runtime("hello world", KeyPlatform::Mac);
    mac.state.set_caret(0);
    mac.frame(0.0);

    mac.key(key_ev(Key::Right, alt_mods()));
    mac.frame(0.0);
    assert_eq!(mac.state.focus, 5, "Mac Alt+Right lands at end of 'hello'");

    mac.key(key_ev(Key::Right, ctrl_mods()));
    mac.frame(0.0);
    assert_eq!(mac.state.focus, 6, "Mac Ctrl+Right steps a single character, not a word");

    mac.key(key_ev(Key::Right, logo_mods()));
    mac.frame(0.0);
    assert_eq!(mac.state.focus, 11, "Mac Logo+Right jumps to line end");

    mac.key(key_ev(Key::Backspace, alt_mods()));
    mac.frame(0.0);
    assert_eq!(mac.state.text, "hello ", "Mac Alt+Backspace deletes 'world'");

    mac.key(key_ev(Key::Left, alt_mods()));
    mac.frame(0.0);
    assert_eq!(mac.state.focus, 0, "Mac Alt+Left moves to start of 'hello'");

    // Linux override: Ctrl+Right lands at next word start (6), Ctrl+Backspace deletes word,
    // Ctrl+K does NOT kill to end of line (AppKit binding is macOS-only).
    let mut linux = editor_runtime("hello world", KeyPlatform::Linux);
    linux.state.set_caret(0);
    linux.frame(0.0);

    linux.key(key_ev(Key::Right, ctrl_mods()));
    linux.frame(0.0);
    assert_eq!(linux.state.focus, 6, "Linux Ctrl+Right lands at start of 'world'");

    linux.key(key_ev(Key::Left, ctrl_mods()));
    linux.frame(0.0);
    assert_eq!(linux.state.focus, 0, "Linux Ctrl+Left moves back to start of 'hello'");

    linux.key(key_ev(Key::Text("k".into()), ctrl_mods()));
    linux.frame(0.0);
    assert_eq!(linux.state.text, "hello world", "Linux Ctrl+K must not kill line");

    linux.state.set_caret(11);
    linux.frame(0.0);
    linux.key(key_ev(Key::Backspace, ctrl_mods()));
    linux.frame(0.0);
    assert_eq!(linux.state.text, "hello ", "Linux Ctrl+Backspace deletes 'world'");
}

#[test]
fn selectable_text_select_all_and_copy_follow_overridden_platform() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .size(260.0, 100.0)
            .selection_group(true)
            .child(text("select me".to_owned()).key("t").font(style).w(200.0).selectable(true))
    }

    let mut rt = Runtime::new((), view, (260.0, 100.0), Env::new(true, 1.0));
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    rt.key(key_ev(Key::Text("a".into()), logo_mods()));
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None);

    rt.key(key_ev(Key::Text("a".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("select me"));

    rt.key(key_ev(Key::Text("c".into()), logo_mods()));
    rt.frame(0.0);
    assert!(rt.take_copy_request().is_none());

    rt.key(key_ev(Key::Text("c".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.take_copy_request().as_deref(), Some("select me"));

    rt.set_key_platform(KeyPlatform::Mac);
    rt.key(key_ev(Key::Text("c".into()), ctrl_mods()));
    rt.frame(0.0);
    assert!(rt.take_copy_request().is_none());

    rt.key(key_ev(Key::Text("c".into()), logo_mods()));
    rt.frame(0.0);
    assert_eq!(rt.take_copy_request().as_deref(), Some("select me"));
}

#[test]
fn command_chord_override_folds_host_mods_and_blocks_text_leak() {
    // Super+Shift+K (⌘⇧K) and Super+Space (⌘Space) arrive off macOS with `logo: true, cmd: false`.
    // Under a Mac override they must classify as command chords and never insert into a focused field.
    let super_shift_k = key_ev(
        Key::Text("K".into()),
        Mods { logo: true, shift: true, ..Mods::default() },
    );
    let super_space = key_ev(Key::Text(" ".into()), logo_mods());

    assert!(super_shift_k.is_command_chord_on(KeyPlatform::Mac));
    assert!(!super_shift_k.is_command_chord_on(KeyPlatform::Linux));
    assert!(!super_shift_k.is_command_chord_on(KeyPlatform::Windows));

    assert!(super_space.is_command_chord_on(KeyPlatform::Mac));
    assert!(!super_space.is_command_chord_on(KeyPlatform::Linux));
    assert!(!super_space.is_command_chord_on(KeyPlatform::Windows));

    let mut mac = editor_runtime("hello", KeyPlatform::Mac);
    mac.state.set_caret(5);
    mac.frame(0.0);
    mac.key(super_shift_k);
    mac.key(super_space);
    mac.frame(0.0);
    assert_eq!(mac.state.text, "hello", "⌘⇧K and ⌘Space must not leak text under Mac override");

    // Native macOS Cmd+Option+A arrives with `cmd: true, logo: true, alt: true` (no Ctrl).
    // Under a Linux/Windows override on macOS it must stay a command chord (Super+Alt, not AltGr)
    // and never insert into a focused field; on non-macOS hosts `cmd` aliases Ctrl so `cmd+logo+alt`
    // carries Ctrl+Alt (AltGr).
    let cmd_opt_a = key_ev(
        Key::Text("a".into()),
        Mods { cmd: true, logo: true, alt: true, ..Mods::default() },
    );
    let expect_cmd_opt_chord = cfg!(any(
        target_os = "macos",
        target_os = "ios",
        all(target_arch = "wasm32", target_os = "unknown")
    ));
    assert_eq!(cmd_opt_a.is_command_chord_on(KeyPlatform::Linux), expect_cmd_opt_chord);
    assert_eq!(cmd_opt_a.is_command_chord_on(KeyPlatform::Windows), expect_cmd_opt_chord);
    assert!(cmd_opt_a.is_command_chord_on(KeyPlatform::Mac));

    let native_logo_alt_a = key_ev(
        Key::Text("a".into()),
        Mods {
            cmd: cfg!(any(target_os = "macos", target_os = "ios")),
            logo: true,
            alt: true,
            ..Mods::default()
        },
    );
    assert!(native_logo_alt_a.is_command_chord_on(KeyPlatform::Linux));
    assert!(native_logo_alt_a.is_command_chord_on(KeyPlatform::Windows));
    assert!(native_logo_alt_a.is_command_chord_on(KeyPlatform::Mac));

    let mut linux = editor_runtime("hello", KeyPlatform::Linux);
    linux.state.set_caret(5);
    linux.frame(0.0);
    linux.key(native_logo_alt_a);
    linux.frame(0.0);
    assert_eq!(linux.state.text, "hello", "Cmd+Option+A / Super+Alt+A must not leak text under Linux override");

    // Real Ctrl+Alt (AltGr) still inserts under Linux override and remains a chord under Mac override.
    let altgr_a = key_ev(
        Key::Text("a".into()),
        Mods { ctrl: true, alt: true, ..Mods::default() },
    );
    assert!(!altgr_a.is_command_chord_on(KeyPlatform::Linux));
    assert!(altgr_a.is_command_chord_on(KeyPlatform::Mac));
    linux.key(altgr_a);
    linux.frame(0.0);
    assert_eq!(linux.state.text, "helloa");
}

#[test]
fn extended_modifiers_do_not_trigger_focused_input_edit_commands() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        input_seen: Vec<(Key, KeyModifierState)>,
        app_seen: Vec<(Key, KeyModifierState)>,
        root_pasted: Vec<String>,
        consume_app: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(300.0, 120.0)
            .on_paste(|s: &mut S, pasted, _| s.root_pasted.push(pasted.to_owned()))
            .child(
                text_input(&s.edit, style)
                    .single_line()
                    .key("field")
                    .size(260.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.edit)
                    .on_input_key(|s: &mut S, ev, tx| {
                        s.input_seen.push((ev.key.clone(), tx.key_modifier_state()));
                        false
                    }),
            )
    }

    let mut rt = Runtime::new(
        S {
            edit: TextEdit::new("hello world").rich(),
            consume_app: true,
            ..S::default()
        },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(|s, ev, tx| {
        s.app_seen.push((ev.key.clone(), tx.key_modifier_state()));
        s.consume_app
    });
    rt.set_system_caret_blink(None);
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);
    click(&mut rt, "field");

    // Seed both an undo step ("hello world") and a redo step ("Ahello world!") so Ctrl+Z / Ctrl+Y
    // would visibly mutate text if triggered.
    rt.state.edit.set_caret(11);
    rt.frame(0.0);
    rt.key(key_ev(Key::Text("!".into()), Mods::default()));
    rt.frame(0.0);
    rt.state.edit.break_history_group();
    rt.state.edit.set_caret(0);
    rt.frame(0.0);
    rt.key(key_ev(Key::Text("A".into()), Mods::default()));
    rt.frame(0.0);
    rt.key(key_ev(Key::Text("z".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hello world!");

    // Select "hello" so copy, cut, paste, select-all, and bold would all mutate state.
    rt.state.edit.set_selection(0, 5);
    rt.frame(0.0);
    rt.state.input_seen.clear();
    rt.state.app_seen.clear();
    let _ = rt.take_copy_request();

    // 1. Ctrl+Hyper+{x,c,v,a,z,y,b} and Shift+Hyper+Insert on Linux: never mutate text, selection,
    //    marks, or clipboard, while reaching both `on_input_key` and `App::on_key`.
    let hyper = KeyModifierState::default().with_hyper(true);
    rt.set_key_modifier_state(hyper);
    for ch in ["x", "c", "v", "a", "z", "y", "b"] {
        rt.key(key_ev(Key::Text(ch.into()), ctrl_mods()));
    }
    rt.key(key_ev(Key::Insert, shift_mods()));
    rt.frame(0.0);

    assert_eq!(rt.state.edit.text, "hello world!");
    assert_eq!(rt.state.edit.range(), (0, 5));
    assert!(rt.state.edit.marks().is_empty());
    assert!(rt.take_copy_request().is_none());
    assert!(rt.edit.paste_queue.is_outbound_empty());
    assert_eq!(rt.state.input_seen.len(), 8);
    assert_eq!(rt.state.app_seen.len(), 8);
    assert!(rt.state.input_seen.iter().all(|(_, ext)| *ext == hyper));
    assert!(rt.state.app_seen.iter().all(|(_, ext)| *ext == hyper));

    // 2. XKB Meta + Key::Command('{x,c,v,a,z}') on Linux: same non-mutating pass-through.
    rt.state.input_seen.clear();
    rt.state.app_seen.clear();
    let xkb_meta = KeyModifierState::default().with_xkb_meta(true);
    rt.set_key_modifier_state(xkb_meta);
    for ch in ['x', 'c', 'v', 'a', 'z'] {
        rt.key(key_ev(Key::Command(ch), ctrl_mods()));
    }
    rt.frame(0.0);

    assert_eq!(rt.state.edit.text, "hello world!");
    assert_eq!(rt.state.edit.range(), (0, 5));
    assert!(rt.take_copy_request().is_none());
    assert!(rt.edit.paste_queue.is_outbound_empty());
    assert_eq!(rt.state.input_seen.len(), 5);
    assert_eq!(rt.state.app_seen.len(), 5);
    assert!(rt.state.input_seen.iter().all(|(_, ext)| *ext == xkb_meta));
    assert!(rt.state.app_seen.iter().all(|(_, ext)| *ext == xkb_meta));

    // 3. Ctrl+Hyper+K on Mac does not trigger AppKit kill-to-end-of-line; plain Ctrl+K still does.
    rt.set_key_platform(KeyPlatform::Mac);
    rt.state.edit.set_caret(0);
    rt.frame(0.0);
    rt.state.input_seen.clear();
    rt.state.app_seen.clear();
    rt.set_key_modifier_state(hyper);
    rt.key(key_ev(Key::Text("k".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hello world!");
    assert_eq!(rt.state.input_seen, [(Key::Text("k".into()), hyper)]);
    assert_eq!(rt.state.app_seen, [(Key::Text("k".into()), hyper)]);

    rt.set_key_modifier_state(KeyModifierState::default());
    rt.key(key_ev(Key::Text("k".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "");

    // 4. Unfocused root `on_paste` ignores Ctrl+Hyper+V and Shift+Hyper+Insert even when `App::on_key` declines.
    rt.set_key_platform(KeyPlatform::Linux);
    rt.key(key_ev(Key::Escape, Mods::default()));
    rt.frame(0.0);
    assert!(!rt.has_focus());
    rt.state.consume_app = false;
    rt.set_key_modifier_state(hyper);
    rt.key(key_ev(Key::Text("v".into()), ctrl_mods()));
    rt.key(key_ev(Key::Insert, shift_mods()));
    rt.frame(0.0);
    assert!(rt.edit.paste_queue.is_outbound_empty());
    assert!(rt.state.root_pasted.is_empty());
}

#[test]
fn extended_modifiers_do_not_trigger_selectable_text_select_all_or_copy() {
    #[derive(Default)]
    struct S {
        app_seen: Vec<(Key, KeyModifierState)>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .size(260.0, 100.0)
            .selection_group(true)
            .child(text("select me".to_owned()).key("t").font(style).w(200.0).selectable(true))
    }

    let mut rt = Runtime::new(S::default(), view, (260.0, 100.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, tx| {
        s.app_seen.push((ev.key.clone(), tx.key_modifier_state()));
        false
    });
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    let hyper = KeyModifierState::default().with_hyper(true);
    let xkb_meta = KeyModifierState::default().with_xkb_meta(true);

    // Ctrl+Hyper+A and Ctrl+XKB_Meta+A must not select all.
    rt.set_key_modifier_state(hyper);
    rt.key(key_ev(Key::Text("a".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None);

    rt.set_key_modifier_state(xkb_meta);
    rt.key(key_ev(Key::Command('a'), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None);

    // Plain Ctrl+A still selects all.
    rt.set_key_modifier_state(KeyModifierState::default());
    rt.key(key_ev(Key::Text("a".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("select me"));

    // Ctrl+Hyper+C and Ctrl+XKB_Meta+C must not copy the active selection.
    rt.set_key_modifier_state(hyper);
    rt.key(key_ev(Key::Text("c".into()), ctrl_mods()));
    rt.frame(0.0);
    assert!(rt.take_copy_request().is_none());

    rt.set_key_modifier_state(xkb_meta);
    rt.key(key_ev(Key::Command('c'), ctrl_mods()));
    rt.frame(0.0);
    assert!(rt.take_copy_request().is_none());

    assert_eq!(
        rt.state.app_seen,
        [
            (Key::Text("a".into()), hyper),
            (Key::Command('a'), xkb_meta),
            (Key::Text("a".into()), KeyModifierState::default()),
            (Key::Text("c".into()), hyper),
            (Key::Command('c'), xkb_meta),
        ]
    );

    // Plain Ctrl+C still copies.
    rt.set_key_modifier_state(KeyModifierState::default());
    rt.key(key_ev(Key::Text("c".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.take_copy_request().as_deref(), Some("select me"));
}

#[test]
fn extended_modifiers_do_not_trigger_tab_focus_traversal_or_list_code_indent() {
    #[derive(Default)]
    struct FocusS {
        app_seen: Vec<(Key, KeyModifierState)>,
    }

    fn focus_view(_: &FocusS, _: &mut Cx<FocusS>) -> El {
        col()
            .size(240.0, 120.0)
            .child(el().key("first").size(100.0, 32.0).focusable(true).autofocus())
            .child(el().key("second").size(100.0, 32.0).focusable(true))
    }

    let focused_key = |rt: &Runtime<FocusS>| {
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
    };

    let mut rt = Runtime::new(FocusS::default(), focus_view, (240.0, 120.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, tx| {
        s.app_seen.push((ev.key.clone(), tx.key_modifier_state()));
        true
    });
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("first", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));

    let hyper = KeyModifierState::default().with_hyper(true);
    let xkb_meta = KeyModifierState::default().with_xkb_meta(true);

    // Hyper+Tab / Shift+Hyper+Tab and XKB Meta+Tab / Shift+XKB Meta+Tab must not move focus.
    rt.set_key_modifier_state(hyper);
    rt.key(key_ev(Key::Tab, Mods::default()));
    rt.key(key_ev(Key::Tab, shift_mods()));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));

    rt.set_key_modifier_state(xkb_meta);
    rt.key(key_ev(Key::Tab, Mods::default()));
    rt.key(key_ev(Key::Tab, shift_mods()));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("first"));
    assert_eq!(
        rt.state.app_seen,
        [
            (Key::Tab, hyper),
            (Key::Tab, hyper),
            (Key::Tab, xkb_meta),
            (Key::Tab, xkb_meta),
        ]
    );

    // Plain Tab still traverses focus normally.
    rt.set_key_modifier_state(KeyModifierState::default());
    rt.key(key_ev(Key::Tab, Mods::default()));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("second"));

    // Hyper+Tab and XKB Meta+Tab inside list and code blocks must neither indent nor move focus.
    #[derive(Default)]
    struct RichS {
        list: TextEdit,
        code: TextEdit,
        input_seen: Vec<(Key, KeyModifierState)>,
        app_seen: Vec<(Key, KeyModifierState)>,
    }

    fn rich_view(s: &RichS, _: &mut Cx<RichS>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(300.0, 160.0)
            .child(
                text_input(&s.list, style)
                    .key("list")
                    .size(260.0, 60.0)
                    .on_edit(|s: &mut RichS| &mut s.list)
                    .on_input_key(|s: &mut RichS, ev, tx| {
                        s.input_seen.push((ev.key.clone(), tx.key_modifier_state()));
                        false
                    }),
            )
            .child(
                text_input(&s.code, style)
                    .key("code")
                    .size(260.0, 60.0)
                    .on_edit(|s: &mut RichS| &mut s.code)
                    .on_input_key(|s: &mut RichS, ev, tx| {
                        s.input_seen.push((ev.key.clone(), tx.key_modifier_state()));
                        false
                    }),
            )
    }

    let mut list = TextEdit::new("item").rich();
    list.set_block(crate::edit::Block::Bullet(0));
    let mut code = TextEdit::new("let x = 1;").rich();
    code.set_block(crate::edit::Block::Code);

    let mut rich = Runtime::new(
        RichS { list, code, ..RichS::default() },
        rich_view,
        (300.0, 160.0),
        Env::new(true, 1.0),
    );
    rich.on_key = Some(|s, ev, tx| {
        s.app_seen.push((ev.key.clone(), tx.key_modifier_state()));
        true
    });
    rich.set_system_caret_blink(None);
    rich.set_key_platform(KeyPlatform::Linux);
    rich.frame(0.0);
    click(&mut rich, "list");

    rich.set_key_modifier_state(hyper);
    rich.key(key_ev(Key::Tab, Mods::default()));
    rich.set_key_modifier_state(xkb_meta);
    rich.key(key_ev(Key::Tab, Mods::default()));
    rich.frame(0.0);
    assert_eq!(rich.state.list.blocks()[0], crate::edit::Block::Bullet(0));
    assert_eq!(rich.state.list.text, "item");
    assert!(rich.state.list.focused);
    assert!(!rich.state.code.focused);
    assert_eq!(rich.state.input_seen, [(Key::Tab, hyper), (Key::Tab, xkb_meta)]);
    assert_eq!(rich.state.app_seen, [(Key::Tab, hyper), (Key::Tab, xkb_meta)]);

    // Plain Tab indents the list item.
    rich.set_key_modifier_state(KeyModifierState::default());
    rich.key(key_ev(Key::Tab, Mods::default()));
    rich.frame(0.0);
    assert_eq!(rich.state.list.blocks()[0], crate::edit::Block::Bullet(1));

    // Focus code block: Hyper+Tab must not insert indentation or move focus.
    click(&mut rich, "code");
    rich.state.code.set_caret(0);
    rich.frame(0.0);
    rich.state.input_seen.clear();
    rich.state.app_seen.clear();

    rich.set_key_modifier_state(hyper);
    rich.key(key_ev(Key::Tab, Mods::default()));
    rich.frame(0.0);
    assert_eq!(rich.state.code.text, "let x = 1;");
    assert!(rich.state.code.focused);
    assert!(!rich.state.list.focused);
    assert_eq!(rich.state.input_seen, [(Key::Tab, hyper)]);
    assert_eq!(rich.state.app_seen, [(Key::Tab, hyper)]);

    // Plain Tab indents the code block.
    rich.set_key_modifier_state(KeyModifierState::default());
    rich.key(key_ev(Key::Tab, Mods::default()));
    rich.frame(0.0);
    assert_ne!(rich.state.code.text, "let x = 1;");
}

#[test]
fn extended_modifiers_windows_edit_chords_and_bare_command_xkb_meta_do_not_mutate() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        input_seen: Vec<(Key, KeyModifierState)>,
        app_seen: Vec<(Key, KeyModifierState)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(300.0, 120.0).child(
            text_input(&s.edit, style)
                .single_line()
                .key("field")
                .size(260.0, 32.0)
                .on_edit(|s: &mut S| &mut s.edit)
                .on_input_key(|s: &mut S, ev, tx| {
                    s.input_seen.push((ev.key.clone(), tx.key_modifier_state()));
                    false
                }),
        )
    }

    let mut rt = Runtime::new(
        S { edit: TextEdit::new("hello world"), ..S::default() },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(|s, ev, tx| {
        s.app_seen.push((ev.key.clone(), tx.key_modifier_state()));
        true
    });
    rt.set_system_caret_blink(None);
    rt.set_key_platform(KeyPlatform::Windows);
    rt.frame(0.0);
    click(&mut rt, "field");

    // Seed undo + redo history so Ctrl+Z / Ctrl+Y would visibly mutate text if triggered.
    rt.state.edit.set_caret(11);
    rt.frame(0.0);
    rt.key(key_ev(Key::Text("!".into()), Mods::default()));
    rt.frame(0.0);
    rt.state.edit.break_history_group();
    rt.state.edit.set_caret(0);
    rt.frame(0.0);
    rt.key(key_ev(Key::Text("A".into()), Mods::default()));
    rt.frame(0.0);
    rt.key(key_ev(Key::Text("z".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hello world!");

    rt.state.edit.set_selection(0, 5);
    rt.frame(0.0);
    rt.state.input_seen.clear();
    rt.state.app_seen.clear();
    let _ = rt.take_copy_request();

    // 1. Windows: Ctrl+Hyper+{x,c,v,a,z,y}, Shift+Hyper+Insert, and Ctrl+Hyper+Insert do not mutate.
    let hyper = KeyModifierState::default().with_hyper(true);
    rt.set_key_modifier_state(hyper);
    for ch in ["x", "c", "v", "a", "z", "y"] {
        rt.key(key_ev(Key::Text(ch.into()), ctrl_mods()));
    }
    rt.key(key_ev(Key::Insert, shift_mods()));
    rt.key(key_ev(Key::Insert, ctrl_mods()));
    rt.frame(0.0);

    assert_eq!(rt.state.edit.text, "hello world!");
    assert_eq!(rt.state.edit.range(), (0, 5));
    assert!(rt.take_copy_request().is_none());
    assert!(rt.edit.paste_queue.is_outbound_empty());
    assert_eq!(rt.state.input_seen.len(), 8);
    assert_eq!(rt.state.app_seen.len(), 8);
    assert!(rt.state.input_seen.iter().all(|(_, ext)| *ext == hyper));
    assert!(rt.state.app_seen.iter().all(|(_, ext)| *ext == hyper));

    // 2. Exact repro: XKB Meta + Key::Command('x') with empty Mods::default() must not cut text.
    rt.state.input_seen.clear();
    rt.state.app_seen.clear();
    let xkb_meta = KeyModifierState::default().with_xkb_meta(true);
    rt.set_key_modifier_state(xkb_meta);
    rt.key(key_ev(Key::Command('x'), Mods::default()));
    rt.frame(0.0);

    assert_eq!(rt.state.edit.text, "hello world!");
    assert_eq!(rt.state.edit.range(), (0, 5));
    assert!(rt.take_copy_request().is_none());
    assert_eq!(rt.state.input_seen, [(Key::Command('x'), xkb_meta)]);
    assert_eq!(rt.state.app_seen, [(Key::Command('x'), xkb_meta)]);

    // Sanity: bare Key::Command('x') without XKB Meta cuts the selected text.
    rt.set_key_modifier_state(KeyModifierState::default());
    rt.key(key_ev(Key::Command('x'), Mods::default()));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, " world!");
    assert_eq!(rt.take_copy_request().as_deref(), Some("hello"));
}