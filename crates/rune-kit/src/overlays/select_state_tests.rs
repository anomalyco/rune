use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, WheelEvent, col};
use serde_json::Value;

use crate::{Kit, Select, SelectAppearance, SelectEvent, SelectOption, SelectPhase, SelectState, root};

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn click_el<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find_el(rt, key).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn has_el<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().into_iter().any(|e| e.key.as_deref() == Some(key) && !e.exiting)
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

#[test]
fn select_state_reexports_match_rune_headless() {
    let mut state: rune_headless::SelectState = SelectState::default();
    let phase: rune_headless::SelectPhase = SelectPhase::Closed;
    assert_eq!(state.phase(), phase);
    let event: rune_headless::SelectEvent = SelectEvent::Open;
    state.step(event);
    assert!(state.is_open());
}

#[test]
fn styled_select_open_state_works_across_constructors_and_form_reset() {
    #[derive(Default)]
    struct Form {
        theme: String,
        theme_picker: SelectState,
        size: String,
        size_picker: SelectState,
        region: String,
        region_picker: SelectState,
    }

    #[derive(Default)]
    struct App {
        form: Form,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let themes = [
            SelectOption::new("system", "System"),
            SelectOption::new("light", "Light"),
            SelectOption::new("dark", "Dark"),
        ];
        let t1 = Select::options("theme", &themes)
            .label("Theme")
            .appearance(SelectAppearance::Field)
            .current(Some(&s.form.theme))
            .open_state(&s.form.theme_picker, |a: &mut App| &mut a.form.theme_picker)
            .on_choose(|a: &mut App, id, _| a.form.theme = id.into())
            .build(&k, &mut layer);
        let t2 = Select::new("size", &["Small", "Medium", "Large"])
            .label("Size")
            .current(Some(&s.form.size))
            .open_state(&s.form.size_picker, |a: &mut App| &mut a.form.size_picker)
            .modal_wheel_outside(true)
            .on_choose(|a: &mut App, v, _| a.form.size = v.into())
            .build(&k, &mut layer);
        let t3 = Select::grouped("region", &[("US", "us-east"), ("EU", "eu-west")])
            .label("Region")
            .current(Some(&s.form.region))
            .open_state(&s.form.region_picker, |a: &mut App| &mut a.form.region_picker)
            .on_choose(|a: &mut App, v, _| a.form.region = v.into())
            .build(&k, &mut layer);
        root(col().w_full().h_full().gap(8.0).padding(12.0).child(t1).child(t2).child(t3), layer)
    }

    let mut rt = Runtime::new(
        App {
            form: Form {
                theme: "system".into(),
                size: "Medium".into(),
                region: "us-east".into(),
                ..Form::default()
            },
        },
        view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!has_el(&rt, "theme-content"));

    // Select::options: open via click, choose "dark" -> closes automatically and updates value.
    click_el(&mut rt, "theme-trigger");
    assert!(rt.state.form.theme_picker.is_open());
    assert!(has_el(&rt, "theme-content"));
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "theme-trigger").expect("theme trigger"), "expanded"));
    click_el(&mut rt, "theme-option-dark");
    assert!(!rt.state.form.theme_picker.is_open());
    assert!(!has_el(&rt, "theme-content"));
    assert_eq!(rt.state.form.theme, "dark");

    // Select::new: open via click, dismiss via outside wheel (modal_wheel_outside + open_state).
    click_el(&mut rt, "size-trigger");
    assert!(rt.state.form.size_picker.is_open());
    rt.wheel_event(WheelEvent::new(0.0, -24.0).at(460.0, 340.0));
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.form.size_picker.is_open());

    // Select::grouped: open via click, Escape closes without mutating region.
    click_el(&mut rt, "region-trigger");
    assert!(rt.state.form.region_picker.is_open());
    press(&mut rt, Key::Escape);
    assert!(!rt.state.form.region_picker.is_open());
    assert_eq!(rt.state.form.region, "us-east");

    // Replacing form state resets every SelectState back to closed automatically.
    click_el(&mut rt, "theme-trigger");
    assert!(rt.state.form.theme_picker.is_open());
    rt.update(|a, _| a.form = Form::default());
    rt.frame(0.0);
    assert!(!rt.state.form.theme_picker.is_open());
    assert!(!has_el(&rt, "theme-content"));
}

#[test]
fn styled_select_open_state_supports_split_and_standalone_trigger() {
    #[derive(Default)]
    struct App {
        split_picker: SelectState,
        custom_picker: SelectState,
        choice: String,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let opts = [SelectOption::new("one", "One"), SelectOption::new("two", "Two")];
        let trigger = Select::options("split", &opts)
            .current(Some(&s.choice))
            .open_state(&s.split_picker, |a: &mut App| &mut a.split_picker)
            .build_trigger(&k);
        Select::options("split", &opts)
            .current(Some(&s.choice))
            .open_state(&s.split_picker, |a: &mut App| &mut a.split_picker)
            .on_choose(|a: &mut App, id, _| a.choice = id.into())
            .build_overlay(&k, &mut layer);
        let standalone = Select::options("custom", &opts)
            .open_state(&s.custom_picker, |a: &mut App| &mut a.custom_picker)
            .trigger(&k);
        root(col().w_full().h_full().gap(8.0).padding(12.0).child(trigger).child(standalone), layer)
    }

    let mut rt = Runtime::new(
        App { choice: "one".into(), ..App::default() },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    click_el(&mut rt, "split-trigger");
    assert!(rt.state.split_picker.is_open());
    assert!(has_el(&rt, "split-content"));
    click_el(&mut rt, "split-option-two");
    assert!(!rt.state.split_picker.is_open());
    assert_eq!(rt.state.choice, "two");

    // Standalone trigger toggles SelectState without mounting any overlay.
    click_el(&mut rt, "custom-trigger");
    assert!(rt.state.custom_picker.is_open());
    assert!(!has_el(&rt, "custom-content"));
    click_el(&mut rt, "custom-trigger");
    assert!(!rt.state.custom_picker.is_open());
}