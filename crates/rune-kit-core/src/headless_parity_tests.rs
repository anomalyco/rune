//! Parity and backwards-compatibility tests between `rune-kit` styled components / re-exports and
//! the standalone `rune-headless` crate.

use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col, el, row, text};

use crate::headless::{FloatingPlacement, TabItem, Tabs};
use crate::{
    Acts, ButtonSkin, ButtonVariant, Grip, Kit, Placement, SegmentedControl, State, over, popover,
    press_over, root, scrim, scrim_tx,
};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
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

#[test]
fn floating_placement_matches_popover_anchor_rect() {
    let win = (400.0, 300.0);
    let trigger = [20.0, 250.0, 60.0, 270.0];
    let res = FloatingPlacement::new(Placement::BottomStart).gap(4.0).compute(trigger, (100.0, 80.0), win);
    assert_eq!(res.rect, popover::anchor_rect(trigger, (100.0, 80.0), Placement::BottomStart, 4.0, win));
}

#[test]
fn public_reusable_utilities_work_together_for_custom_controls() {
    let k = Kit::neutral(true);
    let skin = ButtonSkin::for_variant(&k, ButtonVariant::Contrast);
    let mut acts = Acts::new();
    assert!(acts.is_empty());
    acts.press(|_: &mut ()| {});
    assert!(!acts.is_empty());

    let custom = skin.paint(&k, el().size(80.0, 28.0), State::Rest, true);
    let custom = k.disabled_dim(k.focus_ring_state(custom, 2.0, 2.0, false), false);
    let _ = acts.apply(custom, true);

    let blended = over(k.c.hover, k.c.bg_base);
    assert!(blended.a >= k.c.bg_base.a);
    let p_over = press_over(k.c.hover, k.c.pressed);
    assert!((0.0..=1.0).contains(&p_over.a));

    let mut grip = Grip::default();
    assert_eq!(grip.press(42usize, Some([0.0, 0.0])), None);
    assert!(grip.is_held());
    assert_eq!(grip.release(), Some(42));
}

#[test]
fn rune_kit_reexports_match_rune_headless_types() {
    let acts: rune_headless::Acts = Acts::new();
    assert!(acts.is_empty());
    let g: rune_headless::grip::Grip<u8> = crate::grip::Grip::Idle;
    assert!(!g.is_held());
    let p: rune_headless::Placement = Placement::BottomStart;
    assert_eq!(p, crate::headless::Placement::BottomStart);
    let _s1: El = scrim("s1", |_: &mut ()| {});
    let _s2: El = scrim_tx("s2", |_: &mut (), _| {});
    let _r: El = root(el(), [_s1, _s2]);
    let _step: rune_headless::list_nav::NavStep = crate::list_nav::NavStep::Down;
    let _step2: crate::headless::list_nav::NavStep = _step;
}

#[test]
fn styled_segmented_tabs_and_headless_tabs_agree_on_a11y_and_navigation() {
    #[derive(Default)]
    struct App {
        styled: usize,
        headless: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                SegmentedControl::new(&["General", "Billing", "Security"], Some(s.styled))
                    .label("Settings")
                    .segment_state(1, State::Disabled)
                    .controls(0, "shared-panel")
                    .controls(1, "shared-panel")
                    .controls(2, "shared-panel")
                    .as_tabs()
                    .on_pick(|s: &mut App, i, _| s.styled = i)
                    .build(&k)
                    .key("styled"),
            )
            .child(
                Tabs::new("headless")
                    .label("Settings")
                    .selected(s.headless)
                    .tab(TabItem::new("general", "General").controls("shared-panel"))
                    .tab(TabItem::new("billing", "Billing").disabled(true).controls("shared-panel"))
                    .tab(TabItem::new("security", "Security").controls("shared-panel"))
                    .render_tab(|st| row().size(70.0, 24.0).child(text(st.label)))
                    .on_select(|s: &mut App, i, _| s.headless = i)
                    .build_tablist(),
            )
            .child(
                col()
                    .key("shared-panel")
                    .role("tabpanel")
                    .label("Settings panel")
                    .size(200.0, 32.0),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (320.0, 180.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let s_list = find_a11y(&tree, "styled").expect("styled tablist");
    let h_list = find_a11y(&tree, "headless-tablist").expect("headless tablist");
    assert_eq!(s_list["role"], "tab-list");
    assert_eq!(s_list["role"], h_list["role"]);
    assert_eq!(s_list["orientation"], "horizontal");
    assert_eq!(s_list["orientation"], h_list["orientation"]);
    assert_eq!(s_list["name"], h_list["name"]);
    assert_eq!(s_list["setSize"], 3);
    assert_eq!(s_list["setSize"], h_list["setSize"]);

    let panel = find_a11y(&tree, "shared-panel").expect("shared tabpanel");
    assert_eq!(panel["role"], "tab-panel");

    for i in 0..3 {
        let st = find_a11y(s_list, &format!("segment{i}")).expect("styled tab");
        let ht = find_a11y(h_list, &format!("headless-tab-{i}")).expect("headless tab");
        assert_eq!(st["role"], "tab");
        assert_eq!(st["role"], ht["role"]);
        assert_eq!(st["name"], ht["name"]);
        assert_eq!(st["position"], i + 1);
        assert_eq!(st["position"], ht["position"]);
        assert_eq!(st["controls"], rune::rune_json::json!(["shared-panel"]));
        assert_eq!(st["controls"], ht["controls"]);
        assert_eq!(has_state(st, "selected"), i == 0);
        assert_eq!(has_state(st, "selected"), has_state(ht, "selected"));
        assert!(!has_state(st, "checked") && !has_state(ht, "checked"));
        assert_eq!(has_state(st, "disabled"), i == 1);
        assert_eq!(has_state(st, "disabled"), has_state(ht, "disabled"));
        if i == 1 {
            assert!(st["actions"].is_null());
            assert!(ht["actions"].is_null());
        }
    }

    // Identical horizontal roving (skipping disabled tab 1, wrap, End, Home).
    rt.update(|_, tx| tx.focus("styled", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.styled, 2);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.styled, 0);
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.styled, 2);
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.styled, 0);

    rt.update(|_, tx| tx.focus("headless-tab-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.headless, 2);
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.headless, 0);
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.headless, 2);
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.headless, 0);
}

#[test]
fn rtl_roving_parity_between_styled_segmented_tabs_and_headless_tabs() {
    #[derive(Default)]
    struct App {
        styled: usize,
        headless: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .dir(Direction::Rtl)
            .gap(8.0)
            .child(
                SegmentedControl::new(&["الأول", "معطل", "الثالث"], Some(s.styled))
                    .label("تبويبات")
                    .segment_state(1, State::Disabled)
                    .as_tabs()
                    .on_pick(|s: &mut App, i, _| s.styled = i)
                    .build(&k)
                    .key("rtl-styled"),
            )
            .child(
                Tabs::new("rtl-h")
                    .label("تبويبات")
                    .selected(s.headless)
                    .tab(TabItem::new("a", "الأول"))
                    .tab(TabItem::new("b", "معطل").disabled(true))
                    .tab(TabItem::new("c", "الثالث"))
                    .render_tab(|st| row().size(64.0, 24.0).child(text(st.label)))
                    .on_select(|s: &mut App, i, _| s.headless = i)
                    .build_tablist(),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (320.0, 140.0), Env::new(true, 1.0));
    settle(&mut rt);

    rt.update(|_, tx| tx.focus("rtl-styled", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.styled, 2, "RTL Left skips disabled tab forward");
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.styled, 0, "RTL Right skips disabled tab backward");

    rt.update(|_, tx| tx.focus("rtl-h-tab-0", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.headless, 2, "headless RTL Left skips disabled tab forward");
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.headless, 0, "headless RTL Right skips disabled tab backward");
}
