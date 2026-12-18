use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Orientation, Runtime, col, el, row, text};

use super::{Segmented, SegmentedItem, SegmentedMode};
use crate::{RovingAxis, TabActivation};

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
fn segmented_next_selected_handles_required_and_allow_empty() {
    assert_eq!(Segmented::next_selected(None, 1, false), Some(1));
    assert_eq!(Segmented::next_selected(Some(1), 1, false), Some(1));
    assert_eq!(Segmented::next_selected(Some(1), 2, false), Some(2));
    assert_eq!(Segmented::next_selected(None, 1, true), Some(1));
    assert_eq!(Segmented::next_selected(Some(1), 1, true), None);
    assert_eq!(Segmented::next_selected(Some(1), 2, true), Some(2));
}

#[test]
fn segmented_radio_mode_single_select_roving_rtl_and_cross_axis() {
    #[derive(Default)]
    struct App {
        sel: Option<usize>,
        rtl_sel: usize,
        both_sel: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .gap(8.0)
            .child(
                Segmented::new("range")
                    .label("Range")
                    .selected_opt(s.sel)
                    .item(SegmentedItem::new("day", "Day").shortcut("F2").controls("chart"))
                    .item(SegmentedItem::new("week", "Week").disabled(true))
                    .item(SegmentedItem::new("month", "Month").description("Last 30 days"))
                    .render_item(|st| row().size(64.0, 24.0).child(text(st.label).a11y_hidden()))
                    .on_select(|s: &mut App, i, _| s.sel = Segmented::next_selected(s.sel, i, false))
                    .build(),
            )
            .child(
                row().dir(Direction::Rtl).child(
                    Segmented::new("rtl-seg")
                        .label("نطاق")
                        .selected(s.rtl_sel)
                        .item(SegmentedItem::new("a", "يوم"))
                        .item(SegmentedItem::new("b", "معطل").disabled(true))
                        .item(SegmentedItem::new("c", "شهر"))
                        .render_item(|st| row().size(64.0, 24.0).child(text(st.label).a11y_hidden()))
                        .on_select(|s: &mut App, i, _| s.rtl_sel = i)
                        .build(),
                ),
            )
            .child(
                Segmented::new("both-seg")
                    .label("Both axes")
                    .axis(RovingAxis::Both)
                    .selected(s.both_sel)
                    .item(SegmentedItem::new("one", "One"))
                    .item(SegmentedItem::new("two", "Two"))
                    .render_item(|st| row().size(64.0, 24.0).child(text(st.label).a11y_hidden()))
                    .on_select(|s: &mut App, i, _| s.both_sel = i)
                    .build(),
            )
            .child(el().key("chart").role("region").label("Chart").size(100.0, 20.0))
    }

    let item = SegmentedItem::new("id", "Lbl").selected(true).disabled(false);
    assert_eq!((item.id(), item.label(), item.is_selected(), item.is_disabled()), ("id", "Lbl", true, false));

    let mut rt = Runtime::new(
        App { sel: Some(0), rtl_sel: 0, both_sel: 0 },
        view,
        (260.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let range = find_a11y(&tree, "range").unwrap();
    assert_eq!(range["role"], "radio-group");
    assert_eq!(range["name"], "Range");
    assert!(range["orientation"].is_null(), "radio mode omits orientation by default");
    assert_eq!(range["setSize"], 3);

    let s0 = find_a11y(range, "range-item-0").unwrap();
    assert_eq!(s0["role"], "radio-button");
    assert_eq!(s0["position"], 1);
    assert_eq!(s0["shortcut"], "F2");
    assert_eq!(s0["controls"], rune::rune_json::json!(["chart"]));
    assert!(has_state(s0, "checked"));
    assert!(has_state(find_a11y(range, "range-item-1").unwrap(), "disabled"));
    assert_eq!(find_a11y(range, "range-item-2").unwrap()["description"], "Last 30 days");

    // Default Radio mode uses horizontal axis: Up/Down suppressed, Left/Right/Home/End move and select.
    rt.update(|_, tx| tx.focus("range-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.sel, Some(0));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.sel, Some(2));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.sel, Some(0));
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.sel, Some(2));
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.sel, Some(0));

    // RTL inversion skips disabled middle segment.
    rt.update(|_, tx| tx.focus("rtl-seg-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.rtl_sel, 2);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.rtl_sel, 0);

    // Explicit RovingAxis::Both accepts vertical arrows too.
    rt.update(|_, tx| tx.focus("both-seg-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.both_sel, 1);
}

#[test]
fn segmented_tabs_mode_delegates_to_tabs_automatic_and_manual() {
    #[derive(Default)]
    struct App {
        auto_sel: usize,
        manual_sel: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .gap(8.0)
            .child(
                Segmented::new("auto-tabs")
                    .as_tabs()
                    .label("Sections")
                    .selected(s.auto_sel)
                    .item(
                        SegmentedItem::new("gen", "General")
                            .controls("panel")
                            .shortcut("F3")
                            .description(""),
                    )
                    .item(SegmentedItem::new("lock", "Locked").disabled(true))
                    .item(
                        SegmentedItem::new("sec", "Security")
                            .controls("panel")
                            .description("2 alerts"),
                    )
                    .render_item(|st| {
                        row().size(64.0, 24.0).help("General").child(text(st.label).a11y_hidden())
                    })
                    .on_select(|s: &mut App, i, _| s.auto_sel = i)
                    .build(),
            )
            .child(
                Segmented::new("manual-tabs")
                    .mode(SegmentedMode::Tabs)
                    .orientation(Orientation::Vertical)
                    .activation(TabActivation::Manual)
                    .label("Vertical tabs")
                    .selected(s.manual_sel)
                    .item(SegmentedItem::new("t0", "One"))
                    .item(SegmentedItem::new("t1", "Two"))
                    .render_item(|st| row().size(64.0, 24.0).child(text(st.label).a11y_hidden()))
                    .on_select(|s: &mut App, i, _| s.manual_sel = i)
                    .build(),
            )
            .child(el().key("panel").role("tabpanel").label("Detail").size(100.0, 20.0))
    }

    let mut rt = Runtime::new(App::default(), view, (260.0, 180.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let auto_list = find_a11y(&tree, "auto-tabs").unwrap();
    assert_eq!(auto_list["role"], "tab-list");
    assert_eq!(auto_list["orientation"], "horizontal");
    assert_eq!(auto_list["setSize"], 3);

    let t0 = find_a11y(auto_list, "auto-tabs-item-0").unwrap();
    assert_eq!(t0["role"], "tab");
    assert!(has_state(t0, "selected") && !has_state(t0, "checked"));
    assert_eq!(t0["controls"], rune::rune_json::json!(["panel"]));
    assert_eq!(t0["shortcut"], "F3");
    assert!(t0["description"].is_null());
    assert_eq!(find_a11y(auto_list, "auto-tabs-item-2").unwrap()["description"], "2 alerts");

    // Automatic tabs select immediately on arrow move, skipping disabled tab 1.
    rt.update(|_, tx| tx.focus("auto-tabs-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.auto_sel, 2);

    // Manual vertical tabs move focus on Down without selecting until Space/Enter.
    let man_list = find_a11y(&tree, "manual-tabs").unwrap();
    assert_eq!(man_list["orientation"], "vertical");
    rt.update(|_, tx| tx.focus("manual-tabs-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("manual-tabs-item-1"));
    assert_eq!(rt.state.manual_sel, 0, "manual tab does not select on arrow");
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.manual_sel, 1);
}

#[test]
fn segmented_toggle_mode_single_select_deselect_and_multi_toggle() {
    #[derive(Default)]
    struct App {
        align: Option<usize>,
        marks: [bool; 3],
        disabled_hits: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .gap(8.0)
            .child(
                Segmented::new("align")
                    .as_toggle()
                    .label("Alignment")
                    .selected_opt(s.align)
                    .item(SegmentedItem::new("left", "Left"))
                    .item(SegmentedItem::new("center", "Center").disabled(true))
                    .item(SegmentedItem::new("right", "Right"))
                    .render_item(|st| row().size(64.0, 24.0).child(text(st.label).a11y_hidden()))
                    .on_select(|s: &mut App, i, _| {
                        s.align = Segmented::next_selected(s.align, i, true);
                    })
                    .build(),
            )
            .child(
                Segmented::new("fmt")
                    .as_toggle()
                    .label("Format")
                    .press_on_return(false)
                    .item(SegmentedItem::new("b", "Bold").selected(s.marks[0]))
                    .item(SegmentedItem::new("i", "Italic").selected(s.marks[1]))
                    .item(SegmentedItem::new("u", "Underline").selected(s.marks[2]))
                    .render_item(|st| row().size(64.0, 24.0).child(text(st.label).a11y_hidden()))
                    .on_select(|s: &mut App, i, _| s.marks[i] = !s.marks[i])
                    .build(),
            )
            .child(
                Segmented::new("dis-tog")
                    .as_toggle()
                    .label("Locked")
                    .disabled(true)
                    .selected(0)
                    .item(SegmentedItem::new("a", "A").visual(el().size(48.0, 20.0)))
                    .on_select(|s: &mut App, _, _| s.disabled_hits += 1)
                    .build(),
            )
    }

    let mut rt = Runtime::new(
        App { align: Some(0), marks: [true, false, true], disabled_hits: 0 },
        view,
        (260.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let align = find_a11y(&tree, "align").unwrap();
    assert_eq!(align["role"], "group");
    assert_eq!(align["name"], "Alignment");
    assert_eq!(align["setSize"], 3);
    let a0 = find_a11y(align, "align-item-0").unwrap();
    assert_eq!(a0["role"], "button");
    assert!(has_state(a0, "checked"));
    assert!(has_state(find_a11y(align, "align-item-1").unwrap(), "disabled"));
    assert!(has_state(find_a11y(align, "align-item-2").unwrap(), "unchecked"));

    // Toggle mode arrows rove focus WITHOUT toggling aria-pressed; Enter/Space toggles (with allow_empty deselect).
    rt.update(|_, tx| tx.focus("align-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("align-item-2"));
    assert_eq!(rt.state.align, Some(0), "arrow moves focus without changing selection");
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.align, Some(2));
    press_text(&mut rt, " ");
    assert_eq!(rt.state.align, None, "re-activating selected segment clears when allow_empty");

    // Multi-toggle preserves independent per-item selected states; press_on_return(false) keeps Space only.
    let fmt = find_a11y(&tree, "fmt").unwrap();
    assert!(has_state(find_a11y(fmt, "fmt-item-0").unwrap(), "checked"));
    assert!(has_state(find_a11y(fmt, "fmt-item-1").unwrap(), "unchecked"));
    assert!(has_state(find_a11y(fmt, "fmt-item-2").unwrap(), "checked"));
    rt.update(|_, tx| tx.focus("fmt-item-1", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.marks, [true, false, true], "Enter ignored when press_on_return(false)");
    press_text(&mut rt, " ");
    assert_eq!(rt.state.marks, [true, true, true]);
    click_key(&mut rt, "fmt-item-0");
    assert_eq!(rt.state.marks, [false, true, true]);

    // Disabled toggle group suppresses clicks while preserving checked state.
    let dis = find_a11y(&tree, "dis-tog").unwrap();
    assert!(has_state(dis, "disabled"));
    assert!(has_state(find_a11y(dis, "dis-tog-item-0").unwrap(), "checked"));
    click_key(&mut rt, "dis-tog-item-0");
    assert_eq!(rt.state.disabled_hits, 0);
}

#[test]
fn segmented_aria_disabled_and_no_focus_follows_across_modes() {
    #[derive(Default)]
    struct App {
        radio: Option<usize>,
        tabs: Option<usize>,
        toggle: Vec<usize>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .gap(8.0)
            .child(
                Segmented::new("sr")
                    .label("Radio")
                    .selected_opt(s.radio)
                    .no_focus_follows()
                    .item(SegmentedItem::new("r0", "R0"))
                    .item(SegmentedItem::new("r1", "R1").aria_disabled(true))
                    .item(SegmentedItem::new("r2", "R2"))
                    .render_item(|st| {
                        let tag = if st.aria_disabled { "off" } else { st.label };
                        row().size(48.0, 20.0).child(text(tag).a11y_hidden())
                    })
                    .on_select(|s: &mut App, i, _| s.radio = Some(i))
                    .build(),
            )
            .child(
                Segmented::new("st")
                    .as_tabs()
                    .no_focus_follows()
                    .label("Tabs")
                    .selected_opt(s.tabs)
                    .item(SegmentedItem::new("t0", "T0"))
                    .item(SegmentedItem::new("t1", "T1").aria_disabled(true))
                    .item(SegmentedItem::new("t2", "T2"))
                    .render_item(|st| row().size(48.0, 20.0).child(text(st.label).a11y_hidden()))
                    .on_select(|s: &mut App, i, _| s.tabs = Some(i))
                    .build(),
            )
            .child(
                Segmented::new("sg")
                    .as_toggle()
                    .label("Toggle")
                    .item(SegmentedItem::new("g0", "G0"))
                    .item(SegmentedItem::new("g1", "G1").aria_disabled(true))
                    .render_item(|st| row().size(48.0, 20.0).child(text(st.label).a11y_hidden()))
                    .on_select(|s: &mut App, i, _| s.toggle.push(i))
                    .build(),
            )
    }

    let mut rt = Runtime::new(
        App { radio: Some(0), tabs: Some(0), toggle: Vec::new() },
        view,
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Radio mode: arrows move without selecting, land on aria_disabled without selecting.
    rt.update(|_, tx| tx.focus("sr-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("sr-item-1"));
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.radio, Some(0));
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("sr-item-2"));
    assert_eq!(rt.state.radio, Some(0), "no_focus_follows waits for Space/Enter");
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.radio, Some(2));

    // Tabs mode: no_focus_follows implies Manual; aria_disabled lands without activating.
    rt.update(|_, tx| tx.focus("st-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("st-item-1"));
    press_text(&mut rt, " ");
    assert_eq!(rt.state.tabs, Some(0));
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("st-item-2"));
    assert_eq!(rt.state.tabs, Some(0));
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.tabs, Some(2));

    // Toggle mode: aria_disabled item stays focusable and drops activation.
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "sg-item-1").unwrap(), "disabled"));
    rt.update(|_, tx| tx.focus("sg-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("sg-item-1"));
    press_text(&mut rt, " ");
    click_key(&mut rt, "sg-item-1");
    assert!(rt.state.toggle.is_empty());
}

#[test]
fn segmented_tabs_forwards_axis_and_press_on_return() {
    struct App {
        selected: Option<usize>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        Segmented::new("st-ax")
            .as_tabs()
            .axis(RovingAxis::Both)
            .activation(TabActivation::Manual)
            .press_on_return(false)
            .selected_opt(s.selected)
            .item(SegmentedItem::new("a", "A"))
            .item(SegmentedItem::new("b", "B"))
            .render_item(|st| row().size(48.0, 20.0).child(text(st.label).a11y_hidden()))
            .on_select(|a: &mut App, i, _| a.selected = Some(i))
            .build()
    }

    let mut rt = Runtime::new(App { selected: Some(0) }, view, (200.0, 60.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("st-ax-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(focused_key(&rt).as_deref(), Some("st-ax-item-1"));
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.selected, Some(0), "Enter ignored when press_on_return(false)");
    press_text(&mut rt, " ");
    assert_eq!(rt.state.selected, Some(1), "Space still selects");
}
