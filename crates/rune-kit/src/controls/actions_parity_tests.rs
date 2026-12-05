use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el};

use super::*;

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn states_of(node: &serde_json::Value) -> Vec<&str> {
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

fn actions_of(node: &serde_json::Value) -> Vec<&str> {
    let mut actions: Vec<&str> = node["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str())
        .collect();
    actions.sort_unstable();
    actions
}

fn assert_same_a11y(tree: &serde_json::Value, a: &str, b: &str) {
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
