use rune::{Cx, El, Env, HasPopup, Ime, Key, KeyEvent, Mods, Runtime, col, row, text};
use serde_json::Value;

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
    has_popup: Option<HasPopup>,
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
            has_popup: Some(HasPopup::Listbox),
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
        .has_popup(s.has_popup)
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
    assert_eq!(trigger["hasPopup"], "listbox");
    assert_eq!(trigger["controls"], serde_json::json!(["model-content"]));
    assert!(has_state(trigger, "expanded"));
    assert!(trigger.get("autoComplete").is_none());

    let dialog = find_a11y(&c_tree, "model-content").expect("dialog");
    assert_eq!(dialog["role"], "dialog");
    assert_eq!(dialog["name"], "Model");

    let search = find_a11y(&c_tree, "search").expect("search input");
    assert_eq!(search["role"], "text-input");
    assert_eq!(search["name"], "Search Model");
    assert_eq!(search["autoComplete"], "list");
    assert_eq!(search["controls"], serde_json::json!(["model-listbox"]));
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

    // Optional has_popup(None) / controls(false) omits popup attrs on trigger (styled parity).
    rt_combined.update(|s, _| {
        s.has_popup = None;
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
