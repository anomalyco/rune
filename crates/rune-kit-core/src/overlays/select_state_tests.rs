use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, WheelEvent, col};
use rune::rune_json::Value;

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

fn click_visible<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let v = find_el(rt, key).visible;
    assert!(v[2] > 0.0 && v[3] > 0.0, "element {key:?} is not visible: {v:?}");
    let (x, y) = (v[0] + v[2] * 0.5, v[1] + v[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[allow(clippy::type_complexity)]
fn paint_sig<S: 'static>(
    rt: &Runtime<S>,
) -> Vec<([f32; 4], [f32; 4], [f32; 4], [f32; 4], [f32; 4], [f32; 4], [f32; 4], [u32; 4])> {
    rt.instances
        .iter()
        .map(|i| (i.rect, i.radii, i.fill, i.border, i.params, i.uv, i.clip, i.fade))
        .collect()
}

#[test]
fn styled_select_open_scrolls_current_option_into_view_across_constructors() {
    struct App {
        opt_val: String,
        opt_state: SelectState,
        plain_val: String,
        plain_state: SelectState,
        grp_val: String,
        grp_state: SelectState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let opts: Vec<SelectOption> =
            (0..30).map(|i| SelectOption::new(format!("o{i}"), format!("Option {i}"))).collect();
        let labels: Vec<String> = (0..30).map(|i| format!("Item {i}")).collect();
        let grouped: Vec<(&str, &str)> = labels
            .iter()
            .enumerate()
            .map(|(i, l)| (if i < 15 { "First" } else { "Second" }, l.as_str()))
            .collect();

        let t1 = Select::options("opt", &opts)
            .label("Opt")
            .current(Some(&s.opt_val))
            .open_state(&s.opt_state, |a: &mut App| &mut a.opt_state)
            .on_choose(|a: &mut App, id, _| a.opt_val = id.into())
            .build(&k, &mut layer);
        let t2 = Select::new("plain", &labels)
            .label("Plain")
            .current(Some(&s.plain_val))
            .open_state(&s.plain_state, |a: &mut App| &mut a.plain_state)
            .on_choose(|a: &mut App, v, _| a.plain_val = v.into())
            .build(&k, &mut layer);
        let t3 = Select::grouped("grp", &grouped)
            .label("Grouped")
            .current(Some(&s.grp_val))
            .open_state(&s.grp_state, |a: &mut App| &mut a.grp_state)
            .on_choose(|a: &mut App, v, _| a.grp_val = v.into())
            .build(&k, &mut layer);
        root(col().w_full().h_full().gap(8.0).padding(12.0).child(t1).child(t2).child(t3), layer)
    }

    let mut rt = Runtime::new(
        App {
            opt_val: "o27".into(),
            opt_state: SelectState::default(),
            plain_val: "Item 27".into(),
            plain_state: SelectState::default(),
            grp_val: "Item 27".into(),
            grp_state: SelectState::default(),
        },
        view,
        (480.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Select::options opens scrolled to current option o27.
    click_el(&mut rt, "opt-trigger");
    rt.settle_all();
    rt.frame(0.0);
    let o27 = find_el(&rt, "opt-option-o27");
    assert!(o27.visible[3] > 0.0, "Select::options must reveal o27 on open: {o27:?}");
    assert!(o27.scrolled[1] > 0.0, "Select::options must scroll to reveal o27");

    // Wheel up to top, pick o1, reopen -> o1 visible; then wheel down, pick o28, reopen -> o28 visible.
    let lb = find_el(&rt, "opt-content").rect;
    let (cx, cy) = (lb[0] + lb[2] * 0.5, lb[1] + lb[3] * 0.5);
    rt.wheel_event(WheelEvent::new(0.0, 2000.0).at(cx, cy).precise(true));
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(0.0);
    click_visible(&mut rt, "opt-option-o1");
    assert_eq!(rt.state.opt_val, "o1");
    assert!(!rt.state.opt_state.is_open());
    rt.settle_all();
    rt.frame(0.0);

    click_el(&mut rt, "opt-trigger");
    rt.settle_all();
    rt.frame(0.0);
    assert!(find_el(&rt, "opt-option-o1").visible[3] > 0.0, "reopened listbox reveals o1");
    let lb = find_el(&rt, "opt-content").rect;
    let (cx, cy) = (lb[0] + lb[2] * 0.5, lb[1] + lb[3] * 0.5);
    rt.wheel_event(WheelEvent::new(0.0, -2000.0).at(cx, cy).precise(true));
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(0.0);
    click_visible(&mut rt, "opt-option-o28");
    assert_eq!(rt.state.opt_val, "o28");
    assert!(!rt.state.opt_state.is_open());
    rt.settle_all();
    rt.frame(0.0);

    click_el(&mut rt, "opt-trigger");
    rt.settle_all();
    rt.frame(0.0);
    let o28 = find_el(&rt, "opt-option-o28");
    assert!(o28.visible[3] > 0.0, "reopened listbox must scroll to newly chosen o28: {o28:?}");
    press(&mut rt, Key::Escape);
    assert!(!rt.state.opt_state.is_open());
    rt.settle_all();
    rt.frame(0.0);

    // Select::new (index-keyed) opens scrolled to option27.
    click_el(&mut rt, "plain-trigger");
    rt.settle_all();
    rt.frame(0.0);
    let plain27 = find_el(&rt, "option27");
    assert!(plain27.visible[3] > 0.0, "Select::new must reveal option27 on open: {plain27:?}");
    assert!(plain27.scrolled[1] > 0.0, "Select::new must scroll to reveal option27");
    press(&mut rt, Key::Escape);
    assert!(!rt.state.plain_state.is_open());
    rt.settle_all();
    rt.frame(0.0);

    // Select::grouped opens scrolled to option27.
    click_el(&mut rt, "grp-trigger");
    rt.settle_all();
    rt.frame(0.0);
    let grp27 = find_el(&rt, "option27");
    assert!(grp27.visible[3] > 0.0, "Select::grouped must reveal option27 on open: {grp27:?}");
    assert!(grp27.scrolled[1] > 0.0, "Select::grouped must scroll to reveal option27");
}

#[test]
fn styled_select_disabled_with_open_state_matches_closed_disabled_select() {
    #[derive(Clone, Copy)]
    enum Entry {
        Build,
        BuildTrigger,
        Trigger,
    }

    struct App {
        picker: SelectState,
        disabled: bool,
        appearance: SelectAppearance,
        entry: Entry,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let opts = [SelectOption::new("a", "Alpha"), SelectOption::new("b", "Beta")];
        let sel = Select::options("sel", &opts)
            .label("Choice")
            .appearance(s.appearance)
            .current(Some("a"))
            .open_state(&s.picker, |a: &mut App| &mut a.picker)
            .disabled(s.disabled);
        let trigger = match s.entry {
            Entry::Build => sel.build(&k, &mut layer),
            Entry::BuildTrigger => sel.build_trigger(&k),
            Entry::Trigger => sel.trigger(&k),
        };
        root(col().w_full().h_full().padding(12.0).child(trigger), layer)
    }

    for appearance in [SelectAppearance::Inline, SelectAppearance::Field] {
        for entry in [Entry::Build, Entry::BuildTrigger, Entry::Trigger] {
            let mut open_rt = Runtime::new(
                App { picker: SelectState::with_open(true), disabled: true, appearance, entry },
                view,
                (360.0, 240.0),
                Env::new(true, 1.0),
            );
            let mut closed_rt = Runtime::new(
                App { picker: SelectState::default(), disabled: true, appearance, entry },
                view,
                (360.0, 240.0),
                Env::new(true, 1.0),
            );
            open_rt.frame(0.0);
            closed_rt.frame(0.0);

            assert_eq!(
                open_rt.accessibility_json(),
                closed_rt.accessibility_json(),
                "disabled select with open SelectState must match closed a11y tree ({appearance:?})",
            );
            assert_eq!(
                paint_sig(&open_rt),
                paint_sig(&closed_rt),
                "disabled select with open SelectState must match closed trigger paint ({appearance:?})",
            );
            let tree = open_rt.accessibility_json();
            let trig = find_a11y(&tree, "sel-trigger").expect("trigger");
            assert!(has_state(trig, "disabled"));
            assert!(has_state(trig, "collapsed"));
            assert!(!has_state(trig, "expanded"));
            assert!(!has_el(&open_rt, "sel-content"));

            // Re-enabling a disabled select whose SelectState is still open restores expanded state.
            if matches!(entry, Entry::Build) {
                open_rt.update(|a, _| a.disabled = false);
                open_rt.frame(0.0);
                let tree = open_rt.accessibility_json();
                let trig = find_a11y(&tree, "sel-trigger").expect("re-enabled trigger");
                assert!(has_state(trig, "expanded"));
                assert!(has_el(&open_rt, "sel-content"));
            }
        }
    }
}
