use super::*;
use crate::{col, el, text};

fn id_of<S>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap().id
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

#[test]
fn ancestor_press_capture_keeps_hovered_child_wash_without_flashing() {
    #[derive(Default)]
    struct State {
        presses: usize,
        explicit_motion: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut child = el().key("child").size(80.0, 40.0).hover(Color::WHITE);
        let mut other = el().key("other").size(80.0, 40.0).hover(Color::WHITE);
        if s.explicit_motion {
            let fade: Anim = rune_motion::Curve::tween(0.1, rune_motion::Easing::EASE_OUT).into();
            child = child.hover_motion(Anim::INSTANT, fade);
            other = other.hover_motion(Anim::INSTANT, fade);
        }
        col()
            .key("parent")
            .size(100.0, 100.0)
            .on_press(|s: &mut State| s.presses += 1)
            .child(child)
            .child(other)
    }

    for explicit_motion in [false, true] {
        let mut rt = Runtime::new(
            State { presses: 0, explicit_motion },
            view,
            (100.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        // 1. Hover child: wash lights immediately.
        rt.pointer_move(40.0, 20.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "child"), 1.0, "explicit={explicit_motion}");
        assert_eq!(hover_value(&rt, "child"), 1.0, "explicit={explicit_motion}");
        assert_eq!(hover_target(&rt, "other"), 0.0, "explicit={explicit_motion}");

        // 2. Press without moving: ancestor captures press, child wash must NOT fade out.
        rt.pointer_down(40.0, 20.0);
        for frame in 0..10 {
            rt.frame(1.0 / 60.0);
            assert_eq!(
                hover_target(&rt, "child"),
                1.0,
                "explicit={explicit_motion} frame={frame}: hover target must stay lit while held",
            );
            assert_eq!(
                hover_value(&rt, "child"),
                1.0,
                "explicit={explicit_motion} frame={frame}: hover wash must not fade while held",
            );
            assert_eq!(hover_target(&rt, "other"), 0.0);
        }

        // 3. Release without moving: press fires and hover stays steady with no flash.
        rt.pointer_up(40.0, 20.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.presses, 1);
        assert_eq!(hover_target(&rt, "child"), 1.0);
        assert_eq!(hover_value(&rt, "child"), 1.0);

        // 4. Press on child, drag onto sibling `other`: child fades out, capture gates `other`.
        rt.pointer_down(40.0, 20.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "child"), 1.0);
        rt.pointer_move(40.0, 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "child"), 0.0, "dragging off child turns it off");
        assert_eq!(hover_target(&rt, "other"), 0.0, "capture still gates new hover entry on sibling");

        // 5. Drag back onto child while still held: capture gates re-entry until release.
        rt.pointer_move(40.0, 20.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "child"), 0.0, "capture still gates re-entry after leaving");

        // 6. Release over child: hover returns cleanly.
        rt.pointer_up(40.0, 20.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "child"), 1.0);
    }
}

#[test]
fn selectable_rows_in_focusable_container_keep_hover_on_click_on_text_and_padding() {
    fn row_el(key: &'static str, label: &'static str) -> El {
        col()
            .key(key)
            .size(160.0, 40.0)
            .padding(10.0)
            .hover(Color::WHITE.alpha(0.1))
            .child(text(label).size(100.0, 20.0).selectable(true))
    }
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("container")
            .size(200.0, 120.0)
            .focusable(true)
            .child(row_el("row-0", "alpha"))
            .child(row_el("row-1", "beta"))
    }

    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Clicking on cell text (inside padding at x=25, y=20) keeps row-0 hovered.
    for (label, x, y) in [("cell text", 25.0, 20.0), ("cell padding", 5.0, 5.0)] {
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "row-0"), 1.0, "{label}: hovered before press");

        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "row-0"), 1.0, "{label}: stays hovered while pressed");
        assert_eq!(hover_value(&rt, "row-0"), 1.0, "{label}: wash value stays 1.0");

        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "row-0"), 1.0, "{label}: stays hovered on release");
    }

    // Dragging selection from row-0 onto row-1 turns row-0 off and keeps row-1 unlit until release.
    rt.pointer_move(25.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(25.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(25.0, 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "row-0"), 0.0);
    assert_eq!(hover_target(&rt, "row-1"), 0.0);

    rt.pointer_up(25.0, 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "row-1"), 1.0);
}

#[test]
fn ancestor_capture_keeps_group_motion_and_secondary_press_and_respects_cancel_cover_and_shared() {
    #[derive(Default)]
    struct State {
        cover: bool,
        cancel: bool,
        secondary: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let cancel = s.cancel;
        let mut root = col()
            .key("parent")
            .size(200.0, 140.0)
            .on_press_tx(move |_: &mut State, tx| {
                if cancel {
                    tx.cancel_pointer();
                }
            })
            .on_secondary_press(|s: &mut State, _, _| s.secondary += 1)
            .child(
                col()
                    .key("group")
                    .size(100.0, 40.0)
                    .hover(Color::WHITE.alpha(0.1))
                    .hover_group()
                    .hover_group_shared("shared-row")
                    .child(
                        el().key("badge")
                            .size(20.0, 20.0)
                            .fill(Color::WHITE)
                            .group_opacity(0.0, 1.0)
                            .group_motion(Anim::INSTANT, Anim::INSTANT),
                    ),
            )
            .child(
                el().key("peer")
                    .size(100.0, 40.0)
                    .hover_group_shared("shared-row")
                    .hover_motion(Anim::INSTANT, Anim::INSTANT),
            )
            .child(
                el().key("own-btn")
                    .size(100.0, 40.0)
                    .hover(Color::WHITE.alpha(0.1))
                    .on_press(|_: &mut State| {}),
            );
        if s.cover {
            root = root.child(el().key("cover").absolute(0.0, 0.0).size(100.0, 40.0).hit());
        }
        root
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Hover group: group, its group_motion badge, and its shared peer all light.
    rt.pointer_move(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "group"), 1.0);
    assert_eq!(group_target(&rt, "badge"), 1.0);
    assert_eq!(hover_target(&rt, "peer"), 1.0);

    // Primary press on ancestor: group + badge stay lit; shared peer (not under pointer) is gated off.
    rt.pointer_down(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "group"), 1.0, "group stays lit under ancestor capture");
    assert_eq!(group_target(&rt, "badge"), 1.0, "group_motion member stays lit under ancestor capture");
    assert_eq!(hover_target(&rt, "peer"), 0.0, "capture still gates shared-group hover");

    // Covering hit element mounting over group turns it off even while held.
    rt.update(|s, _| s.cover = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "group"), 0.0, "cover clears hover while held");
    assert_eq!(group_target(&rt, "badge"), 0.0);
    rt.update(|s, _| s.cover = false);
    rt.pointer_up(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "group"), 1.0);

    // pointer_leave while held turns group off immediately.
    rt.pointer_down(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "group"), 1.0);
    rt.pointer_leave();
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "group"), 0.0, "pointer_leave clears hover during capture");
    rt.pointer_up(30.0, 20.0);
    rt.frame(1.0 / 60.0);

    // Secondary press on ancestor also keeps hovered child wash steady.
    rt.pointer_move(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "group"), 1.0);
    rt.secondary_down(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "group"), 1.0, "secondary capture on ancestor keeps child hovered");
    rt.secondary_up(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.secondary, 1);
    assert_eq!(hover_target(&rt, "group"), 1.0);

    // Normal self-captured button still re-lights when dragging off and back on before release.
    rt.pointer_move(30.0, 100.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "own-btn"), 1.0);
    rt.pointer_down(30.0, 100.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(150.0, 100.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "own-btn"), 0.0);
    rt.pointer_move(30.0, 100.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "own-btn"), 1.0, "self-captured button re-lights on re-entry");
    rt.pointer_up(30.0, 100.0);
    rt.frame(1.0 / 60.0);

    // tx.cancel_pointer() clears hover cleanly.
    rt.update(|s, _| s.cancel = true);
    rt.pointer_move(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "group"), 1.0);
    rt.pointer_down(30.0, 20.0);
    rt.pointer_up(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "group"), 0.0, "cancel_pointer clears hover");
}