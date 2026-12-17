use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Orientation, Runtime, col, el, row, text};

use super::{RadioGroup, RadioItem};
use crate::{Acts, RovingAxis};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn press_text<S: 'static>(rt: &mut Runtime<S>, s: &str) {
    rt.key(KeyEvent { key: Key::Text(s.into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .rect;
    rt.pointer_down(rect[0] + 4.0, rect[1] + 4.0);
    rt.pointer_up(rect[0] + 4.0, rect[1] + 4.0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn radio_group_aria_attributes_roving_wrap_and_disabled_skip() {
    struct App {
        selected: Option<usize>,
        last_id: String,
        wrap: bool,
        disabled_clicks: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().padding(8.0).child(
            RadioGroup::new("theme")
                .label("Theme")
                .description("How windows look")
                .selected_opt(s.selected)
                .wrap(s.wrap)
                .item(
                    RadioItem::new("light", "Light")
                        .shortcut("F2")
                        .controls("preview"),
                )
                .item(
                    RadioItem::new("auto", "Auto")
                        .disabled(true)
                        .on_select(|s: &mut App| s.disabled_clicks += 1),
                )
                .item(RadioItem::new("dark", "Dark").description("Easier at night"))
                .render_item(|st| {
                    row()
                        .size(100.0, 24.0)
                        .help(if st.index == 0 { "Light" } else { "" })
                        .child(text(st.label).a11y_hidden())
                })
                .on_select(|s: &mut App, i, id| {
                    s.selected = Some(i);
                    s.last_id = id.to_owned();
                })
                .build(),
        )
        .child(el().key("preview").role("region").label("Preview").size(100.0, 20.0))
    }

    let mut rt = Runtime::new(
        App { selected: Some(0), last_id: String::new(), wrap: true, disabled_clicks: 0 },
        view,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let group = find_a11y(&tree, "theme").expect("radiogroup node");
    assert_eq!(group["role"], "radio-group");
    assert_eq!(group["name"], "Theme");
    assert_eq!(group["description"], "How windows look");
    assert!(group["orientation"].is_null(), "orientation omitted unless explicitly set");
    assert_eq!(group["setSize"], 3);

    let r0 = find_a11y(group, "theme-item-0").expect("item 0");
    assert_eq!(r0["role"], "radio-button");
    assert_eq!(r0["name"], "Light");
    assert_eq!(r0["position"], 1);
    assert_eq!(r0["shortcut"], "F2");
    assert_eq!(r0["controls"], rune::rune_json::json!(["preview"]));
    assert!(has_state(r0, "checked"));
    assert!(!has_state(r0, "unchecked"));

    let r1 = find_a11y(group, "theme-item-1").expect("item 1");
    assert_eq!(r1["position"], 2);
    assert!(has_state(r1, "disabled"));
    assert!(has_state(r1, "unchecked"));
    assert!(r1["actions"].is_null());

    let r2 = find_a11y(group, "theme-item-2").expect("item 2");
    assert_eq!(r2["position"], 3);
    assert_eq!(r2["description"], "Easier at night");
    assert!(has_state(r2, "unchecked"));

    // Bidirectional arrows skip disabled item 1 and wrap at ends.
    rt.update(|_, tx| tx.focus("theme-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!((rt.state.selected, rt.state.last_id.as_str()), (Some(2), "dark"));
    assert_eq!(focused_key(&rt).as_deref(), Some("theme-item-2"));

    press_key(&mut rt, Key::Right);
    assert_eq!((rt.state.selected, rt.state.last_id.as_str()), (Some(0), "light"));
    assert_eq!(focused_key(&rt).as_deref(), Some("theme-item-0"));

    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.selected, Some(2));
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.selected, Some(0));

    // End / Home land on last / first enabled items.
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.selected, Some(2));
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.selected, Some(0));

    // Disabled wrapping clamps at boundary.
    rt.update(|s, _| s.wrap = false);
    settle(&mut rt);
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.selected, Some(0));
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.selected, Some(2));
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.selected, Some(2));

    // Clicking disabled item does nothing; clicking enabled item selects it.
    click_key(&mut rt, "theme-item-1");
    assert_eq!(rt.state.disabled_clicks, 0);
    assert_eq!(rt.state.selected, Some(2));
    click_key(&mut rt, "theme-item-0");
    assert_eq!(rt.state.selected, Some(0));
}

#[test]
fn radio_group_rtl_single_axis_and_space_enter_selection() {
    #[derive(Default)]
    struct App {
        rtl_sel: Option<usize>,
        horiz_sel: Option<usize>,
        no_ret_sel: Option<usize>,
        selects: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .gap(8.0)
            .child(
                row().dir(Direction::Rtl).child(
                    RadioGroup::new("rtl")
                        .label("اتجاه")
                        .orientation(Orientation::Horizontal)
                        .axis(RovingAxis::Horizontal)
                        .selected_opt(s.rtl_sel)
                        .item(RadioItem::new("a", "الأول"))
                        .item(RadioItem::new("b", "معطل").disabled(true))
                        .item(RadioItem::new("c", "الثالث"))
                        .render_item(|st| row().size(60.0, 24.0).child(text(st.label).a11y_hidden()))
                        .on_select(|s: &mut App, i, _| s.rtl_sel = Some(i))
                        .build(),
                ),
            )
            .child(
                RadioGroup::new("horiz")
                    .label("Unselected group")
                    .axis(RovingAxis::Horizontal)
                    .selected_opt(s.horiz_sel)
                    .item(RadioItem::new("x", "X"))
                    .item(RadioItem::new("y", "Y"))
                    .render_item(|st| row().size(60.0, 24.0).child(text(st.label).a11y_hidden()))
                    .on_select(|s: &mut App, i, _| {
                        s.horiz_sel = Some(i);
                        s.selects += 1;
                    })
                    .build(),
            )
            .child(
                RadioGroup::new("noret")
                    .label("Space only")
                    .press_on_return(false)
                    .selected_opt(s.no_ret_sel)
                    .item(RadioItem::new("s0", "First"))
                    .item(RadioItem::new("s1", "Second"))
                    .render_item(|st| row().size(60.0, 24.0).child(text(st.label).a11y_hidden()))
                    .on_select(|s: &mut App, i, _| s.no_ret_sel = Some(i))
                    .build(),
            )
    }

    let mut rt = Runtime::new(
        App { rtl_sel: Some(0), ..Default::default() },
        view,
        (260.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "rtl").unwrap()["orientation"], "horizontal");

    // RTL: Left moves forward (0 -> 2 skipping disabled 1), Right moves backward (2 -> 0),
    // cross-axis Down is suppressed because axis is Horizontal.
    rt.update(|_, tx| tx.focus("rtl-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.rtl_sel, Some(0), "cross-axis arrow suppressed");
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.rtl_sel, Some(2));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.rtl_sel, Some(0));

    // Space and Enter select focused radio when initially unselected.
    rt.update(|_, tx| tx.focus("horiz-item-0", true));
    settle(&mut rt);
    press_text(&mut rt, " ");
    assert_eq!((rt.state.horiz_sel, rt.state.selects), (Some(0), 1));
    rt.update(|_, tx| tx.focus("horiz-item-1", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert_eq!((rt.state.horiz_sel, rt.state.selects), (Some(1), 2));

    // press_on_return(false) ignores Enter while keeping Space.
    rt.update(|_, tx| tx.focus("noret-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.no_ret_sel, None);
    press_text(&mut rt, " ");
    assert_eq!(rt.state.no_ret_sel, Some(0));
}

#[test]
fn radio_group_disabled_selected_id_items_container_and_standalone_item() {
    #[derive(Default)]
    struct App {
        id_sel: String,
        item_hits: usize,
        group_hits: usize,
        standalone_hits: usize,
        disabled_hits: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut acts = Acts::new();
        acts.press(|s: &mut App| s.item_hits += 1);
        col()
            .gap(8.0)
            .child(
                RadioGroup::new("wrapped")
                    .label("Wrapped")
                    .selected_id((!s.id_sel.is_empty()).then_some(s.id_sel.as_str()))
                    .items_container(col().key("items").gap(4.0))
                    .item(
                        RadioItem::new("one", "One")
                            .visual(el().key("custom-one").size(80.0, 20.0))
                            .with_acts(acts),
                    )
                    .item(
                        RadioItem::new("two", "Two")
                            .description("")
                            .visual(el().key("custom-two").size(80.0, 20.0).help("Two tooltip")),
                    )
                    .on_select(|s: &mut App, _, id| {
                        s.id_sel = id.to_owned();
                        s.group_hits += 1;
                    })
                    .build(),
            )
            .child(
                RadioGroup::new("locked")
                    .label("Locked")
                    .disabled(true)
                    .selected(0)
                    .item(RadioItem::new("a", "A").visual(el().size(80.0, 20.0)))
                    .item(RadioItem::new("b", "B").visual(el().size(80.0, 20.0)))
                    .on_select(|s: &mut App, _, _| s.disabled_hits += 1)
                    .build(),
            )
            .child(
                RadioItem::new("solo", "Solo")
                    .checked(s.standalone_hits > 0)
                    .visual(el().key("solo-radio").size(80.0, 20.0))
                    .on_select(|s: &mut App| s.standalone_hits += 1)
                    .build(),
            )
    }

    let meta_item = RadioItem::new("k", "Label").checked(true).disabled(true);
    assert_eq!((meta_item.id(), meta_item.label(), meta_item.is_checked(), meta_item.is_disabled()), ("k", "Label", true, true));

    let mut rt = Runtime::new(
        App { id_sel: "two".into(), ..Default::default() },
        view,
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let wrapped = find_a11y(&tree, "wrapped").unwrap();
    let items_box = find_a11y(wrapped, "items").expect("items_container preserved");
    assert_eq!(items_box["setSize"], 2);
    let custom_two = find_a11y(items_box, "custom-two").expect("explicit key preserved");
    assert!(has_state(custom_two, "checked"));
    assert!(custom_two["description"].is_null(), "empty description suppresses help fallback");

    // Clicking custom-one fires both per-item Acts and group on_select (chained).
    click_key(&mut rt, "custom-one");
    assert_eq!((rt.state.id_sel.as_str(), rt.state.item_hits, rt.state.group_hits), ("one", 1, 1));

    // Disabled group keeps checked state on item 0 while suppressing focus, click, and keys.
    let locked = find_a11y(&tree, "locked").unwrap();
    assert!(has_state(locked, "disabled"));
    let la = find_a11y(locked, "locked-item-0").unwrap();
    assert!(has_state(la, "checked") && has_state(la, "disabled"));
    assert!(la["actions"].is_null());
    click_key(&mut rt, "locked-item-0");
    click_key(&mut rt, "locked-item-1");
    assert_eq!(rt.state.disabled_hits, 0);

    // Standalone RadioItem activates on Space and Enter.
    let solo = find_a11y(&tree, "solo-radio").unwrap();
    assert_eq!(solo["role"], "radio-button");
    assert!(has_state(solo, "unchecked"));
    rt.update(|_, tx| tx.focus("solo-radio", true));
    settle(&mut rt);
    press_text(&mut rt, " ");
    assert_eq!(rt.state.standalone_hits, 1);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.standalone_hits, 2);
}

#[test]
fn radio_group_empty_and_all_disabled_are_safe() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .child(RadioGroup::new("empty").label("Empty").on_select(|_: &mut (), _, _| {}).build())
            .child(
                RadioGroup::new("all-dis")
                    .label("None enabled")
                    .item(RadioItem::new("a", "A").disabled(true).visual(el().size(40.0, 20.0)))
                    .item(RadioItem::new("b", "B").disabled(true).visual(el().size(40.0, 20.0)))
                    .on_select(|_: &mut (), _, _| {})
                    .build(),
            )
    }

    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(true, 1.0));
    settle(&mut rt);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "empty").unwrap()["role"], "radio-group");
    assert_eq!(find_a11y(&tree, "all-dis").unwrap()["setSize"], 2);
}

#[test]
fn radio_group_aria_disabled_lands_without_selecting_and_no_focus_follows() {
    #[derive(Default)]
    struct App {
        sel: Option<usize>,
        manual: Option<usize>,
        group_aria_hits: usize,
        per_item_hits: usize,
        default_hits: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .gap(8.0)
            .child(
                el().key("def-btn")
                    .role("button")
                    .size(40.0, 20.0)
                    .default_button()
                    .on_press(|s: &mut App| s.default_hits += 1),
            )
            .child(
                RadioGroup::new("rg")
                    .label("Plan")
                    .selected_opt(s.sel)
                    .item(RadioItem::new("free", "Free"))
                    .item(RadioItem::new("pro", "Pro").aria_disabled(true))
                    .item(RadioItem::new("legacy", "Legacy").disabled(true))
                    .item(RadioItem::new("team", "Team"))
                    .render_item(|st| {
                        let tag = if st.aria_disabled { "aria-off" } else { "normal" };
                        row().size(80.0, 20.0).child(text(tag).a11y_hidden())
                    })
                    .on_select(|s: &mut App, i, _| s.sel = Some(i))
                    .build(),
            )
            .child(
                RadioGroup::new("man")
                    .label("Manual")
                    .selected_opt(s.manual)
                    .no_focus_follows()
                    .item(RadioItem::new("a", "A").visual(el().size(60.0, 20.0)))
                    .item(RadioItem::new("b", "B").visual(el().size(60.0, 20.0)))
                    .on_select(|s: &mut App, i, _| s.manual = Some(i))
                    .build(),
            )
            .child(
                RadioGroup::new("ga")
                    .label("Locked")
                    .aria_disabled(true)
                    .item(RadioItem::new("x", "X").visual(el().size(60.0, 20.0)))
                    .item(RadioItem::new("y", "Y").visual(el().size(60.0, 20.0)))
                    .on_select(|s: &mut App, _, _| s.group_aria_hits += 1)
                    .build(),
            )
            .child(
                // No group-level on_select (matches styled RadioGroup / SegmentedControl):
                RadioGroup::new("per-item")
                    .label("Per item")
                    .item(RadioItem::new("p0", "P0").checked(true).visual(el().size(60.0, 20.0)))
                    .item(
                        RadioItem::new("p1", "P1")
                            .aria_disabled(true)
                            .visual(el().size(60.0, 20.0))
                            .on_select(|s: &mut App| s.per_item_hits += 1),
                    )
                    .build(),
            )
    }

    let mut rt = Runtime::new(
        App { sel: Some(0), manual: Some(0), group_aria_hits: 0, per_item_hits: 0, default_hits: 0 },
        view,
        (240.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "rg-item-1").unwrap(), "disabled"));
    assert!(has_state(find_a11y(&tree, "ga").unwrap(), "disabled"));
    assert!(has_state(find_a11y(&tree, "ga-item-0").unwrap(), "disabled"));

    // Down from 0 lands on aria-disabled item 1 without selecting; Space/Enter/click do nothing;
    // next Down skips hard-disabled item 2 and selects item 3.
    rt.update(|_, tx| tx.focus("rg-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("rg-item-1"));
    assert_eq!(rt.state.sel, Some(0), "moving onto aria_disabled must not select");
    press_text(&mut rt, " ");
    press_key(&mut rt, Key::Enter);
    click_key(&mut rt, "rg-item-1");
    assert_eq!(rt.state.sel, Some(0), "activating aria_disabled must not select");
    assert_eq!(rt.state.default_hits, 0, "Enter on aria_disabled radio must not fall through to default_button");
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("rg-item-3"));
    assert_eq!(rt.state.sel, Some(3), "hard-disabled item 2 skipped and item 3 selected");

    // no_focus_follows moves focus on arrow without selecting until Space/Enter.
    rt.update(|_, tx| tx.focus("man-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("man-item-1"));
    assert_eq!(rt.state.manual, Some(0));
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.manual, Some(1));

    // Group-level aria_disabled stays focusable and suppresses selection.
    rt.update(|_, tx| tx.focus("ga-item-0", true));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("ga-item-0"));
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("ga-item-1"));
    press_text(&mut rt, " ");
    assert_eq!(rt.state.group_aria_hits, 0);

    // Without group-level on_select, Enter/Space on an aria_disabled item still blocks default_button.
    rt.update(|_, tx| tx.focus("per-item-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("per-item-item-1"));
    press_key(&mut rt, Key::Enter);
    press_text(&mut rt, " ");
    assert_eq!((rt.state.per_item_hits, rt.state.default_hits), (0, 0));
}