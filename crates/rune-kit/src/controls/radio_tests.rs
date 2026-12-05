use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col, el, row, text};

use super::{RadioGroup, RadioItem};
use crate::{Kit, headless};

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
fn styled_and_headless_radio_group_match_a11y_and_roving_navigation() {
    #[derive(Default)]
    struct App {
        styled: Option<usize>,
        headless: Option<usize>,
        rtl_styled: usize,
        rtl_headless: usize,
        solo_styled: usize,
        solo_headless: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                RadioGroup::new()
                    .label("Theme")
                    .description("How windows look")
                    .item(
                        RadioItem::new("Light", s.styled == Some(0))
                            .on_select(|s: &mut App| s.styled = Some(0)),
                    )
                    .item(RadioItem::new("Auto", s.styled == Some(1)).disabled(true))
                    .item(
                        RadioItem::new("Dark", s.styled == Some(2))
                            .description("Easier at night")
                            .on_select(|s: &mut App| s.styled = Some(2)),
                    )
                    .build(&k)
                    .key("styled-rg"),
            )
            .child(
                headless::RadioGroup::new("headless-rg")
                    .label("Theme")
                    .description("How windows look")
                    .selected_opt(s.headless)
                    .items_container(col().key("items").gap(4.0))
                    .item(headless::RadioItem::new("light", "Light"))
                    .item(headless::RadioItem::new("auto", "Auto").disabled(true))
                    .item(
                        headless::RadioItem::new("dark", "Dark").description("Easier at night"),
                    )
                    .render_item(|st| row().size(80.0, 20.0).child(text(st.label).a11y_hidden()))
                    .on_select(|s: &mut App, i, _| s.headless = Some(i))
                    .build(),
            )
            .child(
                row()
                    .dir(Direction::Rtl)
                    .child(
                        RadioGroup::new()
                            .label("RTL")
                            .item(
                                RadioItem::new("First", s.rtl_styled == 0)
                                    .on_select(|s: &mut App| s.rtl_styled = 0),
                            )
                            .item(RadioItem::new("Skip", s.rtl_styled == 1).disabled(true))
                            .item(
                                RadioItem::new("Last", s.rtl_styled == 2)
                                    .on_select(|s: &mut App| s.rtl_styled = 2),
                            )
                            .build(&k)
                            .key("rtl-styled"),
                    )
                    .child(
                        headless::RadioGroup::new("rtl-headless")
                            .label("RTL")
                            .selected(s.rtl_headless)
                            .item(headless::RadioItem::new("a", "First"))
                            .item(headless::RadioItem::new("b", "Skip").disabled(true))
                            .item(headless::RadioItem::new("c", "Last"))
                            .render_item(|st| {
                                row().size(60.0, 20.0).child(text(st.label).a11y_hidden())
                            })
                            .on_select(|s: &mut App, i, _| s.rtl_headless = i)
                            .build(),
                    ),
            )
            .child(
                RadioItem::new("Solo", s.solo_styled > 0)
                    .on_select(|s: &mut App| s.solo_styled += 1)
                    .build(&k)
                    .key("solo-styled"),
            )
            .child(
                headless::RadioItem::new("solo", "Solo")
                    .checked(s.solo_headless > 0)
                    .visual(el().size(80.0, 20.0))
                    .on_select(|s: &mut App| s.solo_headless += 1)
                    .build()
                    .key("solo-headless"),
            )
    }

    let mut rt = Runtime::new(
        App { styled: Some(0), headless: Some(0), ..Default::default() },
        view,
        (360.0, 360.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let sg = find_a11y(&tree, "styled-rg").unwrap();
    let hg = find_a11y(&tree, "headless-rg").unwrap();
    assert_eq!(sg["role"], "radio-group");
    assert_eq!(sg["role"], hg["role"]);
    assert_eq!(sg["name"], hg["name"]);
    assert_eq!(sg["description"], hg["description"]);
    assert!(sg["orientation"].is_null() && hg["orientation"].is_null());

    for i in 0..3 {
        let si = find_a11y(sg, &format!("item{i}")).unwrap();
        let hi = find_a11y(hg, &format!("headless-rg-item-{i}")).unwrap();
        assert_eq!(si["role"], hi["role"]);
        assert_eq!(si["name"], hi["name"]);
        assert_eq!(si["description"], hi["description"]);
        assert_eq!(si["position"], hi["position"]);
        assert_eq!(states_of(si), states_of(hi));
        assert_eq!(actions_of(si), actions_of(hi));
    }

    // Identical arrow/Home/End roving skipping disabled item 1.
    rt.update(|_, tx| tx.focus("styled-rg", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.styled, Some(2));
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.styled, Some(0));
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.styled, Some(2));
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.styled, Some(0));

    rt.update(|_, tx| tx.focus("headless-rg-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.headless, Some(2));
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.headless, Some(0));
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.headless, Some(2));
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.headless, Some(0));

    // Identical RTL Left/Right roving.
    rt.update(|_, tx| tx.focus("rtl-styled", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.rtl_styled, 2);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.rtl_styled, 0);

    rt.update(|_, tx| tx.focus("rtl-headless-item-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.rtl_headless, 2);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.rtl_headless, 0);

    // Standalone RadioItem parity for Space and Enter.
    rt.update(|_, tx| tx.focus("solo-styled", true));
    settle(&mut rt);
    press_text(&mut rt, " ");
    press_key(&mut rt, Key::Enter);
    rt.update(|_, tx| tx.focus("solo-headless", true));
    settle(&mut rt);
    press_text(&mut rt, " ");
    press_key(&mut rt, Key::Enter);
    assert_eq!((rt.state.solo_styled, rt.state.solo_headless), (2, 2));
}