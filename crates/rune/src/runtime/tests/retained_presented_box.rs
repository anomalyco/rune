//! Regression tests for `#5363`: `drawn_box`, `link_at`, and sibling presented-pose geometry &
//! clip queries (`link_drawn_rect`, `hovered_link`, `link_states`, `node_contains`, `shown_box`,
//! `word_at_point`, `element_at`, `find`, `find_shown`, `find_click_point`, `presented`,
//! `elements`) after presenter-only or `PoseOnly` retained-layer scroll and translation without a
//! full `RuntimeCore::build()`.

use std::cell::Cell;
use std::rc::Rc;

use rune_motion::Vec2;

use super::*;
use crate::el::ScrollSpec;
use crate::present::{
    PopulatedRange, PoseFastPathEffect, PropertyUpdate, RetainedLayerId, RetainedLayerSpec,
    ScrollConfig,
};
use crate::text::Link;
use crate::tok::TextStyle;
use crate::{ClickError, Color, GesturePhase, WheelEvent, text};

const BG: Color = Color { r: 0.08, g: 0.10, b: 0.14, a: 1.0 };

fn approx_rect(got: [f32; 4], want: [f32; 4], label: &str) {
    for (axis, (g, w)) in got.into_iter().zip(want).enumerate() {
        assert!(
            (g - w).abs() < 0.05,
            "{label}: axis {axis} got {g}, want {w} (got={got:?}, want={want:?})"
        );
    }
}

fn node_idx<S>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn arm_pose_headless<S>(rt: &mut Runtime<S>, target_px: [u32; 2]) {
    let frame = rt.present_latest_frame().expect("latest presented frame");
    let (armed, _) = rt
        .core()
        .paint
        .present
        .as_deref()
        .expect("present bridge")
        .plan_arm_single_layer(&frame, target_px, 1, 1)
        .expect("retained scroll layer must be pose-armable");
    let effect = rt
        .core_mut()
        .paint
        .present
        .as_deref_mut()
        .expect("present bridge")
        .commit_armed_pose(armed);
    assert_eq!(effect, PoseFastPathEffect::None);
}

fn step_pose_wheel<S>(rt: &mut Runtime<S>, target_px: [u32; 2], wheel_dy: f32, phase: GesturePhase) -> f32 {
    rt.wheel_event(
        WheelEvent::new(0.0, wheel_dy)
            .at(80.0, 100.0)
            .phase(phase)
            .precise(true)
            .notch(false),
    );
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
    let plan = rt
        .core_mut()
        .step_retained_pose_only(target_px, 1, 1)
        .expect("wheel inside painted coverage must admit PosePlan");
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .expect("present bridge")
        .note_pose_submit_succeeded(plan.encoded_frame_id);
    rt.present_latest_frame()
        .and_then(|f| f.layer(RetainedLayerId(1)).map(|l| l.snapped_scroll_offset.y))
        .expect("sampled retained scroll offset")
}

#[test]
fn retained_pose_only_scroll_updates_drawn_box_link_at_hover_and_click() {
    struct State {
        views: Rc<Cell<u64>>,
        clicked: Vec<String>,
        clicked_rect: Option<[f32; 4]>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let rows = (0..10).map(|i| {
            let a_id = format!("alpha-{i}");
            let b_id = format!("beta-{i}");
            el().key(format!("row-{i}"))
                .size(200.0, 36.0)
                .child(
                    text("Open alpha or beta now")
                        .key(format!("links-{i}"))
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .color(Color::WHITE)
                        .w(200.0)
                        .selectable(true)
                        .link(Link::new(5..10, a_id))
                        .link(Link::new(14..18, b_id))
                        .on_link(|st: &mut State, id, tx| {
                            st.clicked.push(id.to_owned());
                            st.clicked_rect = tx.link_rect();
                        }),
                )
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 420.0), 0.0),
        );
        el().w_full().h_full().fill(BG).child(
            col()
                .key("scroller")
                .absolute(20.0, 40.0)
                .size(200.0, 160.0)
                .scroll(ScrollSpec::default())
                .gap(4.0)
                .children(rows)
                .retained_layer(spec),
        )
    }

    let views = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State {
            views: Rc::clone(&views),
            clicked: Vec::new(),
            clicked_rect: None,
        },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    arm_pose_headless(&mut rt, [320, 240]);

    let scroller_i = node_idx(&rt, "scroller");
    let t2_i = node_idx(&rt, "links-2");
    let t4_i = node_idx(&rt, "links-4");
    let t2_id = rt.core().tree.nodes[t2_i].id;

    let scroller_box0 = rt.core().drawn_box(scroller_i);
    let base_box2 = rt.core().drawn_box(t2_i);
    let base_box4 = rt.core().drawn_box(t4_i);
    let boxes2 = rt.core().link_boxes(t2_i, base_box2);
    let base_a2 = boxes2.iter().find(|&&(k, _)| k == 0).unwrap().1;
    let base_b2 = boxes2.iter().find(|&&(k, _)| k == 1).unwrap().1;
    let base_a4 = rt.core().link_boxes(t4_i, base_box4).iter().find(|&&(k, _)| k == 0).unwrap().1;
    let a2_cx = (base_a2[0] + base_a2[2]) * 0.5;
    let a2_cy0 = (base_a2[1] + base_a2[3]) * 0.5;
    let gap2_x = (base_a2[2] + base_b2[0]) * 0.5;
    let a4_cx = (base_a4[0] + base_a4[2]) * 0.5;
    let a4_cy0 = (base_a4[1] + base_a4[3]) * 0.5;

    assert_eq!(rt.core().link_at(t2_i, a2_cx, a2_cy0), Some(0));
    assert_eq!(rt.core().link_at(t2_i, gap2_x, a2_cy0), None);

    let views0 = views.get();
    let build_gen0 = rt.core().tree.build_gen;

    // 1. Positive scroll delta (scroll down -> content moves up by `off1`) with ZERO rebuilds.
    let off1 = step_pose_wheel(&mut rt, [320, 240], -56.0, GesturePhase::Began);
    assert!(off1 > 40.0, "expected positive scroll offset, got {off1}");
    assert_eq!(views.get(), views0, "pose-only scroll must not rebuild view()");
    assert_eq!(rt.core().tree.build_gen, build_gen0, "pose-only scroll must not re-run build()");

    // Scroll viewport container itself stays stationary while descendants shift by -off1.
    approx_rect(rt.core().drawn_box(scroller_i), scroller_box0, "scroller viewport box");
    approx_rect(
        rt.core().drawn_box(t2_i),
        [base_box2[0], base_box2[1] - off1, base_box2[2], base_box2[3] - off1],
        "t2 drawn_box after positive pose-only scroll",
    );
    approx_rect(
        rt.core().drawn_box(t4_i),
        [base_box4[0], base_box4[1] - off1, base_box4[2], base_box4[3] - off1],
        "t4 drawn_box after positive pose-only scroll",
    );

    let a2_cy1 = a2_cy0 - off1;
    let a4_cy1 = a4_cy0 - off1;
    assert_eq!(rt.core().link_at(t2_i, a2_cx, a2_cy1), Some(0), "hit at presented scrolled link");
    assert_eq!(rt.core().link_at(t2_i, a2_cx, a2_cy0), None, "miss at stale pre-scroll y");
    assert_eq!(rt.core().link_at(t2_i, gap2_x, a2_cy1), None, "miss on space between links");
    assert_eq!(rt.core().link_at(t4_i, a4_cx, a4_cy1), Some(0), "previously off-screen row scrolled into view hits");
    assert_eq!(rt.core().link_at(t4_i, a4_cx, a4_cy0), None, "stale off-screen position misses");

    let want_rect1 = [
        base_a2[0],
        base_a2[1] - off1,
        (base_a2[2] - base_a2[0]).max(0.0),
        (base_a2[3] - base_a2[1]).max(0.0),
    ];
    approx_rect(
        rt.core().link_drawn_rect(t2_i, 0, Some((a2_cx, a2_cy1))).expect("link_drawn_rect"),
        want_rect1,
        "link_drawn_rect after positive pose-only scroll",
    );

    // 2. Negative scroll delta (scroll back up -> smaller offset `off2`) with ZERO rebuilds.
    let off2 = step_pose_wheel(&mut rt, [320, 240], 28.0, GesturePhase::Moved);
    assert!(off2 > 10.0 && off2 < off1 - 10.0, "expected reversed scroll offset, got off1={off1} off2={off2}");
    assert_eq!(views.get(), views0, "negative pose-only scroll must not rebuild view()");
    assert_eq!(rt.core().tree.build_gen, build_gen0, "negative pose-only scroll must not re-run build()");

    approx_rect(
        rt.core().drawn_box(t2_i),
        [base_box2[0], base_box2[1] - off2, base_box2[2], base_box2[3] - off2],
        "t2 drawn_box after negative pose-only scroll",
    );
    let a2_cy2 = a2_cy0 - off2;
    assert_eq!(rt.core().link_at(t2_i, a2_cx, a2_cy2), Some(0), "hit at reversed presented link");
    assert_eq!(rt.core().link_at(t2_i, a2_cx, a2_cy1), None, "miss at prior deep-scroll y");
    assert_eq!(rt.core().link_at(t2_i, a2_cx, a2_cy0), None, "miss at initial capture y");

    // 3. Hover and click at the pose-only presented coordinates before any rebuild!
    rt.observe_pointer(a2_cx, a2_cy0);
    assert_ne!(rt.core().hovered_link(), Some((t2_id, 0)), "stale pre-scroll y must not hover t2 link");

    rt.observe_pointer(a2_cx, a2_cy2);
    assert_eq!(rt.core().hovered_link(), Some((t2_id, 0)), "presented scrolled y must hover t2 link");
    assert_eq!(rt.core().link_states(t2_i).0, Some(0), "link_states must report hovered link");

    rt.pointer_down(a2_cx, a2_cy2);
    rt.pointer_up(a2_cx, a2_cy2);
    rt.frame(0.0);
    assert_eq!(rt.state.clicked, vec!["alpha-2"]);
    let want_rect2 = [
        base_a2[0],
        base_a2[1] - off2,
        (base_a2[2] - base_a2[0]).max(0.0),
        (base_a2[3] - base_a2[1]).max(0.0),
    ];
    approx_rect(
        rt.state.clicked_rect.expect("tx.link_rect() on click"),
        want_rect2,
        "tx.link_rect() after pose-only scroll click",
    );
}

#[test]
fn retained_presenter_scroll_and_translation_respect_clipped_edges_and_sibling_queries() {
    #[derive(Default)]
    struct State {
        clicked: Vec<String>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let rows = (0..8).map(|i| {
            let link_id = format!("link-{i}");
            col()
                .key(format!("row-{i}"))
                .size(200.0, 56.0)
                .child(
                    text("Alpha link target")
                        .key(format!("rich-{i}"))
                        .font(TextStyle::new(14.0, 400.0).lh(24.0))
                        .color(Color::WHITE)
                        .w(200.0)
                        .link(Link::new(0..10, link_id))
                        .on_link(|s: &mut State, id, _| s.clicked.push(id.to_owned())),
                )
                .child(
                    // Non-interactive descendant (not in content.targets) to verify sibling queries.
                    text(format!("hello row{i}"))
                        .key(format!("plain-{i}"))
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .color(Color::WHITE)
                        .w(200.0),
                )
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(7)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(-80.0, 480.0), 0.0),
        );
        el().w_full().h_full().fill(BG).child(
            col()
                .key("scroller")
                .absolute(20.0, 40.0)
                .size(200.0, 160.0)
                .scroll(ScrollSpec::default())
                .gap(4.0)
                .children(rows)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let scroller_i = node_idx(&rt, "scroller");
    let rich0_i = node_idx(&rt, "rich-0");
    let plain0_i = node_idx(&rt, "plain-0");
    let rich0_id = rt.core().tree.nodes[rich0_i].id;

    let scroller_box0 = rt.core().drawn_box(scroller_i);
    let base_rich0 = rt.core().drawn_box(rich0_i);
    let base_plain0 = rt.core().drawn_box(plain0_i);
    let base_link0 = rt.core().link_boxes(rich0_i, base_rich0)[0].1;
    let lx = (base_link0[0] + base_link0[2]) * 0.5;
    let base_ly = (base_link0[1] + base_link0[3]) * 0.5;
    let plain_x = base_plain0[0] + 12.0;
    let base_plain_y = (base_plain0[1] + base_plain0[3]) * 0.5;
    let build_gen0 = rt.core().tree.build_gen;

    // 1. Scroll so link-0 straddles the scroller's top clip edge at y = 40.0!
    let straddle_dy = (base_link0[1] + base_link0[3]) * 0.5 - 40.0;
    assert!(
        rt.present_send_property(PropertyUpdate::ScrollDelta {
            id: RetainedLayerId(7),
            delta: Vec2::new(0.0, straddle_dy),
        })
        .is_some()
    );
    assert_eq!(rt.core().tree.build_gen, build_gen0, "presenter scroll must skip build()");

    let moved_link0 = rt.core().link_boxes(rich0_i, rt.core().drawn_box(rich0_i))[0].1;
    assert!(
        moved_link0[1] < 40.0 && moved_link0[3] > 40.0,
        "link-0 must straddle top clip y=40, got {moved_link0:?}"
    );
    let inside_y = (40.0 + moved_link0[3]) * 0.5;
    let outside_y = (moved_link0[1] + 40.0) * 0.5;

    // Inside clip edge: hover, link_at, node_contains, word_at_point, shown_box, find_click_point, elements all hit!
    assert_eq!(rt.core().link_at(rich0_i, lx, inside_y), Some(0));
    assert!(rt.core().node_contains(rich0_i, lx, inside_y));
    assert!(rt.core().word_at_point(lx, inside_y).is_some());
    rt.observe_pointer(lx, inside_y);
    assert_eq!(rt.core().hovered_link(), Some((rich0_id, 0)));

    let shown0 = rt.core().shown_box(rich0_i).expect("partially visible rich-0 has shown_box");
    assert!(shown0[1] >= 40.0 - 0.05, "shown_box top must clamp to scroller clip 40, got {shown0:?}");
    let (_, click_y) = rt.core().find_click_point("link-0").expect("straddling link-0 is clickable");
    assert!(click_y >= 40.0 && click_y <= 200.0, "click point must lie inside scroller clip, got {click_y}");
    let el_link0 = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("link-0"))
        .expect("link-0 in elements()");
    assert!(
        (el_link0.rect[1] - moved_link0[1]).abs() < 0.05 && el_link0.visible[1] >= 40.0 - 0.05,
        "elements() must report shifted rect and clipped visible: {el_link0:?}"
    );

    // Outside top clip edge (y < 40.0): clipped out of hover, click, node_contains, word_at_point, element_at!
    assert!(!rt.core().node_contains(rich0_i, lx, outside_y), "clipped-out half must fail node_contains");
    assert_eq!(rt.core().word_at_point(lx, outside_y), None, "clipped-out half must miss word_at_point");
    assert_ne!(
        rt.element_at(lx, outside_y).and_then(|p| p.key().map(str::to_owned)),
        Some("rich-0".to_owned()),
        "clipped-out half must not pick rich-0"
    );
    rt.observe_pointer(lx, outside_y);
    assert_eq!(rt.core().hovered_link(), None, "clipped-out half must not hover link");

    // 2. Scroll rich-0 & plain-0 completely above y = 40.0 -> hidden from shown_box / find_click_point / find_shown.
    assert!(
        rt.present_send_property(PropertyUpdate::ScrollDelta {
            id: RetainedLayerId(7),
            delta: Vec2::new(0.0, 120.0),
        })
        .is_some()
    );
    assert_eq!(rt.core().shown_box(rich0_i), None);
    assert!(matches!(
        rt.core().find_click_point("link-0"),
        Err(ClickError::NotVisible { .. })
    ));
    assert!(rt.core().find_shown("plain-0").is_err());

    // 3. Negative net scroll offset (scroll_offset.y = -32.0 -> content moves DOWN by +32.0)!
    let back_delta = -(straddle_dy + 120.0 + 32.0);
    assert!(
        rt.present_send_property(PropertyUpdate::ScrollDelta {
            id: RetainedLayerId(7),
            delta: Vec2::new(0.0, back_delta),
        })
        .is_some()
    );
    assert_eq!(rt.core().tree.build_gen, build_gen0, "negative presenter scroll must skip build()");
    approx_rect(
        rt.core().drawn_box(rich0_i),
        [base_rich0[0], base_rich0[1] + 32.0, base_rich0[2], base_rich0[3] + 32.0],
        "rich-0 drawn_box at negative scroll offset (-32 -> +32pt down)",
    );
    approx_rect(
        rt.core().drawn_box(plain0_i),
        [base_plain0[0], base_plain0[1] + 32.0, base_plain0[2], base_plain0[3] + 32.0],
        "non-interactive plain-0 drawn_box at negative scroll offset",
    );
    assert_eq!(rt.core().link_at(rich0_i, lx, base_ly + 32.0), Some(0));
    assert_eq!(rt.core().link_at(rich0_i, lx, base_ly), None);

    // Sibling queries on non-interactive descendant `plain-0`: word_at_point, element_at, presented, find.
    let word = rt
        .core()
        .word_at_point(plain_x, base_plain_y + 32.0)
        .expect("word_at_point at presented shifted plain-0");
    assert_eq!(word.word, "hello");
    assert_ne!(
        rt.core().word_at_point(plain_x, base_plain_y).map(|w| w.word),
        Some("hello".to_owned()),
        "stale pre-scroll y must not hit plain-0 word"
    );
    let picked = rt
        .element_at(plain_x, base_plain_y + 32.0)
        .expect("element_at shifted plain-0");
    assert_eq!(picked.key(), Some("plain-0"));
    approx_rect(
        picked.rect(),
        [
            base_plain0[0],
            base_plain0[1] + 32.0,
            base_plain0[2] - base_plain0[0],
            base_plain0[3] - base_plain0[1],
        ],
        "Picked::rect for shifted non-interactive descendant",
    );
    let (pres_rect, _) = rt.presented("plain-0").expect("presented plain-0");
    approx_rect(pres_rect, picked.rect(), "presented() rect for shifted plain-0");
    let (_, found_y) = rt.find("plain-0").expect("find plain-0");
    assert!((found_y - (base_plain_y + 32.0)).abs() < 0.05);

    // 4. Presenter translation moves BOTH the scroller viewport and its descendants!
    assert!(
        rt.present_send_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(7),
            target: Vec2::new(80.0, 40.0),
            spring: None,
        })
        .is_some()
    );
    approx_rect(
        rt.core().drawn_box(scroller_i),
        [scroller_box0[0] + 80.0, scroller_box0[1] + 40.0, scroller_box0[2] + 80.0, scroller_box0[3] + 40.0],
        "scroller viewport box shifts with presenter translation",
    );
    approx_rect(
        rt.core().drawn_box(rich0_i),
        [base_rich0[0] + 80.0, base_rich0[1] + 72.0, base_rich0[2] + 80.0, base_rich0[3] + 72.0],
        "rich-0 combines presenter translation (+80, +40) and scroll (+32)",
    );
    assert_eq!(rt.core().link_at(rich0_i, lx + 80.0, base_ly + 72.0), Some(0));
    assert_eq!(rt.core().link_at(rich0_i, lx, base_ly + 32.0), None);

    // 5. Return to the straddling clip pose and verify clipped-out click misses while visible-half click fires!
    assert!(
        rt.present_send_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(7),
            target: Vec2::ZERO,
            spring: None,
        })
        .is_some()
    );
    assert!(
        rt.present_send_property(PropertyUpdate::ScrollDelta {
            id: RetainedLayerId(7),
            delta: Vec2::new(0.0, straddle_dy + 32.0),
        })
        .is_some()
    );
    rt.pointer_down(lx, outside_y);
    rt.pointer_up(lx, outside_y);
    rt.frame(0.0);
    assert!(rt.state.clicked.is_empty(), "clicking clipped-out half must not activate link");

    let cur_scroll_y = rt
        .present_latest_frame()
        .and_then(|f| f.layer(RetainedLayerId(7)).map(|l| l.snapped_scroll_offset.y))
        .unwrap_or(0.0);
    if (cur_scroll_y - straddle_dy).abs() > 0.05 {
        assert!(
            rt.present_send_property(PropertyUpdate::ScrollDelta {
                id: RetainedLayerId(7),
                delta: Vec2::new(0.0, straddle_dy - cur_scroll_y),
            })
            .is_some()
        );
    }
    rt.pointer_down(lx, inside_y);
    rt.pointer_up(lx, inside_y);
    rt.frame(0.0);
    assert_eq!(rt.state.clicked, vec!["link-0"], "clicking visible half inside clip edge must activate link");
}

fn assert_bottom_edge_scroll_and_nested_card_clip(clip_root: bool) {
    struct State {
        clip_root: bool,
        layer_id: RetainedLayerId,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = (0..8).map(|i| {
            if i == 5 {
                let card = col()
                    .key("inner-card")
                    .size(200.0, 24.0)
                    .clip_soft(0.0)
                    .child(
                        text("Alpha visible")
                            .key("card-vis")
                            .absolute(0.0, 0.0)
                            .size(200.0, 20.0)
                            .font(TextStyle::new(14.0, 400.0).lh(20.0))
                            .color(Color::WHITE)
                            .link(Link::new(0..5, "card-link-vis")),
                    )
                    .child(
                        text("Beta clipped")
                            .key("card-cut")
                            .absolute(0.0, 20.0)
                            .size(200.0, 20.0)
                            .font(TextStyle::new(14.0, 400.0).lh(20.0))
                            .color(Color::WHITE)
                            .link(Link::new(0..4, "card-link-cut")),
                    );
                return col().key("row-5").size(200.0, 46.0).child(card);
            }
            col()
                .key(format!("row-{i}"))
                .size(200.0, 46.0)
                .child(
                    text("Alpha link target")
                        .key(format!("rich-{i}"))
                        .font(TextStyle::new(14.0, 400.0).lh(24.0))
                        .color(Color::WHITE)
                        .w(200.0)
                        .link(Link::new(0..10, format!("link-{i}"))),
                )
                .child(
                    text(format!("hello row{i}"))
                        .key(format!("plain-{i}"))
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .color(Color::WHITE)
                        .w(200.0),
                )
        });
        let mut spec = RetainedLayerSpec::new(s.layer_id).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 480.0), 0.0),
        );
        if s.clip_root {
            spec = spec.with_force_isolated(true);
        }
        let mut scroller = col()
            .key("scroller")
            .absolute(20.0, 40.0)
            .size(200.0, 160.0)
            .scroll(ScrollSpec::default())
            .gap(4.0)
            .children(rows);
        if s.clip_root {
            scroller = scroller.clip_soft(0.0);
        }
        el().w_full().h_full().fill(BG).child(scroller.retained_layer(spec))
    }

    let layer_id = RetainedLayerId(if clip_root { 11 } else { 12 });
    let mut rt = Runtime::new(
        State { clip_root, layer_id },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let scroller_i = node_idx(&rt, "scroller");
    let rich4_i = node_idx(&rt, "rich-4");
    let plain4_i = node_idx(&rt, "plain-4");
    let rich6_i = node_idx(&rt, "rich-6");
    let plain6_i = node_idx(&rt, "plain-6");
    let card_i = node_idx(&rt, "inner-card");
    let card_vis_i = node_idx(&rt, "card-vis");
    let card_cut_i = node_idx(&rt, "card-cut");

    if clip_root {
        assert!(
            rt.core().paint.inh_clip_of(&rt.core().paint.inh_scratch[scroller_i])[3] <= 200.5
                && rt.core().paint.inh_clip_of(&rt.core().paint.inh_scratch[rich4_i])[3] <= 200.5,
            "clip_root test must exercise inherited viewport clip on scroll root and descendants"
        );
    }

    let base_rich4 = rt.core().drawn_box(rich4_i);
    let base_plain4 = rt.core().drawn_box(plain4_i);
    let base_link4 = rt.core().link_boxes(rich4_i, base_rich4)[0].1;
    let base_rich6 = rt.core().drawn_box(rich6_i);
    let base_plain6 = rt.core().drawn_box(plain6_i);
    let base_link6 = rt.core().link_boxes(rich6_i, base_rich6)[0].1;
    let base_card = rt.core().drawn_box(card_i);
    let base_card_vis = rt.core().drawn_box(card_vis_i);
    let base_card_cut = rt.core().drawn_box(card_cut_i);
    let base_card_link = rt.core().link_boxes(card_vis_i, base_card_vis)[0].1;
    let build_gen0 = rt.core().tree.build_gen;

    // 1. Scroll row-4 UP into the bottom `off1 = 100.0` points of the scroll viewport [40, 200].
    let off1 = 100.0;
    assert!(
        rt.present_send_property(PropertyUpdate::ScrollDelta {
            id: layer_id,
            delta: Vec2::new(0.0, off1),
        })
        .is_some()
    );
    assert_eq!(rt.core().tree.build_gen, build_gen0, "scroll must skip build()");

    let want_rich4 = [base_rich4[0], base_rich4[1] - off1, base_rich4[2], base_rich4[3] - off1];
    let want_plain4 = [base_plain4[0], base_plain4[1] - off1, base_plain4[2], base_plain4[3] - off1];
    assert!(
        want_rich4[1] >= 200.0 - off1 && want_plain4[3] <= 200.0,
        "row-4 must sit inside the bottom `off1` band [{}, 200], got rich4={want_rich4:?} plain4={want_plain4:?}",
        200.0 - off1
    );
    let lx4 = (base_link4[0] + base_link4[2]) * 0.5;
    let ly4 = (base_link4[1] + base_link4[3]) * 0.5 - off1;
    let px4 = base_plain4[0] + 12.0;
    let py4 = (base_plain4[1] + base_plain4[3]) * 0.5 - off1;

    approx_rect(rt.core().drawn_box(rich4_i), want_rich4, "rich-4 drawn_box in bottom scroll band");
    approx_rect(rt.core().drawn_box(plain4_i), want_plain4, "plain-4 drawn_box in bottom scroll band");
    approx_rect(
        rt.core().shown_box(rich4_i).expect("rich-4 shown_box in bottom scroll band"),
        want_rich4,
        "rich-4 shown_box in bottom scroll band",
    );
    approx_rect(
        rt.core().shown_box(plain4_i).expect("plain-4 shown_box in bottom scroll band"),
        want_plain4,
        "plain-4 shown_box in bottom scroll band",
    );
    assert_eq!(rt.core().link_at(rich4_i, lx4, ly4), Some(0), "link_at hits in bottom scroll band");
    assert!(rt.core().node_contains(rich4_i, lx4, ly4), "node_contains hits rich-4 in bottom band");
    assert!(rt.core().node_contains(plain4_i, px4, py4), "node_contains hits plain-4 in bottom band");
    assert_eq!(
        rt.core().word_at_point(px4, py4).map(|w| w.word),
        Some("hello".to_owned()),
        "word_at_point hits plain-4 in bottom band"
    );
    assert!(rt.core().find_shown("plain-4").is_ok(), "find_shown hits plain-4 in bottom band");
    let (_, click_y4) = rt.core().find_click_point("link-4").expect("find_click_point hits link-4");
    assert!(click_y4 >= 200.0 - off1 && click_y4 <= 200.0, "link-4 click point in bottom band: {click_y4}");
    let el4 = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("link-4"))
        .expect("link-4 in elements()");
    assert!(
        el4.visible[3] > 0.0
            && el4.visible[1] >= 200.0 - off1 - 0.05
            && el4.visible[1] + el4.visible[3] <= 200.05,
        "elements() must expose visible link-4 in bottom band: {el4:?}"
    );

    // Row-6 remains inside window (y < 320) yet strictly below scroller bottom edge (y > 200) -> must miss!
    let lx6 = (base_link6[0] + base_link6[2]) * 0.5;
    let ly6 = (base_link6[1] + base_link6[3]) * 0.5 - off1;
    let px6 = base_plain6[0] + 12.0;
    let py6 = (base_plain6[1] + base_plain6[3]) * 0.5 - off1;
    assert!(ly6 > 200.0 && py6 > 200.0 && py6 < 320.0, "row-6 must sit strictly below y=200 inside window");
    assert_eq!(rt.core().shown_box(rich6_i), None, "below-viewport rich-6 has no shown_box");
    assert_eq!(rt.core().shown_box(plain6_i), None, "below-viewport plain-6 has no shown_box");
    assert!(!rt.core().node_contains(rich6_i, lx6, ly6), "below-viewport rich-6 fails node_contains");
    assert!(!rt.core().node_contains(plain6_i, px6, py6), "below-viewport plain-6 fails node_contains");
    assert_eq!(rt.core().word_at_point(px6, py6), None, "below-viewport plain-6 misses word_at_point");
    assert!(matches!(rt.core().find_click_point("link-6"), Err(ClickError::NotVisible { .. })));
    assert!(rt.core().find_shown("plain-6").is_err());

    // 2. Scroll nested clipped card (`inner-card`) UP into the bottom band: only its inner clip shifts!
    let off2 = 150.0;
    assert!(
        rt.present_send_property(PropertyUpdate::ScrollDelta {
            id: layer_id,
            delta: Vec2::new(0.0, off2 - off1),
        })
        .is_some()
    );
    let card_bot = base_card[3] - off2;
    let card_cut_top = base_card_cut[1] - off2;
    let card_cut_bot = base_card_cut[3] - off2;
    assert!(
        card_cut_top < card_bot && card_bot < card_cut_bot && card_cut_bot < 200.0,
        "inner-card must clip card-cut strictly inside outer scroller [40, 200]: top={card_cut_top} card_bot={card_bot} cut_bot={card_cut_bot}"
    );
    let want_card_vis = [base_card_vis[0], base_card_vis[1] - off2, base_card_vis[2], base_card_vis[3] - off2];
    let cvx = (base_card_link[0] + base_card_link[2]) * 0.5;
    let cvy = (base_card_link[1] + base_card_link[3]) * 0.5 - off2;
    let ccx = base_card_cut[0] + 12.0;
    let in_sliver_y = (card_cut_top + card_bot) * 0.5;
    let out_card_y = (card_bot + card_cut_bot) * 0.5;

    approx_rect(
        rt.core().shown_box(card_vis_i).expect("card-vis shown_box inside nested card"),
        want_card_vis,
        "card-vis shown_box",
    );
    assert_eq!(rt.core().link_at(card_vis_i, cvx, cvy), Some(0));
    assert!(rt.core().node_contains(card_vis_i, cvx, cvy));
    assert_eq!(rt.core().word_at_point(cvx, cvy).map(|w| w.word), Some("Alpha".to_owned()));

    approx_rect(
        rt.core().shown_box(card_cut_i).expect("card-cut top sliver shown_box"),
        [base_card_cut[0], card_cut_top, base_card_cut[2], card_bot],
        "card-cut shown_box clamps to shifted nested card bottom",
    );
    assert!(rt.core().node_contains(card_cut_i, ccx, in_sliver_y), "visible sliver inside nested card hits");
    assert!(!rt.core().node_contains(card_cut_i, ccx, out_card_y), "below shifted nested card bottom must miss");
    assert_eq!(rt.core().word_at_point(ccx, out_card_y), None, "word_at_point below nested card bottom must miss");
}

#[test]
fn retained_scroll_bottom_edge_clip_and_nested_card_clip() {
    assert_bottom_edge_scroll_and_nested_card_clip(true);
    assert_bottom_edge_scroll_and_nested_card_clip(false);
}