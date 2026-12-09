use rune::accesskit::Action;
use rune::{Color, Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, Tx, col, el, icon, row, text};
use serde_json::Value;

use crate::{Badge, Button, ControlSize, IconButton, Keybind, Kit, ListRow, State, Switch};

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

fn hover_at<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    for _ in 0..20 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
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
                    .on_press(|s: &mut App, _: &mut Tx| s.composite_presses += 1)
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
                    .on_press(|s: &mut App, tx: &mut Tx| {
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

fn rect_mid(r: [f32; 4]) -> (f32, f32) {
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

#[test]
fn trailing_accessory_and_chevron_hover_and_press_full_row() {
    #[derive(Default)]
    struct App {
        nav_presses: u32,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let list = col()
            .role("list")
            .w(420.0)
            .child(
                ListRow::new("Account")
                    .key("nav")
                    .description("Manage profile and security.")
                    .trailing_accessory(Badge::new("Pro").build(&k).key("pro"))
                    .trailing_accessory(Keybind::new(&["⌘", ","]).build(&k).key("shortcut"))
                    .chevron()
                    .on_press(|s: &mut App| s.nav_presses += 1)
                    .build(&k),
            )
            .child(ListRow::new("Hovered Nav").key("forced-hover").chevron().state(State::Hover).on_press(|_: &mut App| {}).build(&k))
            .child(ListRow::new("Selected Nav").key("forced-sel-hover").selected(true).chevron().state(State::Hover).on_press(|_: &mut App| {}).build(&k))
            .child(ListRow::new("Status").key("static-acc").trailing_accessory(Badge::new("OK").build(&k).key("ok")).chevron().build(&k));
        col().w_full().h_full().items_start().child(list)
    }

    let k = Kit::neutral(true);
    let mut rt = Runtime::new(App::default(), view, (460.0, 300.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    settle(&mut rt);

    // Tab lands directly on the full-width row (single stop) and Enter/Space activate it.
    send_key(&mut rt, Key::Tab);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/nav")));
    send_key(&mut rt, Key::Enter);
    send_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.nav_presses, 2);

    let els = rt.elements();
    assert!(els.iter().all(|e| !e.path.ends_with("/nav/trigger")), "accessory-only row does not split");
    let nav = by_path(&els, "/nav");
    assert_eq!(nav.role, "listitem");
    assert!((nav.rect[2] - 420.0).abs() < 0.5, "row target spans full width: {:?}", nav.rect);
    let (nav_rect, content_rect) = (nav.rect, by_path(&els, "/nav/content").rect);
    let pro_rect = by_path(&els, "/nav/trailing-accessory/pro").rect;
    let shortcut_rect = by_path(&els, "/nav/trailing-accessory/shortcut").rect;
    let chevron_rect = by_path(&els, "/nav/trailing-accessory/chevron").rect;
    assert!(content_rect[0] + content_rect[2] <= pro_rect[0]);
    assert!(pro_rect[0] + pro_rect[2] <= shortcut_rect[0]);
    assert!(shortcut_rect[0] + shortcut_rect[2] <= chevron_rect[0]);
    assert!((chevron_rect[2] - 14.0).abs() < 0.01 && (chevron_rect[3] - 14.0).abs() < 0.01);

    let forced_hover = by_path(&els, "/forced-hover");
    assert!((forced_hover.rect[2] - 420.0).abs() < 0.5);
    assert_eq!(forced_hover.fill, k.c.hover);
    assert_eq!(by_path(&els, "/forced-sel-hover").fill, crate::over(k.c.hover, k.c.pressed));

    let static_acc = by_path(&els, "/static-acc");
    assert!(!static_acc.focusable && static_acc.fill == Color::TRANSPARENT);
    let static_chev = by_path(&els, "/static-acc/trailing-accessory/chevron").rect;
    drop(els);

    // Live hover over chevron, badge, and trailing edge padding all light the full row.
    let pad_pt = (nav_rect[0] + nav_rect[2] - 2.0, nav_rect[1] + nav_rect[3] * 0.5);
    for (label, (x, y)) in [("chevron", rect_mid(chevron_rect)), ("badge", rect_mid(pro_rect)), ("right-padding", pad_pt)] {
        hover_at(&mut rt, x, y);
        let h = by_path(&rt.elements(), "/nav").hover;
        assert!((h - 1.0).abs() < 0.01, "hovering {label} lights full row (got {h})");
    }
    hover_at(&mut rt, 100.0, 260.0);
    assert!(by_path(&rt.elements(), "/nav").hover < 0.01, "leaving clears row hover");

    // Hovering display-only accessory row never activates hover fill.
    let (scx, scy) = rect_mid(static_chev);
    hover_at(&mut rt, scx, scy);
    assert_eq!(by_path(&rt.elements(), "/static-acc").hover, 0.0);

    // Pressing chevron engages row press track; clicking chevron, badge, right pad, and content fire on_press.
    let (cx, cy) = rect_mid(chevron_rect);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert!(by_path(&rt.elements(), "/nav").press > 0.5, "pressing chevron engages row press track");
    rt.pointer_up(cx, cy);
    rt.frame(0.0);
    assert_eq!(rt.state.nav_presses, 3);
    click_rect(&mut rt, pro_rect);
    rt.pointer_down(pad_pt.0, pad_pt.1);
    rt.pointer_up(pad_pt.0, pad_pt.1);
    rt.frame(0.0);
    click_rect(&mut rt, content_rect);
    assert_eq!(rt.state.nav_presses, 6);

    // Accessibility: accessories are hidden like leading (no status/button nesting or echo).
    let tree = rt.accessibility_json();
    assert_no_a11y_echo(&tree);
    let nav_node = a11y_find(&tree, "nav").expect("nav a11y node");
    assert_eq!(nav_node["role"], "list-item");
    assert_eq!(nav_node["name"], "Account");
    assert_eq!(nav_node["description"], "Manage profile and security.");
    assert!(a11y_actions(nav_node).contains(&"click") && a11y_actions(nav_node).contains(&"focus"));
    assert!(!a11y_has_descendant_role(nav_node, "button") && !a11y_has_descendant_role(nav_node, "status"));
    assert!(!nav_node.to_string().contains("\"Pro\""));
    assert!(!a11y_find(&tree, "static-acc").expect("static-acc").to_string().contains("\"OK\""));
}

#[test]
fn mixed_trailing_accessory_and_interactive_trailing_keep_sibling_semantics() {
    #[derive(Default)]
    struct App {
        row_presses: u32,
        enabled: bool,
        disconnect_presses: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .role("list")
            .w(420.0)
            .child(
                ListRow::new("Sync")
                    .key("mixed")
                    .trailing_accessory(Badge::new("Beta").build(&k).key("beta"))
                    .chevron()
                    .trailing(Switch::new(s.enabled).label("Sync toggle").hide_label().on_toggle(|s: &mut App| s.enabled = !s.enabled).build(&k).key("sw"))
                    .trailing(IconButton::new(k.glyph.close).label("Disconnect").control_size(ControlSize::Small).on_press(|s: &mut App| s.disconnect_presses += 1).build(&k).key("disconnect"))
                    .on_press(|s: &mut App| s.row_presses += 1)
                    .build(&k),
            )
            // Calling .chevron() twice before .trailing_accessory(...) still emits one chevron last.
            .child(ListRow::new("Order Check").key("order").chevron().chevron().trailing_accessory(Badge::new("New").build(&k).key("new")).on_press(|_: &mut App| {}).build(&k))
    }

    let mut rt = Runtime::new(App::default(), view, (460.0, 200.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    settle(&mut rt);

    let els = rt.elements();
    let trigger_rect = by_path(&els, "/mixed/trigger").rect;
    let beta_rect = by_path(&els, "/mixed/trigger/trailing-accessory/beta").rect;
    let chev_rect = by_path(&els, "/mixed/trigger/trailing-accessory/chevron").rect;
    let sw_rect = by_path(&els, "/mixed/trailing/sw").rect;
    let disc_rect = by_path(&els, "/mixed/trailing/disconnect").rect;
    assert!(beta_rect[0] + beta_rect[2] <= chev_rect[0]);
    assert!(trigger_rect[0] + trigger_rect[2] <= sw_rect[0] + 0.01);
    let order_new = by_path(&els, "/order/trailing-accessory/new").rect;
    let order_chev = by_path(&els, "/order/trailing-accessory/chevron").rect;
    assert!(order_new[0] + order_new[2] <= order_chev[0], "chevron sits at trailing edge");
    assert_eq!(els.iter().filter(|e| e.path.ends_with("/order/trailing-accessory/chevron")).count(), 1);
    drop(els);

    // Hovering and clicking decorative accessories light/fire ONLY trigger; trailing controls stay independent.
    let (bx, by) = rect_mid(beta_rect);
    hover_at(&mut rt, bx, by);
    assert!((by_path(&rt.elements(), "/mixed/trigger").hover - 1.0).abs() < 0.01);
    click_rect(&mut rt, beta_rect);
    click_rect(&mut rt, chev_rect);
    assert_eq!((rt.state.row_presses, rt.state.enabled, rt.state.disconnect_presses), (2, false, 0));
    click_rect(&mut rt, sw_rect);
    assert_eq!((rt.state.row_presses, rt.state.enabled, rt.state.disconnect_presses), (2, true, 0));
    click_rect(&mut rt, disc_rect);
    assert_eq!((rt.state.row_presses, rt.state.enabled, rt.state.disconnect_presses), (2, true, 1));

    // A11y: trailing controls remain siblings outside Role::Button; accessory badge stays hidden.
    let tree = rt.accessibility_json();
    assert_no_a11y_echo(&tree);
    let children = a11y_find(&tree, "mixed").expect("mixed")["children"].as_array().expect("children");
    assert_eq!(children.len(), 2);
    assert_eq!((children[0]["key"].as_str(), children[0]["role"].as_str()), (Some("trigger"), Some("button")));
    assert!(!a11y_has_descendant_role(&children[0], "switch") && !a11y_has_descendant_role(&children[0], "button") && !a11y_has_descendant_role(&children[0], "status"));
    assert!(!children[0].to_string().contains("\"Beta\""));
    assert_eq!(children[1]["key"], "trailing");
    assert_eq!(a11y_find(&children[1], "sw").expect("sw")["role"], "switch");
    assert_eq!(a11y_find(&children[1], "disconnect").expect("disconnect")["role"], "button");

    // Independent Tab order: trigger -> sw -> disconnect.
    assert!(rt.accessibility_action("trigger", Action::Focus, None));
    settle(&mut rt);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/mixed/trigger")));
    send_key(&mut rt, Key::Tab);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/mixed/trailing/sw")));
    send_key(&mut rt, Key::Tab);
    assert!(focused_path(&rt).is_some_and(|p| p.ends_with("/mixed/trailing/disconnect")));
}

#[test]
fn trailing_accessory_rtl_symmetry_chevron_sizes_and_disabled_state() {
    #[derive(Default)]
    struct App {
        rtl_presses: u32,
        dis_presses: u32,
        trailing_presses: u32,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .role("list")
            .w(320.0)
            .child(
                col()
                    .w(320.0)
                    .dir(Direction::Rtl)
                    .child(ListRow::new("الإعدادات").key("rtl-plain").leading(el().key("lead").size(16.0, 16.0)).build(&k))
                    .child(
                        ListRow::new("الحساب")
                            .key("rtl-acc")
                            .leading(el().key("lead").size(16.0, 16.0))
                            .trailing_accessory(Badge::new("جديد").build(&k).key("badge"))
                            .chevron()
                            .on_press(|s: &mut App| s.rtl_presses += 1)
                            .build(&k),
                    )
                    .child(
                        ListRow::new("المزامنة")
                            .key("rtl-mixed")
                            .leading(el().key("lead").size(16.0, 16.0))
                            .trailing_accessory(Badge::new("تجريبي").build(&k).key("badge"))
                            .trailing(IconButton::new(k.glyph.close).label("Remove").control_size(ControlSize::Small).build(&k).key("rm"))
                            .on_press(|_: &mut App| {})
                            .build(&k),
                    ),
            )
            .child(ListRow::new("Disabled Accessory").key("dis-acc").disabled(true).trailing_accessory(Badge::new("Off").build(&k).key("badge")).chevron().on_press(|s: &mut App| s.dis_presses += 1).build(&k))
            .child(
                ListRow::new("Disabled Mixed")
                    .key("dis-mixed")
                    .disabled(true)
                    .trailing_accessory(Badge::new("Old").build(&k).key("badge"))
                    .trailing(IconButton::new(k.glyph.close).label("Clear").control_size(ControlSize::Small).on_press(|s: &mut App| s.trailing_presses += 1).build(&k).key("act"))
                    .on_press(|s: &mut App| s.dis_presses += 1)
                    .build(&k),
            )
            .child(ListRow::new("Mini").key("c-mini").control_size(ControlSize::Mini).chevron().build(&k))
            .child(ListRow::new("Small").key("c-small").control_size(ControlSize::Small).chevron().build(&k))
            .child(ListRow::new("Regular").key("c-regular").control_size(ControlSize::Regular).chevron().build(&k))
            .child(ListRow::new("Large").key("c-large").control_size(ControlSize::Large).chevron().build(&k))
            .child(ListRow::new("XL").key("c-xl").control_size(ControlSize::ExtraLarge).chevron().build(&k))
    }

    let mut rt = Runtime::new(App::default(), view, (400.0, 500.0), Env::new(true, 1.0));
    settle(&mut rt);

    let els = rt.elements();
    // RTL single accessory row: chevron | badge | content | leading, symmetric edge insets.
    let (rtl_plain_lead, rtl_acc) = (by_path(&els, "/rtl-plain/leading").rect, by_path(&els, "/rtl-acc").rect);
    let (rtl_acc_lead, rtl_acc_content) = (by_path(&els, "/rtl-acc/leading").rect, by_path(&els, "/rtl-acc/content").rect);
    let rtl_acc_badge = by_path(&els, "/rtl-acc/trailing-accessory/badge").rect;
    let rtl_acc_chev = by_path(&els, "/rtl-acc/trailing-accessory/chevron").rect;
    assert!(rtl_acc_chev[0] + rtl_acc_chev[2] <= rtl_acc_badge[0] + 0.01);
    assert!(rtl_acc_badge[0] + rtl_acc_badge[2] <= rtl_acc_content[0] + 0.01);
    assert!(rtl_acc_content[0] + rtl_acc_content[2] <= rtl_acc_lead[0] + 0.01);
    let (left_pad, right_pad) = (rtl_acc_chev[0] - rtl_acc[0], (rtl_acc[0] + rtl_acc[2]) - (rtl_acc_lead[0] + rtl_acc_lead[2]));
    assert!((left_pad - right_pad).abs() < 0.5, "symmetric RTL insets: {left_pad} vs {right_pad}");
    assert!(((rtl_plain_lead[0] + rtl_plain_lead[2]) - (rtl_acc_lead[0] + rtl_acc_lead[2])).abs() < 0.5);

    // RTL mixed composite row: trailing | [accessory | content | leading].
    let (rtl_mix_trail, rtl_mix_trig) = (by_path(&els, "/rtl-mixed/trailing").rect, by_path(&els, "/rtl-mixed/trigger").rect);
    let rtl_mix_acc = by_path(&els, "/rtl-mixed/trigger/trailing-accessory").rect;
    let (rtl_mix_content, rtl_mix_lead) = (by_path(&els, "/rtl-mixed/trigger/content").rect, by_path(&els, "/rtl-mixed/trigger/leading").rect);
    assert!(rtl_mix_trail[0] + rtl_mix_trail[2] <= rtl_mix_trig[0] + 0.01);
    assert!(rtl_mix_acc[0] + rtl_mix_acc[2] <= rtl_mix_content[0] + 0.01);
    assert!(rtl_mix_content[0] + rtl_mix_content[2] <= rtl_mix_lead[0] + 0.01);

    // Disabled accessory row dims entire row including chevron; mixed dims trigger+accessory only.
    let dis_acc = by_path(&els, "/dis-acc");
    let dis_chev = by_path(&els, "/dis-acc/trailing-accessory/chevron");
    assert!(!dis_acc.focusable && (dis_acc.layer_opacity - 0.5).abs() < 0.01 && (dis_chev.layer_opacity - 0.5).abs() < 0.01);
    let dis_mix_badge = by_path(&els, "/dis-mixed/trigger/trailing-accessory/badge");
    let dis_mix_act = by_path(&els, "/dis-mixed/trailing/act");
    assert!((dis_mix_badge.layer_opacity - 0.5).abs() < 0.01);
    assert!((dis_mix_act.layer_opacity - 1.0).abs() < 0.01, "interactive trailing stays undimmed");
    let (dis_chev_rect, dis_mix_badge_rect, dis_mix_act_rect) = (dis_chev.rect, dis_mix_badge.rect, dis_mix_act.rect);

    for (key, expected) in [("c-mini", 12.0), ("c-small", 12.0), ("c-regular", 14.0), ("c-large", 16.0), ("c-xl", 16.0)] {
        let r = by_path(&els, &format!("/{key}/trailing-accessory/chevron")).rect;
        assert!((r[2] - expected).abs() < 0.01 && (r[3] - expected).abs() < 0.01, "{key}: {r:?}");
    }
    drop(els);

    // RTL physical-left chevron hovers and fires on_press; disabled accessory blocks hover and click.
    let (rcx, rcy) = rect_mid(rtl_acc_chev);
    hover_at(&mut rt, rcx, rcy);
    assert!((by_path(&rt.elements(), "/rtl-acc").hover - 1.0).abs() < 0.01);
    click_rect(&mut rt, rtl_acc_chev);
    assert_eq!(rt.state.rtl_presses, 1);

    let (dcx, dcy) = rect_mid(dis_chev_rect);
    hover_at(&mut rt, dcx, dcy);
    assert_eq!(by_path(&rt.elements(), "/dis-acc").hover, 0.0);
    click_rect(&mut rt, dis_chev_rect);
    click_rect(&mut rt, dis_mix_badge_rect);
    assert_eq!(rt.state.dis_presses, 0);
    click_rect(&mut rt, dis_mix_act_rect);
    assert_eq!(rt.state.trailing_presses, 1);

    let tree = rt.accessibility_json();
    let dis_node = a11y_find(&tree, "dis-acc").expect("dis-acc node");
    assert!(a11y_states(dis_node).contains(&"disabled") && a11y_actions(dis_node).is_empty());
}
