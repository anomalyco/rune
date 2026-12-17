use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};
use rune_kit::headless::{combobox_chip_key, combobox_chip_remove_key};
use rune_kit::{Combobox, ComboboxOption, ComboboxState, Kit};
use rune::rune_json::Value;

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn click<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find(rt, key).unwrap_or_else(|| panic!("missing element {key:?}")).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

fn find_a11y<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node.get("key").and_then(|v| v.as_str()) == Some(key) {
        return Some(node);
    }
    node.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

#[test]
fn multi_select_fifty_options_filter_toggle_chips_backspace_and_aria_parity() {
    struct App {
        combo: ComboboxState,
        selected: Vec<String>,
        disabled: bool,
    }

    fn toggle(selected: &mut Vec<String>, id: &str) {
        if let Some(pos) = selected.iter().position(|x| x == id) {
            selected.remove(pos);
        } else {
            selected.push(id.to_owned());
        }
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let options: Vec<_> = (0..50)
            .map(|i| {
                ComboboxOption::new(format!("opt-{i:02}"), format!("Topic {i:02}"))
                    .disabled(i == 12)
            })
            .collect();
        let mut layer = Vec::new();
        let picker = Combobox::new("topics", &s.combo, &options, |s: &mut App| &mut s.combo)
            .label("Topics")
            .placeholder("Pick topics")
            .width(200.0)
            .multiple(true)
            .selected(&s.selected)
            .disabled(s.disabled)
            .on_choose(|s: &mut App, id, _| toggle(&mut s.selected, id))
            .build(&Kit::neutral(true), &mut layer);
        rune_kit::root(col().padding(16.0).child(picker), layer)
    }

    let mut rt = Runtime::new(
        App { combo: ComboboxState::default(), selected: Vec::new(), disabled: false },
        view,
        (480.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Open combobox via trigger press.
    click(&mut rt, "topics-value-trigger");
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.state.combo.is_open());

    // Type "1" to filter -> boundary matches ("Topic 10".."Topic 19") rank first; toggle three
    // rows via Enter and pointer click without closing the popover.
    press(&mut rt, Key::Text("1".into()), Mods::default());
    assert_eq!(rt.state.combo.search().text, "1");

    // Enter selects first filtered match (opt-10) and keeps popover open + filter intact.
    press(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.combo.is_open());
    assert_eq!(rt.state.combo.search().text, "1");
    assert_eq!(rt.state.selected, vec!["opt-10"]);

    // Down moves highlight to opt-11; Enter toggles opt-11 on and keeps highlight on opt-11.
    press(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.combo.active(), Some("opt-11"));
    press(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.combo.is_open());
    assert_eq!(rt.state.combo.search().text, "1");
    assert_eq!(rt.state.combo.active(), Some("opt-11"));
    assert_eq!(rt.state.selected, vec!["opt-10", "opt-11"]);

    // Down skips disabled opt-12 to opt-13 (active & unselected); click toggles opt-14 on.
    press(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.combo.active(), Some("opt-13"));
    click(&mut rt, "topics-option-opt-14");
    assert!(rt.state.combo.is_open());
    assert!(rt.state.combo.search().focused);
    assert_eq!(rt.state.combo.search().text, "1");
    assert_eq!(rt.state.combo.active(), Some("opt-13"));
    assert_eq!(rt.state.selected, vec!["opt-10", "opt-11", "opt-14"]);

    // Three chips exist in trigger with remove buttons.
    for id in ["opt-10", "opt-11", "opt-14"] {
        assert!(find(&rt, &combobox_chip_key("topics", id)).is_some(), "missing chip for {id}");
        assert!(
            find(&rt, &combobox_chip_remove_key("topics", id)).is_some(),
            "missing chip remove button for {id}"
        );
    }

    // Check AccessKit JSON and Web DOM mirror for multiselectable + per-option selected/unselected
    // (including active opt-13 reporting unselected).
    let tree = rt.accessibility_json();
    let lb = find_a11y(&tree, "viewport").expect("listbox");
    assert!(has_state(lb, "multiselectable"), "listbox must be multiselectable: {lb}");
    assert!(has_state(find_a11y(&tree, "topics-option-opt-10").unwrap(), "selected"));
    assert!(has_state(find_a11y(&tree, "topics-option-opt-11").unwrap(), "selected"));
    assert!(has_state(find_a11y(&tree, "topics-option-opt-14").unwrap(), "selected"));
    let opt13 = find_a11y(&tree, "topics-option-opt-13").unwrap();
    assert!(has_state(opt13, "unselected"));
    assert!(!has_state(opt13, "selected"));

    let mirror: Vec<Value> = rune::rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().expect("json array");
    assert!(
        mirror.iter().any(|v| v["o"] == "listbox" && v["ms"] == true),
        "web mirror listbox must expose aria-multiselectable: {mirror:?}"
    );
    assert!(
        mirror.iter().any(|v| v["o"] == "option" && v["t"] == "Topic 10" && v["se"] == true),
        "selected option must expose aria-selected=true in web mirror: {mirror:?}"
    );
    assert!(
        mirror.iter().any(|v| v["o"] == "option" && v["t"] == "Topic 13" && v["se"] == false),
        "active unselected option must expose aria-selected=false in web mirror: {mirror:?}"
    );

    // Clear search ("1") with first Backspace (must NOT remove chip), then pop last chip with second.
    press(&mut rt, Key::Backspace, Mods::default());
    assert_eq!(rt.state.combo.search().text, "");
    assert_eq!(rt.state.selected, vec!["opt-10", "opt-11", "opt-14"]);

    press(&mut rt, Key::Backspace, Mods::default());
    assert!(rt.state.combo.is_open());
    assert_eq!(rt.state.selected, vec!["opt-10", "opt-11"]);

    // Close with Escape, settle exit fade, and remove first chip via its remove button.
    press(&mut rt, Key::Escape, Mods::default());
    rt.settle_all();
    rt.frame(0.0);
    assert!(!rt.state.combo.is_open());

    click(&mut rt, &combobox_chip_remove_key("topics", "opt-10"));
    assert!(!rt.state.combo.is_open());
    assert_eq!(rt.state.selected, vec!["opt-11"]);

    // Disabled multi-select ignores chip remove clicks and trigger presses.
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    click(&mut rt, &combobox_chip_remove_key("topics", "opt-11"));
    assert_eq!(rt.state.selected, vec!["opt-11"]);
    click(&mut rt, "topics-value-trigger");
    assert!(!rt.state.combo.is_open());
}

#[test]
fn single_select_combobox_remains_unchanged_without_multiselectable() {
    #[derive(Default)]
    struct SingleApp {
        combo: ComboboxState,
        current: Option<String>,
    }

    fn view(s: &SingleApp, _: &mut Cx<SingleApp>) -> El {
        let options = [
            ComboboxOption::new("a", "Alpha"),
            ComboboxOption::new("b", "Beta"),
        ];
        let mut layer = Vec::new();
        let picker = Combobox::new("single", &s.combo, &options, |s: &mut SingleApp| &mut s.combo)
            .label("Single")
            .current(s.current.as_deref())
            .on_choose(|s: &mut SingleApp, id, _| s.current = Some(id.to_owned()))
            .build(&Kit::neutral(true), &mut layer);
        rune_kit::root(col().child(picker), layer)
    }

    let mut rt = Runtime::new(SingleApp::default(), view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    click(&mut rt, "single-value-trigger");
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.state.combo.is_open());

    let tree = rt.accessibility_json();
    let lb = find_a11y(&tree, "viewport").expect("listbox");
    assert!(!has_state(lb, "multiselectable"), "single-select must not set multiselectable");

    // Enter selects and closes as before.
    press(&mut rt, Key::Down, Mods::default());
    press(&mut rt, Key::Enter, Mods::default());
    assert!(!rt.state.combo.is_open());
    assert_eq!(rt.state.current.as_deref(), Some("b"));
}
