use rune::a11y::Action;
use rune::{Cx, El, Env, HelpLook, Key, KeyEvent, Mods, Runtime, col, el};

use super::*;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn states_of(node: &rune::rune_json::Value) -> Vec<&str> {
    let mut states: Vec<&str> = node["states"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str())
        .filter(|&s| s != "focused")
        .collect();
    states.sort_unstable();
    states
}

fn actions_of(node: &rune::rune_json::Value) -> Vec<&str> {
    let mut actions: Vec<&str> = node["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str())
        .collect();
    actions.sort_unstable();
    actions
}

fn assert_same_a11y(tree: &rune::rune_json::Value, a: &str, b: &str) {
    let na = find_a11y(tree, a).unwrap_or_else(|| panic!("missing {a}"));
    let nb = find_a11y(tree, b).unwrap_or_else(|| panic!("missing {b}"));
    assert_eq!(na["role"], nb["role"], "{a} vs {b} role");
    assert_eq!(na["name"], nb["name"], "{a} vs {b} name");
    assert_eq!(na["description"], nb["description"], "{a} vs {b} description");
    assert_eq!(na["shortcut"], nb["shortcut"], "{a} vs {b} shortcut");
    assert_eq!(states_of(na), states_of(nb), "{a} vs {b} states");
    assert_eq!(actions_of(na), actions_of(nb), "{a} vs {b} actions");
}

#[test]
fn styled_buttons_and_toggles_match_headless_a11y_and_keyboard_activation() {
    #[derive(Default)]
    struct App {
        window_return: bool,
        s_btn: usize,
        h_btn: usize,
        h_btn_default: usize,
        s_icon: usize,
        h_icon: usize,
        s_toggle: bool,
        h_toggle: bool,
        h_toggle_default: bool,
        s_icon_toggle: bool,
        s_sc_toggle: bool,
        open: bool,
        disabled_clicks: usize,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        if s.window_return {
            cx.press_on_return();
        }
        let k = Kit::neutral(true);
        col()
            .padding(8.0)
            .gap(4.0)
            .child(
                Button::new("Save")
                    .help("Write changes")
                    .shortcut("F5")
                    .on_press(|s: &mut App| s.s_btn += 1)
                    .build(&k)
                    .key("s-btn"),
            )
            .child(
                headless::Button::new(el().size(80.0, 24.0))
                    .label("Save")
                    .description("Write changes")
                    .shortcut("F5")
                    .press_on_return(false)
                    .on_press(|s: &mut App| s.h_btn += 1)
                    .build()
                    .key("h-btn"),
            )
            .child(
                headless::Button::new(el().size(80.0, 24.0))
                    .label("Default return")
                    .on_press(|s: &mut App| s.h_btn_default += 1)
                    .build()
                    .key("h-btn-default"),
            )
            .child(
                Button::new("Menu")
                    .expanded(s.open)
                    .on_press(|s: &mut App| s.open = !s.open)
                    .build(&k)
                    .key("s-disc"),
            )
            .child(
                headless::Button::new(el().size(80.0, 24.0))
                    .label("Menu")
                    .expanded(s.open)
                    .press_on_return(false)
                    .on_press(|s: &mut App| s.open = !s.open)
                    .build()
                    .key("h-disc"),
            )
            .child(
                Button::new("Bold")
                    .variant(ButtonVariant::GhostMuted)
                    .pressed(s.s_toggle)
                    .on_press(|s: &mut App| s.s_toggle = !s.s_toggle)
                    .build(&k)
                    .key("s-toggle"),
            )
            .child(
                headless::Toggle::new(s.h_toggle, el().size(80.0, 24.0))
                    .label("Bold")
                    .press_on_return(false)
                    .on_toggle(|s: &mut App| s.h_toggle = !s.h_toggle)
                    .build()
                    .key("h-toggle"),
            )
            .child(
                headless::Toggle::new(s.h_toggle_default, el().size(80.0, 24.0))
                    .label("Bold return")
                    .on_toggle(|s: &mut App| s.h_toggle_default = !s.h_toggle_default)
                    .build()
                    .key("h-toggle-default"),
            )
            .child(
                Button::new("Italic")
                    .variant(ButtonVariant::GhostMuted)
                    .pressed(s.s_sc_toggle)
                    .shortcut("F6")
                    .on_press(|s: &mut App| s.s_sc_toggle = !s.s_sc_toggle)
                    .build(&k)
                    .key("s-sc-toggle"),
            )
            .child(
                headless::Button::new(el().size(80.0, 24.0))
                    .label("Italic")
                    .pressed(s.s_sc_toggle)
                    .shortcut("F6")
                    .press_on_return(false)
                    .on_press(|s: &mut App| s.s_sc_toggle = !s.s_sc_toggle)
                    .build()
                    .key("h-sc-toggle"),
            )
            .child(
                IconButton::new(k.glyph.close)
                    .label("Close")
                    .help("Close panel")
                    .on_press(|s: &mut App| s.s_icon += 1)
                    .build(&k)
                    .key("s-icon"),
            )
            .child(
                headless::Button::new(el().size(24.0, 24.0))
                    .label("Close")
                    .description("Close panel")
                    .press_on_return(false)
                    .on_press(|s: &mut App| s.h_icon += 1)
                    .build()
                    .key("h-icon"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .help("Copy")
                    .build(&k)
                    .key("s-icon-help-name"),
            )
            .child(
                headless::Button::new(el().size(24.0, 24.0))
                    .label("Copy")
                    .press_on_return(false)
                    .build()
                    .key("h-icon-help-name"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .label("Pin")
                    .pressed(s.s_icon_toggle)
                    .on_press(|s: &mut App| s.s_icon_toggle = !s.s_icon_toggle)
                    .build(&k)
                    .key("s-icon-toggle"),
            )
            .child(
                headless::Toggle::new(s.s_icon_toggle, el().size(24.0, 24.0))
                    .label("Pin")
                    .press_on_return(false)
                    .on_toggle(|s: &mut App| s.s_icon_toggle = !s.s_icon_toggle)
                    .build()
                    .key("h-icon-toggle"),
            )
            .child(
                Button::new("Saving")
                    .variant(ButtonVariant::Loading)
                    .on_press(|s: &mut App| s.disabled_clicks += 1)
                    .build(&k)
                    .key("s-loading"),
            )
            .child(
                headless::Button::new(el().size(80.0, 24.0))
                    .label("Saving")
                    .disabled(true)
                    .on_press(|s: &mut App| s.disabled_clicks += 1)
                    .build()
                    .key("h-loading"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (360.0, 640.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let send = |rt: &mut Runtime<App>, key: Key| {
        rt.key(KeyEvent { key, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    };

    let tree = rt.accessibility_json();
    for (styled, head) in [
        ("s-btn", "h-btn"),
        ("s-disc", "h-disc"),
        ("s-toggle", "h-toggle"),
        ("s-sc-toggle", "h-sc-toggle"),
        ("s-icon", "h-icon"),
        ("s-icon-help-name", "h-icon-help-name"),
        ("s-icon-toggle", "h-icon-toggle"),
        ("s-loading", "h-loading"),
    ] {
        assert_same_a11y(&tree, styled, head);
    }
    // Shortcut-only tooltip must not leak into accessible description.
    assert!(find_a11y(&tree, "s-sc-toggle").unwrap()["description"].is_null());
    assert_eq!(find_a11y(&tree, "s-sc-toggle").unwrap()["shortcut"], "F6");
    // Loading button reports disabled with zero actions.
    assert_eq!(states_of(find_a11y(&tree, "s-loading").unwrap()), vec!["disabled"]);
    assert!(actions_of(find_a11y(&tree, "s-loading").unwrap()).is_empty());

    // Without Cx::press_on_return: styled buttons/toggles match headless press_on_return(false).
    for key in ["s-btn", "h-btn", "s-icon", "h-icon", "s-toggle", "h-toggle", "s-icon-toggle"] {
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.0);
        send(&mut rt, Key::Enter);
    }
    assert_eq!(
        (rt.state.s_btn, rt.state.h_btn, rt.state.s_icon, rt.state.h_icon, rt.state.s_toggle, rt.state.h_toggle, rt.state.s_icon_toggle),
        (0, 0, 0, 0, false, false, false),
    );

    // Space activates all enabled styled and headless buttons/toggles.
    for key in ["s-btn", "h-btn", "s-icon", "h-icon", "s-toggle", "h-toggle", "s-icon-toggle", "s-sc-toggle"] {
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.0);
        send(&mut rt, Key::Text(" ".into()));
    }
    assert_eq!(
        (rt.state.s_btn, rt.state.h_btn, rt.state.s_icon, rt.state.h_icon),
        (1, 1, 1, 1),
    );
    assert!(rt.state.s_toggle && rt.state.h_toggle && rt.state.s_icon_toggle && rt.state.s_sc_toggle);

    let tree = rt.accessibility_json();
    assert_same_a11y(&tree, "s-toggle", "h-toggle");
    assert_eq!(states_of(find_a11y(&tree, "s-toggle").unwrap()), vec!["checked"]);
    assert_same_a11y(&tree, "s-sc-toggle", "h-sc-toggle");
    assert_eq!(states_of(find_a11y(&tree, "s-sc-toggle").unwrap()), vec!["checked"]);

    // Default headless::Button and headless::Toggle still activate on Enter.
    for key in ["h-btn-default", "h-toggle-default"] {
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.0);
        send(&mut rt, Key::Enter);
    }
    assert_eq!(rt.state.h_btn_default, 1);
    assert!(rt.state.h_toggle_default);

    // With Cx::press_on_return: styled Button, IconButton, and toggle Button activate on Enter.
    rt.update(|s, _| s.window_return = true);
    rt.frame(1.0 / 60.0);
    for key in ["s-btn", "s-icon", "s-toggle"] {
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.0);
        send(&mut rt, Key::Enter);
    }
    assert_eq!((rt.state.s_btn, rt.state.s_icon, rt.state.s_toggle), (2, 2, false));

    // Loading/disabled buttons stay unfocusable and ignore pointer clicks.
    for key in ["s-loading", "h-loading"] {
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.0);
        assert!(rt.elements().iter().find(|e| e.focused).and_then(|e| e.key.as_deref()) != Some(key));
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        rt.pointer_down(r[0] + 4.0, r[1] + 4.0);
        rt.pointer_up(r[0] + 4.0, r[1] + 4.0);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.disabled_clicks, 0);
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

#[test]
fn aria_disabled_keeps_button_and_icon_button_tab_focusable_with_disabled_visuals_and_no_press() {
    #[derive(Default)]
    struct App {
        presses: usize,
    }

    fn view(_: &App, cx: &mut Cx<App>) -> El {
        cx.help_look(HelpLook::system(true).delay(0.1).on_focus(true));
        let k = Kit::neutral(true);
        col()
            .padding(16.0)
            .gap(6.0)
            .child(
                Button::new("Save")
                    .help("Waiting for sync")
                    .aria_disabled(true)
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("s-btn-aria"),
            )
            .child(
                headless::Button::new(el().size(80.0, 24.0))
                    .label("Save")
                    .description("Waiting for sync")
                    .aria_disabled(true)
                    .on_press(|s: &mut App| s.presses += 1)
                    .build()
                    .key("h-btn-aria"),
            )
            .child(
                Button::new("Bold")
                    .variant(ButtonVariant::GhostMuted)
                    .pressed(true)
                    .aria_disabled(true)
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("s-toggle-aria"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .label("Copy")
                    .help("Nothing selected")
                    .aria_disabled(true)
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("s-icon-aria"),
            )
            .child(
                headless::Button::new(el().size(24.0, 24.0))
                    .label("Copy")
                    .description("Nothing selected")
                    .aria_disabled(true)
                    .on_press(|s: &mut App| s.presses += 1)
                    .build()
                    .key("h-icon-aria"),
            )
            .child(
                Button::new("Hard off")
                    .disabled(true)
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("s-btn-disabled"),
            )
            .child(
                IconButton::new(k.glyph.close)
                    .label("Close")
                    .disabled(true)
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("s-icon-disabled"),
            )
            .child(
                Button::new("Both")
                    .disabled(true)
                    .aria_disabled(true)
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("s-btn-both"),
            )
            .child(
                IconButton::new(k.glyph.close)
                    .label("Both icon")
                    .aria_disabled(true)
                    .disabled(true)
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("s-icon-both"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (360.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let send = |rt: &mut Runtime<App>, key: Key| {
        rt.key(KeyEvent { key, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    };

    let tree = rt.accessibility_json();
    assert_same_a11y(&tree, "s-btn-aria", "h-btn-aria");
    assert_same_a11y(&tree, "s-icon-aria", "h-icon-aria");

    let els = rt.elements();
    let el_by_key = |key: &str| {
        els.iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"))
    };

    for key in ["s-btn-aria", "s-toggle-aria", "s-icon-aria"] {
        let node = find_a11y(&tree, key).unwrap();
        assert!(states_of(node).contains(&"disabled"), "{key} should report disabled state");
        assert_eq!(actions_of(node), vec!["focus"], "{key} should advertise focus only");
        let info = el_by_key(key);
        assert!(info.focusable && info.disabled, "{key} stays focusable and disabled");
        assert!(
            (info.layer_opacity - 0.5).abs() < 1e-4,
            "{key} applies disabled layer opacity: {}",
            info.layer_opacity
        );
    }
    assert_eq!(states_of(find_a11y(&tree, "s-toggle-aria").unwrap()), vec!["checked", "disabled"]);

    for key in ["s-btn-disabled", "s-icon-disabled", "s-btn-both", "s-icon-both"] {
        let node = find_a11y(&tree, key).unwrap();
        assert_eq!(states_of(node), vec!["disabled"]);
        assert!(actions_of(node).is_empty(), "{key} must stay non-focusable with no actions");
        let info = el_by_key(key);
        assert!(!info.focusable && info.disabled, "{key} stays unfocusable and disabled");
    }

    // Tab traverses only the aria-disabled buttons, surfaces their tooltips on focus, and skips hard-disabled ones.
    send(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("s-btn-aria"));
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Waiting for sync"));
    send(&mut rt, Key::Text(" ".into()));
    send(&mut rt, Key::Enter);

    send(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("h-btn-aria"));

    send(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("s-toggle-aria"));
    send(&mut rt, Key::Text(" ".into()));
    send(&mut rt, Key::Enter);

    send(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("s-icon-aria"));
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Nothing selected"));
    send(&mut rt, Key::Text(" ".into()));
    send(&mut rt, Key::Enter);

    send(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("h-icon-aria"));

    send(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("s-btn-aria"));

    // Pointer clicks and AccessKit Click are ignored, while AccessKit Focus succeeds.
    for key in ["s-btn-aria", "s-toggle-aria", "s-icon-aria"] {
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.accessibility_action(key, Action::Focus, None), "{key} accepts Action::Focus");
        assert!(!rt.accessibility_action(key, Action::Click, None), "{key} refuses Action::Click");
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.presses, 0, "aria_disabled buttons must ignore click, Space, Enter, and a11y click");
}

#[test]
fn press_on_return_builder_activates_button_icon_button_and_toggle_on_enter() {
    #[derive(Default)]
    struct App {
        btn_default: usize,
        btn_return: usize,
        btn_return_off: usize,
        icon_default: usize,
        icon_return: usize,
        toggle_return: bool,
        blocked: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(16.0)
            .gap(6.0)
            .child(
                Button::new("Default")
                    .on_press(|s: &mut App| s.btn_default += 1)
                    .build(&k)
                    .key("btn-default"),
            )
            .child(
                Button::new("Return")
                    .press_on_return(true)
                    .on_press(|s: &mut App| s.btn_return += 1)
                    .build(&k)
                    .key("btn-return"),
            )
            .child(
                Button::new("Return off")
                    .press_on_return(true)
                    .press_on_return(false)
                    .on_press(|s: &mut App| s.btn_return_off += 1)
                    .build(&k)
                    .key("btn-return-off"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .label("Icon default")
                    .on_press(|s: &mut App| s.icon_default += 1)
                    .build(&k)
                    .key("icon-default"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .label("Icon return")
                    .press_on_return(true)
                    .on_press(|s: &mut App| s.icon_return += 1)
                    .build(&k)
                    .key("icon-return"),
            )
            .child(
                Button::new("Toggle return")
                    .pressed(s.toggle_return)
                    .press_on_return(true)
                    .on_press(|s: &mut App| s.toggle_return = !s.toggle_return)
                    .build(&k)
                    .key("toggle-return"),
            )
            .child(
                Button::new("Aria disabled return")
                    .aria_disabled(true)
                    .press_on_return(true)
                    .on_press(|s: &mut App| s.blocked += 1)
                    .build(&k)
                    .key("aria-return"),
            )
            .child(
                Button::new("Disabled return")
                    .disabled(true)
                    .press_on_return(true)
                    .on_press(|s: &mut App| s.blocked += 1)
                    .build(&k)
                    .key("disabled-return"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (360.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let send = |rt: &mut Runtime<App>, key: Key| {
        rt.key(KeyEvent { key, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    };

    for key in [
        "btn-default",
        "btn-return",
        "btn-return-off",
        "icon-default",
        "icon-return",
        "toggle-return",
        "aria-return",
        "disabled-return",
    ] {
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.0);
        send(&mut rt, Key::Enter);
    }

    assert_eq!(rt.state.btn_default, 0, "default Button ignores Enter");
    assert_eq!(rt.state.btn_return_off, 0, "press_on_return(false) ignores Enter");
    assert_eq!(rt.state.icon_default, 0, "default IconButton ignores Enter");
    assert_eq!(rt.state.btn_return, 1, "Button::press_on_return(true) activates on Enter");
    assert_eq!(rt.state.icon_return, 1, "IconButton::press_on_return(true) activates on Enter");
    assert!(rt.state.toggle_return, "toggle Button::press_on_return(true) activates on Enter");
    assert_eq!(rt.state.blocked, 0, "disabled and aria_disabled ignore Enter even with press_on_return(true)");

    // Default and press_on_return(false) buttons still activate on Space.
    for key in ["btn-default", "btn-return-off", "icon-default"] {
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.0);
        send(&mut rt, Key::Text(" ".into()));
    }
    assert_eq!((rt.state.btn_default, rt.state.btn_return_off, rt.state.icon_default), (1, 1, 1));
}

#[test]
fn aria_disabled_pressable_button_and_icon_button_deliver_press_while_keeping_disabled_chrome() {
    #[derive(Default)]
    struct App {
        btn: usize,
        icon: usize,
        toggle: usize,
        headless: usize,
        hard_blocked: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .size(360.0, 420.0)
            .gap(6.0)
            .child(
                Button::new("Upgrade")
                    .aria_disabled(true)
                    .aria_disabled_pressable(true)
                    .press_on_return(true)
                    .help("Requires Pro")
                    .on_press(|s: &mut App| s.btn += 1)
                    .build(&k)
                    .key("btn-pressable"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .label("Copy locked")
                    .aria_disabled(true)
                    .aria_disabled_pressable(true)
                    .press_on_return(true)
                    .on_press(|s: &mut App| s.icon += 1)
                    .build(&k)
                    .key("icon-pressable"),
            )
            .child(
                Button::new("Toggle locked")
                    .pressed(true)
                    .aria_disabled(true)
                    .aria_disabled_pressable(true)
                    .on_press(|s: &mut App| s.toggle += 1)
                    .build(&k)
                    .key("toggle-pressable"),
            )
            .child(
                headless::Button::new(el().size(120.0, 28.0))
                    .label("Upgrade")
                    .description("Requires Pro")
                    .aria_disabled(true)
                    .aria_disabled_pressable(true)
                    .on_press(|s: &mut App| s.headless += 1)
                    .build()
                    .key("headless-pressable"),
            )
            .child(
                Button::new("Hard disabled")
                    .disabled(true)
                    .aria_disabled(true)
                    .aria_disabled_pressable(true)
                    .press_on_return(true)
                    .on_press(|s: &mut App| s.hard_blocked += 1)
                    .build(&k)
                    .key("hard-disabled-pressable"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (360.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let tree = rt.accessibility_json();
    assert_same_a11y(&tree, "btn-pressable", "headless-pressable");
    let els = rt.elements();
    let el_by_key = |key: &str| {
        els.iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"))
    };

    for key in ["btn-pressable", "icon-pressable", "toggle-pressable"] {
        let node = find_a11y(&tree, key).unwrap();
        assert!(states_of(node).contains(&"disabled"), "{key} keeps disabled state");
        assert_eq!(actions_of(node), vec!["click", "focus"], "{key} advertises click + focus");
        let info = el_by_key(key);
        assert!(info.focusable && info.disabled, "{key} stays focusable and disabled");
        assert!(
            (info.layer_opacity - 0.5).abs() < 1e-4,
            "{key} preserves disabled dimming: {}",
            info.layer_opacity
        );
    }

    // Hard disabled overrides aria_disabled_pressable(true).
    let hard_node = find_a11y(&tree, "hard-disabled-pressable").unwrap();
    assert_eq!(states_of(hard_node), vec!["disabled"]);
    assert!(actions_of(hard_node).is_empty(), "hard disabled advertises no actions");

    // Pointer clicks, Space, Enter (when opted in), and AccessKit Click all work.
    let send = |rt: &mut Runtime<App>, key: Key| {
        rt.key(KeyEvent { key, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    };

    for key in ["btn-pressable", "icon-pressable", "toggle-pressable", "headless-pressable", "hard-disabled-pressable"] {
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.btn, 1);
    assert_eq!(rt.state.icon, 1);
    assert_eq!(rt.state.toggle, 1);
    assert_eq!(rt.state.headless, 1);
    assert_eq!(rt.state.hard_blocked, 0);

    rt.update(|_, tx| tx.focus("btn-pressable", true));
    rt.frame(0.0);
    send(&mut rt, Key::Text(" ".into()));
    send(&mut rt, Key::Enter);
    assert_eq!(rt.state.btn, 3, "Button::aria_disabled_pressable fires Space and Enter");

    rt.update(|_, tx| tx.focus("icon-pressable", true));
    rt.frame(0.0);
    send(&mut rt, Key::Enter);
    assert!(rt.accessibility_action("icon-pressable", Action::Click, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.icon, 3, "IconButton::aria_disabled_pressable fires Enter and Action::Click");
    assert!(!rt.accessibility_action("hard-disabled-pressable", Action::Click, None));
    assert_eq!(rt.state.hard_blocked, 0);
}
