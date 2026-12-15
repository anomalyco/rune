use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col, row, text};

use super::SegmentedControl;
use crate::{Kit, State, headless};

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

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn states_of(node: &serde_json::Value) -> Vec<&str> {
    let mut states: Vec<&str> =
        node["states"].as_array().into_iter().flatten().filter_map(|s| s.as_str()).collect();
    states.sort_unstable();
    states
}

fn actions_of(node: &serde_json::Value) -> Vec<&str> {
    let mut actions: Vec<&str> =
        node["actions"].as_array().into_iter().flatten().filter_map(|s| s.as_str()).collect();
    actions.sort_unstable();
    actions
}

#[test]
fn styled_segmented_control_and_headless_segmented_match_radio_a11y_and_roving() {
    #[derive(Default)]
    struct App {
        styled: Option<usize>,
        headless: Option<usize>,
        rtl_styled: usize,
        rtl_headless: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                SegmentedControl::new(&["Day", "Week", "Month"], s.styled)
                    .label("Range")
                    .segment_state(1, State::Disabled)
                    .shortcut(0, "F2")
                    .description(2, "Last 30 days")
                    .controls(0, "range-panel")
                    .on_pick(|s: &mut App, i, _| s.styled = Some(i))
                    .build(&k)
                    .key("styled-seg"),
            )
            .child(
                headless::Segmented::new("headless-seg")
                    .label("Range")
                    .selected_opt(s.headless)
                    .item(
                        headless::SegmentedItem::new("day", "Day")
                            .shortcut("F2")
                            .controls("range-panel"),
                    )
                    .item(headless::SegmentedItem::new("week", "Week").disabled(true))
                    .item(
                        headless::SegmentedItem::new("month", "Month").description("Last 30 days"),
                    )
                    .render_item(|st| row().size(64.0, 24.0).child(text(st.label).a11y_hidden()))
                    .on_select(|s: &mut App, i, _| s.headless = Some(i))
                    .build(),
            )
            .child(
                col()
                    .dir(Direction::Rtl)
                    .gap(4.0)
                    .child(
                        SegmentedControl::new(&["الأول", "معطل", "الثالث"], Some(s.rtl_styled))
                            .label("نطاق")
                            .segment_state(1, State::Disabled)
                            .on_pick(|s: &mut App, i, _| s.rtl_styled = i)
                            .build(&k)
                            .key("rtl-styled-seg"),
                    )
                    .child(
                        headless::Segmented::new("rtl-headless-seg")
                            .label("نطاق")
                            .selected(s.rtl_headless)
                            .item(headless::SegmentedItem::new("a", "الأول"))
                            .item(headless::SegmentedItem::new("b", "معطل").disabled(true))
                            .item(headless::SegmentedItem::new("c", "الثالث"))
                            .render_item(|st| {
                                row().size(64.0, 24.0).child(text(st.label).a11y_hidden())
                            })
                            .on_select(|s: &mut App, i, _| s.rtl_headless = i)
                            .build(),
                    ),
            )
            .child(col().key("range-panel").role("region").label("Panel").size(100.0, 20.0))
    }

    let mut rt = Runtime::new(
        App { styled: Some(0), headless: Some(0), ..Default::default() },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let ss = find_a11y(&tree, "styled-seg").unwrap();
    let hs = find_a11y(&tree, "headless-seg").unwrap();
    assert_eq!(ss["role"], "radio-group");
    assert_eq!(ss["role"], hs["role"]);
    assert_eq!(ss["name"], hs["name"]);
    assert_eq!(ss["setSize"], hs["setSize"]);
    assert!(ss["orientation"].is_null() && hs["orientation"].is_null());

    for i in 0..3 {
        let si = find_a11y(ss, &format!("segment{i}")).unwrap();
        let hi = find_a11y(hs, &format!("headless-seg-item-{i}")).unwrap();
        assert_eq!(si["role"], hi["role"]);
        assert_eq!(si["name"], hi["name"]);
        assert_eq!(si["description"], hi["description"]);
        assert_eq!(si["shortcut"], hi["shortcut"]);
        assert_eq!(si["controls"], hi["controls"]);
        assert_eq!(si["position"], hi["position"]);
        assert_eq!(states_of(si), states_of(hi));
        assert_eq!(actions_of(si), actions_of(hi));
    }

    // Identical horizontal roving skipping disabled segment 1 + Home/End.
    rt.update(|_, tx| tx.focus("styled-seg", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.styled, Some(2));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.styled, Some(0));
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.styled, Some(2));
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.styled, Some(0));

    rt.update(|_, tx| tx.focus("headless-seg-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.headless, Some(2));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.headless, Some(0));
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.headless, Some(2));
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.headless, Some(0));

    // Space / Enter activate focused segment when initially unselected.
    rt.update(|s, tx| {
        s.styled = None;
        s.headless = None;
        tx.focus("styled-seg", true);
    });
    settle(&mut rt);
    press_text(&mut rt, " ");
    assert_eq!(rt.state.styled, Some(0));
    rt.update(|s, tx| {
        s.styled = None;
        tx.focus("styled-seg", true);
    });
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.styled, Some(0));

    rt.update(|_, tx| tx.focus("headless-seg-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.headless, Some(0));

    // RTL roving parity.
    rt.update(|_, tx| tx.focus("rtl-styled-seg", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.rtl_styled, 2);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.rtl_styled, 0);

    rt.update(|_, tx| tx.focus("rtl-headless-seg-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.rtl_headless, 2);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.rtl_headless, 0);
}

#[test]
fn segmented_control_keys_aria_disabled_no_focus_follows_and_look_across_modes() {
    use rune::Color;
    use crate::SegmentedLook;

    const TRACK: Color = Color { r: 0.12, g: 0.14, b: 0.18, a: 1.0 };
    const IND_FILL: Color = Color { r: 0.25, g: 0.45, b: 0.85, a: 1.0 };
    const IND_BORDER: Color = Color { r: 0.9, g: 0.3, b: 0.2, a: 1.0 };
    const ACT_INK: Color = Color { r: 0.98, g: 0.99, b: 1.0, a: 1.0 };
    const INACT_INK: Color = Color { r: 0.55, g: 0.6, b: 0.65, a: 1.0 };
    const TINT_FILL: Color = Color { r: 0.1, g: 0.6, b: 0.3, a: 1.0 };
    const TINT_INK: Color = Color { r: 0.95, g: 1.0, b: 0.95, a: 1.0 };
    const TINT_BORDER: Color = Color { r: 0.2, g: 0.9, b: 0.4, a: 1.0 };

    #[derive(Default)]
    struct App {
        radio: Option<usize>,
        tabs: Option<usize>,
        aria_hits: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut kit_look = Kit::neutral(true);
        kit_look.metrics.segmented_look = Some(SegmentedLook {
            track_fill: TRACK,
            track_border_width: 0.0,
            indicator_fill: IND_FILL,
            indicator_border_width: 1.0,
            indicator_border_color: IND_BORDER,
            active_ink: ACT_INK,
            inactive_ink: INACT_INK,
            flat: true,
            ..SegmentedLook::kit(&kit_look)
        });
        let k = Kit::neutral(true);
        col()
            .w(320.0)
            .gap(8.0)
            // Fixed mode with kit SegmentedLook + per-segment key, aria_disabled, no_focus_follows.
            .child(
                SegmentedControl::new(&["Day", "Week", "Month"], s.radio)
                    .key("fixed-seg")
                    .segment_key(0, "seg-day")
                    .segment_key(1, "seg-week")
                    .segment_aria_disabled(1, true)
                    .no_focus_follows()
                    .on_pick(|s: &mut App, i, _| s.radio = Some(i))
                    .build(&kit_look),
            )
            // Grid (fit) mode with flat(), scrolls(true) key on outermost groove, and active tint/border.
            .child(
                SegmentedControl::new(&["One", "Two"], s.tabs)
                    .key("scroll-fit")
                    .segment_key(0, "tab-one")
                    .segment_key(1, "tab-two")
                    .as_tabs()
                    .scrolls(true)
                    .fit()
                    .flat()
                    .no_focus_follows()
                    .segment_active_tint(1, TINT_FILL, TINT_INK)
                    .segment_active_border(1, TINT_BORDER)
                    .on_pick(|s: &mut App, i, _| s.tabs = Some(i))
                    .build(&k),
            )
            // Fill mode (width(None)) with per-segment active fill/ink/border and explicit look().
            .child(
                SegmentedControl::new(&["Alpha", "Beta"], Some(0))
                    .key("fill-seg")
                    .width(None)
                    .look(SegmentedLook::flat(&k))
                    .segment_active_fill(0, TINT_FILL)
                    .segment_active_ink(0, TINT_INK)
                    .segment_active_border(0, TINT_BORDER)
                    .build(&k),
            )
            // Control-level aria_disabled keeps segments focusable and drops on_pick.
            .child(
                SegmentedControl::new(&["L0", "L1"], Some(0))
                    .key("aria-seg")
                    .aria_disabled(true)
                    .on_pick(|s: &mut App, _, _| s.aria_hits += 1)
                    .build(&k),
            )
    }

    let mut rt = Runtime::new(
        App { radio: Some(0), tabs: Some(1), aria_hits: 0 },
        view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let els = rt.elements();
    let by_key = |key: &str| {
        els.iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let child_under = |root_key: &str, child_key: &str| {
        let root_path = &by_key(root_key).path;
        els.iter().find(|e| {
            e.key.as_deref() == Some(child_key)
                && e.path.starts_with(root_path)
                && e.path.as_bytes().get(root_path.len()) == Some(&b'/')
        })
    };

    // Outermost key on scrolls(true) groove wraps the internal segments scroll viewport.
    let scroll_outer = by_key("scroll-fit");
    assert!(child_under("scroll-fit", "segments").is_some(), "scroll-fit key is on outermost groove");
    assert!(rt.presented_pose(&scroll_outer.path).unwrap().shadows().is_empty(), "flat() omits groove shadow");

    // Fixed mode applies kit SegmentedLook fill/border/ink and flat border instead of shadow.
    let fixed = by_key("fixed-seg");
    assert_eq!(fixed.fill, TRACK);
    let fixed_ind = child_under("fixed-seg", "indicator").unwrap();
    assert_eq!((fixed_ind.fill, fixed_ind.border_color), (IND_FILL, Some(IND_BORDER)));
    assert!(rt.presented_pose(&fixed_ind.path).unwrap().shadows().is_empty());
    assert_eq!(child_under("seg-day", "label").unwrap().text_color, Some(ACT_INK));
    assert_eq!(child_under("seg-week", "label").unwrap().text_color, Some(INACT_INK));

    // Grid (fit) mode applies segment_active_tint + segment_active_border on indicator & label.
    let fit_ind = child_under("scroll-fit", "indicator").unwrap();
    assert_eq!((fit_ind.fill, fit_ind.border_color), (TINT_FILL, Some(TINT_BORDER)));
    let fit_seg1 = child_under("scroll-fit", "tab-two").unwrap();
    let fit_lbl1 = els
        .iter()
        .find(|e| e.key.as_deref() == Some("label") && e.path.starts_with(&fit_seg1.path))
        .unwrap();
    assert_eq!(fit_lbl1.text_color, Some(TINT_INK));

    // Fill mode (width(None)) applies segment_active_fill / ink / border directly on active segment.
    let fill_seg0 = child_under("fill-seg", "segment0").unwrap();
    assert_eq!((fill_seg0.fill, fill_seg0.border_color), (TINT_FILL, Some(TINT_BORDER)));
    let fill_lbl0 = els
        .iter()
        .find(|e| e.key.as_deref() == Some("label") && e.path.starts_with(&fill_seg0.path))
        .unwrap();
    assert_eq!(fill_lbl0.text_color, Some(TINT_INK));

    // no_focus_follows + segment_aria_disabled: Right lands on seg-week without picking,
    // Enter on seg-week does nothing, Right to segment2 still does not pick until Enter.
    let tree = rt.accessibility_json();
    assert!(states_of(find_a11y(&tree, "seg-week").unwrap()).contains(&"disabled"));
    assert!(states_of(find_a11y(&tree, "aria-seg").unwrap()).contains(&"disabled"));

    rt.update(|_, tx| tx.focus("seg-day", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key).as_deref(),
        Some("seg-week")
    );
    assert_eq!(rt.state.radio, Some(0));
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.radio, Some(0), "aria_disabled segment ignores Enter");
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.radio, Some(0), "no_focus_follows waits for Enter");
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.radio, Some(2));

    // as_tabs() + no_focus_follows(): Left moves focus from tab-two to tab-one without picking until Enter.
    rt.update(|_, tx| tx.focus("tab-two", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Left);
    assert_eq!(
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key).as_deref(),
        Some("tab-one")
    );
    assert_eq!(rt.state.tabs, Some(1), "as_tabs no_focus_follows waits for Enter");
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.tabs, Some(0));

    // Control-level aria_disabled stays focusable and drops on_pick.
    rt.update(|_, tx| tx.focus("aria-seg", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.aria_hits, 0);
}