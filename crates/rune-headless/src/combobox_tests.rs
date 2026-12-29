use rune::{Cx, El, Env, HasPopup, Ime, Key, KeyEvent, Mods, Runtime, col, row, text};
use rune::rune_json::Value;

use super::*;
use crate::root;

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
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

struct ComboApp {
    combo: ComboboxState,
    options: Vec<ComboboxOption>,
    current: Option<String>,
    current_label: Option<String>,
    search_label: Option<String>,
    disabled: bool,
    split: bool,
    external: bool,
    has_popup: Option<Option<HasPopup>>,
    controls: bool,
    chooses: Vec<String>,
    queries: Vec<String>,
}

impl Default for ComboApp {
    fn default() -> Self {
        Self {
            combo: ComboboxState::default(),
            options: vec![
                ComboboxOption::new("fast", "Fast").detail("Low latency"),
                ComboboxOption::new("retired", "Retired").detail("Legacy").disabled(true),
                ComboboxOption::new("smart", "Smart").detail("Deep reasoning"),
                ComboboxOption::new("mini", "Mini Fast").detail("Compact"),
            ],
            current: Some("fast".into()),
            current_label: None,
            search_label: None,
            disabled: false,
            split: false,
            external: false,
            has_popup: None,
            controls: true,
            chooses: Vec::new(),
            queries: Vec::new(),
        }
    }
}

fn make_combo(s: &ComboApp) -> Combobox<ComboApp> {
    let mut cb = Combobox::new("model", &s.combo, &s.options, |s: &mut ComboApp| &mut s.combo)
        .label("Model")
        .placeholder("Choose model")
        .current(s.current.as_deref())
        .current_label(s.current_label.as_deref())
        .external_filter(s.external)
        .disabled(s.disabled)
        .controls(s.controls)
        .page_size(2)
        .trigger(row().key("model-value-trigger").size(160.0, 28.0))
        .render_option(|st| row().size(160.0, 24.0).child(text(&st.option.label).a11y_hidden()))
        .empty_content(row().key("empty-row").size(160.0, 24.0).child(text("No matches")))
        .footer(row().key("combo-footer").size(160.0, 20.0).child(text("Footer")))
        .on_search_change(|s: &mut ComboApp, q, _| s.queries.push(q.to_owned()))
        .on_choose(|s: &mut ComboApp, id, _| {
            s.current = Some(id.to_owned());
            s.chooses.push(id.to_owned());
        });
    if let Some(hp) = s.has_popup {
        cb = cb.has_popup(hp);
    }
    if let Some(sl) = &s.search_label {
        cb = cb.search_label(sl);
    }
    cb
}

fn combo_view(s: &ComboApp, _: &mut Cx<ComboApp>) -> El {
    let mut layer = Vec::new();
    let trigger = if s.split {
        let t = make_combo(s).build_trigger();
        make_combo(s).build_overlay(&mut layer);
        t
    } else {
        make_combo(s).build(&mut layer)
    };
    root(col().w_full().h_full().child(trigger), layer)
}

#[test]
fn combobox_state_machine_transitions_and_active_index() {
    let mut state = ComboboxState::default();
    assert!(!state.is_open());
    assert_eq!(state.phase(), &ComboboxPhase::Closed);
    assert_eq!(state.active(), None);

    // Closed ignores Edited and Highlight.
    assert!(state.step(ComboboxEvent::Edited).into_iter().next().is_none());
    assert!(
        state
            .step(ComboboxEvent::Highlight { id: "a".into(), reveal: true })
            .into_iter()
            .next()
            .is_none()
    );
    assert!(!state.is_open());

    // Toggle open focuses search, clears old text, highlights current, and emits Reveal.
    state.search_mut().text = "stale".into();
    let fx: Vec<_> = state.step(ComboboxEvent::Toggle { current: Some("smart") }).into_iter().collect();
    assert!(state.is_open());
    assert!(state.search().focused);
    assert_eq!(state.search().text, "");
    assert_eq!(state.active(), Some("smart"));
    assert_eq!(fx, vec![ComboboxEffect::Reveal("smart".into())]);

    // Highlight with reveal: false updates active without effect; Edited drops highlight.
    assert!(
        state
            .step(ComboboxEvent::Highlight { id: "mini".into(), reveal: false })
            .into_iter()
            .next()
            .is_none()
    );
    assert_eq!(state.active(), Some("mini"));
    state.step(ComboboxEvent::Edited);
    assert_eq!(state.active(), None);

    // active_index skips disabled options and falls back to first enabled.
    let opts = vec![
        ComboboxOption::new("dis", "Disabled").disabled(true),
        ComboboxOption::new("ok1", "First"),
        ComboboxOption::new("ok2", "Second"),
    ];
    state.step(ComboboxEvent::Highlight { id: "dis".into(), reveal: false });
    assert_eq!(state.active_index(&opts, &[0, 1, 2]), Some(1));
    state.step(ComboboxEvent::Highlight { id: "ok2".into(), reveal: false });
    assert_eq!(state.active_index(&opts, &[0, 1, 2]), Some(2));
    assert_eq!(state.active_index(&opts, &[0]), None);

    // Close blurs search and enters Closed.
    state.close();
    assert!(!state.is_open());
    assert!(!state.search().focused);
    assert_eq!(state.active(), None);
}

#[test]
fn combobox_filter_scoring_external_predicate_and_deduplication() {
    let opts = vec![
        ComboboxOption::new("scattered", "F x a x s x t"),
        ComboboxOption::new("detail", "Alpha").detail("fast path"),
        ComboboxOption::new("exact", "Fast"),
        ComboboxOption::new("word", "Ultra Fast"),
    ];

    // Blank/whitespace query preserves slice order.
    assert_eq!(filter_combobox_options(&opts, "   "), vec![0, 1, 2, 3]);

    // Contiguous boundary match outranks scattered subsequence.
    let ranked = filter_combobox_options(&opts, "FAST");
    assert_eq!(ranked[0], 2, "exact 'Fast' ranks first");
    assert!(ranked.contains(&1), "detail text is searched");
    assert_eq!(*ranked.last().unwrap(), 0, "scattered subsequence ranks last");

    // External filter returns all indices in original order.
    assert_eq!(ComboboxFilter::External.apply(&opts, "nomatch"), vec![0, 1, 2, 3]);

    // Predicate filter preserves original order.
    let pred = ComboboxFilter::predicate(|o, q| o.label.contains(q));
    assert_eq!(pred.apply(&opts, "Fast"), vec![2, 3]);

    // Custom ranking drops duplicates and out-of-bounds indices.
    let custom = ComboboxFilter::custom(|_, _| vec![99, 3, 1, 3, 100, 0]);
    assert_eq!(custom.apply(&opts, "any"), vec![3, 1, 0]);

    assert_eq!(combobox_search_label("Model", Some("  ")), "Search Model");
    assert_eq!(combobox_search_label("Model", Some("Filter models")), "Filter models");
    assert_eq!(resolve_combobox_trigger_label(&opts, Some("exact"), None), Some("Fast"));
    assert_eq!(resolve_combobox_trigger_label(&opts, Some("missing"), Some("Custom")), Some("Custom"));
}

#[test]
fn combobox_wai_aria_attributes_and_split_trigger_overlay_parity() {
    let mut open_s = ComboApp::default();
    open_s.combo.step(ComboboxEvent::Toggle { current: Some("smart") });
    let mut split_s = ComboApp { split: true, ..ComboApp::default() };
    split_s.combo.step(ComboboxEvent::Toggle { current: Some("smart") });

    let mut rt_combined = Runtime::new(open_s, combo_view, (400.0, 320.0), Env::new(true, 1.0));
    let mut rt_split = Runtime::new(split_s, combo_view, (400.0, 320.0), Env::new(true, 1.0));
    rt_combined.frame(0.0);
    rt_split.frame(0.0);

    let c_tree = rt_combined.accessibility_json();
    let s_tree = rt_split.accessibility_json();
    assert_eq!(c_tree, s_tree, "split build_trigger + build_overlay must match build()");

    let trigger = find_a11y(&c_tree, "model-value-trigger").expect("trigger");
    assert_eq!(trigger["role"], "combo-box");
    assert_eq!(trigger["name"], "Model");
    assert_eq!(trigger["value"], "Fast");
    assert_eq!(trigger["hasPopup"], "dialog");
    assert_eq!(trigger["controls"], rune::rune_json::json!(["model-content"]));
    assert!(has_state(trigger, "expanded"));
    assert!(trigger.get("autoComplete").is_none());

    let dialog = find_a11y(&c_tree, "model-content").expect("dialog");
    assert_eq!(dialog["role"], "dialog");
    assert_eq!(dialog["name"], "Model");

    let search = find_a11y(&c_tree, "search").expect("search input");
    assert_eq!(search["role"], "text-input");
    assert_eq!(search["name"], "Search Model");
    assert_eq!(search["autoComplete"], "list");
    assert_eq!(search["controls"], rune::rune_json::json!(["model-listbox"]));
    assert_eq!(search["activeDescendant"], "model-option-smart");
    assert!(has_state(search, "focused"));

    let lb = find_a11y(&c_tree, "model-listbox").expect("listbox");
    assert_eq!(lb["role"], "list-box");
    assert_eq!(lb["setSize"], 4);

    let retired = find_a11y(&c_tree, "model-option-retired").expect("disabled row");
    assert!(has_state(retired, "disabled"));
    let smart = find_a11y(&c_tree, "model-option-smart").expect("active row");
    assert!(has_state(smart, "selected"));
    assert!(rt_combined.elements().iter().any(|e| e.key.as_deref() == Some("combo-footer")));

    // Explicit has_popup override remains intact (e.g. HasPopup::Listbox).
    rt_combined.update(|s, _| s.has_popup = Some(Some(HasPopup::Listbox)));
    rt_combined.frame(0.0);
    let o_tree = rt_combined.accessibility_json();
    let ot = find_a11y(&o_tree, "model-value-trigger").unwrap();
    assert_eq!(ot["hasPopup"], "listbox");

    // Optional has_popup(None) / controls(false) omits popup attrs on trigger (styled parity).
    rt_combined.update(|s, _| {
        s.has_popup = Some(None);
        s.controls = false;
    });
    rt_combined.frame(0.0);
    let p_tree = rt_combined.accessibility_json();
    let pt = find_a11y(&p_tree, "model-value-trigger").unwrap();
    assert!(pt.get("hasPopup").is_none());
    assert!(pt.get("controls").is_none());
}

#[test]
fn combobox_filtering_keyboard_navigation_ime_hover_and_dismiss() {
    let mut rt = Runtime::new(ComboApp::default(), combo_view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Click trigger to open on current ("fast").
    click_el(&mut rt, "model-value-trigger");
    assert!(rt.state.combo.is_open());
    assert!(rt.state.combo.search().focused);

    // Down skips disabled "retired" -> "smart"; Ctrl+N -> "mini"; Down wraps -> "fast"; Up wraps -> "mini".
    press(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.combo.active(), Some("smart"));
    press(&mut rt, Key::Text("n".into()), Mods { ctrl: true, ..Mods::default() });
    assert_eq!(rt.state.combo.active(), Some("mini"));
    press(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.combo.active(), Some("fast"));
    press(&mut rt, Key::Up, Mods::default());
    assert_eq!(rt.state.combo.active(), Some("mini"));

    // Home / End jump while query is empty.
    press(&mut rt, Key::Home, Mods::default());
    assert_eq!(rt.state.combo.active(), Some("fast"));
    press(&mut rt, Key::End, Mods::default());
    assert_eq!(rt.state.combo.active(), Some("mini"));

    // Typing clears explicit highlight, updates activeDescendant, and fires on_search_change.
    press(&mut rt, Key::Text("smart".into()), Mods::default());
    assert_eq!(rt.state.combo.active(), None);
    assert_eq!(rt.state.queries, ["smart"]);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "search").unwrap()["activeDescendant"], "model-option-smart");

    // IME preedit prevents Enter/Escape from choosing or dismissing.
    rt.ime(Ime::Preedit("x".into(), None, Vec::new()));
    rt.frame(0.0);
    press(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.combo.is_open(), "Enter during IME composition must not close");
    press(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.combo.is_open(), "Escape during IME composition must not close");
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.frame(0.0);

    // Enter chooses filtered match and closes.
    press(&mut rt, Key::Enter, Mods::default());
    assert!(!rt.state.combo.is_open());
    assert_eq!(rt.state.current.as_deref(), Some("smart"));
    assert_eq!(rt.state.chooses, ["smart"]);

    // Reopening clears prior non-empty query and notifies on_search_change("").
    click_el(&mut rt, "model-value-trigger");
    assert!(rt.state.combo.is_open());
    assert_eq!(rt.state.combo.search().text, "");
    assert_eq!(rt.state.queries, ["smart", ""]);

    // Hovering an enabled option moves highlight; clicking disabled option does nothing.
    let mini_rect = find_el(&rt, "model-option-mini").rect;
    rt.pointer_move(mini_rect[0] + 10.0, mini_rect[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.combo.active(), Some("mini"));

    click_el(&mut rt, "model-option-retired");
    assert!(rt.state.combo.is_open(), "disabled option press must be ignored");

    // Empty filter state renders empty_content and omits activeDescendant.
    press(&mut rt, Key::Text("zzzz".into()), Mods::default());
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("empty-row")));
    assert!(find_a11y(&rt.accessibility_json(), "search").unwrap().get("activeDescendant").is_none());

    // Escape dismisses without changing selection.
    press(&mut rt, Key::Escape, Mods::default());
    assert!(!rt.state.combo.is_open());
    assert_eq!(rt.state.current.as_deref(), Some("smart"));

    // Outside click dismisses.
    click_el(&mut rt, "model-value-trigger");
    assert!(rt.state.combo.is_open());
    rt.pointer_down(390.0, 310.0);
    rt.pointer_up(390.0, 310.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.combo.is_open());

    // Pointer click on enabled option chooses and closes.
    click_el(&mut rt, "model-value-trigger");
    click_el(&mut rt, "model-option-fast");
    assert!(!rt.state.combo.is_open());
    assert_eq!(rt.state.current.as_deref(), Some("fast"));

    // Disabled combobox ignores trigger clicks and suppresses overlay.
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    click_el(&mut rt, "model-value-trigger");
    assert!(!rt.state.combo.is_open());
}

#[test]
fn combobox_multi_select_helpers_resolve_keys_and_labels() {
    assert_eq!(combobox_chip_key("tags", "fast"), "tags-chip-fast");
    assert_eq!(combobox_chip_remove_key("tags", "fast"), "tags-chip-remove-fast");

    let opts = [
        ComboboxOption::new("fast", "Fast"),
        ComboboxOption::new("smart", "Smart"),
    ];
    let selected = vec!["fast".to_owned(), "missing".to_owned(), "smart".to_owned()];
    assert_eq!(
        resolve_combobox_selected_labels(&opts, &selected, None),
        vec![("fast", "Fast"), ("missing", "missing"), ("smart", "Smart")],
    );
    let explicit = vec!["".to_owned(), "External Label".to_owned()];
    assert_eq!(
        resolve_combobox_selected_labels(&opts, &selected, Some(&explicit)),
        vec![("fast", "Fast"), ("missing", "External Label"), ("smart", "Smart")],
    );
    assert_eq!(resolve_combobox_multi_trigger_value(&opts, &[], None, None), None);
    assert_eq!(
        resolve_combobox_multi_trigger_value(&opts, &selected, Some(&explicit), None).as_deref(),
        Some("Fast, External Label, Smart"),
    );
    assert_eq!(
        resolve_combobox_multi_trigger_value(&opts, &selected, None, Some("3 selected")).as_deref(),
        Some("3 selected"),
    );
}

#[test]
fn combobox_multi_select_stays_open_toggles_aria_chips_and_backspace() {
    struct MultiApp {
        combo: ComboboxState,
        options: Vec<ComboboxOption>,
        selected: Vec<String>,
        close_on_choose: Option<bool>,
        use_on_remove: bool,
        removed: Vec<String>,
    }

    fn toggle_id(selected: &mut Vec<String>, id: &str) {
        if let Some(pos) = selected.iter().position(|s| s == id) {
            selected.remove(pos);
        } else {
            selected.push(id.to_owned());
        }
    }

    fn view(s: &MultiApp, _: &mut Cx<MultiApp>) -> El {
        let mut layer = Vec::new();
        let mut cb = Combobox::new("tags", &s.combo, &s.options, |s: &mut MultiApp| &mut s.combo)
            .label("Tags")
            .placeholder("Select tags")
            .multiple(true)
            .selected(&s.selected)
            .render_option(|st| row().size(160.0, 24.0).child(text(&st.option.label).a11y_hidden()))
            .on_choose(|s: &mut MultiApp, id, _| toggle_id(&mut s.selected, id));
        if let Some(close) = s.close_on_choose {
            cb = cb.close_on_choose(close);
        }
        if s.use_on_remove {
            cb = cb.on_remove(|s: &mut MultiApp, id, _| {
                s.selected.retain(|x| x != id);
                s.removed.push(id.to_owned());
            });
        }
        let trigger = cb.build(&mut layer);
        root(col().w_full().h_full().child(trigger), layer)
    }

    let app = MultiApp {
        combo: ComboboxState::default(),
        options: vec![
            ComboboxOption::new("fast", "Fast"),
            ComboboxOption::new("retired", "Retired").disabled(true),
            ComboboxOption::new("smart", "Smart"),
            ComboboxOption::new("mini", "Mini Fast"),
        ],
        selected: Vec::new(),
        close_on_choose: None,
        use_on_remove: false,
        removed: Vec::new(),
    };

    let mut rt = Runtime::new(app, view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Open popover via trigger click.
    click_el(&mut rt, "tags-value-trigger");
    assert!(rt.state.combo.is_open());

    // Listbox is marked multiselectable and options expose unselected state initially.
    let tree = rt.accessibility_json();
    let lb = find_a11y(&tree, "tags-listbox").expect("listbox");
    assert!(has_state(lb, "multiselectable"), "listbox must be multiselectable: {lb}");
    assert!(has_state(find_a11y(&tree, "tags-option-fast").unwrap(), "unselected"));
    assert!(!has_state(find_a11y(&tree, "tags-option-fast").unwrap(), "selected"));

    // Type filter "fa", press Enter on "fast" -> stays open, keeps filter & highlight, selects "fast".
    press(&mut rt, Key::Text("fa".into()), Mods::default());
    press(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.combo.is_open(), "multi-select Enter must keep popover open");
    assert_eq!(rt.state.combo.search().text, "fa", "search filter must be preserved");
    assert_eq!(rt.state.selected, vec!["fast"]);

    // Move Down to "mini" and press Enter -> stays open, keeps filter & active highlight, selects both.
    press(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.combo.active(), Some("mini"));
    press(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.combo.is_open());
    assert_eq!(rt.state.combo.search().text, "fa");
    assert_eq!(rt.state.combo.active(), Some("mini"));
    assert_eq!(rt.state.selected, vec!["fast", "mini"]);

    // Verify ARIA selected states on both rows, chips in trigger, and trigger value.
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "tags-option-fast").unwrap(), "selected"));
    assert!(has_state(find_a11y(&tree, "tags-option-mini").unwrap(), "selected"));
    let trig = find_a11y(&tree, "tags-value-trigger").expect("trigger");
    assert_eq!(trig["value"], "Fast, Mini Fast");
    let remove_fast = find_a11y(&tree, "tags-chip-remove-fast").expect("remove fast button");
    assert_eq!(remove_fast["role"], "button");
    assert_eq!(remove_fast["name"], "Remove Fast");
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("tags-chip-fast")));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("tags-chip-mini")));

    // Pointer click on "fast" toggles it OFF while staying open, preserving filter and search focus.
    click_el(&mut rt, "tags-option-fast");
    assert!(rt.state.combo.is_open());
    assert!(rt.state.combo.search().focused);
    assert_eq!(rt.state.combo.search().text, "fa");
    assert_eq!(rt.state.selected, vec!["mini"]);
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "tags-option-fast").unwrap(), "unselected"));
    assert!(has_state(find_a11y(&tree, "tags-option-mini").unwrap(), "selected"));

    // Backspace deletes search characters first without removing chips.
    press(&mut rt, Key::Backspace, Mods::default());
    assert_eq!(rt.state.combo.search().text, "f");
    assert_eq!(rt.state.selected, vec!["mini"]);
    press(&mut rt, Key::Backspace, Mods::default());
    assert_eq!(rt.state.combo.search().text, "");
    assert_eq!(rt.state.selected, vec!["mini"]);

    // Backspace on empty search removes the last selected chip while keeping popover open.
    press(&mut rt, Key::Backspace, Mods::default());
    assert!(rt.state.combo.is_open());
    assert!(rt.state.selected.is_empty());

    // Select two items, enable explicit on_remove, close with Escape, and remove chip by button.
    rt.update(|s, _| {
        s.selected = vec!["fast".into(), "smart".into()];
        s.use_on_remove = true;
    });
    rt.frame(0.0);
    press(&mut rt, Key::Escape, Mods::default());
    rt.settle_all();
    rt.frame(0.0);
    assert!(!rt.state.combo.is_open());

    click_el(&mut rt, "tags-chip-remove-fast");
    assert!(!rt.state.combo.is_open(), "chip remove click must not toggle popover open");
    assert_eq!(rt.state.selected, vec!["smart"]);
    assert_eq!(rt.state.removed, vec!["fast"]);

    // Explicit close_on_choose(true) closes multi-select on Enter.
    rt.update(|s, _| s.close_on_choose = Some(true));
    rt.frame(0.0);
    click_el(&mut rt, "tags-value-trigger");
    assert!(rt.state.combo.is_open());
    press(&mut rt, Key::Enter, Mods::default());
    assert!(!rt.state.combo.is_open());
}

#[test]
fn combobox_active_index_and_hover_ignore_out_of_bounds_indices() {
    let opts = vec![
        ComboboxOption::new("dis", "Disabled").disabled(true),
        ComboboxOption::new("ok", "Enabled"),
    ];
    let mut state = ComboboxState::default();
    state.step(ComboboxEvent::Toggle { current: Some("ok") });

    assert_eq!(state.active_index(&opts, &[99, usize::MAX, 0, 1]), Some(1));
    assert_eq!(state.active_index(&opts, &[2, usize::MAX]), None);
    state.step(ComboboxEvent::Highlight { id: "missing".into(), reveal: false });
    assert_eq!(state.active_index(&opts, &[5, 0, 1]), Some(1));

    on_combobox_option_hover(&mut state, &opts, &[1, 99], 5);
    assert_eq!(state.active(), Some("missing"));
    on_combobox_option_hover(&mut state, &opts, &[1, 99], 1);
    assert_eq!(state.active(), Some("missing"));
    on_combobox_option_hover(&mut state, &opts, &[1, 99], 0);
    assert_eq!(state.active(), Some("ok"));
    on_combobox_option_hover(&mut state, &opts, &[0, 1], 0);
    assert_eq!(state.active(), Some("ok"));
}

#[test]
fn combobox_chains_caller_trigger_search_and_option_handlers() {
    struct App {
        combo: ComboboxState,
        options: Vec<ComboboxOption>,
        current: Option<String>,
        log: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let search = rune::text_input(s.combo.search(), rune::TextStyle::new(14.0, 400.0))
            .single_line()
            .key("search")
            .size(160.0, 24.0)
            .on_input_change_handler(rune::TxHandler::new(|a: &mut App, _| {
                a.log.push("caller-change");
            }))
            .on_input_key_handler(rune::KeyHandler::new(|a: &mut App, ev, _| {
                if ev.key == Key::Down {
                    a.log.push("caller-key");
                }
                false
            }));
        let cb = Combobox::new("cb", &s.combo, &s.options, |a: &mut App| &mut a.combo)
            .label("Model")
            .current(s.current.as_deref())
            .trigger(
                row()
                    .key("cb-value-trigger")
                    .size(160.0, 28.0)
                    .on_press(|a: &mut App| a.log.push("caller-trigger")),
            )
            .search_input(search)
            .render_option(|st| {
                row()
                    .size(160.0, 24.0)
                    .on_press(|a: &mut App| a.log.push("caller-option"))
                    .child(text(&st.option.label).a11y_hidden())
            })
            .on_search_change(|a: &mut App, _, _| a.log.push("builder-change"))
            .on_choose(|a: &mut App, id, _| {
                a.current = Some(id.to_owned());
                a.log.push("builder-choose");
            });
        root(col().w_full().h_full().child(cb.build(&mut layer)), layer)
    }

    let app = App {
        combo: ComboboxState::default(),
        options: vec![
            ComboboxOption::new("fast", "Fast"),
            ComboboxOption::new("smart", "Smart"),
            ComboboxOption::new("mini", "Mini"),
        ],
        current: Some("fast".into()),
        log: Vec::new(),
    };
    let mut rt = Runtime::new(app, view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    click_el(&mut rt, "cb-value-trigger");
    assert!(rt.state.combo.is_open());
    assert!(rt.state.combo.search().focused);
    assert_eq!(rt.state.log, ["caller-trigger"]);

    rt.state.log.clear();
    press(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.combo.active(), Some("smart"));
    assert_eq!(rt.state.log, ["caller-key"]);

    rt.state.log.clear();
    press(&mut rt, Key::Text("m".into()), Mods::default());
    assert_eq!(rt.state.log, ["caller-change", "builder-change"]);

    rt.state.log.clear();
    click_el(&mut rt, "cb-option-mini");
    assert_eq!(rt.state.current.as_deref(), Some("mini"));
    assert_eq!(rt.state.log, ["caller-option", "builder-choose"]);
}

#[test]
fn combobox_chains_caller_option_hover_with_active_highlight() {
    struct App {
        combo: ComboboxState,
        options: Vec<ComboboxOption>,
        log: Vec<(String, Option<String>)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let cb = Combobox::new("cb", &s.combo, &s.options, |a: &mut App| &mut a.combo)
            .label("Model")
            .current(Some("fast"))
            .trigger(row().key("cb-value-trigger").size(160.0, 28.0))
            .render_option(|st| {
                let id = st.option.id.clone();
                row()
                    .size(160.0, 24.0)
                    .on_hover(move |a: &mut App| {
                        a.log
                            .push((id.clone(), a.combo.active().map(str::to_owned)));
                    })
                    .child(text(&st.option.label).a11y_hidden())
            });
        root(col().w_full().h_full().child(cb.build(&mut layer)), layer)
    }

    let app = App {
        combo: ComboboxState::default(),
        options: vec![
            ComboboxOption::new("fast", "Fast"),
            ComboboxOption::new("smart", "Smart"),
            ComboboxOption::new("mini", "Mini"),
        ],
        log: Vec::new(),
    };
    let mut rt = Runtime::new(app, view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    click_el(&mut rt, "cb-value-trigger");
    assert!(rt.state.combo.is_open());
    assert_eq!(rt.state.combo.active(), Some("fast"));

    rt.state.log.clear();
    let mini_rect = find_el(&rt, "cb-option-mini").rect;
    rt.pointer_move(mini_rect[0] + 10.0, mini_rect[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [("mini".to_owned(), Some("fast".to_owned()))]);
    assert_eq!(rt.state.combo.active(), Some("mini"));
}
