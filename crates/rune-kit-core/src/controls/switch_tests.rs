use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el};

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
    assert_eq!(states_of(na), states_of(nb), "{a} vs {b} states");
    assert_eq!(actions_of(na), actions_of(nb), "{a} vs {b} actions");
}

#[test]
fn styled_and_headless_switch_match_a11y_and_toggle_on_space_and_enter() {
    #[derive(Default)]
    struct App {
        styled_on: bool,
        headless_on: bool,
        no_return_on: bool,
        disabled_toggles: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut h_acts = Acts::new();
        h_acts.press(|s: &mut App| s.headless_on = !s.headless_on);
        col()
            .padding(8.0)
            .gap(6.0)
            .child(
                Switch::new(s.styled_on)
                    .label("Auto save")
                    .description("Save changes automatically")
                    .on_toggle(|s: &mut App| s.styled_on = !s.styled_on)
                    .build(&k)
                    .key("styled-sw"),
            )
            .child(
                headless::Switch::new(s.headless_on, el().size(80.0, 20.0))
                    .label("Auto save")
                    .description("Save changes automatically")
                    .with_acts(h_acts)
                    .build()
                    .key("headless-sw"),
            )
            .child(
                headless::Switch::new(s.no_return_on, el().size(80.0, 20.0))
                    .label("Space only")
                    .press_on_return(false)
                    .on_toggle(|s: &mut App| s.no_return_on = !s.no_return_on)
                    .build()
                    .key("headless-no-return"),
            )
            .child(
                Switch::new(true)
                    .label("Airplane mode")
                    .hide_label()
                    .disabled(true)
                    .on_toggle(|s: &mut App| s.disabled_toggles += 1)
                    .build(&k)
                    .key("styled-dis"),
            )
            .child(
                headless::Switch::new(true, el().size(80.0, 20.0))
                    .label("Airplane mode")
                    .disabled(true)
                    .on_toggle(|s: &mut App| s.disabled_toggles += 1)
                    .build()
                    .key("headless-dis"),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let send = |rt: &mut Runtime<App>, key: Key| {
        rt.key(KeyEvent { key, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    };

    let tree = rt.accessibility_json();
    assert_same_a11y(&tree, "styled-sw", "headless-sw");
    assert_eq!(find_a11y(&tree, "styled-sw").unwrap()["role"], "switch");
    assert_eq!(states_of(find_a11y(&tree, "styled-sw").unwrap()), vec!["unchecked"]);
    assert_same_a11y(&tree, "styled-dis", "headless-dis");
    assert_eq!(states_of(find_a11y(&tree, "styled-dis").unwrap()), vec!["checked", "disabled"]);
    assert!(actions_of(find_a11y(&tree, "styled-dis").unwrap()).is_empty());

    // Both styled and headless Switch toggle on Enter (reconciled drift) and Space.
    rt.update(|_, tx| tx.focus("styled-sw", true));
    rt.frame(0.0);
    send(&mut rt, Key::Enter);
    assert!(rt.state.styled_on, "styled Switch toggles on Enter");
    send(&mut rt, Key::Text(" ".into()));
    assert!(!rt.state.styled_on, "styled Switch toggles on Space");
    send(&mut rt, Key::Enter);
    assert!(rt.state.styled_on);

    rt.update(|_, tx| tx.focus("headless-sw", true));
    rt.frame(0.0);
    send(&mut rt, Key::Enter);
    assert!(rt.state.headless_on, "headless Switch toggles on Enter");
    send(&mut rt, Key::Text(" ".into()));
    assert!(!rt.state.headless_on, "headless Switch toggles on Space");
    send(&mut rt, Key::Enter);
    assert!(rt.state.headless_on);

    let tree = rt.accessibility_json();
    assert_same_a11y(&tree, "styled-sw", "headless-sw");
    assert_eq!(states_of(find_a11y(&tree, "styled-sw").unwrap()), vec!["checked"]);

    // headless::Switch::press_on_return(false) opts out of Enter while keeping Space.
    rt.update(|_, tx| tx.focus("headless-no-return", true));
    rt.frame(0.0);
    send(&mut rt, Key::Enter);
    assert!(!rt.state.no_return_on);
    send(&mut rt, Key::Text(" ".into()));
    assert!(rt.state.no_return_on);

    // Disabled switches cannot take focus and ignore pointer clicks.
    for key in ["styled-dis", "headless-dis"] {
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.0);
        assert!(rt.elements().iter().find(|e| e.focused).and_then(|e| e.key.as_deref()) != Some(key));
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        rt.pointer_down(r[0] + 4.0, r[1] + 4.0);
        rt.pointer_up(r[0] + 4.0, r[1] + 4.0);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.disabled_toggles, 0);
}

#[test]
fn track_on_color_overrides_checked_fill_across_appearances_while_preserving_off_and_disabled() {
    const CUSTOM: Color = Color { r: 0.14, g: 0.72, b: 0.36, a: 1.0 };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(8.0)
            .gap(6.0)
            .child(Switch::new(true).track_on_color(CUSTOM).build(&k).key("compact-on"))
            .child(Switch::new(false).track_on_color(CUSTOM).build(&k).key("compact-off"))
            .child(Switch::new(true).track_on_color(CUSTOM).disabled(true).build(&k).key("compact-dis"))
            .child(Switch::new(true).web().track_on_color(CUSTOM).build(&k).key("web-on"))
            .child(Switch::new(false).web().track_on_color(CUSTOM).build(&k).key("web-off"))
            .child(Switch::new(true).web().track_on_color(CUSTOM).disabled(true).build(&k).key("web-dis"))
            .child(Switch::new(true).standard().track_on_color(CUSTOM).build(&k).key("std-on"))
            .child(Switch::new(false).standard().track_on_color(CUSTOM).build(&k).key("std-off"))
            .child(
                Switch::new(true)
                    .standard()
                    .track_on_color(CUSTOM)
                    .disabled(true)
                    .build(&k)
                    .key("std-dis"),
            )
    }

    let k = Kit::neutral(true);
    let mut rt = Runtime::new((), view, (200.0, 280.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();

    let ctrl = |key: &str| {
        let suffix = format!("{key}/control");
        els.iter()
            .find(|e| e.path.ends_with(&suffix))
            .unwrap_or_else(|| panic!("missing {suffix}"))
    };

    assert_eq!(ctrl("compact-on").fill, CUSTOM);
    assert_eq!(ctrl("compact-off").fill, k.c.layer_04);
    assert_eq!(ctrl("compact-dis").fill, k.c.bg_accent);
    assert!(ctrl("compact-dis").layer_opacity < 0.7);
    assert_eq!(ctrl("web-on").fill, CUSTOM);
    assert_eq!(ctrl("web-off").fill, k.c.layer_04);
    assert_eq!(ctrl("web-dis").fill, k.c.bg_accent);
    assert!(ctrl("web-dis").layer_opacity < 0.7);
    assert_eq!(ctrl("std-on").fill, CUSTOM);
    assert_eq!(ctrl("std-on").border_color, Some(CUSTOM));
    assert_eq!(ctrl("std-off").fill, k.c.surface_base);
    assert_eq!(ctrl("std-dis").fill, k.c.surface_disabled);
}
