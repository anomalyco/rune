//! Regression tests verifying AccessKit page scroll actions (`ScrollUp` / `ScrollDown` with
//! `ScrollUnit::Page`) apply directional scroll snapping (never sticking on the current snap point
//! and never skipping a `ScrollSnapStop::Always` stop) while accumulating from `target_y` across
//! sequential same-frame and mid-glide calls.

use accesskit::{Action as Ak, ActionData, ActionRequest, ScrollUnit, TreeId};

use crate::{Cx, El, Env, Runtime, ScrollSnapAlign, ScrollSnapStop, ScrollSnapType, ScrollSpec, col, el};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..32 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn page_req(target_node: accesskit::NodeId, action: Ak) -> ActionRequest {
    ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node,
        data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
    }
}

#[test]
fn a11y_page_scroll_respects_directional_snap_and_accumulates_from_target_y() {
    // 200pt viewport (page = 180pt) with non-covering 200pt snap items spaced 400pt apart
    // (0, 400, 800): nearest-snap from 0 + 180 would snap back to 0, while directional snap
    // advances to 400 (and up from 400 - 180 advances to 0).
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_snap_type(ScrollSnapType::y_mandatory())
            .child(
                col()
                    .w_full()
                    .child(el().key("s0").w_full().h(200.0).scroll_snap_align(ScrollSnapAlign::Start))
                    .child(el().w_full().h(200.0))
                    .child(el().key("s1").w_full().h(200.0).scroll_snap_align(ScrollSnapAlign::Start))
                    .child(el().w_full().h(200.0))
                    .child(el().key("s2").w_full().h(200.0).scroll_snap_align(ScrollSnapAlign::Start)),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    let mut link = crate::a11y::AccessibilityLink::new();
    link.activate();
    let initial = link.service(&mut rt, "Snap").expect("initial AccessKit tree");
    let vp_id = initial
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("vp"))
        .map(|(id, _)| *id)
        .expect("vp node");

    assert_eq!(rt.scroll_offset_f64("vp"), Some((0.0, 0.0)));

    // Single Page Down from 0 must leave the current snap point and land on s1 (400).
    link.queue_action(page_req(vp_id, Ak::ScrollDown));
    assert!(link.receive_core(rt.core_mut(), "Snap"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("vp"), Some((0.0, 400.0)));
    let _ = link.service(&mut rt, "Snap");

    // Single Page Up from 400 must leave s1 and land back on s0 (0).
    link.queue_action(page_req(vp_id, Ak::ScrollUp));
    assert!(link.receive_core(rt.core_mut(), "Snap"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("vp"), Some((0.0, 0.0)));
    let _ = link.service(&mut rt, "Snap");

    // Two sequential Page Downs in one frame accumulate across both directional snaps (0 -> 400 -> 800).
    link.queue_actions([page_req(vp_id, Ak::ScrollDown), page_req(vp_id, Ak::ScrollDown)]);
    assert!(link.receive_core(rt.core_mut(), "Snap"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("vp"), Some((0.0, 800.0)));
    let _ = link.service(&mut rt, "Snap");

    // Mid-glide Page Up starts from target_y (400), not drawn offset (> 400), and snaps directionally to 0.
    rt.update(|_, tx| tx.scroll_to("vp", 0.0, 400.0));
    assert!(rt.frame(1.0 / 60.0));
    let (_, mid_y) = rt.scroll_offset_f64("vp").expect("mid-glide offset");
    assert!(mid_y > 400.0, "vertical glide still in flight: {mid_y}");
    let _ = link.service(&mut rt, "Snap");
    link.queue_action(page_req(vp_id, Ak::ScrollUp));
    assert!(link.receive_core(rt.core_mut(), "Snap"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("vp"), Some((0.0, 0.0)));
}

#[test]
fn a11y_page_down_respects_always_stop_at_rest_and_mid_glide() {
    // 300pt viewport (page = 270pt) with snap stops at 0, 100 (Always), 300, 500 (Always), 600:
    // nearest-snap from 0 + 270 would skip s1 (100) and land on s2 (300), while directional snap
    // must stop at s1 (100) both from rest and mid-glide targeting 0.
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(300.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_snap_type(ScrollSnapType::y_mandatory())
            .child(
                col()
                    .w_full()
                    .child(el().key("s0").w_full().h(100.0).scroll_snap_align(ScrollSnapAlign::Start))
                    .child(
                        el().key("s1")
                            .w_full()
                            .h(200.0)
                            .scroll_snap_align(ScrollSnapAlign::Start)
                            .scroll_snap_stop(ScrollSnapStop::Always),
                    )
                    .child(el().key("s2").w_full().h(200.0).scroll_snap_align(ScrollSnapAlign::Start))
                    .child(
                        el().key("s3")
                            .w_full()
                            .h(100.0)
                            .scroll_snap_align(ScrollSnapAlign::Start)
                            .scroll_snap_stop(ScrollSnapStop::Always),
                    )
                    .child(el().key("s4").w_full().h(300.0).scroll_snap_align(ScrollSnapAlign::Start)),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);

    let mut link = crate::a11y::AccessibilityLink::new();
    link.activate();
    let initial = link.service(&mut rt, "Snap").expect("initial AccessKit tree");
    let vp_id = initial
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("vp"))
        .map(|(id, _)| *id)
        .expect("vp node");

    // Page Down from 0 (+270) must not skip Always stop s1 (100).
    link.queue_action(page_req(vp_id, Ak::ScrollDown));
    assert!(link.receive_core(rt.core_mut(), "Snap"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("vp"), Some((0.0, 100.0)));
    let _ = link.service(&mut rt, "Snap");

    // Starting on Always stop s1 (100) must not trap; next Page Down advances to s2 (300).
    link.queue_action(page_req(vp_id, Ak::ScrollDown));
    assert!(link.receive_core(rt.core_mut(), "Snap"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("vp"), Some((0.0, 300.0)));
    let _ = link.service(&mut rt, "Snap");

    // Mid-glide from 300 toward target_y = 0 (drawn offset > 100): Page Down accumulates from
    // target_y (0) and stops at Always item s1 (100), not s2 (300) or s3 (500).
    rt.update(|_, tx| tx.scroll_to("vp", 0.0, 0.0));
    assert!(rt.frame(1.0 / 60.0));
    let (_, mid_y) = rt.scroll_offset_f64("vp").expect("mid-glide offset");
    assert!(mid_y > 100.0 && mid_y < 300.0, "glide still in flight above s1: {mid_y}");
    let _ = link.service(&mut rt, "Snap");
    link.queue_action(page_req(vp_id, Ak::ScrollDown));
    assert!(link.receive_core(rt.core_mut(), "Snap"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("vp"), Some((0.0, 100.0)));
}
