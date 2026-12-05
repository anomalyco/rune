use std::collections::HashSet;

use rune::runtime::ElementInfo;
use rune::{Cx, El, Env, Key, Runtime, col};
use rune_kit::{Kit, Select, SelectAppearance, SelectOption, root};

use crate::support::{find, press};

fn find_a11y<'a>(node: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if node.get("key").and_then(|v| v.as_str()) == Some(key) {
        return Some(node);
    }
    node.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &serde_json::Value, state: &str) -> bool {
    node.get("states")
        .and_then(|s| s.as_array())
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(state)))
}

fn focused_key<S>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| !e.exiting && e.focused).and_then(|e| e.key)
}

fn row_check_opacity<S>(rt: &Runtime<S>, row_key: &str) -> f32 {
    let els = rt.elements();
    let row_idx = els
        .iter()
        .position(|e| !e.exiting && e.key.as_deref() == Some(row_key))
        .unwrap_or_else(|| panic!("missing row {row_key}"));
    let ind_idx = els
        .iter()
        .position(|e| !e.exiting && e.parent == Some(row_idx) && e.key.as_deref() == Some("indicator"))
        .unwrap_or_else(|| panic!("missing indicator under {row_key}"));
    els.iter()
        .find(|e| !e.exiting && e.parent == Some(ind_idx))
        .unwrap_or_else(|| panic!("missing check icon under {row_key}"))
        .opacity
}

fn trigger_visible_text<S>(rt: &Runtime<S>, trigger_key: &str) -> String {
    let els = rt.elements();
    let trig_idx = els
        .iter()
        .position(|e| !e.exiting && e.key.as_deref() == Some(trigger_key))
        .unwrap_or_else(|| panic!("missing trigger {trigger_key}"));
    let is_descendant = |mut idx: usize| {
        while let Some(p) = els[idx].parent {
            if p == trig_idx {
                return true;
            }
            idx = p;
        }
        false
    };
    let val_idx = els
        .iter()
        .enumerate()
        .find(|(i, e)| !e.exiting && e.key.as_deref() == Some("value") && is_descendant(*i))
        .map(|(i, _)| i)
        .unwrap_or_else(|| panic!("missing value slot under {trigger_key}"));
    if let Some(t) = &els[val_idx].text {
        return t.clone();
    }
    els.iter()
        .find(|e| !e.exiting && e.parent == Some(val_idx) && e.text.is_some())
        .and_then(|e| e.text.clone())
        .unwrap_or_else(|| panic!("missing text inside value slot of {trigger_key}"))
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("cannot find clickable {key}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn settle_open<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

#[test]
fn duplicate_labels_select_highlight_display_and_click_by_id() {
    struct App {
        appearance: SelectAppearance,
        open: bool,
        current: Option<String>,
        highlighted: Option<String>,
        chosen: Vec<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let options = [
            SelectOption::new("pool-a", "Fast").detail("Pool A"),
            SelectOption::new("pool-b", "Fast").detail("Pool B"),
        ];
        let select = Select::options("storage", &options)
            .label("Storage")
            .placeholder("Choose pool")
            .appearance(s.appearance)
            .current(s.current.as_deref())
            .highlighted(s.highlighted.as_deref())
            .open(s.open)
            .on_toggle_tx(|s: &mut App, tx| {
                s.open = !s.open;
                tx.instant();
            })
            .on_close_tx(|s: &mut App, tx| {
                s.open = false;
                tx.instant();
            })
            .on_choose(|s: &mut App, id, tx| {
                s.current = Some(id.to_owned());
                s.chosen.push(id.to_owned());
                s.open = false;
                tx.instant();
            })
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(select), layer)
    }

    let hover = Kit::neutral(true).c.hover;

    for appearance in [SelectAppearance::Field, SelectAppearance::Inline] {
        let mut rt = Runtime::new(
            App {
                appearance,
                open: true,
                current: Some("pool-a".into()),
                highlighted: Some("pool-b".into()),
                chosen: Vec::new(),
            },
            view,
            (480.0, 320.0),
            Env::new(true, 1.0),
        );
        settle_open(&mut rt);

        // Trigger displays the human label ("Fast"), never the raw ID ("pool-a").
        assert_eq!(trigger_visible_text(&rt, "storage-trigger"), "Fast");

        // Only the matching ID row is selected; only the highlighted ID row carries hover fill.
        let row_a = find(&rt, "storage-option-pool-a");
        let row_b = find(&rt, "storage-option-pool-b");
        assert!(row_a.item_selected, "pool-a should be selected");
        assert!(!row_b.item_selected, "pool-b must not appear selected despite identical label");
        assert_eq!(row_check_opacity(&rt, "storage-option-pool-a"), 1.0);
        assert_eq!(row_check_opacity(&rt, "storage-option-pool-b"), 0.0);
        assert_eq!(row_a.fill.a, 0.0, "unhighlighted pool-a has no forced hover fill");
        assert_eq!(row_b.fill, hover, "highlighted pool-b gets hover fill");
        assert_eq!(row_a.description.as_deref(), Some("Pool A"));
        assert_eq!(row_b.description.as_deref(), Some("Pool B"));

        // AccessKit exposes hyphenated roles, label text, value, descriptions, and distinct selection states.
        let tree = rt.accessibility_json();
        let trig = find_a11y(&tree, "storage-trigger").expect("trigger node");
        assert_eq!(trig["role"].as_str(), Some("combo-box"));
        assert_eq!(trig["name"].as_str(), Some("Storage"));
        assert_eq!(trig["value"].as_str(), Some("Fast"));

        let opt_a = find_a11y(&tree, "storage-option-pool-a").expect("pool-a a11y");
        let opt_b = find_a11y(&tree, "storage-option-pool-b").expect("pool-b a11y");
        assert_eq!(opt_a["role"].as_str(), Some("list-box-option"));
        assert_eq!(opt_a["name"].as_str(), Some("Fast"));
        assert_eq!(opt_a["description"].as_str(), Some("Pool A"));
        assert!(has_state(opt_a, "selected"));
        assert_eq!(opt_b["role"].as_str(), Some("list-box-option"));
        assert_eq!(opt_b["name"].as_str(), Some("Fast"));
        assert_eq!(opt_b["description"].as_str(), Some("Pool B"));
        assert!(has_state(opt_b, "unselected"));

        // Clicking the second "Fast" row returns its ID ("pool-b") and closes.
        click_key(&mut rt, "storage-option-pool-b");
        assert!(!rt.state.open);
        assert_eq!(rt.state.current.as_deref(), Some("pool-b"));
        assert_eq!(rt.state.chosen, ["pool-b"]);
        assert_eq!(trigger_visible_text(&rt, "storage-trigger"), "Fast");

        // Re-opening flips selection cleanly to pool-b only.
        rt.update(|s, tx| {
            s.open = true;
            s.highlighted = None;
            tx.instant();
        });
        settle_open(&mut rt);
        assert!(!find(&rt, "storage-option-pool-a").item_selected);
        assert!(find(&rt, "storage-option-pool-b").item_selected);
        assert_eq!(row_check_opacity(&rt, "storage-option-pool-a"), 0.0);
        assert_eq!(row_check_opacity(&rt, "storage-option-pool-b"), 1.0);
    }
}

#[test]
fn keyboard_navigation_typeahead_and_step_closed_use_ids_and_labels() {
    struct App {
        open: bool,
        step_closed: bool,
        current: Option<String>,
        chosen: Vec<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let options = [
            SelectOption::new("cold", "Cold").detail("Glacier"),
            SelectOption::new("pool-a", "Fast").detail("Pool A"),
            SelectOption::new("pool-b", "Fast").detail("Pool B"),
            SelectOption::new("zzz", "Alpha").detail("Tier 0"),
        ];
        let select = Select::options("storage", &options)
            .label("Storage")
            .appearance(SelectAppearance::Field)
            .width(180.0)
            .current(s.current.as_deref())
            .open(s.open)
            .step_closed(s.step_closed)
            .on_toggle_tx(|s: &mut App, tx| {
                s.open = !s.open;
                tx.instant();
            })
            .on_close_tx(|s: &mut App, tx| {
                s.open = false;
                tx.instant();
            })
            .on_choose(|s: &mut App, id, tx| {
                s.current = Some(id.to_owned());
                s.chosen.push(id.to_owned());
                s.open = false;
                tx.instant();
            })
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(select), layer)
    }

    let mut rt = Runtime::new(
        App { open: false, step_closed: false, current: Some("pool-b".into()), chosen: Vec::new() },
        view,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-trigger"));

    // Opening lands focus on the currently selected ID (the second "Fast" row).
    press(&mut rt, Key::Down);
    assert!(rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-option-pool-b"));

    // Up + Enter picks the first "Fast" row by ID ("pool-a").
    press(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-option-pool-a"));
    press(&mut rt, Key::Enter);
    assert!(!rt.state.open);
    assert_eq!(rt.state.current.as_deref(), Some("pool-a"));
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-trigger"));

    // Typeahead matches display labels, cycles through duplicate "Fast" labels, and commits IDs.
    rt.update(|s, tx| {
        s.current = Some("cold".into());
        tx.instant();
    });
    rt.frame(0.0);
    press(&mut rt, Key::Text(" ".into()));
    assert!(rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-option-cold"));

    press(&mut rt, Key::Text("f".into()));
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-option-pool-a"));
    press(&mut rt, Key::Text("f".into()));
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-option-pool-b"));
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.current.as_deref(), Some("pool-b"));
    assert!(!rt.state.open);

    // Typeahead does not match raw IDs ("zzz"); it matches the label ("Alpha").
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-option-pool-b"));
    press(&mut rt, Key::Text("z".into()));
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-option-pool-b"));
    press(&mut rt, Key::Home);
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-option-cold"));
    press(&mut rt, Key::Text("a".into()));
    assert_eq!(focused_key(&rt).as_deref(), Some("storage-option-zzz"));
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.current.as_deref(), Some("zzz"));
    assert_eq!(trigger_visible_text(&rt, "storage-trigger"), "Alpha");

    // Closed stepping transitions between duplicate-label options by ID.
    rt.update(|s, tx| {
        s.step_closed = true;
        s.current = Some("pool-a".into());
        s.chosen.clear();
        tx.instant();
    });
    rt.frame(0.0);
    press(&mut rt, Key::Down);
    assert!(!rt.state.open);
    assert_eq!(rt.state.current.as_deref(), Some("pool-b"));
    assert_eq!(rt.state.chosen, ["pool-b"]);
    assert_eq!(trigger_visible_text(&rt, "storage-trigger"), "Fast");
    press(&mut rt, Key::Up);
    assert_eq!(rt.state.current.as_deref(), Some("pool-a"));
    assert_eq!(rt.state.chosen, ["pool-b", "pool-a"]);
}

#[test]
fn duplicate_ids_get_unique_keys_and_groups_details_and_fallbacks_work() {
    // Fluent builders match struct literal initialization (mirroring ComboboxOption).
    let literal = SelectOption {
        id: "pool-a".into(),
        label: "Fast".into(),
        detail: "Pool A".into(),
        group: Some("NVMe".into()),
    };
    let built = SelectOption::new("pool-a", "Fast").detail("Pool A").group("NVMe");
    assert_eq!(literal, built);

    struct App {
        chosen: Vec<String>,
        current: Option<String>,
        trigger_only: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let options = [
            SelectOption::new("dup", "First").detail("From option").group("Primary"),
            SelectOption::new("dup", "Second").detail("Replaced").group("Primary"),
            SelectOption::new("dup#2", "Third").group("Secondary"),
            SelectOption::new("dup", "Fourth").group("Secondary"),
        ];
        let select = Select::options("k", &options)
            .label("Kind")
            .details(&[None, Some("From override")])
            .current(s.current.as_deref())
            .open(true)
            .on_close(|_: &mut App| {})
            .on_choose(|s: &mut App, id, tx| {
                s.chosen.push(id.to_owned());
                tx.instant();
            });
        let el = if s.trigger_only { select.trigger(&k) } else { select.build(&k, &mut layer) };
        root(col().w_full().h_full().child(el), layer)
    }

    let mut rt = Runtime::new(
        App { chosen: Vec::new(), current: Some("First".into()), trigger_only: false },
        view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    settle_open(&mut rt);

    // All four rows have distinct keys even when IDs repeat or collide with the `#2` suffix.
    let option_rows: Vec<ElementInfo> =
        rt.elements().into_iter().filter(|e| !e.exiting && e.role == "option").collect();
    assert_eq!(option_rows.len(), 4);
    let keys: Vec<&str> = option_rows.iter().filter_map(|e| e.key.as_deref()).collect();
    assert_eq!(keys, ["k-option-dup", "k-option-dup#2", "k-option-dup#2#2", "k-option-dup#3"]);
    assert_eq!(keys.iter().copied().collect::<HashSet<_>>().len(), 4);

    // Group headers appear once per consecutive group run.
    let group_keys: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|e| (!e.exiting).then_some(e.key).flatten())
        .filter(|k| k.starts_with("group"))
        .collect();
    assert_eq!(group_keys, ["group0", "group2"]);

    // `.details(...)` overrides matching non-None slots and falls back to `SelectOption::detail`.
    assert_eq!(option_rows[0].description.as_deref(), Some("From option"));
    assert_eq!(option_rows[1].description.as_deref(), Some("From override"));
    assert_eq!(option_rows[2].description, None);

    // Passing a label ("First") instead of an ID selects no row, and falls back on the trigger.
    assert!(option_rows.iter().all(|r| !r.item_selected));
    assert_eq!(trigger_visible_text(&rt, "k-trigger"), "First");

    // Clicking deduplicated rows still passes the original option ID to on_choose.
    click_key(&mut rt, "k-option-dup#2#2");
    click_key(&mut rt, "k-option-dup#3");
    assert_eq!(rt.state.chosen, ["dup#2", "dup"]);

    // Standalone trigger resolves ID to label and falls back for unknown IDs.
    rt.update(|s, tx| {
        s.trigger_only = true;
        s.current = Some("dup#2".into());
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(trigger_visible_text(&rt, "k-trigger"), "Third");

    rt.update(|s, tx| {
        s.current = Some("unknown-id".into());
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(trigger_visible_text(&rt, "k-trigger"), "unknown-id");
}

#[test]
fn legacy_string_slice_select_new_api_stays_unchanged() {
    struct App {
        open: bool,
        value: String,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let select = Select::new("fruit", &["Apple", "Banana"])
            .label("Fruit")
            .details(&[Some("Crisp"), None])
            .current(Some(&s.value))
            .open(s.open)
            .on_close(|s: &mut App| s.open = false)
            .on_choose(|s: &mut App, v, tx| {
                s.value = v.to_owned();
                s.open = false;
                tx.instant();
            })
            .build(&k, &mut layer);
        root(col().w_full().h_full().child(select), layer)
    }

    let mut rt = Runtime::new(
        App { open: true, value: "Banana".into() },
        view,
        (400.0, 280.0),
        Env::new(true, 1.0),
    );
    settle_open(&mut rt);

    let opt0 = find(&rt, "option0");
    let opt1 = find(&rt, "option1");
    assert!(!opt0.item_selected);
    assert!(opt1.item_selected);
    assert_eq!(opt0.description.as_deref(), Some("Crisp"));
    assert_eq!(opt1.description, None);
    assert_eq!(trigger_visible_text(&rt, "fruit-trigger"), "Banana");

    click_key(&mut rt, "option0");
    assert!(!rt.state.open);
    assert_eq!(rt.state.value, "Apple");
    assert_eq!(trigger_visible_text(&rt, "fruit-trigger"), "Apple");
}
