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