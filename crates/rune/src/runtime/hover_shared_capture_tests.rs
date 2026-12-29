use super::*;
use crate::{TextStyle, col, el, text};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn id_of<S>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some(key)).unwrap().id
}

fn hover_target<S>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.scene.store().target(id_of(rt, key), P_HOVER).unwrap_or(0.0)
}

fn hover_value<S>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.scene.get(id_of(rt, key), P_HOVER).unwrap_or(0.0)
}

fn group_target<S>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.scene.store().target(id_of(rt, key), P_GROUP_LIT).unwrap_or(0.0)
}

fn hover_scale_target<S>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.scene.store().target(id_of(rt, key), P_HOVER_SCALE).unwrap_or(1.0)
}

fn group_scale_target<S>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.scene.store().target(id_of(rt, key), P_GROUP_SCALE).unwrap_or(1.0)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn opacity_of<S: 'static>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .opacity
}

#[test]
fn hover_group_shared_footer_never_flickers_during_clicks_double_clicks_and_selection() {
    #[derive(Default)]
    struct State {
        focusable_container: bool,
        copies: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col()
            .key("list")
            .size(300.0, 220.0)
            .selection_group(true)
            .child(
                col()
                    .key("t1-row1")
                    .size(300.0, 40.0)
                    .padding(8.0)
                    .hover_group_shared("turn-1")
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(text("Alpha beta gamma").key("t1-p1").font(style()).selectable(true)),
            )
            .child(
                col()
                    .key("t1-row2")
                    .size(300.0, 40.0)
                    .padding(8.0)
                    .hover_group_shared("turn-1")
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(text("Delta epsilon zeta").key("t1-p2").font(style()).selectable(true)),
            )
            .child(
                col()
                    .key("t1-footer")
                    .size(300.0, 40.0)
                    .hover_group_shared("turn-1")
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .hover_scale(1.02)
                    .child(
                        col()
                            .key("t1-actions")
                            .size(120.0, 32.0)
                            .fill(Color::WHITE)
                            .group_opacity(0.0, 1.0)
                            .group_motion(Anim::INSTANT, Anim::INSTANT)
                            .group_scale(1.05)
                            .child(
                                el().key("t1-copy")
                                    .size(60.0, 24.0)
                                    .fill(Color::WHITE)
                                    .on_press(|s: &mut State| s.copies += 1),
                            ),
                    ),
            )
            .child(
                col()
                    .key("t2-row1")
                    .size(300.0, 40.0)
                    .padding(8.0)
                    .hover_group_shared("turn-2")
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(text("Second message body").key("t2-p1").font(style()).selectable(true)),
            )
            .child(
                col()
                    .key("t2-footer")
                    .size(300.0, 40.0)
                    .hover_group_shared("turn-2")
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(
                        el().key("t2-actions")
                            .size(120.0, 32.0)
                            .fill(Color::WHITE)
                            .group_opacity(0.0, 1.0),
                    ),
            );
        if s.focusable_container {
            list = list.focusable(true);
        }
        list
    }

    let assert_turn1_lit = |rt: &Runtime<State>, ctx: &str| {
        assert_eq!(hover_target(rt, "t1-row1"), 1.0, "{ctx}: t1-row1 hover target");
        assert_eq!(hover_target(rt, "t1-footer"), 1.0, "{ctx}: t1-footer hover target");
        assert_eq!(hover_value(rt, "t1-footer"), 1.0, "{ctx}: t1-footer hover value");
        assert_eq!(group_target(rt, "t1-actions"), 1.0, "{ctx}: t1-actions P_GROUP_LIT");
        assert_eq!(opacity_of(rt, "t1-actions"), 1.0, "{ctx}: t1-actions group_opacity");
        assert_eq!(hover_scale_target(rt, "t1-footer"), 1.02, "{ctx}: t1-footer hover_scale");
        assert_eq!(group_scale_target(rt, "t1-actions"), 1.05, "{ctx}: t1-actions group_scale");
    };

    for focusable_container in [false, true] {
        let mut rt = Runtime::new(
            State { focusable_container, copies: 0 },
            view,
            (300.0, 220.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert_eq!(opacity_of(&rt, "t1-actions"), 0.0);

        let p1 = rect_of(&rt, "t1-p1");
        let p2 = rect_of(&rt, "t1-p2");
        let copy = rect_of(&rt, "t1-copy");
        let t2 = rect_of(&rt, "t2-p1");
        let (p1x, p1y) = (p1[0] + 10.0, p1[1] + p1[3] * 0.5);
        let (p2x, p2y) = (p2[0] + p2[2] * 0.5, p2[1] + p2[3] * 0.5);
        let (cx, cy) = (copy[0] + copy[2] * 0.5, copy[1] + copy[3] * 0.5);
        let (t2x, t2y) = (t2[0] + 12.0, t2[1] + t2[3] * 0.5);

        // 1. Hover message row 1: footer reveals at full opacity.
        rt.pointer_move(p1x, p1y);
        rt.frame(1.0 / 60.0);
        assert_turn1_lit(&rt, &format!("focusable={focusable_container} initial hover"));

        // 2. Rapid clicks on message text keep footer continuously lit with zero flicker.
        for click in 0..3 {
            rt.pointer_down(p1x, p1y);
            for hold in 0..3 {
                rt.frame(1.0 / 60.0);
                assert_turn1_lit(
                    &rt,
                    &format!("focusable={focusable_container} click={click} hold={hold}"),
                );
            }
            rt.pointer_up(p1x, p1y);
            rt.frame(1.0 / 60.0);
            assert_turn1_lit(&rt, &format!("focusable={focusable_container} click={click} up"));
        }

        // 3. Double-click word selection keeps footer lit on every frame (down 1, up 1, down 2, up 2).
        rt.frame(1.0);
        rt.pointer_down(p1x, p1y);
        rt.frame(1.0 / 60.0);
        assert_turn1_lit(&rt, &format!("focusable={focusable_container} dbl down 1"));
        rt.pointer_up(p1x, p1y);
        rt.frame(1.0 / 60.0);
        assert_turn1_lit(&rt, &format!("focusable={focusable_container} dbl up 1"));
        rt.pointer_down(p1x, p1y);
        rt.frame(1.0 / 60.0);
        assert_turn1_lit(&rt, &format!("focusable={focusable_container} dbl down 2"));
        assert!(
            rt.selected_text().is_some_and(|s| !s.is_empty()),
            "focusable={focusable_container}: double-click selects word",
        );
        rt.pointer_up(p1x, p1y);
        rt.frame(1.0 / 60.0);
        assert_turn1_lit(&rt, &format!("focusable={focusable_container} dbl up 2"));

        // 4. Dragging text selection across sibling rows in the SAME shared group keeps footer lit.
        rt.update(|_, tx| tx.clear_text_selection());
        rt.frame(1.0);
        rt.pointer_move(p1[0] + 4.0, p1y);
        rt.pointer_down(p1[0] + 4.0, p1y);
        rt.frame(1.0 / 60.0);
        assert_turn1_lit(&rt, &format!("focusable={focusable_container} drag down"));
        rt.pointer_move(p2x, p2y);
        rt.frame(1.0 / 60.0);
        assert_turn1_lit(&rt, &format!("focusable={focusable_container} drag onto row2"));
        rt.frame(1.0 / 60.0);
        assert_turn1_lit(&rt, &format!("focusable={focusable_container} drag hold row2"));
        rt.pointer_up(p2x, p2y);
        rt.frame(1.0 / 60.0);
        assert_turn1_lit(&rt, &format!("focusable={focusable_container} drag up row2"));
        let sel = rt.selected_text().expect("cross-row selection within turn-1");
        assert!(sel.contains('\n'), "focusable={focusable_container}: expected multi-row selection, got {sel:?}");

        // 5. Clicking a button inside the shared footer keeps both message row and footer lit across commit.
        rt.pointer_move(cx, cy);
        rt.frame(1.0 / 60.0);
        assert_turn1_lit(&rt, &format!("focusable={focusable_container} hover copy"));
        rt.pointer_down(cx, cy);
        rt.frame(1.0 / 60.0);
        assert_turn1_lit(&rt, &format!("focusable={focusable_container} down copy"));
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.copies, 1);
        assert_turn1_lit(&rt, &format!("focusable={focusable_container} up copy"));

        // 6. Dragging text selection from turn-1 onto unrelated turn-2 turns turn-1 off and gates turn-2 until release.
        rt.frame(1.0);
        rt.pointer_move(p1x, p1y);
        rt.frame(1.0 / 60.0);
        assert_turn1_lit(&rt, &format!("focusable={focusable_container} before cross-turn drag"));
        rt.pointer_down(p1x, p1y);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(t2x, t2y);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "t1-footer"), 0.0, "leaving turn-1 clears turn-1 footer");
        assert_eq!(opacity_of(&rt, "t1-actions"), 0.0);
        assert_eq!(hover_target(&rt, "t2-row1"), 0.0, "capture gates unrelated turn-2 during drag");
        assert_eq!(hover_target(&rt, "t2-footer"), 0.0, "capture gates unrelated turn-2 footer during drag");
        assert_eq!(opacity_of(&rt, "t2-actions"), 0.0);

        rt.pointer_up(t2x, t2y);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "t2-row1"), 1.0, "release lights turn-2");
        assert_eq!(hover_target(&rt, "t2-footer"), 1.0, "release lights turn-2 footer");
        assert_eq!(opacity_of(&rt, "t2-actions"), 1.0);
    }
}

#[test]
fn unrelated_capture_drag_onto_hover_group_shared_keeps_peers_and_footer_hidden() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(260.0, 140.0)
            .child(
                el().key("outside-btn")
                    .size(260.0, 40.0)
                    .hover(Color::WHITE.alpha(0.2))
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                col()
                    .key("msg-row")
                    .size(260.0, 40.0)
                    .hover_group_shared("turn-1")
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(text("Assistant reply").font(style()).selectable(true)),
            )
            .child(
                col()
                    .key("msg-footer")
                    .size(260.0, 40.0)
                    .hover_group_shared("turn-1")
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .hover_scale(1.03)
                    .child(
                        el().key("footer-actions")
                            .size(100.0, 24.0)
                            .fill(Color::WHITE)
                            .group_opacity(0.0, 1.0)
                            .group_motion(Anim::INSTANT, Anim::INSTANT)
                            .group_scale(1.05),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (260.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Press down on unrelated button outside "turn-1".
    rt.pointer_move(40.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "outside-btn"), 1.0);
    rt.pointer_down(40.0, 20.0);
    rt.frame(1.0 / 60.0);

    // Drag across msg-row and msg-footer: capture isolation keeps both unlit and footer hidden.
    for (label, y) in [("msg-row", 60.0), ("msg-footer", 100.0)] {
        rt.pointer_move(40.0, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "msg-row"), 0.0, "{label}: msg-row must stay unlit");
        assert_eq!(hover_target(&rt, "msg-footer"), 0.0, "{label}: msg-footer must stay unlit");
        assert_eq!(group_target(&rt, "footer-actions"), 0.0, "{label}: group_motion must stay unlit");
        assert_eq!(opacity_of(&rt, "footer-actions"), 0.0, "{label}: group_opacity must stay hidden");
        assert_eq!(hover_scale_target(&rt, "msg-footer"), 1.0, "{label}: hover_scale must stay at rest");
        assert_eq!(group_scale_target(&rt, "footer-actions"), 1.0, "{label}: group_scale must stay at rest");
    }

    // Releasing over msg-row lights both peers and reveals footer cleanly.
    rt.pointer_up(40.0, 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "msg-row"), 1.0);
    assert_eq!(hover_target(&rt, "msg-footer"), 1.0);
    assert_eq!(group_target(&rt, "footer-actions"), 1.0);
    assert_eq!(opacity_of(&rt, "footer-actions"), 1.0);
    assert_eq!(hover_scale_target(&rt, "msg-footer"), 1.03);
    assert_eq!(group_scale_target(&rt, "footer-actions"), 1.05);
}

#[test]
fn ancestor_has_hover_share_handles_stale_and_cyclic_parents() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(160.0, 100.0)
            .child(
                col()
                    .key("group")
                    .size(120.0, 60.0)
                    .hover_group_shared("turn-1")
                    .child(
                        col()
                            .key("branch")
                            .size(100.0, 40.0)
                            .child(el().key("leaf").size(80.0, 24.0)),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (160.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let len = rt.tree.live_len();
    let index_of = |rt: &Runtime<()>, key: &str| {
        rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).expect("node")
    };
    let (leaf, branch, group) =
        (index_of(&rt, "leaf"), index_of(&rt, "branch"), index_of(&rt, "group"));
    let key: std::rc::Rc<str> = std::rc::Rc::from("turn-1");
    let other: std::rc::Rc<str> = std::rc::Rc::from("turn-2");

    // Healthy ancestor chain resolves `turn-1` and rejects unrelated keys.
    assert!(rt.core().ancestor_has_hover_share(leaf, &key));
    assert!(!rt.core().ancestor_has_hover_share(leaf, &other));

    // Out-of-bounds start index returns false without panicking.
    assert!(!rt.core().ancestor_has_hover_share(len + 10, &key));

    // Stale out-of-bounds parent index stops cleanly without panicking.
    rt.tree.node_mut(leaf).set_parent(Some(len + 10));
    assert!(!rt.core().ancestor_has_hover_share(leaf, &key));
    assert!(rt.core().ancestor_has_hover_share(group, &key));

    // Cyclic parent links (`leaf <-> branch`) terminate cleanly without hanging.
    rt.tree.node_mut(leaf).set_parent(Some(branch));
    rt.tree.node_mut(branch).set_parent(Some(leaf));
    assert!(!rt.core().ancestor_has_hover_share(leaf, &key));

    // Cyclic parent links that include the shared group match its key and terminate on misses.
    rt.tree.node_mut(branch).set_parent(Some(group));
    rt.tree.node_mut(group).set_parent(Some(leaf));
    assert!(rt.core().ancestor_has_hover_share(leaf, &key));
    assert!(!rt.core().ancestor_has_hover_share(leaf, &other));
}
