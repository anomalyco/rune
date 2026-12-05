use rune::accesskit::Action;
use rune::{Color, Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, Tx, col, el, icon, row, text};
use serde_json::Value;

use crate::{Badge, Button, ControlSize, IconButton, Kit, ListRow, State, Switch};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn click_rect<S: 'static>(rt: &mut Runtime<S>, rect: [f32; 4]) {
    let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

fn by_path<'a>(els: &'a [rune::ElementInfo], suffix: &str) -> &'a rune::ElementInfo {
    els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| {
        let paths: Vec<&str> = els.iter().map(|e| e.path.as_str()).collect();
        panic!("missing path ending with {suffix:?} in {paths:?}")
    })
}

fn focused_path<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).map(|e| e.path)
}

fn a11y_find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| a11y_find(c, key))
}

fn a11y_states(v: &Value) -> Vec<&str> {
    v["states"].as_array().map_or(Vec::new(), |s| s.iter().filter_map(Value::as_str).collect())
}

fn a11y_actions(v: &Value) -> Vec<&str> {
    v["actions"].as_array().map_or(Vec::new(), |s| s.iter().filter_map(Value::as_str).collect())
}

fn a11y_has_descendant_role(v: &Value, role: &str) -> bool {
    v["children"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| c["role"] == role || a11y_has_descendant_role(c, role))
}

fn assert_no_a11y_echo(v: &Value) {
    let name = v["name"].as_str().unwrap_or("");
    for c in v["children"].as_array().into_iter().flatten() {
        if !name.is_empty() && c["role"] == "label" {
            assert_ne!(c["name"].as_str(), Some(name), "{} {name:?} echoes label", v["role"]);
        }
        assert_no_a11y_echo(c);
    }
}

#[test]
fn title_only_and_display_only_rows_stay_non_interactive_while_trailing_works() {
    #[derive(Default)]
    struct App {
        auto_save: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .role("list")
            .w(360.0)
            .child(ListRow::new("Version").key("plain").description("   ").build(&k))
            .child(
                ListRow::new("Auto-save")
                    .key("display-with-switch")
                    .description("Writes open files every minute.")
                    .trailing(
                        Switch::new(s.auto_save)
                            .label("Auto-save toggle")
                            .hide_label()
                            .on_toggle(|s: &mut App| s.auto_save = !s.auto_save)
                            .build(&k)
                            .key("sw"),
                    )
                    .build(&k),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (400.0, 240.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    settle(&mut rt);

    let els = rt.elements();
    let plain = by_path(&els, "/plain");
    assert_eq!(plain.role, "listitem");
    assert_eq!(plain.label.as_deref(), Some("Version"));
    assert_eq!(plain.description, None, "blank description is omitted");
    assert!(!plain.focusable);
    assert_eq!(plain.fill, Color::TRANSPARENT);
    assert!(plain.rect[3] >= 36.0);
    assert!(els.iter().all(|e| !e.path.ends_with("/plain/content/description")));

    let disp = by_path(&els, "/display-with-switch");
    assert_eq!(disp.role, "listitem");
    assert!(!disp.focusable);
    let sw_rect = by_path(&els, "/display-with-switch/trailing/sw").rect;
    let content_rect = by_path(&els, "/display-with-switch/content").rect;
    assert!(content_rect[0] + content_rect[2] <= sw_rect[0], "content does not overlap trailing switch");
    drop(els);

    let tree = rt.accessibility_json();
    assert_no_a11y_echo(&tree);
    let plain_node = a11y_find(&tree, "plain").expect("plain a11y node");
    assert_eq!(plain_node["role"], "list-item");
    assert_eq!(plain_node["name"], "Version");
    assert!(a11y_actions(plain_node).is_empty());

    let disp_node = a11y_find(&tree, "display-with-switch").expect("display-with-switch node");
    assert_eq!(disp_node["role"], "list-item");
    assert_eq!(disp_node["name"], "Auto-save");
    assert_eq!(disp_node["description"], "Writes open files every minute.");
    assert!(a11y_actions(disp_node).is_empty());
    let sw_node = a11y_find(disp_node, "sw").expect("trailing switch node");
    assert_eq!(sw_node["role"], "switch");

    // Tab skips non-interactive rows and lands directly on the trailing switch.
    send_key(&mut rt, Key::Tab);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/display-with-switch/trailing/sw")));
    click_rect(&mut rt, sw_rect);
    assert!(rt.state.auto_save);
}

#[test]
fn multiline_description_wraps_and_title_truncates_without_overlap() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .w(240.0)
            .child(ListRow::new("Short").key("one-line").build(&k))
            .child(
                ListRow::new("A remarkably long primary row title that should truncate cleanly")
                    .key("multi-line")
                    .leading(el().key("swatch").size(16.0, 16.0).fill(k.c.bg_accent))
                    .description(
                        "This secondary description explains the option in enough detail to wrap onto multiple lines inside a narrow dialog row.",
                    )
                    .trailing(el().key("chevron").size(14.0, 14.0).child(icon(k.glyph.caret_right, 14.0)))
                    .on_press(|_: &mut ()| {})
                    .build(&k),
            )
    }

    let mut rt = Runtime::new((), view, (260.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);

    let els = rt.elements();
    let one_line = by_path(&els, "/one-line").rect;
    let multi = by_path(&els, "/multi-line").rect;
    let trigger = by_path(&els, "/multi-line/trigger").rect;
    let leading = by_path(&els, "/multi-line/trigger/leading").rect;
    let content = by_path(&els, "/multi-line/trigger/content").rect;
    let title = by_path(&els, "/multi-line/trigger/content/title");
    let desc = by_path(&els, "/multi-line/trigger/content/description");
    let trailing = by_path(&els, "/multi-line/trailing").rect;

    assert!(title.truncate, "primary title truncates by default");
    assert!(desc.wrap, "description wraps across multiple lines");
    assert!(desc.rect[3] > 24.0, "description wrapped onto multiple lines: {:?}", desc.rect);
    assert!(multi[3] > one_line[3] + 20.0, "multi-line row grew taller: {multi:?} vs {one_line:?}");
    assert!((trigger[3] - multi[3]).abs() < 0.5, "trigger stretches to full row height: {trigger:?} vs {multi:?}");
    assert!(leading[0] + leading[2] <= content[0], "leading before content: {leading:?} vs {content:?}");
    assert!(content[0] + content[2] <= trailing[0], "content before trailing: {content:?} vs {trailing:?}");
    assert!(trigger[0] + trigger[2] <= trailing[0] + 0.01, "trigger before trailing: {trigger:?} vs {trailing:?}");
    assert!((trailing[0] + trailing[2] - multi[0] - multi[2]).abs() < 0.5, "trailing fits inside row width");
}

#[test]
fn leading_and_trailing_interactive_controls_stay_independent_and_outside_button_role() {
    #[derive(Default)]
    struct App {
        row_presses: u32,
        enabled: bool,
        more_presses: u32,
        delete_presses: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().role("list").w(420.0).child(
            ListRow::new("Telemetry")
                .key("telemetry")
                .description("Share anonymous crash reports.")
                .leading(el().key("lead-icon").size(16.0, 16.0).fill(k.c.info.icon))
                .trailing(
                    Switch::new(s.enabled)
                        .label("Telemetry switch")
                        .hide_label()
                        .on_toggle(|s: &mut App| s.enabled = !s.enabled)
                        .build(&k)
                        .key("sw"),
                )
                .trailing(
                    Button::new("More")
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut App| s.more_presses += 1)
                        .build(&k)
                        .key("more"),
                )
                .trailing(
                    IconButton::new(k.glyph.close)
                        .label("Remove")
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut App| s.delete_presses += 1)
                        .build(&k)
                        .key("remove"),
                )
                .on_press(|s: &mut App| s.row_presses += 1)
                .build(&k),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (440.0, 200.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    settle(&mut rt);

    let els = rt.elements();
    let lead_rect = by_path(&els, "/telemetry/trigger/leading/lead-icon").rect;
    let trigger_rect = by_path(&els, "/telemetry/trigger").rect;
    let sw_rect = by_path(&els, "/telemetry/trailing/sw").rect;
    let more_rect = by_path(&els, "/telemetry/trailing/more").rect;
    let remove_rect = by_path(&els, "/telemetry/trailing/remove").rect;
    assert!(sw_rect[0] >= trigger_rect[0] + trigger_rect[2]);
    assert!(more_rect[0] >= sw_rect[0] + sw_rect[2]);
    assert!(remove_rect[0] >= more_rect[0] + more_rect[2]);
    drop(els);

    // Accessibility: trigger is role "button" with NO interactive controls nested inside it;
    // trailing controls are siblings under the list-item container.
    let tree = rt.accessibility_json();
    assert_no_a11y_echo(&tree);
    let row_node = a11y_find(&tree, "telemetry").expect("row node");
    assert_eq!(row_node["role"], "list-item");
    let children = row_node["children"].as_array().expect("row children");
    assert_eq!(children.len(), 2, "trigger and trailing are sibling children: {row_node}");
    let trigger_node = &children[0];
    let trailing_node = &children[1];
    assert_eq!(trigger_node["key"], "trigger");
    assert_eq!(trigger_node["role"], "button");
    assert_eq!(trigger_node["name"], "Telemetry");
    assert_eq!(trigger_node["description"], "Share anonymous crash reports.");
    assert!(a11y_actions(trigger_node).contains(&"click"));
    assert!(a11y_actions(trigger_node).contains(&"focus"));
    assert!(!a11y_has_descendant_role(trigger_node, "switch"));
    assert!(!a11y_has_descendant_role(trigger_node, "button"));
    assert_eq!(trailing_node["key"], "trailing");
    assert_eq!(a11y_find(trailing_node, "sw").expect("switch")["role"], "switch");
    assert_eq!(a11y_find(trailing_node, "more").expect("more")["role"], "button");
    assert_eq!(a11y_find(trailing_node, "remove").expect("remove")["role"], "button");

    // Clicking trailing controls does NOT invoke row on_press.
    click_rect(&mut rt, sw_rect);
    assert_eq!((rt.state.row_presses, rt.state.enabled, rt.state.more_presses, rt.state.delete_presses), (0, true, 0, 0));
    click_rect(&mut rt, more_rect);
    assert_eq!((rt.state.row_presses, rt.state.enabled, rt.state.more_presses, rt.state.delete_presses), (0, true, 1, 0));
    click_rect(&mut rt, remove_rect);
    assert_eq!((rt.state.row_presses, rt.state.enabled, rt.state.more_presses, rt.state.delete_presses), (0, true, 1, 1));

    // Clicking leading icon and trigger body both invoke row on_press.
    click_rect(&mut rt, lead_rect);
    assert_eq!(rt.state.row_presses, 1);
    click_rect(&mut rt, trigger_rect);
    assert_eq!(rt.state.row_presses, 2);

    // Independent Tab order: trigger -> switch -> more -> remove.
    assert!(rt.accessibility_action("trigger", Action::Focus, None));
    settle(&mut rt);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/telemetry/trigger")));
    send_key(&mut rt, Key::Tab);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/telemetry/trailing/sw")));
    send_key(&mut rt, Key::Tab);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/telemetry/trailing/more")));
    send_key(&mut rt, Key::Tab);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/telemetry/trailing/remove")));
}

#[test]
fn selected_state_paints_fill_and_exposes_a11y_selected() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col()
            .role("list")
            .w(360.0)
            .child(ListRow::new("Unselected").key("unsel").on_press(|_: &mut ()| {}).build(&k))
            .child(ListRow::new("Selected").key("sel").selected(true).on_press(|_: &mut ()| {}).build(&k))
            .child(
                ListRow::new("Selected Composite")
                    .key("sel-comp")
                    .selected(true)
                    .trailing(Button::new("Edit").control_size(ControlSize::Small).build(&k).key("edit"))
                    .on_press(|_: &mut ()| {})
                    .build(&k),
            )
            .child(ListRow::new("Selected Static").key("sel-static").selected(true).build(&k))
    }

    let k = Kit::neutral(true);
    let mut rt = Runtime::new((), view, (400.0, 280.0), Env::new(true, 1.0));
    settle(&mut rt);

    let els = rt.elements();
    let unsel = by_path(&els, "/unsel");
    assert!(!unsel.item_selected);
    assert_eq!(unsel.fill, Color::TRANSPARENT);

    let sel = by_path(&els, "/sel");
    assert!(sel.item_selected);
    assert_eq!(sel.fill, k.c.pressed);

    let sel_comp = by_path(&els, "/sel-comp");
    assert!(sel_comp.item_selected);
    assert_eq!(sel_comp.fill, k.c.pressed);

    let sel_static = by_path(&els, "/sel-static");
    assert!(sel_static.item_selected);
    assert_eq!(sel_static.fill, k.c.pressed);
    drop(els);

    let tree = rt.accessibility_json();
    assert_no_a11y_echo(&tree);
    assert!(!a11y_states(a11y_find(&tree, "unsel").expect("unsel")).contains(&"selected"));
    assert!(a11y_states(a11y_find(&tree, "sel").expect("sel")).contains(&"selected"));
    let comp_node = a11y_find(&tree, "sel-comp").expect("sel-comp");
    assert!(a11y_states(comp_node).contains(&"selected"));
    assert_eq!(comp_node["name"], "Selected Composite", "selected composite row keeps plain title as name");
    assert!(a11y_states(a11y_find(&tree, "sel-static").expect("sel-static")).contains(&"selected"));
}

#[test]
fn disabled_rows_block_pointer_keyboard_and_a11y_and_dim() {
    #[derive(Default)]
    struct App {
        single_presses: u32,
        composite_presses: u32,
        trailing_presses: u32,
        after_presses: u32,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .role("list")
            .w(360.0)
            .child(
                ListRow::new("Disabled Single")
                    .key("dis-single")
                    .disabled(true)
                    .on_press(|s: &mut App| s.single_presses += 1)
                    .build(&k),
            )
            .child(
                ListRow::new("Disabled Composite")
                    .key("dis-comp")
                    .disabled(true)
                    .trailing(
                        Button::new("Help")
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut App| s.trailing_presses += 1)
                            .build(&k)
                            .key("help"),
                    )
                    .on_press_tx(|s: &mut App, _| s.composite_presses += 1)
                    .build(&k),
            )
            .child(
                ListRow::new("Enabled After")
                    .key("after")
                    .on_press(|s: &mut App| s.after_presses += 1)
                    .build(&k),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (400.0, 260.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    settle(&mut rt);

    let els = rt.elements();
    let dis_single = by_path(&els, "/dis-single");
    assert!(!dis_single.focusable);
    assert!((dis_single.layer_opacity - 0.5).abs() < 0.01);
    let dis_single_rect = dis_single.rect;

    let dis_trigger = by_path(&els, "/dis-comp/trigger");
    assert!(!dis_trigger.focusable);
    assert!((dis_trigger.layer_opacity - 0.5).abs() < 0.01);
    let dis_trigger_rect = dis_trigger.rect;
    let help_btn = by_path(&els, "/dis-comp/trailing/help");
    assert!((help_btn.layer_opacity - 1.0).abs() < 0.01, "trailing control is not double-dimmed");
    let help_rect = help_btn.rect;
    drop(els);

    // Accessibility reports disabled and omits click/focus actions.
    let tree = rt.accessibility_json();
    let single_node = a11y_find(&tree, "dis-single").expect("dis-single");
    assert!(a11y_states(single_node).contains(&"disabled"));
    assert!(a11y_actions(single_node).is_empty());
    let comp_trigger = a11y_find(a11y_find(&tree, "dis-comp").expect("dis-comp"), "trigger").expect("trigger");
    assert!(a11y_states(comp_trigger).contains(&"disabled"));
    assert!(a11y_actions(comp_trigger).is_empty());

    // Pointer clicks and assistive click actions are ignored on disabled row targets.
    click_rect(&mut rt, dis_single_rect);
    click_rect(&mut rt, dis_trigger_rect);
    assert!(!rt.accessibility_action("dis-single", Action::Click, None));
    assert_eq!((rt.state.single_presses, rt.state.composite_presses), (0, 0));

    // Independent trailing control stays clickable unless disabled by caller.
    click_rect(&mut rt, help_rect);
    assert_eq!(rt.state.trailing_presses, 1);

    // Tab skips both disabled rows/triggers and moves straight between enabled stops.
    assert!(rt.accessibility_action("help", Action::Focus, None));
    settle(&mut rt);
    send_key(&mut rt, Key::Tab);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/after")));

    // Trying to send Enter/Space when disabled row cannot take focus does not trigger it.
    assert!(!rt.accessibility_action("dis-single", Action::Focus, None));
    settle(&mut rt);
    send_key(&mut rt, Key::Enter);
    send_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.single_presses, 0);
}

#[test]
fn on_press_on_press_tx_and_keyboard_enter_space_activate_rows() {
    #[derive(Default)]
    struct App {
        plain: u32,
        tx_hits: u32,
        composite: u32,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .role("list")
            .w(360.0)
            .child(
                ListRow::new("Plain Action")
                    .key("plain")
                    .on_press(|s: &mut App| s.plain += 1)
                    .build(&k),
            )
            .child(
                ListRow::new("Tx Action")
                    .key("tx-row")
                    .on_press_tx(|s: &mut App, tx: &mut Tx| {
                        s.tx_hits += 1;
                        tx.focus("target", true);
                    })
                    .build(&k),
            )
            .child(
                ListRow::new("Composite Action")
                    .key("comp")
                    .trailing(el().key("badge").size(16.0, 16.0))
                    .on_press(|s: &mut App| s.composite += 1)
                    .build(&k),
            )
            .child(Button::new("Target").build(&k).key("target"))
    }

    let mut rt = Runtime::new(App::default(), view, (400.0, 280.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    settle(&mut rt);

    // Focus single-element row and activate with both Enter (no Cx::press_on_return) and Space.
    send_key(&mut rt, Key::Tab);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/plain")));
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.plain, 1);
    send_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.plain, 2);

    // Assistive Action::Click also fires on_press.
    assert!(rt.accessibility_action("plain", Action::Click, None));
    settle(&mut rt);
    assert_eq!(rt.state.plain, 3);

    // Tab to on_press_tx row: Enter fires handler and Tx::focus transfers focus in same commit.
    send_key(&mut rt, Key::Tab);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/tx-row")));
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.tx_hits, 1);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/target")));

    // Focus composite row trigger and activate with Enter and Space.
    assert!(rt.accessibility_action("trigger", Action::Focus, None));
    settle(&mut rt);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/comp/trigger")));
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.composite, 1);
    send_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.composite, 2);
}

#[test]
fn control_size_forced_states_key_title_with_and_rtl_layout() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let expected_font = k.ty.ui_medium;
        let expected_ink = k.c.text_base;
        let badge = Badge::new("Beta").build(&k);
        col()
            .w(360.0)
            .child(ListRow::new("Mini").key("mini").control_size(ControlSize::Mini).build(&k))
            .child(ListRow::new("Small").key("small").control_size(ControlSize::Small).build(&k))
            .child(ListRow::new("Regular").key("regular").control_size(ControlSize::Regular).build(&k))
            .child(ListRow::new("Large").key("large").control_size(ControlSize::Large).build(&k))
            .child(ListRow::new("XL").key("xl").control_size(ControlSize::ExtraLarge).build(&k))
            .child(ListRow::new("Hover").key("hover").state(State::Hover).on_press(|_: &mut ()| {}).build(&k))
            .child(ListRow::new("Pressed").key("pressed").state(State::Pressed).on_press(|_: &mut ()| {}).build(&k))
            .child(
                ListRow::new("Sel Hover")
                    .key("sel-hover")
                    .selected(true)
                    .state(State::Hover)
                    .on_press(|_: &mut ()| {})
                    .build(&k),
            )
            .child(ListRow::new("Unkeyed").key("   ").build(&k))
            .child(
                ListRow::new("Sync — Beta")
                    .key("rich")
                    .title_with(move |font, ink| {
                        assert_eq!(font.size, expected_font.size);
                        assert_eq!(ink, expected_ink);
                        row()
                            .key("rich-title")
                            .gap(6.0)
                            .center_y()
                            .child(text("Sync").font(font).color(ink))
                            .child(badge)
                    })
                    .on_press(|_: &mut ()| {})
                    .build(&k),
            )
            .child(
                col()
                    .w(320.0)
                    .dir(Direction::Rtl)
                    .child(
                        ListRow::new("الإعدادات")
                            .key("rtl-plain")
                            .leading(el().key("lead").size(16.0, 16.0))
                            .build(&k),
                    )
                    .child(
                        ListRow::new("الإشعارات")
                            .key("rtl-comp")
                            .leading(el().key("lead").size(16.0, 16.0))
                            .trailing(el().key("trail").size(24.0, 16.0))
                            .on_press(|_: &mut ()| {})
                            .build(&k),
                    ),
            )
    }

    let k = Kit::neutral(true);
    let mut rt = Runtime::new((), view, (400.0, 720.0), Env::new(true, 1.0));
    settle(&mut rt);

    let els = rt.elements();
    for (key, min_h, radius) in [
        ("mini", 24.0, k.radius_sm()),
        ("small", 28.0, k.radius_sm()),
        ("regular", 36.0, k.radius_md()),
        ("large", 44.0, k.radius_md()),
        ("xl", 52.0, k.radius_md()),
    ] {
        let info = by_path(&els, &format!("/{key}"));
        assert_eq!(info.rect[3], min_h, "{key} min height");
        assert_eq!(info.radius, radius, "{key} radius");
    }

    assert_eq!(by_path(&els, "/hover").fill, k.c.hover);
    assert_eq!(by_path(&els, "/pressed").fill, k.c.pressed);
    assert_eq!(by_path(&els, "/sel-hover").fill, crate::over(k.c.hover, k.c.pressed));
    assert!(els.iter().all(|e| e.key.as_deref() != Some("   ")), "blank key is ignored");

    // RTL: leading sits to the right of content, trailing sits to the left of trigger,
    // and start edge alignment matches between plain and composite rows.
    let rtl_plain_lead = by_path(&els, "/rtl-plain/leading").rect;
    let rtl_comp_lead = by_path(&els, "/rtl-comp/trigger/leading").rect;
    let rtl_comp_content = by_path(&els, "/rtl-comp/trigger/content").rect;
    let rtl_comp_trigger = by_path(&els, "/rtl-comp/trigger").rect;
    let rtl_comp_trailing = by_path(&els, "/rtl-comp/trailing").rect;
    assert!(rtl_comp_lead[0] >= rtl_comp_content[0] + rtl_comp_content[2], "RTL leading is to the right of content");
    assert!(rtl_comp_trigger[0] >= rtl_comp_trailing[0] + rtl_comp_trailing[2] - 0.01, "RTL trailing is to the left of trigger");
    assert!(
        ((rtl_plain_lead[0] + rtl_plain_lead[2]) - (rtl_comp_lead[0] + rtl_comp_lead[2])).abs() < 0.5,
        "RTL start edge aligns between plain and composite rows: {rtl_plain_lead:?} vs {rtl_comp_lead:?}"
    );
    drop(els);

    // Custom title_with keeps plain title as accessible name and hides inner text from a11y.
    let tree = rt.accessibility_json();
    let rich = a11y_find(&tree, "rich").expect("rich a11y node");
    assert_eq!(rich["name"], "Sync — Beta");
    assert!(!rich.to_string().contains("\"Beta\""));
}
