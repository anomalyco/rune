use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};
use rune_kit::{Kit, Select, SelectAppearance, SelectOption, root};
use rune::rune_json::Value;

use crate::support::press;

struct App {
    options: Vec<SelectOption>,
    details: Vec<Option<String>>,
    current: Option<String>,
    highlighted: Option<String>,
    appearance: SelectAppearance,
    open: bool,
    step_closed: bool,
    trigger_only: bool,
    chooses: Vec<String>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            options: vec![
                SelectOption::new("pool-a", "Fast").detail("Pool A"),
                SelectOption::new("pool-b", "Fast").detail("Pool B"),
                SelectOption::new("pool-c", "Standard").detail("Pool C"),
            ],
            details: Vec::new(),
            current: Some("pool-b".into()),
            highlighted: None,
            appearance: SelectAppearance::Field,
            open: false,
            step_closed: false,
            trigger_only: false,
            chooses: Vec::new(),
        }
    }
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let mut select = Select::options("storage", &s.options)
        .label("Storage")
        .placeholder("Choose pool")
        .appearance(s.appearance)
        .width(160.0)
        .current(s.current.as_deref())
        .highlighted(s.highlighted.as_deref())
        .open(s.open)
        .step_closed(s.step_closed)
        .on_toggle(|s: &mut App| s.open = !s.open)
        .on_close(|s: &mut App| s.open = false)
        .on_choose(|s: &mut App, id: &str, _| {
            s.current = Some(id.to_owned());
            s.chooses.push(id.to_owned());
            s.open = false;
        });
    if !s.details.is_empty() {
        let refs: Vec<Option<&str>> = s.details.iter().map(|d| d.as_deref()).collect();
        select = select.details(&refs);
    }
    let trigger = if s.trigger_only {
        select.trigger(&k)
    } else {
        select.build(&k, &mut layer)
    };
    root(col().w_full().h_full().child(trigger), layer)
}

fn focused_key(rt: &Runtime<App>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn find_el(rt: &Runtime<App>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
}

fn check_opacity(rt: &Runtime<App>, option_key: &str) -> f32 {
    let prefix = format!("/{option_key}/indicator/");
    rt.elements()
        .into_iter()
        .find(|e| e.path.contains(&prefix))
        .unwrap_or_else(|| panic!("missing check icon under {option_key}"))
        .opacity
}

fn find_a11y<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node.get("key").and_then(Value::as_str) == Some(key) {
        return Some(node);
    }
    node.get("children")
        .and_then(Value::as_array)
        .and_then(|kids| kids.iter().find_map(|k| find_a11y(k, key)))
}

fn a11y_states(node: &Value) -> Vec<&str> {
    node.get("states")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn click_key(rt: &mut Runtime<App>, key: &str) {
    let rect = find_el(rt, key).rect;
    let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn select_options_distinguish_duplicate_labels_by_id() {
    let mut rt = Runtime::new(
        App { open: true, ..App::default() },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let row_a = find_el(&rt, "storage-option-pool-a");
    let row_b = find_el(&rt, "storage-option-pool-b");
    let row_c = find_el(&rt, "storage-option-pool-c");
    assert!(!row_a.item_selected, "first duplicate label row is not selected");
    assert!(row_b.item_selected, "only the matching ID row is selected");
    assert!(!row_c.item_selected);
    assert_eq!(check_opacity(&rt, "storage-option-pool-a"), 0.0);
    assert_eq!(check_opacity(&rt, "storage-option-pool-b"), 1.0);
    assert_eq!(check_opacity(&rt, "storage-option-pool-c"), 0.0);

    // Accessibility tree exposes human-readable labels, descriptions, and single selected state.
    let tree = rt.accessibility_json();
    let trigger = find_a11y(&tree, "storage-trigger").expect("trigger in a11y tree");
    assert_eq!(trigger["value"].as_str(), Some("Fast"), "trigger value is display label, not ID");
    let a11y_a = find_a11y(&tree, "storage-option-pool-a").expect("pool-a in a11y tree");
    let a11y_b = find_a11y(&tree, "storage-option-pool-b").expect("pool-b in a11y tree");
    assert_eq!(a11y_a["name"].as_str(), Some("Fast"));
    assert_eq!(a11y_b["name"].as_str(), Some("Fast"));
    assert_eq!(a11y_a["description"].as_str(), Some("Pool A"));
    assert_eq!(a11y_b["description"].as_str(), Some("Pool B"));
    assert!(a11y_states(a11y_a).contains(&"unselected"));
    assert!(a11y_states(a11y_b).contains(&"selected"));

    // Clicking the first duplicate-label row reports its own ID.
    click_key(&mut rt, "storage-option-pool-a");
    assert_eq!(rt.state.current.as_deref(), Some("pool-a"));
    assert_eq!(rt.state.chooses, ["pool-a"]);
    assert!(!rt.state.open);

    // Re-open and choose the second duplicate-label row.
    rt.update(|s, _| s.open = true);
    rt.frame(1.0 / 60.0);
    click_key(&mut rt, "storage-option-pool-b");
    assert_eq!(rt.state.current.as_deref(), Some("pool-b"));
    assert_eq!(rt.state.chooses, ["pool-a", "pool-b"]);
}

#[test]
fn select_options_display_label_on_inline_field_and_standalone_trigger() {
    for (appearance, trigger_only) in [
        (SelectAppearance::Inline, false),
        (SelectAppearance::Field, false),
        (SelectAppearance::Inline, true),
        (SelectAppearance::Field, true),
    ] {
        let mut rt = Runtime::new(
            App { appearance, trigger_only, current: Some("pool-b".into()), ..App::default() },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        let value_text = rt
            .elements()
            .into_iter()
            .find(|e| e.path.contains("/storage-trigger/value") && e.text.is_some())
            .and_then(|e| e.text);
        assert_eq!(value_text.as_deref(), Some("Fast"), "{appearance:?} trigger_only={trigger_only}");
        let tree = rt.accessibility_json();
        let trigger = find_a11y(&tree, "storage-trigger").expect("trigger");
        assert_eq!(trigger["value"].as_str(), Some("Fast"));
    }
}

#[test]
fn select_options_unknown_current_id_falls_back_to_placeholder_without_a11y_value() {
    for (appearance, trigger_only) in [
        (SelectAppearance::Inline, false),
        (SelectAppearance::Field, false),
        (SelectAppearance::Inline, true),
        (SelectAppearance::Field, true),
    ] {
        let mut rt = Runtime::new(
            App {
                appearance,
                trigger_only,
                current: Some("missing".into()),
                ..App::default()
            },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        let value_el = rt
            .elements()
            .into_iter()
            .find(|e| e.path.contains("/storage-trigger/value") && e.text.is_some())
            .expect("trigger value text element");
        assert_eq!(
            value_el.text.as_deref(),
            Some("Choose pool"),
            "{appearance:?} trigger_only={trigger_only}: unknown ID shows placeholder"
        );
        let tree = rt.accessibility_json();
        let trigger = find_a11y(&tree, "storage-trigger").expect("trigger in a11y tree");
        assert!(
            trigger.get("value").is_none(),
            "{appearance:?} trigger_only={trigger_only}: unknown ID omits a11y value, got {trigger}"
        );
    }

    // With an icon, an unknown ID paints identically to current(None) (faint placeholder + muted
    // icon ink), whereas a matched ID uses active text and icon ink.
    fn icon_view(current: &Option<String>, _: &mut Cx<Option<String>>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Select::options(
            "storage",
            [SelectOption::new("pool-a", "Fast")],
        )
        .placeholder("Choose pool")
        .icon(k.glyph.search)
        .current(current.as_deref())
        .build(&k, &mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }
    let paint = |cur: Option<&str>| {
        let mut rt = Runtime::new(cur.map(str::to_owned), icon_view, (400.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.instances.iter().map(|i| (i.rect, i.fill)).collect::<Vec<_>>()
    };
    let none_paint = paint(None);
    let missing_paint = paint(Some("missing"));
    let matched_paint = paint(Some("pool-a"));
    assert_eq!(missing_paint, none_paint, "unknown ID matches current(None) text and icon ink");
    assert_ne!(missing_paint, matched_paint, "unknown ID differs from a matched option");

    // Select::new keeps its raw fallback (relied on by Combobox's empty-options trigger).
    fn plain_fallback_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let trigger = Select::new::<&str>("model", &[])
            .placeholder("Choose model")
            .current(Some("Parakeet"))
            .trigger(&k);
        col().w_full().h_full().child(trigger)
    }
    let mut rt = Runtime::new((), plain_fallback_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let value_el = rt
        .elements()
        .into_iter()
        .find(|e| e.path.contains("/model-trigger/value") && e.text.is_some())
        .expect("plain trigger value");
    assert_eq!(value_el.text.as_deref(), Some("Parakeet"));
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "model-trigger").unwrap()["value"].as_str(), Some("Parakeet"));
}

#[test]
fn select_options_highlight_matches_id_only() {
    let k = Kit::neutral(true);
    let mut rt = Runtime::new(
        App {
            open: true,
            current: Some("pool-a".into()),
            highlighted: Some("pool-b".into()),
            ..App::default()
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let row_a = find_el(&rt, "storage-option-pool-a");
    let row_b = find_el(&rt, "storage-option-pool-b");
    assert_eq!(row_b.fill, k.c.hover, "highlighted ID row gets hover fill");
    assert_ne!(row_a.fill, k.c.hover, "other duplicate-label row is not highlighted");
}

#[test]
fn select_options_keyboard_step_closed_and_reorder_preserve_id_identity() {
    let mut rt = Runtime::new(
        App { current: Some("pool-b".into()), ..App::default() },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Opening focuses the matching ID row (pool-b), not the first duplicate label (pool-a).
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-trigger"));
    press(&mut rt, Key::Down);
    assert!(rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-option-pool-b"));

    // Prepending an option while open keeps focus on pool-b thanks to ID-based row keys.
    rt.update(|s, _| {
        s.options.insert(0, SelectOption::new("pool-0", "Archive"));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-option-pool-b"));

    // Down + Enter picks pool-c by ID.
    press(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-option-pool-c"));
    press(&mut rt, Key::Enter);
    assert!(!rt.state.open);
    assert_eq!(rt.state.current.as_deref(), Some("pool-c"));
    assert_eq!(rt.state.chooses, ["pool-c"]);

    // step_closed steps across duplicate labels by ID without getting stuck on the first "Fast".
    rt.update(|s, _| {
        s.options.remove(0);
        s.current = Some("pool-a".into());
        s.step_closed = true;
        s.chooses.clear();
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.current.as_deref(), Some("pool-b"));
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.current.as_deref(), Some("pool-c"));
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.current.as_deref(), Some("pool-b"));
    assert_eq!(rt.state.chooses, ["pool-b", "pool-c", "pool-b"]);
}

#[test]
fn select_options_support_groups_and_details_override() {
    let options = vec![
        SelectOption::new("nvme-a", "Fast").group("NVMe").detail("Pool A"),
        SelectOption::new("nvme-b", "Fast").group("NVMe").detail("Pool B"),
        SelectOption::new("hdd-a", "Archive").group("HDD"),
    ];
    let mut rt = Runtime::new(
        App {
            options,
            details: vec![Some("Override A".into()), None, Some("Cold".into())],
            current: Some("nvme-b".into()),
            open: true,
            ..App::default()
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // One header per distinct consecutive group.
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("group0")));
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("group1")));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("group2")));

    let tree = rt.accessibility_json();
    assert_eq!(
        find_a11y(&tree, "storage-option-nvme-a").unwrap()["description"].as_str(),
        Some("Override A"),
    );
    assert_eq!(
        find_a11y(&tree, "storage-option-nvme-b").unwrap()["description"].as_str(),
        Some("Pool B"),
    );
    assert_eq!(
        find_a11y(&tree, "storage-option-hdd-a").unwrap()["description"].as_str(),
        Some("Cold"),
    );
}

#[test]
fn select_options_accept_owned_iterators_blank_metadata_and_keep_new_defaults() {
    let opt = SelectOption::new("", "None").group("   ").detail("   ");
    assert_eq!((opt.id(), opt.label()), ("", "None"));

    fn view_pair(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let keyed = Select::options(
            "iter",
            [
                SelectOption::new("", "None").group("   ").detail("   "),
                SelectOption::new("fast", "Fast"),
            ],
        )
        .current(Some(""))
        .open(true)
        .build(&k, &mut layer);
        let plain = Select::new("plain", &["Alpha", "Beta"])
            .current(Some("Beta"))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(keyed).child(plain), layer)
    }

    let mut rt = Runtime::new((), view_pair, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Blank group emits no header; empty ID is still uniquely keyed and selected.
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("group0")));
    let empty_row = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("iter-option-"))
        .expect("empty-ID row keyed");
    assert!(empty_row.item_selected);
    let tree = rt.accessibility_json();
    let iter_trigger = find_a11y(&tree, "iter-trigger").expect("iter trigger");
    assert_eq!(iter_trigger["value"].as_str(), Some("None"));
    let empty_a11y = find_a11y(&tree, "iter-option-").expect("empty-ID option");
    assert!(empty_a11y.get("description").is_none());

    // Default Select::new keeps positional option{i} keys unchanged.
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("option0")));
    let plain_opt1 = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("option1"))
        .expect("plain Select::new keeps option1 key");
    assert!(plain_opt1.item_selected);
}
