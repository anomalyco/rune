use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, row, text};
use serde_json::Value;

use super::*;
use crate::root;

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

struct FocusApp {
    options: Vec<SelectOption>,
    current: Option<String>,
    highlighted: Option<String>,
    open: bool,
    split: bool,
    chooses: Vec<String>,
}

impl FocusApp {
    fn new(current: Option<&str>, highlighted: Option<&str>, split: bool) -> Self {
        Self {
            options: vec![
                SelectOption::new("apple", "Apple"),
                SelectOption::new("banana", "Banana").disabled(true),
                SelectOption::new("cherry", "Cherry"),
                SelectOption::new("plum", "Plum"),
            ],
            current: current.map(str::to_owned),
            highlighted: highlighted.map(str::to_owned),
            open: true,
            split,
            chooses: Vec::new(),
        }
    }
}

fn build_select(s: &FocusApp) -> Select {
    Select::new("fruit")
        .label("Fruit")
        .options(&s.options)
        .current(s.current.as_deref())
        .highlighted(s.highlighted.as_deref())
        .open(s.open)
        .trigger(row().size(140.0, 28.0))
        .render_option(|opt| row().size(140.0, 24.0).child(text(opt.label).a11y_hidden()))
        .on_close_tx(|a: &mut FocusApp, _| a.open = false)
        .on_choose(|a: &mut FocusApp, id, _| {
            a.current = Some(id.to_owned());
            a.chooses.push(id.to_owned());
            a.open = false;
        })
}

fn focus_view(s: &FocusApp, _: &mut Cx<FocusApp>) -> El {
    let mut layer = Vec::new();
    let trigger = if s.split {
        let t = build_select(s).build_trigger();
        build_select(s).build_overlay(&mut layer);
        t
    } else {
        build_select(s).build(&mut layer)
    };
    root(col().w_full().h_full().child(trigger), layer)
}

#[test]
fn select_modal_focus_honors_highlighted_and_preserves_aria_selected() {
    for split in [false, true] {
        // current=apple, highlighted=cherry -> focus lands on cherry, Enter chooses cherry,
        // while apple keeps aria-selected before choosing.
        let mut rt = Runtime::new(
            FocusApp::new(Some("apple"), Some("cherry"), split),
            focus_view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("fruit-option-cherry"), "split={split}");
        press(&mut rt, Key::Tab);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("fruit-option-cherry"),
            "split={split}: Tab must stay trapped in modal listbox",
        );
        let tree = rt.accessibility_json();
        let apple = find_a11y(&tree, "fruit-option-apple").expect("apple");
        let cherry = find_a11y(&tree, "fruit-option-cherry").expect("cherry");
        assert!(has_state(apple, "selected"), "split={split}: apple stays selected: {apple}");
        assert!(has_state(cherry, "unselected"), "split={split}: cherry stays unselected: {cherry}");
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.chooses, ["cherry"], "split={split}");
        assert!(!rt.state.open, "split={split}");

        // current=None, highlighted=cherry -> focus lands on cherry, Space chooses cherry.
        let mut rt_none = Runtime::new(
            FocusApp::new(None, Some("cherry"), split),
            focus_view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt_none.frame(0.0);
        assert_eq!(focused_key(&rt_none).as_deref(), Some("fruit-option-cherry"), "split={split}");
        press(&mut rt_none, Key::Text(" ".into()));
        assert_eq!(rt_none.state.chooses, ["cherry"], "split={split}");
        assert!(!rt_none.state.open, "split={split}");

        // Disabled highlighted (banana) falls back to current (apple).
        let mut rt_dis = Runtime::new(
            FocusApp::new(Some("apple"), Some("banana"), split),
            focus_view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt_dis.frame(0.0);
        assert_eq!(focused_key(&rt_dis).as_deref(), Some("fruit-option-apple"), "split={split}");
        press(&mut rt_dis, Key::Escape);
        assert!(!rt_dis.state.open, "split={split}: Escape dismisses modal listbox");
    }
}
