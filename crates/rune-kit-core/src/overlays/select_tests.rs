use std::cell::Cell;
use std::rc::Rc;

use rune::render::{KIND_LAYER, KIND_LAYER_END};
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};
use rune::rune_json::Value;

use super::{Select, SelectAppearance, SelectOption, step_option};
use crate::{Kit, Placement, root};

fn find_el<S>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing live element `{key}`"))
}

fn try_find_el<S>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn focused_key<S>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let rect = find_el(rt, key).rect;
    let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node.get("key").and_then(Value::as_str) == Some(key) {
        return Some(node);
    }
    node.get("children")
        .and_then(Value::as_array)
        .and_then(|kids| kids.iter().find_map(|k| find_a11y(k, key)))
}

fn a11y_list<'a>(node: &'a Value, field: &str) -> Vec<&'a str> {
    node.get(field)
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn check_opacity<S>(rt: &Runtime<S>, option_key: &str) -> f32 {
    let prefix = format!("/{option_key}/indicator/");
    rt.elements()
        .into_iter()
        .find(|e| e.path.contains(&prefix))
        .unwrap_or_else(|| panic!("missing check icon under `{option_key}`"))
        .opacity
}

#[test]
fn step_option_skips_disabled_and_clamps_enabled_bounds() {
    let empty: Vec<(String, bool)> = Vec::new();
    assert_eq!(step_option(&empty, None, true), None);
    assert_eq!(step_option(&empty, None, false), None);

    let all_disabled = vec![("a".into(), true), ("b".into(), true)];
    assert_eq!(step_option(&all_disabled, None, true), None);
    assert_eq!(step_option(&all_disabled, None, false), None);
    assert_eq!(step_option(&all_disabled, Some("a"), true), None);
    assert_eq!(step_option(&all_disabled, Some("b"), false), None);

    let opts = vec![
        ("lead".into(), true),
        ("a".into(), false),
        ("mid1".into(), true),
        ("mid2".into(), true),
        ("b".into(), false),
        ("trail".into(), true),
    ];
    // Absent or unknown current picks first/last enabled option.
    assert_eq!(step_option(&opts, None, true), Some("a"));
    assert_eq!(step_option(&opts, None, false), Some("b"));
    assert_eq!(step_option(&opts, Some("missing"), true), Some("a"));
    assert_eq!(step_option(&opts, Some("missing"), false), Some("b"));

    // Skips consecutive disabled options and clamps at enabled ends.
    assert_eq!(step_option(&opts, Some("a"), true), Some("b"));
    assert_eq!(step_option(&opts, Some("a"), false), None);
    assert_eq!(step_option(&opts, Some("b"), false), Some("a"));
    assert_eq!(step_option(&opts, Some("b"), true), None);

    // Stepping from a disabled current moves outward to the adjacent enabled option.
    assert_eq!(step_option(&opts, Some("mid1"), true), Some("b"));
    assert_eq!(step_option(&opts, Some("mid2"), false), Some("a"));
    assert_eq!(step_option(&opts, Some("lead"), true), Some("a"));
    assert_eq!(step_option(&opts, Some("lead"), false), None);
    assert_eq!(step_option(&opts, Some("trail"), false), Some("b"));
    assert_eq!(step_option(&opts, Some("trail"), true), None);
}

#[test]
fn split_build_trigger_and_overlay_escape_clipped_memo_panel_and_match_build() {
    struct App {
        open: bool,
        disabled: bool,
        current: Option<String>,
        custom_label: Option<String>,
        highlighted: Option<String>,
        chooses: Vec<String>,
        memo_builds: Rc<Cell<usize>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let options = [
            SelectOption::new("100", "1:100"),
            SelectOption::new("250", "1:250"),
            SelectOption::new("500", "1:500"),
            SelectOption::new("1000", "1:1000"),
        ];
        let trigger_label = s.custom_label.clone().or_else(|| {
            s.current
                .as_deref()
                .and_then(|id| options.iter().find(|o| o.id() == id))
                .map(|o| o.label().to_owned())
        });
        let memo_key = (s.open, s.disabled, s.current.clone(), trigger_label.clone());
        let builds = s.memo_builds.clone();
        let open = s.open;
        let disabled = s.disabled;
        let current = s.current.clone();
        let kit_memo = k.clone();

        let panel = rune::memo("scale-panel", memo_key, move || {
            builds.set(builds.get() + 1);
            let trigger = Select::options("scale", Vec::<SelectOption>::new())
                .label("Scale")
                .placeholder("Pick scale")
                .appearance(SelectAppearance::Field)
                .width(140.0)
                .current(current.as_deref())
                .current_label(trigger_label)
                .open(open)
                .disabled(disabled)
                .on_toggle(|s: &mut App| s.open = !s.open)
                .build_trigger(&kit_memo);
            col().pt(12.0).pl(16.0).w(200.0).h(52.0).clip_soft(0.0).child(trigger)
        });

        let mut layer = Vec::new();
        Select::options("scale", &options)
            .label("Scale")
            .placeholder("Pick scale")
            .placement(Placement::BottomStart)
            .current(s.current.as_deref())
            .highlighted(s.highlighted.as_deref())
            .open(s.open)
            .disabled(s.disabled)
            .on_close(|s: &mut App| s.open = false)
            .on_choose(|s: &mut App, id, _| {
                s.current = Some(id.to_owned());
                s.custom_label = None;
                s.highlighted = None;
                s.chooses.push(id.to_owned());
                s.open = false;
            })
            .build_overlay(&k, &mut layer);

        root(col().w_full().h_full().child(panel), layer)
    }

    let memo_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        App {
            open: false,
            disabled: false,
            current: Some("custom".into()),
            custom_label: Some("1:750".into()),
            highlighted: None,
            chooses: Vec::new(),
            memo_builds: memo_builds.clone(),
        },
        view,
        (420.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(memo_builds.get(), 1);
    assert!(try_find_el(&rt, "scale-content").is_none(), "closed overlay must mount nothing");

    // Trigger carries popup metadata and explicit custom label even with an empty option slice.
    let closed_a11y = rt.accessibility_json();
    let trig_a11y = find_a11y(&closed_a11y, "scale-trigger").expect("trigger in a11y tree");
    assert_eq!(trig_a11y["hasPopup"].as_str(), Some("listbox"));
    assert!(a11y_list(trig_a11y, "controls").is_empty(), "closed overlay omits dangling controls ref");
    assert_eq!(trig_a11y["value"].as_str(), Some("1:750"));
    assert!(a11y_list(trig_a11y, "states").contains(&"collapsed"));

    // Click memoized trigger to open root-mounted overlay escaping the 52 pt clipped panel.
    click_key(&mut rt, "scale-trigger");
    assert!(rt.state.open);
    let open_builds = memo_builds.get();
    let trig_rect = find_el(&rt, "scale-trigger").rect;
    let content = find_el(&rt, "scale-content");
    assert!(content.rect[1] >= trig_rect[1] + trig_rect[3] - 0.5, "listbox sits below trigger");
    assert!(content.rect[1] + content.rect[3] > 52.0, "listbox extends past clipped panel height");
    assert!(
        (content.visible[3] - content.rect[3]).abs() < 0.5,
        "root overlay must not be clipped by panel: rect={:?} visible={:?}",
        content.rect,
        content.visible
    );

    let open_a11y = rt.accessibility_json();
    let open_trig = find_a11y(&open_a11y, "scale-trigger").expect("open trigger in a11y tree");
    assert_eq!(a11y_list(open_trig, "controls"), ["scale-content"]);
    assert!(a11y_list(open_trig, "states").contains(&"expanded"));

    // Updating overlay-only state does not invalidate the memoized trigger subtree.
    rt.update(|s, _| s.highlighted = Some("500".into()));
    rt.frame(1.0 / 60.0);
    assert_eq!(memo_builds.get(), open_builds, "overlay update must not rebuild memo trigger");

    // Keyboard navigation after pointer open: first Down reveals the unshown highlight on "100",
    // second Down advances to "250", Enter picks it and returns focus to the memoized trigger.
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("scale-option-100"));
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("scale-option-250"));
    press_key(&mut rt, Key::Enter);
    assert!(!rt.state.open);
    assert_eq!(rt.state.current.as_deref(), Some("250"));
    assert_eq!(rt.state.chooses, ["250"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("scale-trigger"));

    // Reopen from keyboard and dismiss with Escape -> focus returns to trigger.
    press_key(&mut rt, Key::Down);
    assert!(rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("scale-option-250"));
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("scale-trigger"));

    // Reopen and dismiss with outside press.
    press_key(&mut rt, Key::Down);
    assert!(rt.state.open);
    rt.pointer_down(400.0, 340.0);
    rt.pointer_up(400.0, 340.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open);

    // Disabled state mounts no overlay even if open is true and ignores trigger clicks.
    rt.update(|s, _| {
        s.disabled = true;
        s.open = true;
    });
    rt.frame(1.0 / 60.0);
    assert!(try_find_el(&rt, "scale-content").is_none(), "disabled overlay must mount nothing");
    rt.update(|s, _| s.open = false);
    rt.frame(1.0 / 60.0);
    click_key(&mut rt, "scale-trigger");
    assert!(!rt.state.open, "disabled trigger ignores clicks");

    // Monolithic Select::build and split build_trigger + build_overlay emit identical a11y trees.
    fn pair_view(split: &bool, _: &mut Cx<bool>) -> El {
        let k = Kit::neutral(true);
        let opts = [SelectOption::new("a", "Alpha"), SelectOption::new("b", "Beta")];
        let mut layer = Vec::new();
        let trigger = if *split {
            let t = Select::options("cmp", &opts)
                .label("Compare")
                .current(Some("b"))
                .open(true)
                .build_trigger(&k);
            Select::options("cmp", &opts)
                .label("Compare")
                .current(Some("b"))
                .open(true)
                .build_overlay(&k, &mut layer);
            t
        } else {
            Select::options("cmp", &opts)
                .label("Compare")
                .current(Some("b"))
                .open(true)
                .build(&k, &mut layer)
        };
        root(col().w_full().h_full().child(trigger), layer)
    }
    let mut mono = Runtime::new(false, pair_view, (400.0, 300.0), Env::new(true, 1.0));
    mono.frame(0.0);
    let mut split = Runtime::new(true, pair_view, (400.0, 300.0), Env::new(true, 1.0));
    split.frame(0.0);
    assert_eq!(split.accessibility_json(), mono.accessibility_json());
}

#[test]
fn select_option_disabled_dims_exposes_a11y_blocks_clicks_and_skips_keyboard_nav() {
    struct App {
        options: Vec<SelectOption>,
        current: Option<String>,
        highlighted: Option<String>,
        open: bool,
        step_closed: bool,
        chooses: Vec<String>,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        let k = Kit::neutral(cx.system_dark());
        let mut layer = Vec::new();
        let trigger = Select::options("tier", &s.options)
            .label("Tier")
            .placeholder("Choose tier")
            .appearance(SelectAppearance::Field)
            .width(180.0)
            .current(s.current.as_deref())
            .highlighted(s.highlighted.as_deref())
            .open(s.open)
            .step_closed(s.step_closed)
            .on_toggle(|s: &mut App| s.open = !s.open)
            .on_close(|s: &mut App| s.open = false)
            .on_choose(|s: &mut App, id, _| {
                s.current = Some(id.to_owned());
                s.chooses.push(id.to_owned());
                s.open = false;
            })
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    let make_options = || {
        vec![
            SelectOption::new("legacy", "Legacy").disabled(true),
            SelectOption::new("alpha", "Alpha"),
            SelectOption::new("beta", "Beta").disabled(true),
            SelectOption::new("berry", "Berry").disabled(true).disabled(false),
            SelectOption::new("retired", "Retired").disabled(true),
        ]
    };

    // Compositing layers balance in both light and dark modes when disabled options paint.
    for dark in [false, true] {
        let mut rt = Runtime::new(
            App {
                options: make_options(),
                current: Some("legacy".into()),
                highlighted: Some("beta".into()),
                open: true,
                step_closed: false,
                chooses: Vec::new(),
            },
            view,
            (400.0, 320.0),
            Env::new(dark, 1.0),
        );
        rt.frame(0.0);
        let mut depth = 0i32;
        for inst in &rt.instances {
            if inst.params[1] == KIND_LAYER {
                depth += 1;
            }
            if inst.params[1] == KIND_LAYER_END {
                depth -= 1;
            }
            assert!(depth >= 0, "dark={dark}: unmatched layer end");
        }
        assert_eq!(depth, 0, "dark={dark}: unclosed compositing layer");
    }

    let k = Kit::neutral(true);
    let mut rt = Runtime::new(
        App {
            options: make_options(),
            current: Some("legacy".into()),
            highlighted: Some("beta".into()),
            open: true,
            step_closed: false,
            chooses: Vec::new(),
        },
        view,
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Styling, focusability, and highlight suppression.
    let legacy = find_el(&rt, "tier-option-legacy");
    let alpha = find_el(&rt, "tier-option-alpha");
    let beta = find_el(&rt, "tier-option-beta");
    let berry = find_el(&rt, "tier-option-berry");
    assert!(!legacy.focusable && !beta.focusable);
    assert!(alpha.focusable && berry.focusable, "disabled(false) re-enables option");
    assert!((legacy.layer_opacity - 0.5).abs() < 0.01);
    assert!((beta.layer_opacity - 0.5).abs() < 0.01);
    assert!((alpha.layer_opacity - 1.0).abs() < 0.01);
    assert!((berry.layer_opacity - 1.0).abs() < 0.01);
    assert_ne!(beta.fill, k.c.hover, "highlighted disabled option must not receive hover fill");

    // Disabled current option still displays its checkmark and selected a11y state, while roving
    // `item_selected` (`focus_selected`) and focus follow the first enabled option ("alpha").
    assert!(!legacy.item_selected);
    assert!(alpha.item_selected);
    assert_eq!(check_opacity(&rt, "tier-option-legacy"), 1.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("tier-option-alpha"));

    let tree = rt.accessibility_json();
    let a11y_legacy = find_a11y(&tree, "tier-option-legacy").expect("legacy in a11y");
    assert!(a11y_list(a11y_legacy, "states").contains(&"disabled"));
    assert!(a11y_list(a11y_legacy, "states").contains(&"selected"));
    assert!(!a11y_list(a11y_legacy, "actions").contains(&"click"));
    assert!(!a11y_list(a11y_legacy, "actions").contains(&"focus"));
    let a11y_beta = find_a11y(&tree, "tier-option-beta").expect("beta in a11y");
    assert!(a11y_list(a11y_beta, "states").contains(&"disabled"));
    assert!(!a11y_list(a11y_beta, "actions").contains(&"click"));
    assert!(!a11y_list(a11y_beta, "actions").contains(&"focus"));

    // Clicking a disabled option keeps the listbox open, preserves focus, and never calls on_choose.
    click_key(&mut rt, "tier-option-beta");
    assert!(rt.state.open, "clicking disabled option must keep listbox open");
    assert_eq!(rt.state.current.as_deref(), Some("legacy"));
    assert!(rt.state.chooses.is_empty());
    assert_eq!(focused_key(&rt).as_deref(), Some("tier-option-alpha"));

    // First Down after pointer activity reveals the unshown focus highlight on "alpha";
    // subsequent arrows skip disabled rows (and wrap past trailing/leading disabled rows).
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("tier-option-alpha"));
    assert!(find_el(&rt, "tier-option-alpha").focus_visible);
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("tier-option-berry"));
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("tier-option-alpha"));
    press_key(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("tier-option-berry"));

    // Typeahead 'b' skips disabled "Beta" and lands on enabled "Berry".
    press_key(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("tier-option-alpha"));
    press_key(&mut rt, Key::Text("b".into()));
    assert_eq!(focused_key(&rt).as_deref(), Some("tier-option-berry"));
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open);

    // Closed stepping skips disabled options, including stepping from a disabled current value.
    rt.update(|s, _| {
        s.step_closed = true;
        s.current = Some("beta".into());
        s.chooses.clear();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("tier-trigger"));
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.current.as_deref(), Some("berry"));
    assert!(!rt.state.open);
    press_key(&mut rt, Key::Down); // clamped before trailing disabled "retired"
    assert_eq!(rt.state.current.as_deref(), Some("berry"));
    press_key(&mut rt, Key::Up); // skips disabled "beta" -> "alpha"
    assert_eq!(rt.state.current.as_deref(), Some("alpha"));
    press_key(&mut rt, Key::Up); // clamped after leading disabled "legacy"
    assert_eq!(rt.state.current.as_deref(), Some("alpha"));
    assert_eq!(rt.state.chooses, ["berry", "alpha"]);

    // All-disabled listbox opens cleanly, ignores clicks/stepping, and closes on Escape.
    rt.update(|s, _| {
        s.options = vec![
            SelectOption::new("x", "X").disabled(true),
            SelectOption::new("y", "Y").disabled(true),
        ];
        s.current = None;
        s.chooses.clear();
    });
    rt.frame(1.0 / 60.0);
    press_key(&mut rt, Key::Down);
    assert!(rt.state.chooses.is_empty() && !rt.state.open);
    rt.update(|s, _| s.open = true);
    rt.frame(1.0 / 60.0);
    assert_ne!(focused_key(&rt).as_deref(), Some("tier-option-x"));
    assert_ne!(focused_key(&rt).as_deref(), Some("tier-option-y"));
    click_key(&mut rt, "tier-option-x");
    assert!(rt.state.open && rt.state.chooses.is_empty());
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open);
}

#[test]
fn select_current_label_displays_out_of_list_and_override_values() {
    #[derive(Clone, Copy)]
    enum Mode {
        Build,
        BuildTrigger,
        Trigger,
    }

    struct App {
        appearance: SelectAppearance,
        mode: Mode,
        current: Option<String>,
        current_label: Option<String>,
        clear_override: bool,
        open: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let presets = [
            SelectOption::new("100", "1:100"),
            SelectOption::new("500", "1:500"),
        ];
        let mut layer = Vec::new();
        let mut sel = Select::options("scale", &presets)
            .label("Scale")
            .placeholder("Choose scale")
            .icon(k.glyph.search)
            .appearance(s.appearance)
            .width(160.0)
            .current(s.current.as_deref())
            .current_label(s.current_label.clone())
            .open(s.open);
        if s.clear_override {
            sel = sel.current_label(None::<&str>);
        }
        let trigger = match s.mode {
            Mode::Build => sel.build(&k, &mut layer),
            Mode::BuildTrigger => sel.build_trigger(&k),
            Mode::Trigger => sel.trigger(&k),
        };
        root(col().w_full().h_full().child(trigger), layer)
    }

    for appearance in [SelectAppearance::Inline, SelectAppearance::Field] {
        for mode in [Mode::Build, Mode::BuildTrigger, Mode::Trigger] {
            let mut rt = Runtime::new(
                App {
                    appearance,
                    mode,
                    current: Some("custom".into()),
                    current_label: Some(String::from("1:750")),
                    clear_override: false,
                    open: false,
                },
                view,
                (400.0, 240.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            let value_text = rt
                .elements()
                .into_iter()
                .find(|e| e.path.contains("/scale-trigger/value") && e.text.is_some())
                .and_then(|e| e.text);
            assert_eq!(value_text.as_deref(), Some("1:750"));
            let tree = rt.accessibility_json();
            let trig = find_a11y(&tree, "scale-trigger").expect("trigger in a11y");
            assert_eq!(trig["value"].as_str(), Some("1:750"));
        }
    }

    // Active text & icon ink matches a looked-up option rather than faint placeholder ink.
    let paint_of = |current: Option<&str>, label: Option<&str>| {
        let mut rt = Runtime::new(
            App {
                appearance: SelectAppearance::Field,
                mode: Mode::Build,
                current: current.map(str::to_owned),
                current_label: label.map(str::to_owned),
                clear_override: false,
                open: false,
            },
            view,
            (400.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.instances.iter().map(|i| (i.rect, i.fill)).collect::<Vec<_>>()
    };
    let placeholder_paint = paint_of(Some("missing"), None);
    let matched_paint = paint_of(Some("100"), None);
    let override_paint = paint_of(Some("missing"), Some("1:100"));
    assert_eq!(override_paint, matched_paint, "current_label uses active text and icon ink");
    assert_ne!(override_paint, placeholder_paint);

    // Overriding a matched ID replaces trigger text while keeping listbox selection on current ID.
    let mut rt = Runtime::new(
        App {
            appearance: SelectAppearance::Field,
            mode: Mode::Build,
            current: Some("500".into()),
            current_label: Some("Custom 1:500".into()),
            clear_override: false,
            open: true,
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(find_a11y(&rt.accessibility_json(), "scale-trigger").unwrap()["value"].as_str(), Some("Custom 1:500"));
    assert!(find_el(&rt, "scale-option-500").item_selected);
    assert!(!find_el(&rt, "scale-option-100").item_selected);

    // Passing current_label(None::<&str>) clears the override back to option lookup.
    rt.update(|s, _| s.clear_override = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(find_a11y(&rt.accessibility_json(), "scale-trigger").unwrap()["value"].as_str(), Some("1:500"));

    // current_label also works with current(None).
    rt.update(|s, _| {
        s.current = None;
        s.clear_override = false;
        s.current_label = Some("Mixed".into());
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(find_a11y(&rt.accessibility_json(), "scale-trigger").unwrap()["value"].as_str(), Some("Mixed"));

    // Select::new honors current_label as well.
    fn plain_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let trigger = Select::new("plain", &["A", "B"])
            .current(Some("A"))
            .current_label(Some("Display A"))
            .build_trigger(&k);
        col().w_full().h_full().child(trigger)
    }
    let mut plain_rt = Runtime::new((), plain_view, (300.0, 120.0), Env::new(true, 1.0));
    plain_rt.frame(0.0);
    assert_eq!(find_a11y(&plain_rt.accessibility_json(), "plain-trigger").unwrap()["value"].as_str(), Some("Display A"));
}

#[test]
fn select_option_equality_includes_disabled() {
    assert_ne!(
        SelectOption::new("a", "A").disabled(true),
        SelectOption::new("a", "A").disabled(false),
    );
    assert_eq!(
        SelectOption::new("a", "A").disabled(true).disabled(false),
        SelectOption::new("a", "A"),
    );
}
#[derive(Clone, Copy)]
struct MatchSpec {
    appearance: SelectAppearance,
    fill: bool,
    match_trigger: bool,
    min_width: Option<f32>,
    menu_width: Option<f32>,
    menu_width_first: bool,
    placement: Placement,
    container_w: Option<f32>,
    in_row: bool,
    long_option: bool,
    split: bool,
    mount_trigger: bool,
    open: bool,
    pad_top: f32,
}

impl Default for MatchSpec {
    fn default() -> Self {
        Self {
            appearance: SelectAppearance::Field,
            fill: true,
            match_trigger: false,
            min_width: None,
            menu_width: None,
            menu_width_first: false,
            placement: Placement::BottomEnd,
            container_w: Some(460.0),
            in_row: false,
            long_option: false,
            split: false,
            mount_trigger: true,
            open: true,
            pad_top: 0.0,
        }
    }
}

fn configure_match_select(spec: &MatchSpec, opts: &[&str]) -> Select {
    let mut s = Select::new("pick", opts)
        .appearance(spec.appearance)
        .placement(spec.placement)
        .current(Some("A"))
        .open(spec.open)
        .on_close(|_: &mut MatchSpec| {});
    if spec.fill {
        s = s.fill();
    }
    if spec.menu_width_first
        && let Some(w) = spec.menu_width
    {
        s = s.menu_width(w);
    }
    if spec.match_trigger {
        s = s.match_trigger_width();
    }
    if let Some(m) = spec.min_width {
        s = s.menu_min_width(m);
    }
    if !spec.menu_width_first
        && let Some(w) = spec.menu_width
    {
        s = s.menu_width(w);
    }
    s
}

fn run_match_select(spec: MatchSpec, window: (f32, f32)) -> Runtime<MatchSpec> {
    fn view(spec: &MatchSpec, _: &mut Cx<MatchSpec>) -> El {
        let k = Kit::neutral(true);
        let opts: &[&str] = if spec.long_option {
            &["A", "An extraordinarily long option label that would normally widen an unconstrained dropdown well beyond 240 points"]
        } else {
            &["A", "B"]
        };
        let mut layer = Vec::new();
        let trigger = if spec.split {
            configure_match_select(spec, opts).build_overlay(&k, &mut layer);
            spec.mount_trigger.then(|| configure_match_select(spec, opts).build_trigger(&k))
        } else {
            Some(configure_match_select(spec, opts).build(&k, &mut layer))
        };
        let mut host = if spec.in_row {
            let mut r = rune::row().gap(12.0).center_y().child(rune::text("Theme").w(80.0));
            if let Some(t) = trigger { r = r.child(t); }
            r
        } else {
            let mut c = col().pt(spec.pad_top);
            if spec.appearance == SelectAppearance::Inline { c = c.items_start(); }
            if let Some(t) = trigger { c = c.child(t); }
            c
        };
        host = match spec.container_w {
            Some(w) => host.w(w).ml(20.0),
            None => host.w_full().px(60.0),
        };
        root(col().w_full().h_full().items_start().child(host), layer)
    }
    let mut rt = Runtime::new(spec, view, window, Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn match_trigger_width_matches_narrow_and_wide_fill_triggers_and_preserves_default() {
    // Default behavior (match_trigger_width unset) keeps content-sized 160..=368 listbox.
    let default_rt = run_match_select(MatchSpec::default(), (800.0, 400.0));
    assert_eq!(find_el(&default_rt, "pick-trigger").rect[2], 460.0);
    let default_w = find_el(&default_rt, "pick-content").rect[2];
    assert!((160.0..=368.0).contains(&default_w), "default width must stay in 160..=368: {default_w}");

    // Narrow flexible trigger (< 160) matches trigger width exactly when no floor is set.
    let narrow_rt = run_match_select(MatchSpec { match_trigger: true, container_w: Some(110.0), ..MatchSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&narrow_rt, "pick-trigger").rect[2], 110.0);
    assert_eq!(find_el(&narrow_rt, "pick-content").rect[2], 110.0);

    // Wide flexible trigger (> 368 default max) matches trigger width and aligns both edges under BottomEnd.
    let wide_rt = run_match_select(MatchSpec { match_trigger: true, container_w: Some(460.0), ..MatchSpec::default() }, (800.0, 400.0));
    let trig = find_el(&wide_rt, "pick-trigger").rect;
    let menu = find_el(&wide_rt, "pick-content").rect;
    assert_eq!(trig[2], 460.0);
    assert_eq!(menu[2], 460.0);
    assert!((menu[0] - trig[0]).abs() < 0.5 && ((menu[0] + menu[2]) - (trig[0] + trig[2])).abs() < 0.5);

    // Long option label truncates rather than widening a matched listbox past its trigger.
    let long_rt = run_match_select(MatchSpec { match_trigger: true, container_w: Some(240.0), long_option: true, ..MatchSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&long_rt, "pick-content").rect[2], 240.0);

    // Horizontal row beside a label matches remaining trigger width (360 - 80 - 12 = 268).
    let row_rt = run_match_select(MatchSpec { match_trigger: true, container_w: Some(360.0), in_row: true, ..MatchSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&row_rt, "pick-trigger").rect[2], 268.0);
    assert_eq!(find_el(&row_rt, "pick-content").rect[2], 268.0);

    // Inline trigger matches its intrinsic fit-content width.
    let inline_rt = run_match_select(MatchSpec { appearance: SelectAppearance::Inline, fill: false, match_trigger: true, container_w: Some(400.0), ..MatchSpec::default() }, (800.0, 400.0));
    let itrig = find_el(&inline_rt, "pick-trigger").rect[2];
    assert!(itrig > 0.0 && itrig < 160.0, "inline trigger should stay fit-content: {itrig}");
    assert!((find_el(&inline_rt, "pick-content").rect[2] - itrig).abs() < 0.5);

    // Trigger wider than viewport clamps listbox to viewport minus 16pt margins.
    let clamped_rt = run_match_select(MatchSpec { match_trigger: true, container_w: Some(1000.0), ..MatchSpec::default() }, (500.0, 400.0));
    let clamped = find_el(&clamped_rt, "pick-content").rect;
    assert_eq!(clamped[2], 484.0);
    assert!(clamped[0] >= 8.0 && clamped[0] + clamped[2] <= 492.0 + 0.5);
}

#[test]
fn match_trigger_width_honors_min_width_floor_and_explicit_menu_width_override() {
    // trigger < min_w uses floor; trigger > min_w tracks trigger width.
    let below = run_match_select(MatchSpec { match_trigger: true, min_width: Some(160.0), container_w: Some(110.0), ..MatchSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&below, "pick-content").rect[2], 160.0);
    let above = run_match_select(MatchSpec { match_trigger: true, min_width: Some(160.0), container_w: Some(260.0), ..MatchSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&above, "pick-content").rect[2], 260.0);

    // Standalone menu_min_width adjusts the default 160..=368 bounds (raising max_w when > 368).
    let floor_mid = run_match_select(MatchSpec { min_width: Some(220.0), ..MatchSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&floor_mid, "pick-content").rect[2], 220.0);
    let floor_wide = run_match_select(MatchSpec { min_width: Some(420.0), ..MatchSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&floor_wide, "pick-content").rect[2], 420.0);

    // Explicit menu_width overrides match_trigger_width and menu_min_width in either call order.
    for menu_width_first in [false, true] {
        let ov = run_match_select(
            MatchSpec { match_trigger: true, min_width: Some(240.0), menu_width: Some(130.0), menu_width_first, container_w: Some(460.0), ..MatchSpec::default() },
            (800.0, 400.0),
        );
        assert_eq!(find_el(&ov, "pick-content").rect[2], 130.0);
    }

    // Negative floor clamps to 0.0; non-finite menu_width and menu_min_width clear to None.
    let neg = run_match_select(MatchSpec { match_trigger: true, min_width: Some(-20.0), container_w: Some(110.0), ..MatchSpec::default() }, (800.0, 400.0));
    assert_eq!(find_el(&neg, "pick-content").rect[2], 110.0);
    let nan_ov = run_match_select(
        MatchSpec { match_trigger: true, min_width: Some(f32::NAN), menu_width: Some(f32::INFINITY), container_w: Some(330.0), ..MatchSpec::default() },
        (800.0, 400.0),
    );
    assert_eq!(find_el(&nan_ov, "pick-content").rect[2], 330.0);
}

#[test]
fn match_trigger_width_handles_zero_and_unmounted_trigger_without_collapsing() {
    // True 0-width anchor (no horizontal padding) falls back cleanly without collapsing to 0.
    fn zero_anchor_view(min_w: &Option<f32>, _: &mut Cx<Option<f32>>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut s = Select::new("pick", &["A", "B"]).open(true).match_trigger_width();
        if let Some(m) = *min_w {
            s = s.menu_min_width(m);
        }
        s.build_overlay(&k, &mut layer);
        root(col().w_full().h_full().items_start().child(rune::el().key("pick-trigger").size(0.0, 28.0)), layer)
    }
    let mut zero_rt = Runtime::new(None, zero_anchor_view, (800.0, 400.0), Env::new(true, 1.0));
    zero_rt.frame(0.0);
    assert_eq!(find_el(&zero_rt, "pick-trigger").rect[2], 0.0);
    assert!(find_el(&zero_rt, "pick-content").rect[2] >= 160.0);

    let mut zero_floor0 = Runtime::new(Some(0.0), zero_anchor_view, (800.0, 400.0), Env::new(true, 1.0));
    zero_floor0.frame(0.0);
    assert!(find_el(&zero_floor0, "pick-content").rect[2] >= 160.0);

    let mut zero_floor220 = Runtime::new(Some(220.0), zero_anchor_view, (800.0, 400.0), Env::new(true, 1.0));
    zero_floor220.frame(0.0);
    assert_eq!(find_el(&zero_floor220, "pick-content").rect[2], 220.0);

    // Split build_overlay with no trigger mounted returns no measured width (keeping the default
    // floor), stays suppressed by Rune's unresolved-anchor guard, and matches once mounted.
    assert_eq!(crate::overlays::popover::measured_trigger_width("pick-trigger", None), None);
    let mut unmounted = run_match_select(MatchSpec { split: true, mount_trigger: false, match_trigger: true, ..MatchSpec::default() }, (800.0, 400.0));
    let hidden = find_el(&unmounted, "pick-content");
    assert_eq!(hidden.rect, [0.0; 4]);
    assert_eq!(hidden.opacity, 0.0);
    unmounted.update(|s, _| s.mount_trigger = true);
    unmounted.frame(1.0 / 60.0);
    assert_eq!(find_el(&unmounted, "pick-content").rect[2], 460.0);

    // Outside a Runtime view build, building with match_trigger_width still emits a valid overlay.
    let mut layer = Vec::new();
    let solo_trigger = Select::new("solo", &["A", "B"]).open(true).match_trigger_width().build(&Kit::neutral(true), &mut layer);
    assert_eq!(solo_trigger.key_ref(), Some("solo-trigger"));
    assert_eq!(layer.len(), 1);
}

#[test]
fn match_trigger_width_tracks_resize_and_split_build_inside_memo() {
    // Standard build tracks unclamped viewport resize via Runtime::set_viewport (w_full with px(60)).
    let mut std_rt = run_match_select(MatchSpec { match_trigger: true, min_width: Some(180.0), container_w: None, ..MatchSpec::default() }, (600.0, 400.0));
    assert_eq!(find_el(&std_rt, "pick-content").rect[2], 480.0);
    std_rt.set_viewport((360.0, 400.0), 1.0);
    std_rt.frame(1.0 / 60.0);
    assert_eq!(find_el(&std_rt, "pick-content").rect[2], 240.0);
    std_rt.set_viewport((260.0, 400.0), 1.0);
    std_rt.frame(1.0 / 60.0);
    assert_eq!(find_el(&std_rt, "pick-content").rect[2], 180.0);
    std_rt.set_viewport((520.0, 400.0), 1.0);
    std_rt.frame(1.0 / 60.0);
    assert_eq!(find_el(&std_rt, "pick-content").rect[2], 400.0);

    // State-driven container resize + collapse + recovery on split build_trigger/build_overlay.
    let mut split_rt = run_match_select(
        MatchSpec { split: true, match_trigger: true, min_width: Some(180.0), container_w: Some(420.0), ..MatchSpec::default() },
        (800.0, 400.0),
    );
    assert_eq!(find_el(&split_rt, "pick-content").rect[2], 420.0);
    split_rt.update(|s, _| s.container_w = Some(120.0));
    split_rt.frame(1.0 / 60.0);
    assert_eq!(find_el(&split_rt, "pick-content").rect[2], 180.0);
    split_rt.update(|s, _| s.container_w = Some(0.0));
    split_rt.frame(1.0 / 60.0);
    assert_eq!(find_el(&split_rt, "pick-content").rect[2], 180.0);
    split_rt.update(|s, _| { s.container_w = Some(340.0); s.pad_top = 40.0; });
    split_rt.frame(1.0 / 60.0);
    assert_eq!(find_el(&split_rt, "pick-content").rect[2], 340.0);

    // Split trigger inside a clipped rune::memo panel with root-mounted build_overlay.
    struct MemoApp { open: bool, panel_w: f32, memo_builds: Rc<Cell<usize>> }
    fn memo_view(s: &MemoApp, _: &mut Cx<MemoApp>) -> El {
        let k = Kit::neutral(true);
        let builds = s.memo_builds.clone();
        let open = s.open;
        let km = k.clone();
        let panel = rune::memo("sel-panel", open, move || {
            builds.set(builds.get() + 1);
            col().w_full().clip_soft(0.0).child(
                Select::new("msel", &["A", "B"])
                    .appearance(SelectAppearance::Field)
                    .fill()
                    .open(open)
                    .build_trigger(&km),
            )
        });
        let mut layer = Vec::new();
        Select::new("msel", &["A", "B"])
            .open(s.open)
            .match_trigger_width()
            .menu_min_width(180.0)
            .build_overlay(&k, &mut layer);
        root(col().w_full().h_full().items_start().child(col().w(s.panel_w).child(panel)), layer)
    }
    let builds = Rc::new(Cell::new(0));
    let mut mrt = Runtime::new(MemoApp { open: true, panel_w: 440.0, memo_builds: builds.clone() }, memo_view, (800.0, 400.0), Env::new(true, 1.0));
    mrt.frame(0.0);
    assert_eq!(find_el(&mrt, "msel-content").rect[2], 440.0);
    let after_open = builds.get();
    mrt.update(|s, _| s.panel_w = 290.0);
    mrt.frame(1.0 / 60.0);
    assert_eq!(find_el(&mrt, "msel-content").rect[2], 290.0);
    assert_eq!(builds.get(), after_open, "resizing wrapper updates root overlay without rebuilding memoized trigger");
}

#[test]
fn styled_select_shares_headless_option_type_and_aria_contract() {
    let opts: [crate::headless::SelectOption; 2] = [
        SelectOption::new("a", "Alpha").detail("First"),
        SelectOption::new("b", "Beta").disabled(true),
    ];
    fn view(opts: &[crate::headless::SelectOption; 2], _: &mut Cx<[crate::headless::SelectOption; 2]>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let t = Select::options("p", opts)
            .label("Pick")
            .current(Some("a"))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(t), layer)
    }
    let mut rt = Runtime::new(opts, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    fn walk<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
        if v["key"] == k { return Some(v); }
        v["children"].as_array()?.iter().find_map(|c| walk(c, k))
    }
    assert_eq!(walk(&tree, "p-trigger").unwrap()["role"], "combo-box");
    assert_eq!(walk(&tree, "p-content").unwrap()["role"], "list-box");
    assert_eq!(walk(&tree, "p-option-a").unwrap()["description"], "First");
    assert!(walk(&tree, "p-option-b").unwrap()["states"].as_array().unwrap().iter().any(|s| s == "disabled"));
}