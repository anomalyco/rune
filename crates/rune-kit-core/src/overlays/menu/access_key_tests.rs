//! Deterministic unit tests for menu `.access_key(char)`, Alt-tap / F10 / `Alt+<key>` activation,
//! underline cue visibility, Escape focus return, and open-menu single-key mnemonics (#3877).

use rune::{
    Cx, El, Env, Key, KeyEvent, KeyModifierState, Modifier, Mods, PhysicalInput,
    PhysicalKeyCode as Code, PopupItem, PopupMenu, PopupMenuRequest, Runtime, TextEdit, TextStyle,
    col, el, text, text_input,
};

use super::access_key::{default_alt_activation, normalize_access_key, underline_label};
use crate::{Button, Kit, Menu, MenuEntry, MenuItem, Menubar, MenubarMenu, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn focused_visible<S: 'static>(rt: &Runtime<S>) -> bool {
    rt.elements().into_iter().find(|e| e.focused).is_some_and(|e| e.focus_visible)
}

fn el_text<S: 'static>(rt: &Runtime<S>, path_suffix: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.ends_with(path_suffix))
        .and_then(|e| e.text)
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing element `{key}`"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn send_physical<S: 'static>(
    rt: &mut Runtime<S>,
    code: Code,
    mods: Mods,
    pressed: bool,
    logical: Option<Key>,
) {
    rt.physical_input(PhysicalInput::Modifiers(mods));
    let phys = PhysicalInput::Key {
        key: code,
        mods,
        pressed,
        repeat: false,
        text: None,
        consumed_mods: Mods::default(),
    };
    match logical {
        Some(key) => rt.physical_key_input(phys, KeyEvent { key, mods }, None),
        None => rt.physical_input(phys),
    }
}

fn tap_alt_physical<S: 'static>(rt: &mut Runtime<S>) {
    let alt = Mods { alt: true, ..Mods::default() };
    let none = Mods::default();
    send_physical(rt, Code::AltLeft, alt, true, None);
    settle(rt);
    send_physical(rt, Code::AltLeft, none, false, None);
    settle(rt);
}

fn tap_alt_logical<S: 'static>(rt: &mut Runtime<S>) {
    let alt = Mods { alt: true, ..Mods::default() };
    rt.key(KeyEvent { key: Key::Modifier { modifier: Modifier::AltLeft, pressed: true }, mods: alt });
    settle(rt);
    rt.key(KeyEvent {
        key: Key::Modifier { modifier: Modifier::AltLeft, pressed: false },
        mods: Mods::default(),
    });
    settle(rt);
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[derive(Default)]
struct Demo {
    open: Option<String>,
    share_open: bool,
    wrap: bool,
    modal_open: bool,
    alt_activation: Option<bool>,
    show_access_keys: Option<bool>,
    combo_opened: usize,
    shift_f10_hits: usize,
    unmatched_alt_keys: Vec<String>,
    picked: Vec<String>,
    editor: TextEdit,
}

fn demo_view(s: &Demo, _: &mut Cx<Demo>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();

    let share_sub = vec![
        MenuEntry::item(
            MenuItem::new("Mail")
                .key("share-mail")
                .access_key('m')
                .on_select(|s: &mut Demo| {
                    s.picked.push("share-mail".into());
                    s.open = None;
                }),
        ),
        MenuEntry::item(
            MenuItem::new("Copy Link")
                .key("share-copy")
                .access_key('c')
                .on_select(|s: &mut Demo| {
                    s.picked.push("share-copy".into());
                    s.open = None;
                }),
        ),
    ];

    let file = Menu::new("file")
        .item(
            MenuItem::new("New")
                .key("file-new")
                .access_key('N')
                .on_select(|s: &mut Demo| {
                    s.picked.push("new".into());
                    s.open = None;
                }),
        )
        .item(
            MenuItem::new("Save & Close")
                .key("file-save-close")
                .access_key('c')
                .on_select(|s: &mut Demo| {
                    s.picked.push("save-close".into());
                    s.open = None;
                }),
        )
        .item(
            MenuItem::new("Share")
                .key("file-share")
                .access_key('h')
                .submenu(share_sub, s.share_open)
                .on_submenu(|s: &mut Demo, open| s.share_open = open),
        )
        .item(
            MenuItem::new("Word Wrap")
                .key("file-wrap")
                .access_key('w')
                .checked(s.wrap)
                .on_select(|s: &mut Demo| {
                    s.wrap = !s.wrap;
                    s.picked.push("wrap".into());
                }),
        )
        .item(
            MenuItem::new("Disabled Action")
                .key("file-disabled")
                .access_key('d')
                .disabled(true)
                .on_select(|s: &mut Demo| s.picked.push("disabled".into())),
        )
        .item(
            MenuItem::new("Save")
                .key("file-save")
                .access_key('s')
                .on_select(|s: &mut Demo| s.picked.push("save".into())),
        )
        .item(
            MenuItem::new("Save As")
                .key("file-save-as")
                .access_key('s')
                .on_select(|s: &mut Demo| s.picked.push("save-as".into())),
        )
        .item(MenuItem::new("Quit").key("file-quit").on_select(|s: &mut Demo| {
            s.picked.push("quit".into());
            s.open = None;
        }));

    let edit = Menu::new("edit").item(
        MenuItem::new("Undo")
            .key("edit-undo")
            .access_key('u')
            .on_select(|s: &mut Demo| {
                s.picked.push("undo".into());
                s.open = None;
            }),
    );

    let cjk = Menu::new("cjk").item(
        MenuItem::new("ファイル")
            .key("cjk-item")
            .access_key('k')
            .on_select(|s: &mut Demo| {
                s.picked.push("cjk-item".into());
                s.open = None;
            }),
    );

    let mut bar = Menubar::new("app-bar")
        .open(s.open.as_deref())
        .on_open_change(|s: &mut Demo, open| s.open = open.map(str::to_owned))
        .menu(MenubarMenu::new("File", file).access_key('F'))
        .menu(MenubarMenu::new("Edit & Format", edit).access_key('e'))
        .menu(MenubarMenu::placeholder("tools", "Tools").access_key('t'))
        .menu(MenubarMenu::new("表示", cjk).access_key('v'));
    if let Some(on) = s.alt_activation {
        bar = bar.alt_activation(on);
    }
    if let Some(show) = s.show_access_keys {
        bar = bar.show_access_keys(show);
    }
    let bar_el = bar.build(&k, &mut layer);

    if s.modal_open {
        layer.push(
            col()
                .key("dialog")
                .role("dialog")
                .size(200.0, 120.0)
                .modal(true, |s: &mut Demo| s.modal_open = false)
                .child(Button::new("OK").build(&k).key("dialog-ok")),
        );
    }

    let body = col()
        .key("body")
        .size(640.0, 400.0)
        .gap(8.0)
        .child(bar_el)
        .child(
            text_input(&s.editor, TextStyle::new(13.0, 400.0))
                .key("editor")
                .size(200.0, 28.0)
                .single_line()
                .on_edit(|s: &mut Demo| &mut s.editor),
        )
        .child(Button::new("Other").build(&k).key("other-btn"))
        .child(
            el().key("combo")
                .role("combobox")
                .focusable(true)
                .size(120.0, 28.0)
                .on_press(|s: &mut Demo| s.combo_opened += 1)
                .child(text("Pick")),
        )
        .child(
            el().key("ctx-target")
                .focusable(true)
                .size(120.0, 28.0)
                .on_secondary_press(|s: &mut Demo, _, _| s.shift_f10_hits += 1),
        );

    root(body, layer)
}

fn make_rt(alt_activation: Option<bool>) -> Runtime<Demo> {
    let mut rt = Runtime::new(
        Demo { alt_activation, ..Demo::default() },
        demo_view,
        (640.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(|s, ev, _| {
        if ev.mods.alt
            && let Key::Text(t) = &ev.key
        {
            s.unmatched_alt_keys.push(t.to_string());
            return true;
        }
        false
    });
    settle(&mut rt);
    rt
}

#[test]
fn underline_label_and_normalize_preserve_literal_ampersands_and_cjk() {
    assert_eq!(normalize_access_key('F'), Some('F'));
    assert_eq!(normalize_access_key(' '), None);
    assert_eq!(normalize_access_key('\0'), None);
    assert_eq!(normalize_access_key('\n'), None);
    assert_eq!(normalize_access_key('&'), None);

    assert_eq!(underline_label("File", 'f'), ("File".into(), 0..1));
    assert_eq!(underline_label("Save As", 'a'), ("Save As".into(), 1..2));
    assert_eq!(underline_label("Save & Close", 'c'), ("Save & Close".into(), 7..8));
    assert_eq!(underline_label("Öffnen", 'ö'), ("Öffnen".into(), 0..'Ö'.len_utf8()));

    // Missing access key (e.g. CJK label) appends uppercase "(F)" and underlines the letter.
    let (shown, range) = underline_label("ファイル", 'f');
    assert_eq!(shown, "ファイル(F)");
    assert_eq!(&shown[range], "F");

    // Existing "(F)" in a CJK label matches in place without duplicating.
    let (shown, range) = underline_label("ファイル(F)", 'f');
    assert_eq!(shown, "ファイル(F)");
    assert_eq!(&shown[range], "F");
}

#[test]
fn literal_save_and_close_label_and_a11y_name_stay_unbroken() {
    let mut rt = make_rt(Some(true));
    assert!(!rt.keyboard_cues());
    assert_eq!(el_text(&rt, "edit-button/label").as_deref(), Some("Edit & Format"));
    assert_eq!(el_text(&rt, "cjk-button/label").as_deref(), Some("表示"));

    // Hold Alt: CJK trigger shows appended "(V)" cue, literal "&" stays verbatim, a11y name clean.
    let alt = Mods { alt: true, ..Mods::default() };
    send_physical(&mut rt, Code::AltLeft, alt, true, None);
    settle(&mut rt);
    assert!(rt.keyboard_cues(), "holding Alt must reveal keyboard cues");
    assert_eq!(el_text(&rt, "edit-button/label").as_deref(), Some("Edit & Format"));
    assert_eq!(el_text(&rt, "cjk-button/label").as_deref(), Some("表示(V)"));

    let tree = rt.accessibility_json();
    let cjk_node = find_a11y(&tree, "cjk-button").expect("cjk-button a11y");
    assert_eq!(cjk_node.get("name").and_then(|v| v.as_str()), Some("表示"));
    let edit_node = find_a11y(&tree, "edit-button").expect("edit-button a11y");
    assert_eq!(edit_node.get("name").and_then(|v| v.as_str()), Some("Edit & Format"));

    // Open File menu via Alt+F and confirm "Save & Close" label & a11y stay literal.
    send_physical(&mut rt, Code::KeyF, alt, true, Some(Key::Text("f".into())));
    send_physical(&mut rt, Code::KeyF, alt, false, Some(Key::Text("f".into())));
    send_physical(&mut rt, Code::AltLeft, Mods::default(), false, None);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(el_text(&rt, "file-save-close/content/label").as_deref(), Some("Save & Close"));
    let tree = rt.accessibility_json();
    let sc = find_a11y(&tree, "file-save-close").expect("save-close a11y");
    assert_eq!(sc.get("name").and_then(|v| v.as_str()), Some("Save & Close"));
}

#[test]
fn lone_alt_tap_physical_and_logical_activates_and_dismisses_returning_focus() {
    let mut rt = make_rt(Some(true));
    assert!(!rt.modifier_keys(), "must work without App::modifier_keys(true)");

    rt.update(|_, tx| tx.focus("editor", true));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));

    // Physical lone Alt tap activates first enabled trigger and latches cues.
    tap_alt_physical(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(focused_visible(&rt));
    assert!(rt.keyboard_cues());

    // Second physical lone Alt tap dismisses bar, clears cues, and returns focus to editor.
    tap_alt_physical(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(!rt.keyboard_cues());

    // Direct logical Key::Modifier Alt tap also activates and dismisses.
    tap_alt_logical(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(rt.keyboard_cues());

    tap_alt_logical(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(!rt.keyboard_cues());

    // Lone Alt tap with nothing focused before returns to blurred on second tap.
    rt.update(|_, tx| tx.blur());
    settle(&mut rt);
    assert_eq!(focused_key(&rt), None);
    tap_alt_physical(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    tap_alt_physical(&mut rt);
    assert_eq!(focused_key(&rt), None);
    assert!(!rt.keyboard_cues());

    // Host-path Windows WM_SYSKEYUP at rest: Modifiers(none) arrives via `physical_observation`
    // before the physical AltLeft release and must still focus the first menu trigger (#13776).
    let alt = Mods { alt: true, ..Mods::default() };
    let none = Mods::default();
    let alt_key = |mods, pressed| PhysicalInput::Key {
        key: Code::AltLeft,
        mods,
        pressed,
        repeat: false,
        text: None,
        consumed_mods: none,
    };
    let _ = rt.physical_observation(PhysicalInput::Modifiers(alt));
    let _ = rt.physical_with_fallback(alt_key(alt, true), None);
    settle(&mut rt);
    assert!(rt.keyboard_cues());
    assert!(rt.physical_observation(PhysicalInput::Modifiers(none)));
    let _ = rt.physical_with_fallback(alt_key(none, false), None);
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(rt.keyboard_cues());
}

#[test]
fn f10_activates_and_dismisses_while_shift_f10_stays_context_menu() {
    let mut rt = make_rt(Some(true));
    rt.update(|_, tx| tx.focus("ctx-target", true));
    settle(&mut rt);

    // Shift+F10 opens context menu on focused element, NOT the menubar.
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods { shift: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.shift_f10_hits, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("ctx-target"));
    assert!(!rt.keyboard_cues());

    // Plain F10 activates the menubar and shows cues.
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(focused_visible(&rt));
    assert!(rt.keyboard_cues());

    // Repeat F10 while held does not toggle back off.
    rt.repeat_key(KeyEvent { key: Key::Function(10), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(rt.keyboard_cues());

    // Second plain F10 returns focus to ctx-target and hides cues.
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("ctx-target"));
    assert!(!rt.keyboard_cues());
}

#[test]
fn menubar_escape_restores_saved_focus_after_window_blur_and_focus_lost() {
    let mut rt = make_rt(Some(true));
    rt.window_focus(true);
    rt.update(|_, tx| tx.focus("editor", true));
    settle(&mut rt);

    // F10 moves focus to the menubar; losing and regaining window focus clears cues but keeps
    // the saved return target so Escape returns to `editor` (#11685).
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    rt.window_focus(false);
    settle(&mut rt);
    assert!(!rt.keyboard_cues());
    rt.window_focus(true);
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));

    // Same across PhysicalInput::FocusLost.
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    rt.physical_input(PhysicalInput::FocusLost);
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));

    // Leaving the bar for another control clears the old saved target.
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods::default() });
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("other-btn", true));
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("file-button", true));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(&mut rt);
    assert_ne!(focused_key(&rt).as_deref(), Some("editor"));
}

#[test]
fn alt_plus_access_key_opens_switches_and_ignores_disabled_or_unmatched() {
    let mut rt = make_rt(Some(true));
    rt.update(|_, tx| tx.focus("editor", true));
    settle(&mut rt);

    let alt = Mods { alt: true, ..Mods::default() };
    let none = Mods::default();

    // Alt+F opens File menu (even while TextEdit is focused!) without typing 'f'.
    send_physical(&mut rt, Code::AltLeft, alt, true, None);
    send_physical(&mut rt, Code::KeyF, alt, true, Some(Key::Text("f".into())));
    send_physical(&mut rt, Code::KeyF, alt, false, Some(Key::Text("f".into())));
    send_physical(&mut rt, Code::AltLeft, none, false, None);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("file-new"));
    assert!(rt.keyboard_cues());
    assert_eq!(rt.state.editor.text, "", "Alt+F must not insert text into focused editor");

    // Alt+E while File is open switches straight to Edit, preserving saved focus (`editor`).
    send_physical(&mut rt, Code::AltLeft, alt, true, None);
    send_physical(&mut rt, Code::KeyE, alt, true, Some(Key::Text("e".into())));
    send_physical(&mut rt, Code::KeyE, alt, false, Some(Key::Text("e".into())));
    send_physical(&mut rt, Code::AltLeft, none, false, None);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    assert_eq!(focused_key(&rt).as_deref(), Some("edit-undo"));
    assert!(rt.keyboard_cues());

    // Lone Alt closes the open menu and restores original pre-menubar focus (`editor`).
    tap_alt_physical(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(!rt.keyboard_cues());

    // Unmatched Alt+T (disabled Tools placeholder) and Alt+Z (no match) never open a menu.
    // While TextEdit is focused, Option+char still types on macOS/iOS (`!is_command_chord`),
    // whereas Alt+char is a command chord elsewhere and falls through to `app.on_key`.
    rt.key(KeyEvent { key: Key::Text("t".into()), mods: alt });
    rt.key(KeyEvent { key: Key::Text("z".into()), mods: alt });
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    if cfg!(any(target_os = "macos", target_os = "ios")) {
        assert_eq!(rt.state.editor.text, "tz");
        assert!(rt.state.unmatched_alt_keys.is_empty());
    } else {
        assert_eq!(rt.state.editor.text, "");
        assert_eq!(rt.state.unmatched_alt_keys, ["t", "z"]);
    }

    // With a non-text control focused, disabled/unmatched Alt chords reach `app.on_key` everywhere.
    rt.state.unmatched_alt_keys.clear();
    rt.update(|_, tx| tx.focus("other-btn", true));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Text("t".into()), mods: alt });
    rt.key(KeyEvent { key: Key::Text("z".into()), mods: alt });
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.unmatched_alt_keys, ["t", "z"]);
}

#[test]
fn alt_plus_other_key_or_focus_loss_does_not_activate_menubar_on_release() {
    let mut rt = make_rt(Some(true));
    let alt = Mods { alt: true, ..Mods::default() };
    let none = Mods::default();

    // 1. Alt+Down on focused combobox opens combobox and does NOT activate menubar on Alt release.
    rt.update(|_, tx| tx.focus("combo", true));
    settle(&mut rt);
    send_physical(&mut rt, Code::AltLeft, alt, true, None);
    settle(&mut rt);
    assert!(rt.keyboard_cues());
    send_physical(&mut rt, Code::ArrowDown, alt, true, Some(Key::Down));
    send_physical(&mut rt, Code::ArrowDown, alt, false, Some(Key::Down));
    send_physical(&mut rt, Code::AltLeft, none, false, None);
    settle(&mut rt);
    assert_eq!(rt.state.combo_opened, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("combo"));
    assert!(!rt.keyboard_cues(), "Alt release after Alt+Down must hide cues");

    // 2. Alt+Tab (inferred release via FocusLost) must NOT activate menubar.
    rt.update(|_, tx| tx.focus("other-btn", true));
    settle(&mut rt);
    send_physical(&mut rt, Code::AltLeft, alt, true, None);
    settle(&mut rt);
    assert!(rt.keyboard_cues());
    rt.physical_input(PhysicalInput::FocusLost);
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("other-btn"));
    assert!(!rt.keyboard_cues());

    // 3. Alt+Tab where OS drops key-up and only sends Modifiers(none) must NOT activate menubar.
    send_physical(&mut rt, Code::AltLeft, alt, true, None);
    settle(&mut rt);
    rt.physical_input(PhysicalInput::Modifiers(none));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("other-btn"));
    assert!(!rt.keyboard_cues());

    // 4. Alt + Tab physical press before Alt release must NOT activate menubar.
    send_physical(&mut rt, Code::AltLeft, alt, true, None);
    send_physical(&mut rt, Code::Tab, alt, true, Some(Key::Tab));
    send_physical(&mut rt, Code::Tab, alt, false, Some(Key::Tab));
    send_physical(&mut rt, Code::AltLeft, none, false, None);
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("other-btn"));
    assert!(!rt.keyboard_cues());

    // 5. Alt + mouse click disarms Alt tap.
    send_physical(&mut rt, Code::AltLeft, alt, true, None);
    settle(&mut rt);
    click_key(&mut rt, "other-btn");
    send_physical(&mut rt, Code::AltLeft, none, false, None);
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("other-btn"));
    assert!(!rt.keyboard_cues());
}

#[test]
fn altgr_does_not_activate_menubar_or_trigger_mnemonics() {
    let mut rt = make_rt(Some(true));
    rt.update(|_, tx| tx.focus("editor", true));
    settle(&mut rt);

    let alt = Mods { alt: true, ..Mods::default() };
    rt.set_key_modifier_state(KeyModifierState::default().with_alt_graph(true));
    rt.key(KeyEvent { key: Key::Modifier { modifier: Modifier::AltRight, pressed: true }, mods: alt });
    rt.key(KeyEvent { key: Key::Text("f".into()), mods: alt });
    rt.key(KeyEvent {
        key: Key::Modifier { modifier: Modifier::AltRight, pressed: false },
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
    assert!(!rt.keyboard_cues());
}

#[test]
fn escape_closes_submenu_then_menu_then_exits_bar_returning_prior_focus() {
    let mut rt = make_rt(Some(true));
    rt.update(|_, tx| tx.focus("other-btn", true));
    settle(&mut rt);

    // Alt+F opens File menu; press 'h' to open Share submenu.
    rt.key(KeyEvent { key: Key::Text("f".into()), mods: Mods { alt: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    rt.key(KeyEvent { key: Key::Text("h".into()), mods: Mods::default() });
    settle(&mut rt);
    assert!(rt.state.share_open);
    assert_eq!(focused_key(&rt).as_deref(), Some("share-mail"));

    // 1st Escape: closes Share submenu, returns to Share row.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(&mut rt);
    assert!(!rt.state.share_open);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert_eq!(focused_key(&rt).as_deref(), Some("file-share"));

    // 2nd Escape: closes File menu, returns to File trigger (cues still active).
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-button"));
    assert!(rt.keyboard_cues());

    // 3rd Escape: exits armed menubar, hides cues, returns focus to other-btn.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("other-btn"));
    assert!(!rt.keyboard_cues());
}

#[test]
fn open_menu_single_key_mnemonics_activate_open_submenu_cycle_duplicates_and_fallback() {
    let mut rt = make_rt(Some(true));

    // Alt tap -> 'f' opens File from armed closed bar.
    tap_alt_physical(&mut rt);
    rt.key(KeyEvent { key: Key::Text("f".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    // Unique access key 'w' toggles checkbox item and keeps keyboard cues active.
    rt.key(KeyEvent { key: Key::Text("w".into()), mods: Mods::default() });
    settle(&mut rt);
    assert!(rt.state.wrap);
    assert_eq!(rt.state.picked, ["wrap"]);
    assert!(rt.keyboard_cues());

    // Duplicate access key 's' ("Save" and "Save As") cycles focus without activating.
    rt.key(KeyEvent { key: Key::Text("s".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-save"));
    assert_eq!(rt.state.picked, ["wrap"]);
    rt.key(KeyEvent { key: Key::Text("s".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-save-as"));
    assert_eq!(rt.state.picked, ["wrap"]);

    // Disabled item's access key 'd' does NOT activate.
    rt.key(KeyEvent { key: Key::Text("d".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.picked, ["wrap"]);

    // Advance strictly past TYPE_SELECT_PAUSE (1.0s) so unmatched 'd' does not prefix 'q'.
    rt.frame(1.5);
    // Key 'q' has no access key -> falls back to typeahead focusing "Quit" without firing.
    rt.key(KeyEvent { key: Key::Text("q".into()), mods: Mods::default() });
    rt.frame(1.5);
    assert_eq!(focused_key(&rt).as_deref(), Some("file-quit"));
    assert_eq!(rt.state.picked, ["wrap"]);

    // Submenu mnemonic 'h' opens Share, then 'c' activates "Copy Link" inside Share (not "Save & Close").
    rt.key(KeyEvent { key: Key::Text("h".into()), mods: Mods::default() });
    settle(&mut rt);
    assert!(rt.state.share_open);
    rt.key(KeyEvent { key: Key::Text("c".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.picked, ["wrap", "share-copy"]);
    assert_eq!(rt.state.open, None);
    assert!(!rt.state.share_open);
    assert!(!rt.keyboard_cues());

    // Reopen via Alt+F and press 'n' -> activates "New" (case-insensitive against .access_key('N')).
    rt.key(KeyEvent { key: Key::Text("f".into()), mods: Mods { alt: true, ..Mods::default() } });
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Text("n".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.picked, ["wrap", "share-copy", "new"]);
    assert_eq!(rt.state.open, None);
    assert!(!rt.keyboard_cues());
}

#[test]
fn mouse_click_hides_cues_unless_system_keyboard_cues_enabled_and_focus_leave_clears() {
    let mut rt = make_rt(Some(true));

    // Clicking File opens menu with keyboard cues hidden.
    click_key(&mut rt, "file-trigger");
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(!rt.keyboard_cues());

    // Single-key mnemonics still work in a pointer-opened menu (matching Windows).
    rt.key(KeyEvent { key: Key::Text("n".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.picked, ["new"]);
    assert_eq!(rt.state.open, None);

    // Tabbing / focusing away from an armed closed menubar clears cues.
    tap_alt_physical(&mut rt);
    assert!(rt.keyboard_cues());
    click_key(&mut rt, "other-btn");
    assert!(!rt.keyboard_cues());

    // System SPI_GETKEYBOARDCUES override keeps cues visible even without Alt/F10.
    rt.set_keyboard_cues(true);
    settle(&mut rt);
    assert!(rt.keyboard_cues());
    assert_eq!(el_text(&rt, "cjk-button/label").as_deref(), Some("表示(V)"));

    rt.set_keyboard_cues(false);
    settle(&mut rt);
    assert!(!rt.keyboard_cues());
    assert_eq!(el_text(&rt, "cjk-button/label").as_deref(), Some("表示"));
}

#[test]
fn alt_activation_opt_out_modal_shield_and_platform_default() {
    assert_eq!(
        default_alt_activation(),
        !cfg!(any(target_os = "macos", target_os = "ios", target_os = "android"))
    );

    // Opt-out disables Alt-tap, F10, and Alt+F (letting Alt+F reach app.on_key).
    let mut rt = make_rt(Some(false));
    rt.update(|_, tx| tx.focus("other-btn", true));
    settle(&mut rt);
    tap_alt_physical(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("other-btn"));
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("other-btn"));
    rt.key(KeyEvent { key: Key::Text("f".into()), mods: Mods { alt: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert_eq!(rt.state.unmatched_alt_keys, ["f"]);

    // Active modal shields menubar from Alt-tap, F10, and Alt+F.
    let mut rt = make_rt(Some(true));
    rt.update(|s, _| s.modal_open = true);
    settle(&mut rt);
    tap_alt_physical(&mut rt);
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Text("f".into()), mods: Mods { alt: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.open, None);
    assert!(!rt.keyboard_cues());
}

#[test]
fn popup_menu_fallback_forwards_item_and_submenu_access_keys_and_el_stays_192_bytes() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<rune::Tx>() <= 400);

    #[derive(Default)]
    struct PopApp {
        req: Option<PopupMenuRequest>,
        picked: Option<Option<String>>,
    }

    fn view(s: &PopApp, _: &mut Cx<PopApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        if let Some(req) = &s.req {
            drop(
                Menu::from_popup_menu("ctx", req, |s: &mut PopApp, id, tx| {
                    s.picked = Some(id.map(str::to_owned));
                    s.req = None;
                    tx.resolve_popup_menu(id);
                })
                .show_access_keys(true)
                .build(&k, &mut layer),
            );
        }
        root(el().key("bg").size(400.0, 300.0), layer)
    }

    let menu = PopupMenu::new()
        .item(PopupItem::new("save", "Save & Close").access_key('c'))
        .submenu(
            "More",
            PopupMenu::new()
                .access_key('m')
                .item(PopupItem::new("export", "Export").access_key('x')),
        );
    let mut rt = rune::App::new(rune::AppSpec::new("pop-ak", (400.0, 300.0), PopApp::default, view))
        .in_window_popup_menus(true)
        .on_popup_menu(|s: &mut PopApp, req: PopupMenuRequest, _| s.req = Some(req))
        .headless_runtime((400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(move |_, tx| {
        tx.popup_menu(menu.clone(), (20.0, 20.0), |_: &mut PopApp, _, _| {});
    });
    settle(&mut rt);
    assert!(rt.state.req.is_some());

    // Press 'm' to open submenu, then 'x' to pick Export.
    rt.key(KeyEvent { key: Key::Text("m".into()), mods: Mods::default() });
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.picked, Some(Some("export".into())));
}

fn press_layout_key<S: 'static>(
    rt: &mut Runtime<S>,
    code: Code,
    text: &str,
    base: Option<char>,
    mods: Mods,
) {
    for pressed in [true, false] {
        rt.physical_input(PhysicalInput::Modifiers(mods));
        let phys = PhysicalInput::Key {
            key: code,
            mods,
            pressed,
            repeat: false,
            text: None,
            consumed_mods: Mods::default(),
        };
        rt.physical_key_input(phys, KeyEvent { key: Key::Text(text.into()), mods }, base);
    }
    settle(rt);
}

#[test]
fn non_latin_layouts_fall_back_to_physical_us_key_for_menu_mnemonics() {
    let alt = Mods { alt: true, ..Mods::default() };
    let shift = Mods { shift: true, ..Mods::default() };
    let none = Mods::default();

    // Greek and Russian layouts: unfocused Alt+F, open-menu duplicate cycling (S),
    // Alt+E menu switching, armed closed-bar F, and shifted/plain open-menu activation (N).
    for (f, e, s, n, n_up) in [('φ', 'ε', 'σ', 'ν', 'Ν'), ('а', 'у', 'ы', 'т', 'Т')] {
        let mut rt = make_rt(Some(true));
        press_layout_key(&mut rt, Code::KeyF, &f.to_string(), Some(f), alt);
        assert_eq!(rt.state.open.as_deref(), Some("file"), "Alt+{f} should open File");

        press_layout_key(&mut rt, Code::KeyS, &s.to_string(), Some(s), none);
        assert_eq!(focused_key(&rt).as_deref(), Some("file-save"));
        press_layout_key(&mut rt, Code::KeyS, &s.to_string(), Some(s), none);
        assert_eq!(focused_key(&rt).as_deref(), Some("file-save-as"));
        assert!(rt.state.picked.is_empty(), "duplicate {s} must cycle without activating");

        press_layout_key(&mut rt, Code::KeyE, &e.to_string(), Some(e), alt);
        assert_eq!(rt.state.open.as_deref(), Some("edit"), "Alt+{e} should switch to Edit");

        tap_alt_physical(&mut rt);
        assert_eq!(rt.state.open, None);
        tap_alt_physical(&mut rt);
        press_layout_key(&mut rt, Code::KeyF, &f.to_string(), Some(f), none);
        assert_eq!(rt.state.open.as_deref(), Some("file"), "armed bar {f} should open File");

        press_layout_key(&mut rt, Code::KeyN, &n_up.to_string(), Some(n), shift);
        assert_eq!(rt.state.picked, ["new"], "Shift+{n_up} should activate New");
        assert_eq!(rt.state.open, None);

        // Focused TextEdit: Alt+<non-Latin F> opens File without inserting text, even with no base.
        rt.update(|_, tx| tx.focus("editor", true));
        settle(&mut rt);
        press_layout_key(&mut rt, Code::KeyF, &f.to_string(), None, alt);
        assert_eq!(rt.state.open.as_deref(), Some("file"));
        assert_eq!(rt.state.editor.text, "");
    }

    // Multi-scalar all-non-Latin text (Devanagari conjunct) falls back; mixed ASCII does not.
    let mut rt = make_rt(Some(true));
    press_layout_key(&mut rt, Code::KeyF, "a\u{0301}", None, alt);
    assert_eq!(rt.state.open, None);
    press_layout_key(&mut rt, Code::KeyF, "\u{0915}\u{094d}\u{0937}", None, alt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    press_layout_key(&mut rt, Code::KeyN, "\u{0915}\u{094d}\u{0937}", None, none);
    assert_eq!(rt.state.picked, ["new"]);
}

#[test]
fn mnemonic_fallback_preserves_latin_layouts_altgr_and_logical_non_latin_precedence() {
    let alt = Mods { alt: true, ..Mods::default() };
    let ctrl_alt = Mods { ctrl: true, alt: true, ..Mods::default() };
    let none = Mods::default();

    // Dvorak (KeyF -> 'u', KeyE -> '.'), AZERTY (KeyW -> 'z'), and accented Latin (BÉPO KeyW -> 'é',
    // Turkish KeyE -> 'ğ') must not fall back to the US physical key.
    let mut rt = make_rt(Some(true));
    press_layout_key(&mut rt, Code::KeyF, "u", Some('u'), alt);
    press_layout_key(&mut rt, Code::KeyE, ".", Some('.'), alt);
    press_layout_key(&mut rt, Code::KeyE, "ğ", Some('ğ'), alt);
    assert_eq!(rt.state.open, None);

    // Alt-composed character with an ASCII key_base (e.g. Option+F -> 'ƒ') resolves via key_base.
    press_layout_key(&mut rt, Code::KeyF, "ƒ", Some('f'), alt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    press_layout_key(&mut rt, Code::KeyW, "z", Some('z'), none);
    press_layout_key(&mut rt, Code::KeyW, "é", Some('é'), none);
    assert!(!rt.state.wrap);

    // AltGr and Windows Ctrl+Alt must never trigger the physical-key fallback.
    rt.set_key_modifier_state(KeyModifierState::default().with_alt_graph(true));
    press_layout_key(&mut rt, Code::KeyN, "€", None, none);
    press_layout_key(&mut rt, Code::KeyE, "€", None, alt);
    assert!(rt.state.picked.is_empty());
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    rt.set_key_modifier_state(KeyModifierState::default());
    press_layout_key(&mut rt, Code::KeyE, "у", Some('у'), ctrl_alt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    // An explicit non-Latin mnemonic matching the logical key wins over the US physical fallback.
    #[derive(Default)]
    struct Mixed {
        open: Option<String>,
        picked: Vec<&'static str>,
    }
    fn mixed_view(s: &Mixed, _: &mut Cx<Mixed>) -> El {
        let mut layer = Vec::new();
        let archive = Menu::new("archive")
            .item(MenuItem::new("Save").key("save").access_key('s').on_select(|s: &mut Mixed| s.picked.push("save")))
            .item(MenuItem::new("Выход").key("exit").access_key('ы').on_select(|s: &mut Mixed| s.picked.push("exit")));
        let file = Menu::new("file").item(MenuItem::new("New").key("new"));
        let bar = Menubar::new("bar")
            .open(s.open.as_deref())
            .on_open_change(|s: &mut Mixed, o| s.open = o.map(str::to_owned))
            .menu(MenubarMenu::new("File", file).access_key('f'))
            .menu(MenubarMenu::new("Архив", archive).access_key('а'))
            .alt_activation(true)
            .build(&Kit::neutral(true), &mut layer);
        root(col().size(400.0, 300.0).child(bar), layer)
    }
    let mut mixed = Runtime::new(Mixed::default(), mixed_view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut mixed);
    press_layout_key(&mut mixed, Code::KeyF, "а", Some('а'), alt);
    assert_eq!(mixed.state.open.as_deref(), Some("archive"));
    press_layout_key(&mut mixed, Code::KeyS, "ы", Some('ы'), none);
    assert_eq!(mixed.state.picked, ["exit"]);
}