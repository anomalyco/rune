use rune::{
    A11yAuditOptions, A11yAuditRule, Cx, El, Env, Key, KeyEvent, Mods, Orientation, Runtime, col,
    el, row, text,
};

use super::{TabActivation, TabItem, Tabs};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"]
        .as_array()?
        .iter()
        .find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"]
        .as_array()
        .is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused)
        .and_then(|e| e.key)
}

#[test]
fn headless_tabs_vertical_cross_axis_and_wrap_false() {
    #[derive(Default)]
    struct App {
        selected: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        Tabs::new("v")
            .label("Sections")
            .orientation(Orientation::Vertical)
            .wrap(false)
            .selected(s.selected)
            .tab(TabItem::new("one", "One").panel(el().size(80.0, 24.0)))
            .tab(
                TabItem::new("two", "Two")
                    .disabled(true)
                    .panel(el().size(80.0, 24.0)),
            )
            .tab(TabItem::new("three", "Three").panel(el().size(80.0, 24.0)))
            .render_tab(|st| row().size(64.0, 24.0).child(text(st.label)))
            .on_select(|s: &mut App, i, _| s.selected = i)
            .build()
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 140.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    assert_eq!(
        find_a11y(&tree, "v-tablist").unwrap()["orientation"],
        "vertical"
    );

    rt.update(|_, tx| tx.focus("v-tab-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    press_key(&mut rt, Key::Left);
    assert_eq!(
        rt.state.selected, 0,
        "cross-axis arrows ignore vertical tablist"
    );
    assert_eq!(focused_key(&rt).as_deref(), Some("v-tab-0"));

    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.selected, 2, "Down skips disabled tab");
    press_key(&mut rt, Key::Down);
    assert_eq!(
        rt.state.selected, 2,
        "wrap(false) clamps at last enabled tab"
    );
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.selected, 0);
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.selected, 2);
}

#[test]
fn headless_tabs_manual_activation_space_enter_and_cross_axis() {
    #[derive(Default)]
    struct App {
        selected: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        Tabs::new("m")
            .label("Manual tabs")
            .activation(TabActivation::Manual)
            .selected(s.selected)
            .tab(TabItem::new("a", "Alpha").panel(el().size(80.0, 24.0)))
            .tab(
                TabItem::new("b", "Beta")
                    .disabled(true)
                    .panel(el().size(80.0, 24.0)),
            )
            .tab(TabItem::new("c", "Gamma").panel(el().size(80.0, 24.0)))
            .render_tab(|st| row().size(64.0, 24.0).child(text(st.label)))
            .on_select(|s: &mut App, i, _| s.selected = i)
            .build()
    }

    let mut rt = Runtime::new(App::default(), view, (260.0, 120.0), Env::new(true, 1.0));
    settle(&mut rt);

    rt.update(|_, tx| tx.focus("m-tab-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("m-tab-2"));
    assert_eq!(
        rt.state.selected, 0,
        "manual arrow moves focus without selecting"
    );

    press_key(&mut rt, Key::Down);
    press_key(&mut rt, Key::Up);
    assert_eq!(focused_key(&rt).as_deref(), Some("m-tab-2"));
    assert_eq!(
        rt.state.selected, 0,
        "cross-axis arrows must not activate in manual mode"
    );

    press_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(
        rt.state.selected, 2,
        "Space activates focused tab in manual mode"
    );

    press_key(&mut rt, Key::Home);
    assert_eq!(focused_key(&rt).as_deref(), Some("m-tab-0"));
    assert_eq!(rt.state.selected, 2);

    press_key(&mut rt, Key::Enter);
    assert_eq!(
        rt.state.selected, 0,
        "Enter activates focused tab in manual mode"
    );
}

#[test]
fn headless_tabs_selected_opt_none_and_explicit_trigger_keys() {
    #[derive(Default)]
    struct App {
        selected: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let (custom_list, custom_panel) = Tabs::new("custom")
            .label("Custom keyed")
            .selected(s.selected)
            .tab(
                TabItem::new("a", "")
                    .trigger(row().key("custom-a").label("Alpha Tab").size(64.0, 24.0))
                    .panel(col().size(100.0, 24.0).child(text("Alpha body"))),
            )
            .tab(
                TabItem::new("b", "")
                    .trigger(row().key("custom-b").label("Beta Tab").size(64.0, 24.0))
                    .panel(col().size(100.0, 24.0).child(text("Beta body"))),
            )
            .on_select(|s: &mut App, i, _| s.selected = i)
            .build_parts();

        let empty_sel = Tabs::new("opt")
            .label("Unselected")
            .selected_opt(None)
            .tab(TabItem::new("x", "One").trigger(row().size(50.0, 24.0)))
            .tab(TabItem::new("y", "Two").trigger(row().size(50.0, 24.0)))
            .build_tablist();

        let mut body = col().gap(8.0).child(custom_list);
        if let Some(p) = custom_panel {
            body = body.child(p);
        }
        body.child(empty_sel)
    }

    let mut rt = Runtime::new(App::default(), view, (260.0, 140.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let tab_a = find_a11y(&tree, "custom-a").expect("explicit trigger key preserved");
    assert_eq!(tab_a["controls"], rune::rune_json::json!(["custom-panel-0"]));
    let panel_0 = find_a11y(&tree, "custom-panel-0").expect("active tabpanel");
    assert_eq!(panel_0["role"], "tab-panel");
    assert_eq!(
        panel_0["name"], "Alpha Tab",
        "tabpanel name resolved via labelled_by custom key"
    );

    for i in 0..2 {
        let t = find_a11y(&tree, &format!("opt-tab-{i}")).expect("unselected tab");
        assert!(!has_state(t, "selected"));
        assert!(
            t["controls"].is_null(),
            "build_tablist omits default dangling controls"
        );
    }

    rt.update(|_, tx| tx.focus("custom-a", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("custom-b"));
    assert_eq!(rt.state.selected, 1);
    let tree2 = rt.accessibility_json();
    assert_eq!(
        find_a11y(&tree2, "custom-panel-1").unwrap()["name"],
        "Beta Tab"
    );
}

#[test]
fn tabs_aria_disabled_lands_without_selecting_and_manual_no_focus_follows() {
    #[derive(Default)]
    struct App {
        selected: usize,
        manual_picks: Vec<usize>,
        default_hits: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let auto = Tabs::new("ad")
            .label("Auto")
            .selected(s.selected)
            .tab(TabItem::new("a", "A"))
            .tab(TabItem::new("b", "B").aria_disabled(true))
            .tab(TabItem::new("c", "C"))
            .render_tab(|st| {
                let tag = if st.aria_disabled { "aria-off" } else { st.label };
                row().size(48.0, 24.0).child(text(tag).a11y_hidden())
            })
            .on_select(|s: &mut App, i, _| s.selected = i)
            .build_tablist();

        // Manual tablist without group on_select (per-item on_press, as styled SegmentedControl uses):
        // prepare_tablist/build_inner applies no_focus_follows() so arrows move without auto-pressing.
        let manual = Tabs::new("man")
            .label("Manual")
            .activation(TabActivation::Manual)
            .selected(0)
            .tab(
                TabItem::new("m0", "M0")
                    .trigger(row().size(48.0, 24.0).on_press(|s: &mut App| s.manual_picks.push(0))),
            )
            .tab(
                TabItem::new("m1", "M1")
                    .trigger(row().size(48.0, 24.0).on_press(|s: &mut App| s.manual_picks.push(1))),
            )
            .tab(
                TabItem::new("m2", "M2")
                    .aria_disabled(true)
                    .trigger(row().size(48.0, 24.0).on_press(|s: &mut App| s.manual_picks.push(2))),
            )
            .build_tablist();

        col()
            .gap(8.0)
            .child(
                el().key("def-btn")
                    .role("button")
                    .size(40.0, 20.0)
                    .default_button()
                    .on_press(|s: &mut App| s.default_hits += 1),
            )
            .child(auto)
            .child(manual)
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 120.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "ad-tab-1").unwrap(), "disabled"));

    rt.update(|_, tx| tx.focus("ad-tab-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("ad-tab-1"));
    assert_eq!(rt.state.selected, 0, "aria_disabled tab does not auto-select");
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.selected, 0, "aria_disabled tab suppresses Enter");
    assert_eq!(rt.state.default_hits, 0, "Enter on aria_disabled tab must not fall through to default_button");
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("ad-tab-2"));
    assert_eq!(rt.state.selected, 2);

    rt.update(|_, tx| tx.focus("man-tab-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("man-tab-1"));
    assert!(rt.state.manual_picks.is_empty(), "manual tablist suppresses focus_follows auto-press");
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.manual_picks, vec![1]);
    // Without group-level on_select, Enter on aria_disabled tab consumes activation and blocks default_button.
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("man-tab-2"));
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.manual_picks, vec![1]);
    assert_eq!(rt.state.default_hits, 0, "Enter on aria_disabled tab without group on_select must not fire default_button");
}

#[test]
fn tabs_press_on_return_false_blocks_enter_and_keeps_space_in_manual_mode() {
    #[derive(Default)]
    struct App {
        selected: Option<usize>,
        manual_hits: Vec<usize>,
        default_hits: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let with_cb = Tabs::new("rcb")
            .activation(TabActivation::Manual)
            .selected_opt(s.selected)
            .tab(TabItem::new("a", "A").press_on_return(false))
            .tab(TabItem::new("b", "B").press_on_return(false))
            .tab(TabItem::new("c", "C").press_on_return(true))
            .render_tab(|st| row().size(48.0, 24.0).child(text(st.label).a11y_hidden()))
            .on_select(|a: &mut App, i, _| a.selected = Some(i))
            .build_tablist();
        let per_item = Tabs::new("rpi")
            .activation(TabActivation::Manual)
            .selected(0)
            .tab(
                TabItem::new("m0", "M0")
                    .press_on_return(false)
                    .trigger(row().size(48.0, 24.0).on_press(|a: &mut App| a.manual_hits.push(0))),
            )
            .tab(
                TabItem::new("m1", "M1")
                    .press_on_return(false)
                    .trigger(row().size(48.0, 24.0).on_press(|a: &mut App| a.manual_hits.push(1))),
            )
            .build_tablist();
        col()
            .child(
                el().key("ok")
                    .role("button")
                    .size(40.0, 20.0)
                    .default_button()
                    .on_press(|a: &mut App| a.default_hits += 1),
            )
            .child(with_cb)
            .child(per_item)
    }

    let mut rt = Runtime::new(App { selected: Some(0), ..Default::default() }, view, (240.0, 120.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Group on_select: Enter on press_on_return(false) tab falls through to default_button; Space activates.
    rt.update(|_, tx| tx.focus("rcb-tab-1", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.selected, Some(0));
    assert_eq!(rt.state.default_hits, 1);
    press_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.selected, Some(1));

    // Per-item press_on_return(true) sibling still activates on Enter without hitting default_button.
    rt.update(|_, tx| tx.focus("rcb-tab-2", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.selected, Some(2));
    assert_eq!(rt.state.default_hits, 1);

    // Per-item on_press (no group on_select): Enter does not activate tab; Space still does.
    rt.update(|_, tx| tx.focus("rpi-tab-1", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert!(rt.state.manual_hits.is_empty());
    assert_eq!(rt.state.default_hits, 2);
    press_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.manual_hits, vec![1]);
}

#[test]
fn tabs_controls_only_targets_mounted_panel_and_passes_dangling_controls_audit() {
    #[derive(Default)]
    struct App {
        selected: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let stacked = Tabs::new("tab")
            .label("Sections")
            .selected(s.selected)
            .tab(TabItem::new("first", "First").panel(el().size(80.0, 24.0).child(text("One"))))
            .tab(TabItem::new("second", "Second").panel(el().size(80.0, 24.0).child(text("Two"))))
            .render_tab(|st| row().size(64.0, 24.0).child(text(st.label)))
            .on_select(|a: &mut App, i, _| a.selected = i)
            .build();

        let (parts_list, parts_panel) = Tabs::new("parts")
            .label("Parts")
            .selected(s.selected)
            .tab(TabItem::new("a", "A").panel(el().size(80.0, 24.0).child(text("PA"))))
            .tab(TabItem::new("b", "B").panel(el().size(80.0, 24.0).child(text("PB"))))
            .render_tab(|st| row().size(64.0, 24.0).child(text(st.label)))
            .build_parts();

        let none_selected = Tabs::new("none")
            .label("None")
            .selected_opt(None)
            .tab(TabItem::new("x", "X").panel(el().size(80.0, 24.0)))
            .tab(TabItem::new("y", "Y").panel(el().size(80.0, 24.0)))
            .render_tab(|st| row().size(64.0, 24.0).child(text(st.label)))
            .build();

        let explicit = Tabs::new("exp")
            .label("Explicit")
            .selected(0)
            .tab(
                TabItem::new("e0", "E0")
                    .controls("shared-panel")
                    .trigger(row().size(48.0, 24.0)),
            )
            .tab(
                TabItem::new("e1", "E1")
                    .controls("shared-panel")
                    .trigger(row().size(48.0, 24.0)),
            )
            .build();

        let mut root = col()
            .gap(4.0)
            .child(stacked)
            .child(parts_list)
            .child(none_selected)
            .child(explicit)
            .child(el().key("shared-panel").role("tabpanel").label("Shared").size(80.0, 24.0));
        if let Some(p) = parts_panel {
            root = root.child(p);
        }
        root
    }

    let mut rt = Runtime::new(App::default(), view, (320.0, 320.0), Env::new(true, 1.0));
    settle(&mut rt);

    let audit_opts = A11yAuditOptions::new().with_dangling_controls(true);
    let dangling = |rt: &Runtime<App>| -> Vec<_> {
        rt.a11y_audit_with(&audit_opts)
            .into_iter()
            .filter(|issue| issue.rule == A11yAuditRule::DanglingControls)
            .collect()
    };

    assert!(
        dangling(&rt).is_empty(),
        "expected no DanglingControls issues: {:?}",
        dangling(&rt)
    );

    let tree = rt.accessibility_json();
    assert_eq!(
        find_a11y(&tree, "tab-tab-0").unwrap()["controls"],
        rune::rune_json::json!(["tab-panel-0"])
    );
    assert!(
        find_a11y(&tree, "tab-tab-1").unwrap()["controls"].is_null(),
        "unselected tab must omit default controls for unmounted panel"
    );
    assert_eq!(
        find_a11y(&tree, "parts-tab-0").unwrap()["controls"],
        rune::rune_json::json!(["parts-panel-0"])
    );
    assert!(find_a11y(&tree, "parts-tab-1").unwrap()["controls"].is_null());
    assert!(find_a11y(&tree, "none-tab-0").unwrap()["controls"].is_null());
    assert!(find_a11y(&tree, "none-tab-1").unwrap()["controls"].is_null());
    assert_eq!(
        find_a11y(&tree, "exp-tab-0").unwrap()["controls"],
        rune::rune_json::json!(["shared-panel"])
    );
    assert_eq!(
        find_a11y(&tree, "exp-tab-1").unwrap()["controls"],
        rune::rune_json::json!(["shared-panel"])
    );

    // Selecting the second tab moves controls to tab 1 and clears tab 0.
    rt.update(|_, tx| tx.focus("tab-tab-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.selected, 1);
    assert!(
        dangling(&rt).is_empty(),
        "expected no DanglingControls issues after switching tabs: {:?}",
        dangling(&rt)
    );
    let tree2 = rt.accessibility_json();
    assert!(find_a11y(&tree2, "tab-tab-0").unwrap()["controls"].is_null());
    assert_eq!(
        find_a11y(&tree2, "tab-tab-1").unwrap()["controls"],
        rune::rune_json::json!(["tab-panel-1"])
    );
    assert!(find_a11y(&tree2, "parts-tab-0").unwrap()["controls"].is_null());
    assert_eq!(
        find_a11y(&tree2, "parts-tab-1").unwrap()["controls"],
        rune::rune_json::json!(["parts-panel-1"])
    );
}
