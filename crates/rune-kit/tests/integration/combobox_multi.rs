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

#[test]
fn multi_select_chip_hit_slop_defaults_to_24pt_floor_and_supports_override() {
    use rune::{A11yAuditOptions, A11yAuditRule, el, row, text};

    struct App {
        combo: ComboboxState,
        selected: Vec<String>,
        chip_hit_slop: Option<f32>,
        read_only: bool,
        custom_with: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let options = [
            ComboboxOption::new("alpha", "Alpha"),
            ComboboxOption::new("beta", "Beta"),
        ];
        let mut layer = Vec::new();
        let mut cb = Combobox::new("tags", &s.combo, &options, |s: &mut App| &mut s.combo)
            .label("Tags")
            .width(280.0)
            .multiple(true)
            .read_only(s.read_only)
            .selected(&s.selected)
            .on_remove(|s: &mut App, id, _| s.selected.retain(|x| x != id));
        if let Some(slop) = s.chip_hit_slop {
            cb = cb.chip_hit_slop(slop);
        }
        if s.custom_with {
            cb = cb.render_chip_with(|st, remove| {
                row()
                    .h(18.0)
                    .center_y()
                    .hit_slop(6.0)
                    .child(text(st.label).a11y_hidden())
                    .child(remove.bind(el().size(16.0, 16.0).hit_slop(4.0)))
            });
        }
        rune_kit::root(col().padding(24.0).child(cb.build(&Kit::neutral(true), &mut layer)), layer)
    }

    fn small_target_keys(rt: &Runtime<App>, opts: &A11yAuditOptions) -> Vec<Option<String>> {
        rt.a11y_audit_with(opts)
            .into_iter()
            .filter(|i| i.rule == A11yAuditRule::SmallTarget)
            .map(|i| i.key)
            .collect()
    }

    let mut rt = Runtime::new(
        App {
            combo: ComboboxState::default(),
            selected: vec!["alpha".into(), "beta".into()],
            chip_hit_slop: None,
            read_only: false,
            custom_with: false,
        },
        view,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Default desktop chips and remove buttons keep compact drawn rects and pass 24 pt SmallTarget.
    let alpha_chip = find(&rt, &combobox_chip_key("tags", "alpha")).expect("alpha chip").rect;
    let alpha_rm = find(&rt, &combobox_chip_remove_key("tags", "alpha")).expect("alpha rm").rect;
    assert_eq!(alpha_chip[3], 20.0);
    assert_eq!((alpha_rm[2], alpha_rm[3]), (16.0, 16.0));
    let default_issues = small_target_keys(&rt, &A11yAuditOptions::all());
    assert!(default_issues.is_empty(), "unexpected default SmallTarget issues: {default_issues:?}");

    // Clicking 3 pt above the 16x16 remove button (inside its 4 pt floor slop, above the 20 pt chip)
    // hits the remove button rather than the parent chip/trigger.
    let (rx, ry) = (alpha_rm[0] + alpha_rm[2] * 0.5, alpha_rm[1] - 3.0);
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(0.0);
    assert_eq!(rt.state.selected, vec!["beta"]);
    assert!(!rt.state.combo.is_open());

    // chip_hit_slop(0.0) opts out of the default floor without changing layout.
    rt.update(|s, _| s.chip_hit_slop = Some(0.0));
    rt.settle_all();
    rt.frame(0.0);
    let beta_chip_zero = find(&rt, &combobox_chip_key("tags", "beta")).expect("beta chip").rect;
    let beta_rm_zero = find(&rt, &combobox_chip_remove_key("tags", "beta")).expect("beta rm").rect;
    assert_eq!(beta_chip_zero[3], 20.0);
    assert_eq!((beta_rm_zero[2], beta_rm_zero[3]), (16.0, 16.0));
    let zero_issues = small_target_keys(&rt, &A11yAuditOptions::all());
    assert!(
        zero_issues.contains(&Some(combobox_chip_key("tags", "beta"))),
        "expected SmallTarget on chip with 0.0 slop, got {zero_issues:?}"
    );
    assert!(
        zero_issues.contains(&Some(combobox_chip_remove_key("tags", "beta"))),
        "expected SmallTarget on remove button with 0.0 slop, got {zero_issues:?}"
    );
    rt.pointer_down(beta_rm_zero[0] + beta_rm_zero[2] * 0.5, beta_rm_zero[1] - 3.0);
    rt.pointer_up(beta_rm_zero[0] + beta_rm_zero[2] * 0.5, beta_rm_zero[1] - 3.0);
    rt.frame(0.0);
    assert_eq!(rt.state.selected, vec!["beta"]);

    // Close popover if the click above the chip hit the trigger, then test a larger override.
    if rt.state.combo.is_open() {
        press(&mut rt, Key::Escape, Mods::default());
        rt.settle_all();
        rt.frame(0.0);
    }
    rt.update(|s, _| s.chip_hit_slop = Some(8.0));
    rt.frame(0.0);
    let beta_chip_big = find(&rt, &combobox_chip_key("tags", "beta")).expect("beta chip").rect;
    let beta_rm_big = find(&rt, &combobox_chip_remove_key("tags", "beta")).expect("beta rm").rect;
    assert_eq!(beta_chip_big, beta_chip_zero);
    assert_eq!(beta_rm_big, beta_rm_zero);
    let big_issues = small_target_keys(&rt, &A11yAuditOptions::all().min_target_size(32.0));
    assert!(
        !big_issues.contains(&Some(combobox_chip_key("tags", "beta")))
            && !big_issues.contains(&Some(combobox_chip_remove_key("tags", "beta"))),
        "expected 8 pt slop to clear 32 pt floor, got {big_issues:?}"
    );
    rt.pointer_down(beta_rm_big[0] + beta_rm_big[2] * 0.5, beta_rm_big[1] - 6.0);
    rt.pointer_up(beta_rm_big[0] + beta_rm_big[2] * 0.5, beta_rm_big[1] - 6.0);
    rt.frame(0.0);
    assert!(rt.state.selected.is_empty());
    assert!(!rt.state.combo.is_open());

    // Read-only default chips also clear the 24 pt floor and copy when clicked in their top slop.
    rt.update(|s, _| {
        s.selected = vec!["alpha".into()];
        s.chip_hit_slop = None;
        s.read_only = true;
    });
    rt.settle_all();
    rt.frame(0.0);
    let ro_issues = small_target_keys(&rt, &A11yAuditOptions::all());
    assert!(ro_issues.is_empty(), "unexpected read-only SmallTarget issues: {ro_issues:?}");
    let ro_chip = find(&rt, &combobox_chip_key("tags", "alpha")).expect("ro chip").rect;
    rt.pointer_down(ro_chip[0] + ro_chip[2] * 0.5, ro_chip[1] - 1.5);
    rt.pointer_up(ro_chip[0] + ro_chip[2] * 0.5, ro_chip[1] - 1.5);
    rt.frame(0.0);
    assert_eq!(rt.take_copy_request().expect("slop click copies").content().text(), "Alpha");

    // render_chip_with keeps its own hit_slop when chip_hit_slop is unset (18 + 2*6 = 30 pt).
    rt.update(|s, _| {
        s.read_only = false;
        s.custom_with = true;
        s.chip_hit_slop = None;
    });
    rt.settle_all();
    rt.frame(0.0);
    let custom_issues = small_target_keys(&rt, &A11yAuditOptions::all().min_target_size(30.0));
    assert!(
        !custom_issues.contains(&Some(combobox_chip_key("tags", "alpha"))),
        "unset chip_hit_slop must not overwrite render_chip_with hit_slop: {custom_issues:?}"
    );
}
