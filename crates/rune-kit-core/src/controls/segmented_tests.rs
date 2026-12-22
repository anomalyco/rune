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

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn states_of(node: &rune::rune_json::Value) -> Vec<&str> {
    let mut states: Vec<&str> =
        node["states"].as_array().into_iter().flatten().filter_map(|s| s.as_str()).collect();
    states.sort_unstable();
    states
}

fn actions_of(node: &rune::rune_json::Value) -> Vec<&str> {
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
#[test]
fn segmented_control_icon_el_and_icon_with_resolve_ink_sizing_and_a11y() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use rune::{Color, el};

    use crate::SegmentedLook;

    const PUA: &str = "\u{e9b0}";
    const PUA_FIXED: &str = "\u{e9b1}";
    const ACT_INK: Color = Color { r: 0.96, g: 0.97, b: 1.0, a: 1.0 };
    const INACT_INK: Color = Color { r: 0.50, g: 0.55, b: 0.62, a: 1.0 };
    const SEG_ACT_INK: Color = Color { r: 0.20, g: 0.85, b: 0.45, a: 1.0 };
    const FIXED_INK: Color = Color { r: 0.90, g: 0.25, b: 0.30, a: 1.0 };

    fn make_look(k: &Kit) -> SegmentedLook {
        SegmentedLook { active_ink: ACT_INK, inactive_ink: INACT_INK, ..SegmentedLook::kit(k) }
    }

    let k = Kit::neutral(true);
    let look = make_look(&k);
    let record = || {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&seen);
        let cb = move |ink: Color| {
            log.borrow_mut().push(ink);
            text(PUA).key("glyph").color(ink)
        };
        (seen, cb)
    };
    let (sel_calls, sel_cb) = record();
    let (live_calls, live_cb) = record();
    let (dis_calls, dis_cb) = record();
    let (aria_calls, aria_cb) = record();
    let (hover_calls, hover_cb) = record();
    let (oob_calls, oob_cb) = record();
    let _built = SegmentedControl::new(&["A", "B", "C", "D", "E"], Some(0))
        .look(look)
        .segment_active_ink(0, SEG_ACT_INK)
        .segment_state(2, State::Disabled)
        .segment_aria_disabled(3, true)
        .segment_state(4, State::Hover)
        .icon_with(0, sel_cb)
        .icon_with(1, live_cb)
        .icon_with(2, dis_cb)
        .icon_with(3, aria_cb)
        .icon_with(4, hover_cb)
        .icon_el(99, el())
        .icon_with(99, oob_cb)
        .on_pick(|_: &mut (), _, _| {})
        .build(&k);
    assert_eq!(*sel_calls.borrow(), vec![SEG_ACT_INK]);
    assert_eq!(*live_calls.borrow(), vec![INACT_INK, ACT_INK]);
    assert_eq!(*dis_calls.borrow(), vec![INACT_INK]);
    assert_eq!(*aria_calls.borrow(), vec![INACT_INK]);
    assert_eq!(*hover_calls.borrow(), vec![ACT_INK]);
    assert!(oob_calls.borrow().is_empty(), "out-of-bounds icon_with must be a no-op");

    let (static_calls, static_cb) = record();
    let _built = SegmentedControl::new(&["A", "B"], Some(0)).look(look).icon_with(1, static_cb).build(&k);
    assert_eq!(*static_calls.borrow(), vec![INACT_INK]);

    let (same_calls, same_cb) = record();
    let same_look = SegmentedLook { active_ink: ACT_INK, inactive_ink: ACT_INK, ..look };
    let _built = SegmentedControl::new(&["A", "B"], Some(0))
        .look(same_look)
        .icon_with(1, same_cb)
        .on_pick(|_: &mut (), _, _| {})
        .build(&k);
    assert_eq!(*same_calls.borrow(), vec![ACT_INK]);

    // labels_fit treats icon_el and icon_with identically to vector Icons.
    assert!(
        SegmentedControl::new(&["Very long hidden label", "Another long label"], Some(0))
            .icon_el(0, el().size(14.0, 14.0))
            .icon_with(1, |ink| el().size(14.0, 14.0).fill(ink))
            .icon_only(true)
            .width(Some(54.0))
            .labels_fit(&k),
    );
    assert!(SegmentedControl::new(&["", ""], Some(0)).width(Some(60.0)).labels_fit(&k));
    assert!(
        !SegmentedControl::new(&["", ""], Some(0))
            .icon_el(0, el().size(14.0, 14.0))
            .icon_with(1, |ink| el().size(14.0, 14.0).fill(ink))
            .width(Some(60.0))
            .labels_fit(&k),
    );
    assert!(
        !SegmentedControl::new(&["Icon", "Fallback"], Some(0))
            .icon_el(0, el().size(14.0, 14.0))
            .icon_only(true)
            .width(Some(40.0))
            .labels_fit(&k),
    );

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let look = make_look(&k);
        col()
            .gap(8.0)
            .items_start()
            .child(
                row()
                    .key("outer-row")
                    .w(240.0)
                    .h(32.0)
                    .px(8.0)
                    .gap(8.0)
                    .center_y()
                    .hover_group()
                    .child(text("Outside").key("outer-label").grow(1.0))
                    .child(
                        SegmentedControl::new(&["Preview", "Code", "Locked", "Pending"], Some(0))
                            .key("live")
                            .label("View mode")
                            .segment_key(0, "live-sel")
                            .segment_key(1, "live-hover")
                            .segment_key(2, "live-dis")
                            .segment_key(3, "live-aria")
                            .icon_with(0, |ink| text(PUA).key("glyph").color(ink))
                            .icon_with(1, |ink| text(PUA).key("glyph").color(ink))
                            .icon_with(2, |ink| text(PUA).key("glyph").color(ink))
                            .icon_with(3, |ink| text(PUA).key("glyph").color(ink))
                            .icon_only(true)
                            .icon_size(16.0)
                            .segment_size(27.0, 28.0)
                            .segment_active_ink(0, SEG_ACT_INK)
                            .segment_state(2, State::Disabled)
                            .segment_aria_disabled(3, true)
                            .help(1, "Inspect code")
                            .help(2, "")
                            .no_focus_follows()
                            .look(look)
                            .on_pick(|_: &mut (), _, _| {})
                            .build(&k),
                    ),
            )
            .child(
                SegmentedControl::new(&["Swatch", "Glyph"], Some(1))
                    .key("compact")
                    .label("Compact mode")
                    .segment_key(0, "cmp-el")
                    .segment_key(1, "cmp-with")
                    .icon_el(0, el().key("fixed").size(10.0, 10.0).fill(FIXED_INK))
                    .icon_with(1, |ink| text(PUA).key("glyph").color(ink))
                    .icon_only(true)
                    .look(look)
                    .on_pick(|_: &mut (), _, _| {})
                    .build(&k),
            )
            .child(
                SegmentedControl::new(&["Icon", "Fallback"], Some(0))
                    .key("mixed")
                    .icon_el(0, text(PUA_FIXED).key("fixed-pua").color(FIXED_INK))
                    .icon_only(true)
                    .look(look)
                    .build(&k),
            )
    }

    let mut rt = Runtime::new((), view, (360.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);

    let find_key = |rt: &Runtime<()>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let try_sub = |rt: &Runtime<()>, parent_key: &str, suffix: &str| {
        let full = format!("{}/{suffix}", find_key(rt, parent_key).path);
        rt.elements().into_iter().find(|e| e.path == full)
    };
    let find_sub = |rt: &Runtime<()>, parent_key: &str, suffix: &str| {
        try_sub(rt, parent_key, suffix).unwrap_or_else(|| panic!("missing {parent_key}/{suffix}"))
    };
    let assert_centred = |inner: [f32; 4], outer: [f32; 4]| {
        assert!(((inner[0] + inner[2] * 0.5) - (outer[0] + outer[2] * 0.5)).abs() < 0.05);
        assert!(((inner[1] + inner[3] * 0.5) - (outer[1] + outer[3] * 0.5)).abs() < 0.05);
    };

    // Custom segment_size + icon_size, segment_active_ink, hover cross-fade layers, and tooltips.
    assert_eq!((find_key(&rt, "live").rect[2], find_key(&rt, "live").rect[3]), (108.0, 28.0));
    let sel = find_key(&rt, "live-sel");
    let sel_ic = find_sub(&rt, "live-sel", "icon");
    assert_eq!((sel.rect[2], sel.rect[3]), (27.0, 28.0));
    assert_eq!((sel_ic.rect[2], sel_ic.rect[3]), (16.0, 16.0));
    assert_centred(sel_ic.rect, sel.rect);
    assert_eq!(find_sub(&rt, "live-sel", "icon/glyph").text_color, Some(SEG_ACT_INK));
    assert!(try_sub(&rt, "live-sel", "icon/glyph-rest").is_none());
    assert!(try_sub(&rt, "live-sel", "label").is_none());
    assert_eq!(sel.help.as_deref(), Some("Preview"));
    assert_eq!(find_key(&rt, "live-hover").help.as_deref(), Some("Inspect code"));
    assert_eq!(find_key(&rt, "live-dis").help, None);

    let hov_ic = find_sub(&rt, "live-hover", "icon").rect;
    for layer in ["icon/glyph-rest", "icon/glyph-hover"] {
        let lr = find_sub(&rt, "live-hover", layer).rect;
        assert!((0..4).all(|i| (lr[i] - hov_ic[i]).abs() < 0.05), "{layer}: {lr:?} vs {hov_ic:?}");
    }
    let rest_g = find_sub(&rt, "live-hover", "icon/glyph-rest/glyph");
    let hover_g = find_sub(&rt, "live-hover", "icon/glyph-hover/glyph");
    assert_eq!((rest_g.text_color, rest_g.opacity), (Some(INACT_INK), 1.0));
    assert_eq!((hover_g.text_color, hover_g.opacity), (Some(ACT_INK), 0.0));

    // Disabled and aria-disabled segments dim and mount a single inactive glyph (no cross-fade).
    let dis = find_key(&rt, "live-dis");
    let aria = find_key(&rt, "live-aria");
    assert_eq!((dis.layer_opacity, dis.focusable), (0.45, false));
    assert_eq!((aria.layer_opacity, aria.focusable), (0.45, true));
    for seg in ["live-dis", "live-aria"] {
        assert_eq!(find_sub(&rt, seg, "icon/glyph").text_color, Some(INACT_INK));
        assert!(try_sub(&rt, seg, "icon/glyph-rest").is_none());
    }

    // Compact square defaults (28x28) with default 14pt icon slots and fixed-colour icon_el.
    assert_eq!((find_key(&rt, "compact").rect[2], find_key(&rt, "compact").rect[3]), (56.0, 28.0));
    let cmp_el = find_key(&rt, "cmp-el");
    let cmp_el_ic = find_sub(&rt, "cmp-el", "icon");
    assert_eq!((cmp_el.rect[2], cmp_el.rect[3]), (28.0, 28.0));
    assert_eq!((cmp_el_ic.rect[2], cmp_el_ic.rect[3]), (14.0, 14.0));
    assert_centred(cmp_el_ic.rect, cmp_el.rect);
    assert_eq!(find_sub(&rt, "cmp-el", "icon/fixed").fill, FIXED_INK);
    assert!(try_sub(&rt, "cmp-el", "icon/glyph-rest").is_none());
    assert_eq!(find_sub(&rt, "cmp-with", "icon/glyph").text_color, Some(ACT_INK));
    assert!(try_sub(&rt, "cmp-with", "icon/glyph-rest").is_none());

    // Missing glyph under icon_only(true) falls back to showing its visible label.
    assert!(try_sub(&rt, "mixed", "segment0/icon/fixed-pua").is_some());
    assert!(try_sub(&rt, "mixed", "segment0/label").is_none());
    assert!(try_sub(&rt, "mixed", "segment1/icon").is_none());
    assert_eq!(find_sub(&rt, "mixed", "segment1/label").text.as_deref(), Some("Fallback"));

    // Accessibility JSON keeps segment names/states and leaks no glyph nodes or PUA code points.
    let tree = rt.accessibility_json();
    let raw = tree.to_string();
    assert!(!raw.contains(PUA) && !raw.contains("\\ue9b0") && !raw.contains("\\uE9B0"));
    assert!(!raw.contains(PUA_FIXED) && !raw.contains("\\ue9b1") && !raw.contains("\\uE9B1"));
    let live_a11y = find_a11y(&tree, "live").unwrap();
    assert_eq!(live_a11y["role"], "radio-group");
    assert_eq!(find_a11y(live_a11y, "live-sel").unwrap()["name"], "Preview");
    assert_eq!(find_a11y(live_a11y, "live-hover").unwrap()["name"], "Code");
    assert!(states_of(find_a11y(live_a11y, "live-dis").unwrap()).contains(&"disabled"));
    assert!(states_of(find_a11y(live_a11y, "live-aria").unwrap()).contains(&"disabled"));
    for hidden in ["icon", "glyph-rest", "glyph-hover", "glyph", "fixed", "fixed-pua"] {
        assert!(find_a11y(&tree, hidden).is_none(), "{hidden} leaked into a11y tree");
    }

    // Hover cross-fade tracks direct pointer hover only (no keyboard-focus or outer-row leak).
    let step_settle = |rt: &mut Runtime<()>| {
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        // Advance past the default 100 ms hover-exit ease-out tween (not snapped by Commit::Settle).
        rt.frame(0.15);
        rt.frame(1.0 / 60.0);
    };
    rt.update(|_, tx| tx.focus("live-sel", true));
    step_settle(&mut rt);
    press_key(&mut rt, Key::Right);
    step_settle(&mut rt);
    assert!(find_key(&rt, "live-hover").focused);
    assert_eq!(find_sub(&rt, "live-hover", "icon/glyph-rest/glyph").opacity, 1.0);
    assert_eq!(find_sub(&rt, "live-hover", "icon/glyph-hover/glyph").opacity, 0.0);

    let (ox, oy) = rt.find("outer-label").unwrap();
    rt.pointer_move(ox, oy);
    step_settle(&mut rt);
    assert_eq!(find_sub(&rt, "live-hover", "icon/glyph-rest/glyph").opacity, 1.0);
    assert_eq!(find_sub(&rt, "live-hover", "icon/glyph-hover/glyph").opacity, 0.0);

    let (hx, hy) = rt.find("live-hover").unwrap();
    rt.pointer_move(hx, hy);
    step_settle(&mut rt);
    assert_eq!(find_sub(&rt, "live-hover", "icon/glyph-rest/glyph").opacity, 0.0);
    assert_eq!(find_sub(&rt, "live-hover", "icon/glyph-hover/glyph").opacity, 1.0);

    rt.pointer_move(ox, oy);
    step_settle(&mut rt);
    assert_eq!(find_sub(&rt, "live-hover", "icon/glyph-rest/glyph").opacity, 1.0);
    assert_eq!(find_sub(&rt, "live-hover", "icon/glyph-hover/glyph").opacity, 0.0);

    let (ex, ey) = rt.find("cmp-el").unwrap();
    rt.pointer_move(ex, ey);
    step_settle(&mut rt);
    assert_eq!(find_sub(&rt, "cmp-el", "icon/fixed").fill, FIXED_INK);
}

#[test]
fn segmented_control_guards_oob_indices_and_non_finite_widths() {
    use super::Width;
    use crate::controls::{finite_pos, sanitize_opt_width};

    const BAD: [(&str, f32); 3] = [("nan", f32::NAN), ("inf", f32::INFINITY), ("neg-inf", f32::NEG_INFINITY)];
    for &(_, bad) in &BAD {
        assert_eq!(finite_pos(bad), None);
        assert_eq!(sanitize_opt_width(Some(bad), Some(160.0)), Some(160.0));
        assert_eq!(sanitize_opt_width(Some(bad), None), None);
        assert_eq!(SegmentedControl::new(&["A", "B"], Some(0)).width(Some(bad)).width, Width::Default);
    }
    assert_eq!((finite_pos(-0.0), finite_pos(0.0), finite_pos(-12.0), finite_pos(42.5)), (Some(1.0), Some(1.0), Some(1.0), Some(42.5)));
    assert_eq!(sanitize_opt_width(None, Some(160.0)), None);
    assert_eq!(sanitize_opt_width(Some(-5.0), Some(160.0)), Some(1.0));
    assert_eq!(sanitize_opt_width(Some(200.0), Some(160.0)), Some(200.0));
    assert_eq!(SegmentedControl::new(&["A", "B"], Some(0)).width(Some(-8.0)).width, Width::Points(1.0));
    assert_eq!(SegmentedControl::new(&["A", "B"], Some(0)).width(None).width, Width::Fill);

    let guarded = SegmentedControl::new(&["A", "B"], Some(0))
        .segment_state(0, State::Disabled)
        .segment_state(2, State::Hover)
        .segment_state(usize::MAX - 1, State::Focus)
        .segment_state(usize::MAX, State::Disabled);
    assert_eq!(guarded.states, vec![State::Disabled]);
    let empty_labels: &[&str] = &[];
    assert!(SegmentedControl::new(empty_labels, Some(0)).segment_state(0, State::Disabled).states.is_empty());

    let k = Kit::neutral(true);
    let default_fit = SegmentedControl::new(&["A", "B"], Some(0)).labels_fit(&k);
    assert_eq!(SegmentedControl::new(&["A", "B"], Some(0)).width(Some(f32::NAN)).labels_fit(&k), default_fit);
    assert!(!SegmentedControl::new(&["A", "B"], Some(0)).width(Some(0.0)).labels_fit(&k));

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let empty: &[&str] = &[];
        let mut body = col()
            .w(500.0)
            .items_start()
            .gap(4.0)
            .child(SegmentedControl::new(&["A", "B"], Some(1)).width(Some(200.0)).key("in-bounds").build(&k))
            .child(SegmentedControl::new(&["A", "B"], Some(5)).width(Some(200.0)).key("oob-pts").build(&k))
            .child(SegmentedControl::new(&["A", "B"], Some(usize::MAX)).fit().key("oob-fit").build(&k))
            .child(SegmentedControl::new(empty, Some(0)).key("empty-pts").build(&k))
            .child(SegmentedControl::new(&["A", "B"], Some(0)).key("seg-default").build(&k))
            .child(SegmentedControl::new(&["A", "B"], Some(0)).width(Some(1.0)).key("seg-one").build(&k))
            .child(SegmentedControl::new(&["A", "B"], Some(0)).width(Some(0.0)).key("seg-zero").build(&k))
            .child(SegmentedControl::new(&["A", "B"], Some(0)).width(Some(-12.0)).key("seg-neg").build(&k))
            .child(SegmentedControl::new(&["A", "B"], Some(0)).width(None).key("seg-fill").build(&k))
            .child(SegmentedControl::icons_only(&[("A", k.glyph.check), ("B", k.glyph.close)], Some(0)).key("seg-icon-default").build(&k))
            .child(SegmentedControl::icons_only(&[("A", k.glyph.check), ("B", k.glyph.close)], Some(0)).width(Some(f32::NAN)).key("seg-icon-nan").build(&k));
        for &(tag, bad) in &BAD {
            body = body.child(SegmentedControl::new(&["A", "B"], Some(0)).width(Some(bad)).key(format!("seg-{tag}")).build(&k));
        }
        col().w_full().h_full().items_start().child(body)
    }

    let mut rt = Runtime::new((), view, (600.0, 800.0), Env::new(true, 1.0));
    settle(&mut rt);
    let els = rt.elements();
    assert!(els.iter().all(|e| e.rect.iter().all(|v| v.is_finite())));
    let by_key = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));
    let has_indicator = |root_key: &str| {
        let p = &by_key(root_key).path;
        els.iter().any(|e| e.key.as_deref() == Some("indicator") && e.path.starts_with(p) && e.path.as_bytes().get(p.len()) == Some(&b'/'))
    };

    assert!(has_indicator("in-bounds"));
    assert!(!has_indicator("oob-pts") && !has_indicator("oob-fit") && !has_indicator("empty-pts"));
    assert_eq!(by_key("seg-default").rect[2], 232.0);
    for &(tag, _) in &BAD {
        assert_eq!(by_key(&format!("seg-{tag}")).rect[2], 232.0);
    }
    let one_w = by_key("seg-one").rect[2];
    assert_eq!((by_key("seg-zero").rect[2], by_key("seg-neg").rect[2]), (one_w, one_w));
    assert_eq!(by_key("seg-fill").rect[2], 500.0);
    assert_eq!(by_key("seg-icon-nan").rect[2], by_key("seg-icon-default").rect[2]);
}

#[test]
fn controls_sanitize_non_finite_dimensions_and_preserve_fill() {
    use rune::TextEdit;

    #[cfg(feature = "extra-widgets")]
    use crate::{FindBar, FindBarAppearance, ShortcutRecorder, ShortcutRecorderState};
    use crate::{
        DateField, DateFieldState, DateTimeField, DateTimeFieldState, NumberField,
        NumberFieldState, TextArea, TextInput, TimeField, TimeFieldState,
    };

    const BAD: [(&str, f32); 3] = [("nan", f32::NAN), ("inf", f32::INFINITY), ("neg-inf", f32::NEG_INFINITY)];

    #[derive(Default)]
    struct Form {
        edit: TextEdit,
        num: NumberFieldState,
        time: TimeFieldState,
        date: DateFieldState,
        dt: DateTimeFieldState,
        #[cfg(feature = "extra-widgets")]
        shortcut: ShortcutRecorderState,
    }

    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let k = Kit::neutral(true);
        let kf = k.with_fill_fields(true);
        let mut layer = Vec::new();
        let mut body = col()
            .w(500.0)
            .items_start()
            .gap(4.0)
            .child(TimeField::new(&s.time).key("tf-default").build(&k))
            .child(TimeField::new(&s.time).width(Some(1.0)).height(1.0).key("tf-one").build(&k))
            .child(TimeField::new(&s.time).width(Some(-5.0)).height(-5.0).key("tf-neg").build(&k))
            .child(TimeField::new(&s.time).width(None).key("tf-fill").build(&k))
            .child(DateField::new(&s.date).key("df-default").build(&k, &mut layer))
            .child(DateField::new(&s.date).width(Some(1.0)).height(1.0).key("df-one").build(&k, &mut layer))
            .child(DateField::new(&s.date).width(Some(-4.0)).height(-4.0).key("df-neg").build(&k, &mut layer))
            .child(DateField::new(&s.date).width(None).key("df-fill").build(&k, &mut layer))
            .child(DateTimeField::new(&s.dt).key("dt-default").build(&k))
            .child(DateTimeField::new(&s.dt).width(Some(1.0)).height(1.0).key("dt-one").build(&k))
            .child(DateTimeField::new(&s.dt).width(Some(0.0)).height(0.0).key("dt-neg").build(&k))
            .child(DateTimeField::new(&s.dt).width(None).key("dt-fill").build(&k))
            .child(NumberField::new(&s.num).build(&k).key("nf-default"))
            .child(NumberField::new(&s.num).width(Some(1.0)).height(1.0).build(&k).key("nf-one"))
            .child(NumberField::new(&s.num).width(Some(-8.0)).height(-8.0).build(&k).key("nf-neg"))
            .child(NumberField::new(&s.num).width(None).build(&k).key("nf-fill"))
            .child(TextInput::new(&s.edit).leading_icon(k.glyph.search).build(&k).key("ti-default"))
            .child(TextInput::new(&s.edit).leading_icon(k.glyph.search).leading_icon_size(1.0).width(Some(1.0)).height(1.0).build(&k).key("ti-one"))
            .child(TextInput::new(&s.edit).leading_icon(k.glyph.search).leading_icon_size(-4.0).width(Some(-4.0)).height(-4.0).build(&k).key("ti-neg"))
            .child(TextInput::new(&s.edit).width(None).build(&k).key("ti-fill"))
            .child(TextArea::new(&s.edit).build(&k).key("ta-default"))
            .child(TextArea::new(&s.edit).width(Some(1.0)).max_height(1.0).build(&k).key("ta-one"))
            .child(TextArea::new(&s.edit).width(Some(0.0)).max_height(-4.0).build(&k).key("ta-neg"))
            .child(TextArea::new(&s.edit).width(None).build(&k).key("ta-fill"));
        #[cfg(feature = "extra-widgets")]
        {
            body = body
                .child(FindBar::new(&s.edit).key("fb-float-one").width(Some(1.0)).build(&k))
                .child(FindBar::new(&s.edit).key("fb-float-neg").width(Some(-10.0)).build(&k))
                .child(FindBar::new(&s.edit).key("fb-float-fill").width(None).build(&k))
                .child(ShortcutRecorder::new("sr-neg", &s.shortcut, |s: &mut Form| &mut s.shortcut).width(-5.0).build(&k));
        }
        for &(tag, bad) in &BAD {
            body = body
                .child(TimeField::new(&s.time).width(Some(bad)).height(bad).key(format!("tf-{tag}")).build(&k))
                .child(DateField::new(&s.date).width(Some(bad)).height(bad).key(format!("df-{tag}")).build(&k, &mut layer))
                .child(DateTimeField::new(&s.dt).width(Some(bad)).height(bad).key(format!("dt-{tag}")).build(&k))
                .child(NumberField::new(&s.num).width(Some(bad)).height(bad).build(&k).key(format!("nf-{tag}")))
                .child(TextInput::new(&s.edit).leading_icon(k.glyph.search).leading_icon_size(bad).width(Some(bad)).height(bad).build(&k).key(format!("ti-{tag}")))
                .child(TextInput::new(&s.edit).width(Some(bad)).build(&kf).key(format!("ti-kf-{tag}")))
                .child(TextArea::new(&s.edit).width(Some(bad)).max_height(bad).build(&k).key(format!("ta-{tag}")))
                .child(TextArea::new(&s.edit).width(Some(bad)).build(&kf).key(format!("ta-kf-{tag}")));
            #[cfg(feature = "extra-widgets")]
            {
                body = body
                    .child(FindBar::new(&s.edit).key(format!("fb-float-{tag}")).width(Some(bad)).build(&k))
                    .child(FindBar::new(&s.edit).key(format!("fb-inline-{tag}")).appearance(FindBarAppearance::Inline).width(Some(bad)).build(&k))
                    .child(ShortcutRecorder::new(format!("sr-{tag}"), &s.shortcut, |s: &mut Form| &mut s.shortcut).width(bad).build(&k));
            }
        }
        crate::root(col().w_full().h_full().items_start().child(body), layer)
    }

    let mut rt = Runtime::new(Form::default(), view, (600.0, 3200.0), Env::new(true, 1.0));
    settle(&mut rt);
    let els = rt.elements();
    assert!(els.iter().all(|e| e.rect.iter().all(|v| v.is_finite())));
    let by_key = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));
    let size = |key: &str| {
        let r = by_key(key).rect;
        (r[2], r[3])
    };
    let leading_size = |root_key: &str| {
        let p = &by_key(root_key).path;
        let r = els
            .iter()
            .find(|e| e.key.as_deref() == Some("leading") && e.path.starts_with(p) && e.path.as_bytes().get(p.len()) == Some(&b'/'))
            .unwrap_or_else(|| panic!("missing {root_key}/leading"))
            .rect;
        (r[2], r[3])
    };

    for (prefix, default_w) in [("tf", 140.0), ("df", 164.0), ("dt", 260.0), ("nf", 160.0), ("ti", 280.0), ("ta", 280.0)] {
        let def = size(&format!("{prefix}-default"));
        assert_eq!(def.0, default_w, "{prefix}");
        for &(tag, _) in &BAD {
            assert_eq!(size(&format!("{prefix}-{tag}")), def, "{prefix}-{tag}");
        }
        assert_eq!(size(&format!("{prefix}-neg")), size(&format!("{prefix}-one")), "{prefix}-neg");
        assert_eq!(size(&format!("{prefix}-fill")).0, 500.0, "{prefix}-fill");
    }
    assert!(size("nf-neg").1 < size("nf-default").1);
    assert!(size("ta-default").1 > size("ta-one").1);
    let ti_lead = leading_size("ti-default");
    assert_eq!(leading_size("ti-neg"), leading_size("ti-one"));
    assert!(leading_size("ti-neg").0 < ti_lead.0 && leading_size("ti-neg").1 < ti_lead.1);
    #[cfg(feature = "extra-widgets")]
    {
        assert_eq!((size("fb-float-neg").0, size("fb-float-fill").0), (size("fb-float-one").0, 500.0));
        assert_eq!(size("sr-neg-field").0, 1.0);
    }
    for &(tag, _) in &BAD {
        assert_eq!(leading_size(&format!("ti-{tag}")), ti_lead);
        assert_eq!(size(&format!("ti-kf-{tag}")).0, 500.0);
        assert_eq!(size(&format!("ta-kf-{tag}")).0, 500.0);
        #[cfg(feature = "extra-widgets")]
        {
            assert_eq!(size(&format!("fb-float-{tag}")).0, 340.0);
            assert_eq!(size(&format!("fb-inline-{tag}")).0, 500.0);
            assert_eq!(size(&format!("sr-{tag}-field")).0, 240.0);
        }
    }
}

#[test]
fn segmented_look_kit_matches_legacy_paint_and_recessed_lifts_pill() {
    use crate::SegmentedLook;

    let k = Kit::neutral(true);
    let kit = SegmentedLook::kit(&k);
    assert_eq!(
        kit,
        SegmentedLook {
            track_fill: k.c.layer_01,
            track_border_width: 0.5,
            track_border_color: k.c.border_base,
            indicator_fill: k.c.bg_base,
            indicator_border_width: 0.5,
            indicator_border_color: k.c.border_strong,
            indicator_elevated: false,
            hover_fill: k.c.hover,
            active_ink: k.c.text_base,
            inactive_ink: k.c.text_muted,
            flat: false,
        }
    );
    assert_eq!(k.segmented_look(), kit);
    let flat = SegmentedLook::flat(&k);
    assert_eq!(
        (flat.flat, flat.track_border_width, flat.indicator_border_width, flat.indicator_elevated),
        (true, 0.0, 0.0, false)
    );

    for dark in [true, false] {
        let k = Kit::neutral(dark);
        let look = SegmentedLook::recessed(&k);
        let (track, pill) = if dark { (k.c.bg_deep, k.c.layer_02) } else { (k.c.layer_02, k.c.bg_base) };
        assert_eq!((look.track_fill, look.track_border_width, look.track_border_color), (track, 0.5, k.c.border_muted));
        assert_eq!(
            (look.indicator_fill, look.indicator_border_width, look.indicator_border_color),
            (pill, 0.0, k.c.border_strong)
        );
        assert_eq!((look.indicator_elevated, look.hover_fill, look.flat), (true, k.c.hover, false));
        assert_eq!((look.active_ink, look.inactive_ink), (k.c.text_base, k.c.text_muted));
        assert_ne!(look.track_fill, look.indicator_fill, "dark={dark}: groove and pill must differ");
    }
}

#[test]
fn segmented_look_recessed_renders_fit_fill_scroll_and_flat() {
    use rune::Color;
    use crate::SegmentedLook;

    const HOVER: Color = Color { r: 0.3, g: 0.6, b: 0.9, a: 1.0 };
    struct Dark(bool);
    fn view(s: &Dark, _: &mut Cx<Dark>) -> El {
        let mut k = Kit::neutral(s.0);
        let recessed = SegmentedLook::recessed(&k);
        k.metrics.segmented_look = Some(recessed);
        col()
            .w(320.0)
            .gap(8.0)
            .child(SegmentedControl::new(&["A", "B"], Some(0)).key("fit").fit().build(&k))
            .child(SegmentedControl::new(&["A", "B"], Some(0)).key("fill").width(None).build(&k))
            .child(SegmentedControl::new(&["A", "B"], Some(0)).key("scroll").fit().scrolls(true).build(&k))
            .child(SegmentedControl::new(&["A", "B"], Some(0)).key("flat").fit().flat().build(&k))
            .child(
                SegmentedControl::new(&["A", "B"], Some(0))
                    .key("hover")
                    .width(None)
                    .look(SegmentedLook { hover_fill: HOVER, ..recessed })
                    .segment_state(1, State::Hover)
                    .build(&k),
            )
    }
    for dark in [true, false] {
        let mut k = Kit::neutral(dark);
        let recessed = SegmentedLook::recessed(&k);
        k.metrics.segmented_look = Some(recessed);
        let expected: Vec<_> = k.shadow_layers(&k.elevation.elements).collect();
        let mut rt = Runtime::new(Dark(dark), view, (360.0, 260.0), Env::new(dark, 1.0));
        settle(&mut rt);
        let els = rt.elements();
        let by_key =
            |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));
        let child_under = |root_key: &str, child_key: &str| {
            let root_path = &by_key(root_key).path;
            els.iter().find(|e| {
                e.key.as_deref() == Some(child_key)
                    && e.path.starts_with(root_path)
                    && e.path.as_bytes().get(root_path.len()) == Some(&b'/')
            })
        };
        for key in ["fit", "fill", "scroll"] {
            let groove = by_key(key);
            assert_eq!(groove.fill, recessed.track_fill, "{key} groove fill (dark={dark})");
            let shadows = rt.presented_pose(&groove.path).unwrap().shadows().to_vec();
            assert!(shadows.iter().any(|s| s.spread == 0.5 && s.color == recessed.track_border_color), "{key} border");
        }
        for (root, child) in [("fit", "indicator"), ("fill", "segment0"), ("scroll", "indicator")] {
            let pill = child_under(root, child).unwrap();
            assert_eq!((pill.fill, pill.border_color), (recessed.indicator_fill, None), "{root}/{child}");
            assert_eq!(rt.presented_pose(&pill.path).unwrap().shadows(), expected.as_slice(), "{root}/{child}");
        }
        assert!(child_under("scroll", "segments").is_some());
        assert!(rt.presented_pose(&by_key("flat").path).unwrap().shadows().is_empty());
        assert!(rt.presented_pose(&child_under("flat", "indicator").unwrap().path).unwrap().shadows().is_empty());
        assert_eq!(child_under("hover", "segment1").unwrap().fill, HOVER);
    }
}
