//! Clean-room unit tests for per-`Runtime` `KeyPlatform` overrides (`Runtime::set_key_platform`,
//! `Runtime::key_platform`, `Tx::key_platform`).

use super::*;
use crate::{
    Chord, ClipboardContent, Cx, El, Env, Key, KeyContext, KeyEvent, KeyPlatform, Keybind, Keymap,
    Mods, StrokeRef, TextEdit, TextStyle, Tx, col, el, text, text_input,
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
        assert_eq!(std::mem::size_of::<El>(), 192, "El must stay 192 bytes");
        assert_eq!(std::mem::size_of::<Node>(), 192, "Node must stay 192 bytes");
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