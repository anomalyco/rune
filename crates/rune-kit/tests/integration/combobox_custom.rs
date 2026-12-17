use std::cell::Cell;
use std::rc::Rc;

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, row, text};
use rune_kit::{Combobox, ComboboxEvent, ComboboxOption, ComboboxState, Kit};

fn key<S: 'static>(rt: &mut Runtime<S>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn turkish_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'İ' => out.push('i'),
            'I' => out.push('ı'),
            other => out.extend(other.to_lowercase()),
        }
    }
    out
}

#[test]
fn external_filter_preserves_caller_order_and_navigates_and_keeps_current_label() {
    #[derive(Default)]
    struct App {
        combo: ComboboxState,
        chosen: Option<String>,
        queries: Vec<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let catalog = [
            ComboboxOption::new("epsg:4326", "WGS 84").detail("Geographic"),
            ComboboxOption::new("epsg:3857", "Web Mercator").detail("Projected"),
            ComboboxOption::new("pinned-sep", "Disabled divider").disabled(true),
            ComboboxOption::new("epsg:5254", "TUREF / TM30").detail("Turkey"),
        ];
        let q = s.combo.search().text.as_str();
        // Domain-specific external filter: reverse order on "rev", match alias "merc" -> epsg:3857.
        let shown: Vec<ComboboxOption> = if q == "rev" {
            catalog.iter().rev().cloned().collect()
        } else if q == "merc" {
            vec![catalog[1].clone()]
        } else if q == "none" {
            Vec::new()
        } else {
            catalog.to_vec()
        };
        let current_label = s
            .chosen
            .as_deref()
            .and_then(|id| catalog.iter().find(|o| o.id == id))
            .map(|o| o.label.as_str());
        let mut layer = Vec::new();
        let trigger = Combobox::new("crs", &s.combo, &shown, |s: &mut App| &mut s.combo)
            .label("CRS")
            .placeholder("Select CRS")
            .current(s.chosen.as_deref())
            .current_label(current_label)
            .external_filter(true)
            .on_search_change(|s, q, _| s.queries.push(q.to_owned()))
            .on_choose(|s, id, _| s.chosen = Some(id.to_owned()))
            .build(&Kit::neutral(true), &mut layer);
        rune_kit::root(col().child(trigger), layer)
    }

    let mut state = App { chosen: Some("epsg:4326".into()), ..App::default() };
    state.combo.step(ComboboxEvent::Toggle { current: Some("epsg:4326") });
    let mut rt = Runtime::new(state, view, (420.0, 420.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Type "rev" — built-in filter would yield 0 hits, external filter returns all 4 reversed.
    key(&mut rt, Key::Text("rev".into()), Mods::default());
    assert_eq!(rt.state.queries, vec!["rev"]);
    let r_turkey = find(&rt, "crs-option-epsg:5254").expect("reversed first");
    let r_merc = find(&rt, "crs-option-epsg:3857").expect("reversed after disabled");
    let r_wgs = find(&rt, "crs-option-epsg:4326").expect("reversed last");
    assert!(r_turkey.rect[1] < r_merc.rect[1] && r_merc.rect[1] < r_wgs.rect[1]);

    // Down from epsg:5254 skips disabled pinned-sep and lands on epsg:3857.
    key(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.combo.active(), Some("epsg:3857"));

    // Filter out the selected option: current_label keeps the trigger showing "WGS 84".
    rt.update(|s, _| {
        s.combo.close();
        s.combo.step(ComboboxEvent::Toggle { current: s.chosen.as_deref() });
    });
    rt.frame(0.0);
    key(&mut rt, Key::Text("merc".into()), Mods::default());
    let tree = rt.accessibility_json();
    let trigger_json = find_a11y(&tree, "crs-value-trigger").expect("trigger in a11y");
    assert_eq!(trigger_json["value"].as_str(), Some("WGS 84"));
    assert!(find(&rt, "crs-option-epsg:3857").is_some());
    assert!(find(&rt, "crs-option-epsg:4326").is_none());

    // Enter selects the externally filtered item and closes.
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.chosen.as_deref(), Some("epsg:3857"));
    assert!(!rt.state.combo.is_open());

    // Re-opening via trigger press clears prior non-empty search and notifies on_search_change("").
    rt.settle_all();
    rt.frame(0.0);
    let trig = find(&rt, "crs-value-trigger").expect("trigger rect").rect;
    rt.pointer_down(trig[0] + 10.0, trig[1] + 10.0);
    rt.pointer_up(trig[0] + 10.0, trig[1] + 10.0);
    rt.frame(0.0);
    assert!(rt.state.combo.is_open());
    assert_eq!(rt.state.combo.search().text, "");
    assert_eq!(rt.state.queries.last().map(String::as_str), Some(""));
}

#[test]
fn custom_filter_predicate_supports_turkish_case_folding_and_raw_query() {
    #[derive(Default)]
    struct App {
        combo: ComboboxState,
        chosen: Option<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let options = [
            ComboboxOption::new("ist", "İstanbul"),
            ComboboxOption::new("isp", "Isparta"),
            ComboboxOption::new("ank", "Ankara"),
        ];
        let mut layer = Vec::new();
        let trigger = Combobox::new("city", &s.combo, &options, |s: &mut App| &mut s.combo)
            .filter(|opt, query| {
                let q = turkish_lower(query.trim());
                q.is_empty() || turkish_lower(&opt.label).contains(&q)
            })
            .on_choose(|s, id, _| s.chosen = Some(id.to_owned()))
            .build(&Kit::neutral(true), &mut layer);
        rune_kit::root(col().child(trigger), layer)
    }

    let mut state = App::default();
    state.combo.step(ComboboxEvent::Toggle { current: None });
    let mut rt = Runtime::new(state, view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Uppercase dotted 'İ' matches "İstanbul", not "Isparta".
    key(&mut rt, Key::Text("İS".into()), Mods::default());
    assert!(find(&rt, "city-option-ist").is_some());
    assert!(find(&rt, "city-option-isp").is_none());
    assert!(find(&rt, "city-option-ank").is_none());

    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.chosen.as_deref(), Some("ist"));

    // Dotless 'ı' matches "Isparta" ('I' -> 'ı'), not "İstanbul" ('İ' -> 'i').
    rt.update(|s, _| {
        s.combo.step(ComboboxEvent::Toggle { current: None });
    });
    rt.frame(0.0);
    key(&mut rt, Key::Text("ıs".into()), Mods::default());
    assert!(find(&rt, "city-option-isp").is_some());
    assert!(find(&rt, "city-option-ist").is_none());
}

#[test]
fn filter_with_ranks_pinned_items_and_ignores_invalid_or_duplicate_indices() {
    #[derive(Default)]
    struct App {
        combo: ComboboxState,
        chosen: Option<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let options = [
            ComboboxOption::new("a", "Alpha"),
            ComboboxOption::new("b", "Beta"),
            ComboboxOption::new("pin", "Pinned Default"),
        ];
        let mut layer = Vec::new();
        let trigger = Combobox::new("rank", &s.combo, &options, |s: &mut App| &mut s.combo)
            .filter_with(|opts, query| {
                // Intentionally emit duplicate index 2 and out-of-bounds index 99 to test clamping.
                let mut out = vec![2, 99, 2];
                for (i, o) in opts.iter().enumerate() {
                    if i != 2 && (query.is_empty() || o.label.to_lowercase().contains(&query.to_lowercase())) {
                        out.push(i);
                    }
                }
                out
            })
            .on_choose(|s, id, _| s.chosen = Some(id.to_owned()))
            .build(&Kit::neutral(true), &mut layer);
        rune_kit::root(col().child(trigger), layer)
    }

    let mut state = App::default();
    state.combo.step(ComboboxEvent::Toggle { current: None });
    let mut rt = Runtime::new(state, view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    key(&mut rt, Key::Text("bet".into()), Mods::default());
    let opt_count = rt.elements().iter().filter(|e| !e.exiting && e.role == "option").count();
    assert_eq!(opt_count, 2, "duplicate and out-of-bounds indices must be filtered out");
    let pin = find(&rt, "rank-option-pin").expect("pinned row");
    let beta = find(&rt, "rank-option-b").expect("beta row");
    assert!(pin.rect[1] < beta.rect[1], "pinned row stays above matched rows");

    key(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.combo.active(), Some("b"));
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.chosen.as_deref(), Some("b"));
}

#[test]
fn custom_row_renderers_are_lazy_virtualized_and_preserve_a11y_label() {
    struct App {
        combo: ComboboxState,
        chosen: Option<String>,
        rendered: Rc<Cell<usize>>,
        show_check: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let options: Vec<_> = (0..300)
            .map(|i| ComboboxOption::new(format!("lt-{i}"), format!("Dashed {i:03}")).detail("ISO"))
            .collect();
        let rendered = s.rendered.clone();
        let mut layer = Vec::new();
        let trigger = Combobox::new("lt", &s.combo, &options, |s: &mut App| &mut s.combo)
            .label("Line type")
            .current(s.chosen.as_deref())
            .show_check(s.show_check)
            .option_leading(|opt| Some(el().key(format!("lead-{}", opt.id)).size(16.0, 4.0)))
            .option_trailing(|opt, selected| {
                selected.then(|| text("ACTIVE").key(format!("tag-{}", opt.id)))
            })
            .render_option(move |opt, _selected| {
                rendered.set(rendered.get() + 1);
                row()
                    .key(format!("custom-{}", opt.id))
                    .gap(8.0)
                    .center_y()
                    .child(text(&opt.id).w(60.0))
                    .child(text(&opt.label).grow(1.0).truncate())
            })
            .build(&Kit::neutral(true), &mut layer);
        rune_kit::root(col().child(trigger), layer)
    }

    let rendered = Rc::new(Cell::new(0));
    let mut combo = ComboboxState::default();
    combo.step(ComboboxEvent::Toggle { current: None });
    let mut rt = Runtime::new(
        App { combo, chosen: Some("lt-0".into()), rendered: rendered.clone(), show_check: true },
        view,
        (420.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let count = rendered.get();
    assert!(count > 0 && count < 60, "only mounted virtual rows should render, got {count}");
    assert!(find(&rt, "lead-lt-0").is_some(), "leading preview renders");
    assert!(find(&rt, "custom-lt-0").is_some(), "custom row content renders");
    assert!(find(&rt, "tag-lt-0").is_some(), "trailing element renders for selected row");
    assert!(find(&rt, "tag-lt-1").is_none(), "trailing returns None for unselected row");

    // Accessible name stays option.label and custom body suppresses duplicate plain description.
    let tree = rt.accessibility_json();
    let opt0 = find_a11y(&tree, "lt-option-lt-0").expect("option 0 in a11y");
    assert_eq!(opt0["name"].as_str(), Some("Dashed 000"));
    assert!(find(&rt, "description").is_none(), "render_option replaces plain detail text");

    // Custom row width grows when show_check is disabled (reclaiming the check column).
    let with_check_w = find(&rt, "custom-lt-1").expect("row 1 with check").rect[2];
    rt.update(|s, _| s.show_check = false);
    rt.frame(0.0);
    let without_check_w = find(&rt, "custom-lt-1").expect("row 1 without check").rect[2];
    assert!(
        without_check_w > with_check_w + 10.0,
        "show_check(false) should give custom row more width: {with_check_w} -> {without_check_w}"
    );
}

#[test]
fn footer_slot_stays_pinned_below_scrolling_results_and_empty_state() {
    #[derive(Default)]
    struct App {
        combo: ComboboxState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let options: Vec<_> = (0..100)
            .map(|i| ComboboxOption::new(format!("id-{i}"), format!("Entry {i:03}")))
            .collect();
        let mut layer = Vec::new();
        let footer = row()
            .key("status-banner")
            .h(26.0)
            .px(8.0)
            .center_y()
            .child(text("Partial catalog loaded"));
        let trigger = Combobox::new("cat", &s.combo, &options, |s: &mut App| &mut s.combo)
            .max_height(2000.0)
            .footer(footer)
            .build(&Kit::neutral(true), &mut layer);
        rune_kit::root(col().pt(20.0).child(trigger), layer)
    }

    let mut combo = ComboboxState::default();
    combo.step(ComboboxEvent::Toggle { current: None });
    let mut rt = Runtime::new(App { combo }, view, (400.0, 260.0), Env::new(true, 1.0));
    rt.settle_all();
    rt.frame(0.0);

    let surface = find(&rt, "cat-content").expect("surface").rect;
    let viewport = find(&rt, "viewport").expect("viewport").rect;
    let divider = find(&rt, "footer-divider").expect("footer divider").rect;
    let footer = find(&rt, "status-banner").expect("footer banner").rect;

    assert!(surface[1] + surface[3] <= 260.0, "fits inside short window: {surface:?}");
    assert!(divider[1] >= viewport[1] + viewport[3], "divider sits below scrolling viewport");
    assert!(footer[1] >= divider[1] + divider[3] - 0.5, "footer sits below divider");
    assert!((footer[3] - 26.0).abs() < 0.5, "footer keeps its full height while list shrinks");
    assert!(footer[1] + footer[3] <= surface[1] + surface[3] + 0.5, "footer stays inside surface");

    // Empty state still displays the footer below the empty message.
    key(&mut rt, Key::Text("zzzz".into()), Mods::default());
    rt.frame(0.0);
    let empty = find(&rt, "empty").expect("empty").rect;
    let footer_empty = find(&rt, "status-banner").expect("footer on empty").rect;
    assert!(footer_empty[1] >= empty[1] + empty[3], "footer stays below empty state");
}

#[test]
fn decoupled_trigger_inside_memo_pairs_with_root_overlay() {
    struct App {
        combo: ComboboxState,
        chosen: Option<String>,
        disabled: bool,
        memo_builds: Rc<Cell<usize>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let options = [
            ComboboxOption::new("wgs84", "WGS 84"),
            ComboboxOption::new("nad83", "NAD 83"),
            ComboboxOption::new("etrs89", "ETRS 89"),
        ];
        let current_label = s
            .chosen
            .as_deref()
            .and_then(|id| options.iter().find(|o| o.id == id))
            .map(|o| o.label.as_str());
        let memo_key = (s.chosen.clone(), s.combo.is_open(), s.disabled);
        let builds = s.memo_builds.clone();
        let combo_snapshot = s.combo.clone();
        let chosen_id = s.chosen.clone();
        let chosen_label = current_label.map(str::to_owned);
        let disabled = s.disabled;
        let kit_for_memo = k.clone();

        let panel = rune::memo("crs-panel", memo_key, move || {
            builds.set(builds.get() + 1);
            let trigger = Combobox::new("crs", &combo_snapshot, &[], |s: &mut App| &mut s.combo)
                .label("CRS")
                .placeholder("Pick CRS")
                .current(chosen_id.as_deref())
                .current_label(chosen_label.as_deref())
                .disabled(disabled)
                .build_trigger(&kit_for_memo);
            col().pt(24.0).pl(16.0).child(trigger)
        });

        let mut layer = Vec::new();
        Combobox::new("crs", &s.combo, &options, |s: &mut App| &mut s.combo)
            .label("CRS")
            .current(s.chosen.as_deref())
            .disabled(s.disabled)
            .on_choose(|s, id, _| s.chosen = Some(id.to_owned()))
            .build_overlay(&k, &mut layer);

        rune_kit::root(panel, layer)
    }

    let memo_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        App { combo: ComboboxState::default(), chosen: Some("wgs84".into()), disabled: false, memo_builds: memo_builds.clone() },
        view,
        (420.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(memo_builds.get(), 1);
    assert!(find(&rt, "crs-content").is_none(), "closed overlay mounts nothing");

    // Click the memoized trigger to open the root-mounted overlay.
    let trig = find(&rt, "crs-value-trigger").expect("memoized trigger").rect;
    rt.pointer_down(trig[0] + 12.0, trig[1] + 12.0);
    rt.pointer_up(trig[0] + 12.0, trig[1] + 12.0);
    rt.frame(0.0);
    assert!(rt.state.combo.is_open() && rt.state.combo.search().focused);
    let open_builds = memo_builds.get();

    // Overlay anchors beneath the memoized trigger.
    let content = find(&rt, "crs-content").expect("root overlay").rect;
    assert!(content[1] >= trig[1] + trig[3] - 0.5, "overlay {content:?} below trigger {trig:?}");
    assert!((content[0] - trig[0]).abs() < 2.0, "overlay left aligns with trigger");

    // Typing filters the overlay without invalidating the memoized trigger subtree.
    key(&mut rt, Key::Text("etrs".into()), Mods::default());
    assert_eq!(memo_builds.get(), open_builds, "typing must not rebuild the memo panel");
    assert!(find(&rt, "crs-option-etrs89").is_some());
    assert!(find(&rt, "crs-option-wgs84").is_none());

    // Enter selects the option, closes the overlay, and returns focus to the memoized trigger.
    key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.chosen.as_deref(), Some("etrs89"));
    assert!(!rt.state.combo.is_open());
    let focused = rt.elements().into_iter().find(|e| e.focused).expect("focus returned");
    assert_eq!(focused.key.as_deref(), Some("crs-value-trigger"));

    // Disabled trigger ignores presses and disabled overlay mounts nothing even if state is open.
    rt.settle_all();
    rt.frame(0.0);
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    let trig = find(&rt, "crs-value-trigger").expect("disabled trigger").rect;
    rt.pointer_down(trig[0] + 12.0, trig[1] + 12.0);
    rt.pointer_up(trig[0] + 12.0, trig[1] + 12.0);
    rt.frame(0.0);
    assert!(!rt.state.combo.is_open(), "disabled trigger must not open combobox");
    rt.update(|s, _| {
        s.combo.step(ComboboxEvent::Toggle { current: None });
    });
    rt.frame(0.0);
    assert!(find(&rt, "crs-content").is_none(), "disabled overlay mounts nothing");
}

#[test]
fn combobox_option_struct_literal_remains_compatible() {
    let lit = ComboboxOption {
        id: "id".into(),
        label: "Label".into(),
        detail: "Detail".into(),
        disabled: false,
    };
    let fluent = ComboboxOption::new("id", "Label").detail("Detail").disabled(false);
    assert_eq!((&lit.id, &lit.label, &lit.detail, lit.disabled), (&fluent.id, &fluent.label, &fluent.detail, fluent.disabled));
}

fn find_a11y<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if node.get("key").and_then(|v| v.as_str()) == Some(key) {
        return Some(node);
    }
    node.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}
