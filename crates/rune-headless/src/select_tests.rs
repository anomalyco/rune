use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec, WheelEvent, col, row, text};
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

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn click_el<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find_el(rt, key).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

struct SelectApp {
    options: Vec<SelectOption>,
    details: Vec<Option<String>>,
    current: Option<String>,
    current_label: Option<String>,
    highlighted: Option<String>,
    open: bool,
    disabled: bool,
    step_closed: bool,
    split: bool,
    key_by_index: bool,
    emit_active_descendant: bool,
    has_popup: bool,
    match_by_id: bool,
    chooses: Vec<String>,
    toggles: usize,
    closes: usize,
}

impl Default for SelectApp {
    fn default() -> Self {
        Self {
            options: vec![
                SelectOption::new("apple", "Apple").detail("Crisp"),
                SelectOption::new("banana", "Banana").disabled(true),
                SelectOption::new("cherry", "Cherry").detail("Sweet"),
                SelectOption::new("plum", "Plum"),
            ],
            details: Vec::new(),
            current: Some("apple".into()),
            current_label: None,
            highlighted: None,
            open: false,
            disabled: false,
            step_closed: false,
            split: false,
            key_by_index: false,
            emit_active_descendant: true,
            has_popup: true,
            match_by_id: true,
            chooses: Vec::new(),
            toggles: 0,
            closes: 0,
        }
    }
}

fn make_select(s: &SelectApp) -> Select {
    let mut sel = Select::new("fruit")
        .label("Fruit")
        .placeholder("Pick fruit")
        .options(&s.options)
        .current(s.current.as_deref())
        .current_label(s.current_label.as_deref())
        .match_current_by_id(s.match_by_id)
        .highlighted(s.highlighted.as_deref())
        .open(s.open)
        .disabled(s.disabled)
        .step_closed(s.step_closed)
        .has_popup(s.has_popup)
        .key_options_by_index(s.key_by_index)
        .emit_active_descendant(s.emit_active_descendant)
        .trigger(row().size(140.0, 28.0))
        .render_option(|opt| row().size(140.0, 24.0).child(text(opt.label).a11y_hidden()))
        .on_toggle_tx(|s: &mut SelectApp, _tx| {
            s.open = !s.open;
            s.toggles += 1;
        })
        .on_close_tx(|s: &mut SelectApp, _tx| {
            s.open = false;
            s.closes += 1;
        })
        .on_choose(|s: &mut SelectApp, id, _| {
            s.current = Some(id.to_owned());
            s.chooses.push(id.to_owned());
            s.open = false;
        });
    if !s.details.is_empty() {
        let refs: Vec<Option<&str>> = s.details.iter().map(|d| d.as_deref()).collect();
        sel = sel.details(&refs);
    }
    sel
}

fn select_view(s: &SelectApp, _: &mut Cx<SelectApp>) -> El {
    let mut layer = Vec::new();
    let trigger = if s.split {
        let t = make_select(s).build_trigger();
        make_select(s).build_overlay(&mut layer);
        t
    } else {
        make_select(s).build(&mut layer)
    };
    root(col().w_full().h_full().child(trigger), layer)
}

#[test]
fn select_option_metadata_and_step_helper_skip_disabled() {
    let opt = SelectOption::new("pool-a", "Fast").group("  ").detail("  ").disabled(true);
    assert_eq!(opt.id(), "pool-a");
    assert_eq!(opt.label(), "Fast");
    assert_eq!(opt.group_label(), None);
    assert_eq!(opt.detail_text(), None);
    assert!(opt.is_disabled());

    let grouped = SelectOption::new("nvme", "NVMe").group("Fast").detail("Tier 0");
    assert_eq!(grouped.group_label(), Some("Fast"));
    assert_eq!(grouped.detail_text(), Some("Tier 0"));
    assert!(!grouped.is_disabled());

    let opts = vec![
        ("a".into(), true),
        ("b".into(), false),
        ("c".into(), true),
        ("d".into(), false),
        ("e".into(), true),
    ];
    assert_eq!(step_select_option(&opts, None, true), Some("b"));
    assert_eq!(step_select_option(&opts, None, false), Some("d"));
    assert_eq!(step_select_option(&opts, Some("b"), true), Some("d"));
    assert_eq!(step_select_option(&opts, Some("d"), true), None);
    assert_eq!(step_select_option(&opts, Some("d"), false), Some("b"));
    assert_eq!(step_select_option(&opts, Some("b"), false), None);
    assert_eq!(step_select_option(&opts, Some("missing"), true), Some("b"));

    let all_disabled = vec![("x".into(), true), ("y".into(), true)];
    assert_eq!(step_select_option(&all_disabled, None, true), None);
    assert_eq!(step_select_option(&[], None, false), None);
}

#[test]
fn select_exposes_wai_aria_roles_controls_active_descendant_and_split_parity() {
    let mut combined = Runtime::new(SelectApp::default(), select_view, (400.0, 300.0), Env::new(true, 1.0));
    combined.frame(0.0);

    let closed_tree = combined.accessibility_json();
    let trigger = find_a11y(&closed_tree, "fruit-trigger").expect("trigger");
    assert_eq!(trigger["role"], "combo-box");
    assert_eq!(trigger["name"], "Fruit");
    assert_eq!(trigger["value"], "Apple");
    assert_eq!(trigger["hasPopup"], "listbox");
    assert!(has_state(trigger, "collapsed"));
    assert!(find_a11y(&closed_tree, "fruit-content").is_none());

    // Open both combined and split instances and assert identical a11y JSON.
    let open_state = SelectApp {
        open: true,
        highlighted: Some("cherry".into()),
        details: vec![Some("Override crisp".into()), None, None, Some("Tart".into())],
        ..SelectApp::default()
    };
    let split_state = SelectApp {
        open: true,
        split: true,
        highlighted: Some("cherry".into()),
        details: vec![Some("Override crisp".into()), None, None, Some("Tart".into())],
        ..SelectApp::default()
    };
    let mut rt_combined = Runtime::new(open_state, select_view, (400.0, 300.0), Env::new(true, 1.0));
    let mut rt_split = Runtime::new(split_state, select_view, (400.0, 300.0), Env::new(true, 1.0));
    rt_combined.frame(0.0);
    rt_split.frame(0.0);

    let c_tree = rt_combined.accessibility_json();
    let s_tree = rt_split.accessibility_json();
    assert_eq!(c_tree, s_tree, "split build_trigger + build_overlay must match build()");

    let t = find_a11y(&c_tree, "fruit-trigger").expect("open trigger");
    assert!(has_state(t, "expanded"));
    assert_eq!(t["controls"], rune::rune_json::json!(["fruit-content"]));

    let lb = find_a11y(&c_tree, "fruit-content").expect("listbox");
    assert_eq!(lb["role"], "list-box");
    assert_eq!(lb["name"], "Fruit");
    assert_eq!(lb["activeDescendant"], "fruit-option-cherry");

    let apple = find_a11y(&c_tree, "fruit-option-apple").expect("apple");
    assert_eq!(apple["role"], "list-box-option");
    assert_eq!(apple["position"], 1);
    assert_eq!(apple["description"], "Override crisp");
    assert!(has_state(apple, "selected"));

    let banana = find_a11y(&c_tree, "fruit-option-banana").expect("banana");
    assert!(has_state(banana, "disabled"));
    assert_eq!(banana["position"], 2);

    let cherry = find_a11y(&c_tree, "fruit-option-cherry").expect("cherry");
    assert_eq!(cherry["description"], "Sweet");
    assert!(has_state(cherry, "unselected"));

    let plum = find_a11y(&c_tree, "fruit-option-plum").expect("plum");
    assert_eq!(plum["description"], "Tart");
}

#[test]
fn select_keyboard_navigation_skips_disabled_typeahead_escape_and_outside_dismiss() {
    let mut rt = Runtime::new(SelectApp::default(), select_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    press(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("fruit-trigger"));

    // Down opens on currently selected option ("apple").
    press(&mut rt, Key::Down, Mods::default());
    assert!(rt.state.open);
    assert_eq!(rt.state.toggles, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("fruit-option-apple"));

    // Down skips disabled "banana" and lands on "cherry".
    press(&mut rt, Key::Down, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("fruit-option-cherry"));

    // Tab stays trapped inside the modal listbox.
    press(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("fruit-option-cherry"));

    // Escape closes and returns focus to trigger without changing selection.
    press(&mut rt, Key::Escape, Mods::default());
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 1);
    assert_eq!(rt.state.current.as_deref(), Some("apple"));
    assert_eq!(focused_key(&rt).as_deref(), Some("fruit-trigger"));

    // Space opens; typeahead "p" jumps to "Plum"; Enter chooses and closes.
    press(&mut rt, Key::Text(" ".into()), Mods::default());
    assert!(rt.state.open);
    press(&mut rt, Key::Text("p".into()), Mods::default());
    press(&mut rt, Key::Enter, Mods::default());
    assert!(!rt.state.open);
    assert_eq!(rt.state.current.as_deref(), Some("plum"));
    assert_eq!(rt.state.chooses, ["plum"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("fruit-trigger"));

    // Clicking a disabled option does not choose or close; clicking outside dismisses.
    press(&mut rt, Key::Down, Mods::default());
    assert!(rt.state.open);
    click_el(&mut rt, "fruit-option-banana");
    assert!(rt.state.open, "clicking disabled option must not close or choose");
    assert_eq!(rt.state.current.as_deref(), Some("plum"));

    rt.pointer_down(390.0, 290.0);
    rt.pointer_up(390.0, 290.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open, "outside press dismisses open select");
    assert_eq!(rt.state.closes, 2);
}

#[test]
fn select_step_closed_current_label_disabled_and_compat_flags() {
    // step_closed skips disabled "banana", clamps at ends, and keeps Alt+Down opening.
    let mut rt = Runtime::new(
        SelectApp { step_closed: true, ..SelectApp::default() },
        select_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    press(&mut rt, Key::Tab, Mods::default());
    press(&mut rt, Key::Down, Mods::default());
    assert!(!rt.state.open);
    assert_eq!(rt.state.current.as_deref(), Some("cherry"));
    press(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.current.as_deref(), Some("plum"));
    press(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.chooses, ["cherry", "plum"], "clamped Down must not re-fire");
    press(&mut rt, Key::Up, Mods::default());
    press(&mut rt, Key::Up, Mods::default());
    assert_eq!(rt.state.current.as_deref(), Some("apple"));
    press(&mut rt, Key::Down, Mods { alt: true, ..Mods::default() });
    assert!(rt.state.open, "Alt+Down still opens step_closed select");

    // current_label override works for out-of-list values and empty option slices.
    let mut custom = Runtime::new(
        SelectApp {
            options: Vec::new(),
            current: Some("custom".into()),
            current_label: Some("1:750".into()),
            ..SelectApp::default()
        },
        select_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    custom.frame(0.0);
    let tree = custom.accessibility_json();
    assert_eq!(find_a11y(&tree, "fruit-trigger").unwrap()["value"], "1:750");

    // match_current_by_id(true) omits value when unmatched; false preserves raw current.
    let mut unmatched = Runtime::new(
        SelectApp { current: Some("missing".into()), match_by_id: true, ..SelectApp::default() },
        select_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    unmatched.frame(0.0);
    assert!(find_a11y(&unmatched.accessibility_json(), "fruit-trigger").unwrap().get("value").is_none());

    unmatched.update(|s, _| s.match_by_id = false);
    unmatched.frame(0.0);
    assert_eq!(find_a11y(&unmatched.accessibility_json(), "fruit-trigger").unwrap()["value"], "missing");

    // Disabled select suppresses overlay mount and trigger press.
    let mut dis = Runtime::new(
        SelectApp { disabled: true, open: true, ..SelectApp::default() },
        select_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    dis.frame(0.0);
    let dtree = dis.accessibility_json();
    assert!(has_state(find_a11y(&dtree, "fruit-trigger").unwrap(), "disabled"));
    assert!(find_a11y(&dtree, "fruit-content").is_none());
    click_el(&mut dis, "fruit-trigger");
    assert_eq!(dis.state.toggles, 0);

    // Index option keys + emit_active_descendant(false) + has_popup(false).
    let mut compat = Runtime::new(
        SelectApp {
            open: true,
            key_by_index: true,
            emit_active_descendant: false,
            has_popup: false,
            ..SelectApp::default()
        },
        select_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    compat.frame(0.0);
    let ctree = compat.accessibility_json();
    let t = find_a11y(&ctree, "fruit-trigger").unwrap();
    assert!(t.get("hasPopup").is_none());
    assert!(t.get("controls").is_none());
    let lb = find_a11y(&ctree, "fruit-content").unwrap();
    assert!(lb.get("activeDescendant").is_none());
    assert!(find_a11y(&ctree, "option0").is_some());
    assert!(find_a11y(&ctree, "option2").is_some());
}

#[test]
fn select_groups_emit_one_header_per_consecutive_group_and_flag_after_header() {
    use std::cell::RefCell;
    use std::rc::Rc;

    type Flags = Rc<RefCell<Vec<(usize, bool)>>>;
    fn group_view(flags: &Flags, _: &mut Cx<Flags>) -> El {
        flags.borrow_mut().clear();
        let rec = Rc::clone(flags);
        let mut layer = Vec::new();
        let opts = [
            SelectOption::new("a", "Alpha").group("First"),
            SelectOption::new("b", "Beta").group("First"),
            SelectOption::new("c", "Gamma").group("   "),
            SelectOption::new("d", "Delta").group("Second"),
        ];
        let t = Select::new("g")
            .options(opts)
            .open(true)
            .trigger(row().size(120.0, 24.0))
            .render_option(move |st| {
                rec.borrow_mut().push((st.index, st.after_group_header));
                row().size(120.0, 22.0)
            })
            .build(&mut layer);
        root(col().w_full().h_full().child(t), layer)
    }
    let flags: Flags = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(Rc::clone(&flags), group_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let keys: Vec<_> = rt.elements().into_iter().filter_map(|e| e.key).collect();
    assert!(keys.iter().any(|k| k == "group0"));
    assert!(!keys.iter().any(|k| k == "group1"));
    assert!(!keys.iter().any(|k| k == "group2"));
    assert!(keys.iter().any(|k| k == "group3"));
    assert_eq!(*flags.borrow(), vec![(0, true), (1, false), (2, false), (3, true)]);
}

#[test]
fn select_state_machine_transitions() {
    let mut s = SelectState::default();
    assert_eq!(s, SelectState::new());
    assert!(!s.is_open());
    assert_eq!(s.phase(), SelectPhase::Closed);

    s.close();
    assert!(!s.is_open());
    s.open();
    assert!(s.is_open());
    assert_eq!(s.phase(), SelectPhase::Open);
    s.open();
    assert!(s.is_open());

    s.toggle();
    assert!(!s.is_open());
    s.toggle();
    assert!(s.is_open());

    s.step(SelectEvent::Close);
    assert_eq!(s.phase(), SelectPhase::Closed);
    s.step(SelectEvent::Open);
    assert_eq!(s.phase(), SelectPhase::Open);
    s.step(SelectEvent::Toggle);
    assert_eq!(s.phase(), SelectPhase::Closed);

    assert!(SelectState::with_open(true).is_open());
    assert!(!SelectState::with_open(false).is_open());
}

#[test]
fn select_open_state_lifecycle_and_a11y_parity() {
    #[derive(Default)]
    struct App {
        picker: SelectState,
        current: Option<String>,
        open_during_choose: Vec<bool>,
        reopen_on_choose: bool,
        with_choose: bool,
        split: bool,
        wheel_dismiss: bool,
    }

    fn make(s: &App) -> Select {
        let opts = [
            SelectOption::new("apple", "Apple").detail("Crisp"),
            SelectOption::new("banana", "Banana").disabled(true),
            SelectOption::new("cherry", "Cherry").detail("Sweet"),
        ];
        let mut sel = Select::new("fruit")
            .label("Fruit")
            .options(&opts)
            .current(s.current.as_deref())
            .open_state(&s.picker, |a: &mut App| &mut a.picker)
            .modal_wheel_outside(s.wheel_dismiss)
            .trigger(row().size(140.0, 28.0))
            .render_option(|opt| row().size(140.0, 24.0).child(text(opt.label).a11y_hidden()));
        if s.with_choose {
            sel = sel.on_choose(|a: &mut App, id, _| {
                a.open_during_choose.push(a.picker.is_open());
                a.current = Some(id.to_owned());
                if a.reopen_on_choose {
                    a.picker.open();
                }
            });
        }
        sel
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let trigger = if s.split {
            let t = make(s).build_trigger();
            make(s).build_overlay(&mut layer);
            t
        } else {
            make(s).build(&mut layer)
        };
        root(col().w_full().h_full().child(trigger), layer)
    }

    let mut rt = Runtime::new(
        App { current: Some("apple".into()), with_choose: true, ..App::default() },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.state.picker.is_open());

    // Click trigger to open; compare a11y JSON byte-for-byte with manual `.open(true)`.
    click_el(&mut rt, "fruit-trigger");
    assert!(rt.state.picker.is_open());

    let mut manual = Runtime::new(
        (),
        |_, _: &mut Cx<()>| {
            let opts = [
                SelectOption::new("apple", "Apple").detail("Crisp"),
                SelectOption::new("banana", "Banana").disabled(true),
                SelectOption::new("cherry", "Cherry").detail("Sweet"),
            ];
            let mut layer = Vec::new();
            let t = Select::new("fruit")
                .label("Fruit")
                .options(&opts)
                .current(Some("apple"))
                .open(true)
                .trigger(row().size(140.0, 28.0))
                .render_option(|opt| row().size(140.0, 24.0).child(text(opt.label).a11y_hidden()))
                .on_toggle(|_: &mut ()| {})
                .on_close(|_: &mut ()| {})
                .on_choose(|_: &mut (), _, _| {})
                .build(&mut layer);
            root(col().w_full().h_full().child(t), layer)
        },
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    manual.frame(0.0);
    assert_eq!(rt.accessibility_json(), manual.accessibility_json());

    // Clicking disabled option neither closes nor calls on_choose.
    click_el(&mut rt, "fruit-option-banana");
    assert!(rt.state.picker.is_open());
    assert_eq!(rt.state.current.as_deref(), Some("apple"));

    // Escape closes and returns focus to trigger.
    press(&mut rt, Key::Escape, Mods::default());
    assert!(!rt.state.picker.is_open());
    assert_eq!(rt.state.current.as_deref(), Some("apple"));
    assert_eq!(focused_key(&rt).as_deref(), Some("fruit-trigger"));

    // Down opens, skips disabled "banana", Enter closes BEFORE invoking on_choose.
    press(&mut rt, Key::Down, Mods::default());
    assert!(rt.state.picker.is_open());
    press(&mut rt, Key::Down, Mods::default());
    press(&mut rt, Key::Enter, Mods::default());
    assert!(!rt.state.picker.is_open());
    assert_eq!(rt.state.current.as_deref(), Some("cherry"));
    assert_eq!(rt.state.open_during_choose, vec![false]);
    assert_eq!(focused_key(&rt).as_deref(), Some("fruit-trigger"));

    // Reopening inside on_choose is preserved because close() ran first.
    rt.update(|s, _| {
        s.reopen_on_choose = true;
        s.picker.open();
    });
    rt.frame(0.0);
    click_el(&mut rt, "fruit-option-apple");
    assert!(rt.state.picker.is_open());
    assert_eq!(rt.state.current.as_deref(), Some("apple"));

    // Outside pointer press dismisses.
    rt.pointer_down(390.0, 290.0);
    rt.pointer_up(390.0, 290.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.picker.is_open());

    // Without on_choose, picking an enabled option still closes SelectState.
    rt.update(|s, _| {
        s.with_choose = false;
        s.reopen_on_choose = false;
        s.picker.open();
    });
    rt.frame(0.0);
    click_el(&mut rt, "fruit-option-cherry");
    assert!(!rt.state.picker.is_open());

    // Split build_trigger + build_overlay with modal_wheel_outside works without on_close.
    rt.update(|s, _| {
        s.split = true;
        s.wheel_dismiss = true;
    });
    rt.frame(0.0);
    click_el(&mut rt, "fruit-trigger");
    assert!(rt.state.picker.is_open());
    rt.wheel_event(rune::WheelEvent::new(0.0, -24.0).at(390.0, 290.0));
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.picker.is_open());
}

#[test]
fn select_open_state_observers_order_erased_lens_step_closed_and_precedence() {
    #[derive(Default)]
    struct App {
        picker: SelectState,
        current: Option<String>,
        mode: u8,
        log: Vec<&'static str>,
        step_closed: bool,
        disabled: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let opts = [
            SelectOption::new("a", "Alpha"),
            SelectOption::new("b", "Beta"),
        ];
        let mut sel = Select::new("sel")
            .options(&opts)
            .current(s.current.as_deref())
            .step_closed(s.step_closed)
            .disabled(s.disabled)
            .trigger(row().size(120.0, 24.0))
            .render_option(|opt| row().size(120.0, 22.0).child(text(opt.label).a11y_hidden()))
            .on_choose(|a: &mut App, id, _| {
                a.current = Some(id.to_owned());
                a.log.push(if a.picker.is_open() { "choose-open" } else { "choose-closed" });
            });
        sel = match s.mode {
            // Observers registered BEFORE open_state.
            0 => sel
                .on_toggle(|a: &mut App| {
                    a.log.push(if a.picker.is_open() { "tog-open" } else { "tog-closed" });
                })
                .on_close(|a: &mut App| {
                    a.log.push(if a.picker.is_open() { "cls-open" } else { "cls-closed" });
                })
                .open_state(&s.picker, |a: &mut App| &mut a.picker),
            // Observers registered AFTER open_state.
            1 => sel
                .open_state(&s.picker, |a: &mut App| &mut a.picker)
                .on_toggle_tx(|a: &mut App, _| {
                    a.log.push(if a.picker.is_open() { "tog-open" } else { "tog-closed" });
                })
                .on_close_tx(|a: &mut App, _| {
                    a.log.push(if a.picker.is_open() { "cls-open" } else { "cls-closed" });
                }),
            // Pre-erased Lens<SelectState>.
            2 => {
                let lens: crate::Lens<SelectState> =
                    Rc::new(crate::pin_lens(|sa| &mut sa.downcast::<App>().picker));
                sel.open(true).open_state_lens(&s.picker, lens)
            }
            // `.open(false)` after `.open_state(...)` clears lens (last call wins).
            _ => sel.open_state(&s.picker, |a: &mut App| &mut a.picker).open(false),
        };
        let mut layer = Vec::new();
        let t = sel.build(&mut layer);
        root(col().w_full().h_full().child(t), layer)
    }

    for mode in [0u8, 1] {
        let mut rt = Runtime::new(App { mode, ..App::default() }, view, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        click_el(&mut rt, "sel-trigger");
        assert!(rt.state.picker.is_open(), "mode {mode}");
        press(&mut rt, Key::Escape, Mods::default());
        assert!(!rt.state.picker.is_open(), "mode {mode}");
        assert_eq!(rt.state.log, vec!["tog-open", "cls-closed"], "mode {mode}");
    }

    // Mode 2: pre-erased lens + `.open(true).open_state_lens(&closed, lens)` starts closed.
    let mut rt = Runtime::new(
        App { mode: 2, current: Some("a".into()), step_closed: true, ..App::default() },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(find_a11y(&rt.accessibility_json(), "sel-content").is_none());
    press(&mut rt, Key::Tab, Mods::default());
    press(&mut rt, Key::Down, Mods::default());
    assert!(!rt.state.picker.is_open());
    assert_eq!(rt.state.current.as_deref(), Some("b"));
    press(&mut rt, Key::Down, Mods { alt: true, ..Mods::default() });
    assert!(rt.state.picker.is_open());
    click_el(&mut rt, "sel-option-a");
    assert!(!rt.state.picker.is_open());
    assert_eq!(rt.state.current.as_deref(), Some("a"));

    // Disabled open SelectState omits overlay and ignores click.
    rt.update(|s, _| {
        s.disabled = true;
        s.picker.open();
    });
    rt.frame(0.0);
    assert!(find_a11y(&rt.accessibility_json(), "sel-content").is_none());
    click_el(&mut rt, "sel-trigger");
    assert!(rt.state.picker.is_open());

    // Mode 3: `.open(false)` after `.open_state(...)` clears state lens.
    rt.update(|s, _| {
        s.disabled = false;
        s.mode = 3;
        s.picker.open();
    });
    rt.frame(0.0);
    assert!(find_a11y(&rt.accessibility_json(), "sel-content").is_none());
    click_el(&mut rt, "sel-trigger");
    assert!(rt.state.picker.is_open(), "manual .open(false) must not toggle SelectState");
}

#[test]
fn select_boundary_confines_overlay_and_survives_placement_and_gap() {
    #[derive(Clone, Copy)]
    struct Spec {
        boundary: Option<&'static str>,
        placement_after: bool,
        gap_after: Option<f32>,
        clear_after: bool,
        split: bool,
    }

    fn view(s: &Spec, _: &mut Cx<Spec>) -> El {
        let opts = [
            SelectOption::new("a", "Alpha"),
            SelectOption::new("b", "Beta"),
            SelectOption::new("c", "Gamma"),
            SelectOption::new("d", "Delta"),
        ];
        let mut sel = Select::new("sel")
            .options(&opts)
            .open(true)
            .trigger(row().size(100.0, 24.0))
            .render_option(|opt| row().size(100.0, 24.0).child(text(opt.label).a11y_hidden()));
        if !s.placement_after {
            sel = sel.placement(Placement::BottomStart);
        }
        if let Some(b) = s.boundary {
            sel = sel.boundary(b);
        }
        if s.placement_after {
            sel = sel.placement(Placement::BottomStart);
        }
        if let Some(g) = s.gap_after {
            sel = sel.gap(g);
        }
        if s.clear_after {
            sel = sel.boundary("");
        }
        let mut layer = Vec::new();
        let trigger = if s.split {
            let t = Select::new("sel")
                .options(&opts)
                .open(true)
                .trigger(row().size(100.0, 24.0))
                .build_trigger();
            sel.build_overlay(&mut layer);
            t
        } else {
            sel.build(&mut layer)
        };
        let pane = col().key("pane").w_full().h(180.0).pt(120.0).pl(20.0).child(trigger);
        root(col().w_full().h_full().child(pane), layer)
    }

    let rect_of = |spec: Spec| {
        let mut rt = Runtime::new(spec, view, (300.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        find_el(&rt, "sel-content").rect
    };

    let base = Spec { boundary: None, placement_after: false, gap_after: None, clear_after: false, split: false };
    let unbounded = rect_of(base);
    assert!(unbounded[1] + unbounded[3] > 180.5, "unbounded overlay extends below 180pt pane: {unbounded:?}");

    let bounded = rect_of(Spec { boundary: Some("pane"), ..base });
    assert!(bounded[1] >= -0.5 && bounded[1] + bounded[3] <= 180.5, "bounded overlay stays in pane: {bounded:?}");
    assert!(bounded[1] < 120.0, "bounded overlay flips above trigger: {bounded:?}");

    let after_placement = rect_of(Spec { boundary: Some("pane"), placement_after: true, ..base });
    assert_eq!(after_placement, bounded, ".placement() must preserve .boundary()");

    let after_gap = rect_of(Spec { boundary: Some("pane"), placement_after: true, gap_after: Some(8.0), ..base });
    assert!(after_gap[1] >= -0.5 && after_gap[1] + after_gap[3] <= 180.5, ".gap() must preserve .boundary(): {after_gap:?}");
    assert!(((bounded[1] - after_gap[1]) - 4.0).abs() < 0.5, ".gap(8) shifts flipped surface 4pt further up: {after_gap:?} vs {bounded:?}");

    let split_bounded = rect_of(Spec { boundary: Some("pane"), split: true, ..base });
    assert_eq!(split_bounded, bounded, "split build_overlay must match build boundary");

    let cleared = rect_of(Spec { boundary: Some("pane"), clear_after: true, ..base });
    assert_eq!(cleared, unbounded, "empty boundary clears prior boundary");
}

#[test]
fn select_open_scrolls_active_option_into_view_within_listbox_scope() {
    struct App {
        options: Vec<SelectOption>,
        current: Option<String>,
        highlighted: Option<String>,
        open: bool,
        key_by_index: bool,
        emit_active_descendant: bool,
        split: bool,
        tick: usize,
    }
    fn make(s: &App) -> Select {
        Select::new("sel")
            .label("Items")
            .options(&s.options)
            .current(s.current.as_deref())
            .highlighted(s.highlighted.as_deref())
            .open(s.open)
            .key_options_by_index(s.key_by_index)
            .emit_active_descendant(s.emit_active_descendant)
            .trigger(row().size(140.0, 28.0).child(text(format!("t{}", s.tick)).a11y_hidden()))
            .surface(col().w(160.0).max_h(120.0).min_h(0.0).shrink())
            .wrap_rows(|rows| col().key("vp").w_full().shrink().min_h(0.0).scroll(ScrollSpec::default()).child(rows))
            .render_option(|opt| row().w_full().h(24.0).child(text(opt.label).a11y_hidden()))
            .on_toggle(|a: &mut App| a.open = !a.open)
            .on_close(|a: &mut App| a.open = false)
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let trigger = if s.split {
            let t = make(s).build_trigger();
            make(s).build_overlay(&mut layer);
            t
        } else {
            make(s).build(&mut layer)
        };
        let outer = col().key("outer-scroll").size(140.0, 120.0).scroll(ScrollSpec::default()).child(
            col().w_full().children((0..30).map(|i| {
                row().key(format!("option{i}")).w_full().h(24.0).child(text(format!("Outer {i}")).a11y_hidden())
            })),
        );
        root(row().w_full().h_full().gap(16.0).padding(12.0).child(outer).child(trigger), layer)
    }
    let find_in = |rt: &Runtime<App>, scope: &str, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && e.path.contains(scope) && !e.exiting)
            .unwrap_or_else(|| panic!("missing element {key:?} in scope {scope:?}"))
    };

    let options: Vec<SelectOption> = (0..30).map(|i| SelectOption::new(format!("o{i}"), format!("Option {i}"))).collect();
    let mut rt = Runtime::new(
        App {
            options, current: Some("o27".into()), highlighted: None,
            open: false, key_by_index: false, emit_active_descendant: true, split: false, tick: 0,
        },
        view,
        (420.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Opening reveals current off-screen option without scrolling outer viewport.
    click_el(&mut rt, "sel-trigger");
    rt.settle_all();
    rt.frame(0.0);
    let o27 = find_in(&rt, "/sel-content/", "sel-option-o27");
    assert!(o27.visible[3] > 0.0 && o27.scrolled[1] > 0.0, "o27 must scroll into view on open: {o27:?}");
    assert_eq!(find_in(&rt, "/outer-scroll/", "option27").scrolled[1], 0.0, "outer viewport must stay unscrolled");

    // User wheel scroll is preserved across unrelated re-renders while open.
    let lb = find_el(&rt, "sel-content").rect;
    rt.wheel_event(WheelEvent::new(0.0, 1200.0).at(lb[0] + lb[2] * 0.5, lb[1] + lb[3] * 0.5).precise(true));
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(0.0);
    let after_wheel = find_in(&rt, "/sel-content/", "sel-option-o0");
    assert!(after_wheel.visible[3] > 0.0 && after_wheel.scrolled[1] == 0.0, "wheel scroll brings o0 into view");
    rt.update(|a, _| a.tick += 1);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(0.0);
    let after_rerender = find_in(&rt, "/sel-content/", "sel-option-o0");
    assert!(after_rerender.visible[3] > 0.0 && after_rerender.scrolled[1] == 0.0, "re-render must not reset wheel scroll");

    // Closing and reopening with `highlighted` reveals highlighted over `current`.
    press(&mut rt, Key::Escape, Mods::default());
    assert!(!rt.state.open);
    rt.update(|a, _| { a.current = Some("o2".into()); a.highlighted = Some("o25".into()); a.open = true; });
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(find_in(&rt, "/sel-content/", "sel-option-o25").visible[3] > 0.0, "highlighted o25 must be revealed");

    // key_options_by_index(true) + emit_active_descendant(false) + split build scopes to listbox.
    rt.update(|a, _| a.open = false);
    rt.frame(1.0 / 60.0);
    rt.update(|a, _| {
        a.current = Some("o27".into()); a.highlighted = None;
        a.key_by_index = true; a.emit_active_descendant = false; a.split = true; a.open = true;
    });
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(0.0);
    let idx27 = find_in(&rt, "/sel-content/", "option27");
    assert!(idx27.visible[3] > 0.0 && idx27.scrolled[1] > 0.0, "split index-keyed option27 must scroll into view");
    assert_eq!(find_in(&rt, "/outer-scroll/", "option27").scrolled[1], 0.0, "outer option27 must stay unscrolled");
}

#[test]
fn select_disabled_with_open_state_reports_collapsed_in_both_builder_orders() {
    struct App { picker: SelectState, disabled: bool, mode: u8, split: bool }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let opts = [SelectOption::new("a", "Alpha"), SelectOption::new("b", "Beta")];
        let build_sel = || {
            let base = Select::new("sel")
                .label("Choice")
                .options(&opts)
                .current(Some("a"))
                .trigger(row().size(120.0, 24.0))
                .render_option(|opt| row().size(120.0, 22.0).child(text(opt.label).a11y_hidden()));
            match s.mode {
                0 => base.open(true).disabled(s.disabled),
                1 => base.disabled(s.disabled).open(true),
                2 => base.open_state(&s.picker, |a: &mut App| &mut a.picker).disabled(s.disabled),
                _ => base.disabled(s.disabled).open_state(&s.picker, |a: &mut App| &mut a.picker),
            }
        };
        let mut layer = Vec::new();
        let trigger = if s.split {
            let t = build_sel().build_trigger();
            build_sel().build_overlay(&mut layer);
            t
        } else {
            build_sel().build(&mut layer)
        };
        root(col().w_full().h_full().child(trigger), layer)
    }

    for split in [false, true] {
        for mode in 0..4u8 {
            let mut rt = Runtime::new(
                App { picker: SelectState::with_open(true), disabled: true, mode, split },
                view,
                (320.0, 240.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            let tree = rt.accessibility_json();
            let trig = find_a11y(&tree, "sel-trigger").expect("trigger");
            assert!(has_state(trig, "disabled") && has_state(trig, "collapsed") && !has_state(trig, "expanded"), "mode={mode} split={split}: {trig}");
            assert_eq!(find_el(&rt, "sel-trigger").expanded, Some(false));
            assert!(find_a11y(&tree, "sel-content").is_none(), "no overlay while disabled");

            rt.update(|a, _| a.disabled = false);
            rt.frame(0.0);
            let tree = rt.accessibility_json();
            let trig = find_a11y(&tree, "sel-trigger").expect("re-enabled trigger");
            assert!(has_state(trig, "expanded") && !has_state(trig, "collapsed"), "mode={mode} split={split}: re-expands");
            assert!(find_a11y(&tree, "sel-content").is_some(), "overlay mounts when re-enabled");
        }
    }
}
