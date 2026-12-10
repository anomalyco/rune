use super::*;
use crate::{Tx, col, el, text};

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
            .on_press(move |_: &mut State, tx: &mut Tx| {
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

    // Primary press on ancestor: group, badge, and shared peer stay lit while pointer stays on group.
    rt.pointer_down(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "group"), 1.0, "group stays lit under ancestor capture");
    assert_eq!(group_target(&rt, "badge"), 1.0, "group_motion member stays lit under ancestor capture");
    assert_eq!(hover_target(&rt, "peer"), 1.0, "shared-group peer stays lit while pointer stays on group");

    // Covering hit element mounting over group turns it and its shared peer off even while held.
    rt.update(|s, _| s.cover = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "group"), 0.0, "cover clears hover while held");
    assert_eq!((group_target(&rt, "badge"), hover_target(&rt, "peer")), (0.0, 0.0));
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
#[test]
fn resize_handle_drag_suppresses_unrelated_hover_callbacks_links_tooltips_and_restores_on_up() {
    use crate::el::{Cursor, Phase, row};
    use crate::{Link, TextStyle};

    #[derive(Default)]
    struct State {
        resizing: bool,
        drag_phases: Vec<Phase>,
        log: Vec<String>,
        link_hovers: Vec<(Option<String>, bool)>,
        hover_enters: Vec<&'static str>,
        root_hovers: usize,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let left = col()
            .key("left")
            .size(160.0, 140.0)
            .child(
                col()
                    .key("row-0")
                    .size(160.0, 40.0)
                    .hover(Color::WHITE.alpha(0.2))
                    .hover_group()
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .focusable(true)
                    .label("row-0")
                    .focus_highlight(Color::WHITE.alpha(0.3))
                    .help("Row tooltip")
                    .on_press(|_: &mut State| {})
                    .on_hover(|s: &mut State| s.hover_enters.push("row-0"))
                    .on_hover_change(|s: &mut State, on, _| {
                        s.log.push(format!("row-0:{on}:{}", s.resizing));
                    })
                    .child(
                        el().key("row-badge")
                            .size(12.0, 12.0)
                            .fill(Color::WHITE)
                            .group_opacity(0.0, 1.0)
                            .group_motion(Anim::INSTANT, Anim::INSTANT),
                    ),
            )
            .child(
                text("Open docs now")
                    .key("doc")
                    .selectable(true)
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .size(160.0, 40.0)
                    .link(Link::new(5..9, "https://example.com/docs"))
                    .on_link(|_: &mut State, _, _| {})
                    .on_link_hover(|s: &mut State, url, _, tx| {
                        s.link_hovers.push((url.map(str::to_owned), tx.pressing()));
                    }),
            );

        let divider = el()
            .key("divider")
            .size(6.0, 140.0)
            .cursor(Cursor::ResizeEw)
            .hover(Color::WHITE.alpha(0.5))
            .press(Color::WHITE)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_hover_change(|s: &mut State, on, _| {
                s.log.push(format!("divider:{on}:{}", s.resizing));
            })
            .on_drag(|s: &mut State, d, _| {
                s.resizing = d.phase != Phase::Up;
                s.drag_phases.push(d.phase);
                s.log.push(format!("drag:{:?}", d.phase));
            });

        let right = col()
            .key("right")
            .size(160.0, 140.0)
            .child(
                el().key("btn")
                    .size(120.0, 40.0)
                    .cursor(Cursor::Pointer)
                    .hover(Color::WHITE.alpha(0.2))
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .help("Button tooltip")
                    .on_press(|_: &mut State| {})
                    .on_hover(|s: &mut State| s.hover_enters.push("btn"))
                    .on_hover_change(|s: &mut State, on, _| {
                        s.log.push(format!("btn:{on}:{}", s.resizing));
                    }),
            );

        row()
            .key("root")
            .size(360.0, 140.0)
            .on_hover(|s: &mut State| s.root_hovers += 1)
            .child(left)
            .child(divider)
            .child(right)
    }

    let mut rt = Runtime::new(State::default(), view, (360.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (lx, ly) = rt.find("https://example.com/docs").expect("link box");

    // 1. Hover divider (x=160..166) and start dragging.
    rt.pointer_move(163.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.cursor(), Cursor::ResizeEw);
    assert_eq!(hover_target(&rt, "divider"), 1.0);
    assert_eq!(rt.state.log, ["divider:true:false"]);
    rt.state.log.clear();

    rt.pointer_down(163.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.resizing);
    assert_eq!(rt.cursor(), Cursor::ResizeEw);

    // 2. Sweep across left row-0 (hover tint, group_motion, on_hover, on_hover_change, focus_highlight, tooltip).
    rt.pointer_move(40.0, 20.0);
    rt.frame(1.0);
    assert_eq!(rt.cursor(), Cursor::ResizeEw, "captured divider owns cursor during drag");
    assert_eq!(hover_target(&rt, "row-0"), 0.0, "row-0 hover tint suppressed during drag");
    assert_eq!(group_target(&rt, "row-badge"), 0.0, "row-0 group_motion suppressed during drag");
    assert!(rt.state.hover_enters.is_empty(), "on_hover suppressed: {:?}", rt.state.hover_enters);
    assert!(!rt.kbd.focus.hovered(), "focus_highlight HoverFocus suppressed during drag");
    assert!(rt.help_tooltip().is_none(), "tooltip suppressed during drag");
    assert!(rt.pointer.hovered.is_none(), "pointer.hovered cleared over unrelated row");
    assert!(rt.pointer.hover_hit.is_none(), "pointer.hover_hit cleared over unrelated row");
    assert!(!rt.state.log.iter().any(|e| e.starts_with("row-0:")), "row-0 on_hover_change must not fire: {:?}", rt.state.log);
    assert!(!rt.state.log.iter().any(|e| e.starts_with("divider:false")), "divider retains default held hover");

    // 3. Sweep across link in left pane: no on_link_hover, no hovered_link highlight.
    rt.pointer_move(lx, ly);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.link_hovers.is_empty(), "on_link_hover suppressed: {:?}", rt.state.link_hovers);
    assert_eq!(rt.core().hovered_link(), None, "link hover paint state suppressed");
    assert_eq!(rt.cursor(), Cursor::ResizeEw);

    // 4. Sweep across empty padding of ancestor `root` (x=340): ancestor on_hover must not fire mid-drag.
    rt.pointer_move(340.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.root_hovers, 0, "ancestor on_hover suppressed while dragging child divider");

    // 5. Sweep across right btn: suppressed while held.
    rt.pointer_move(210.0, 20.0);
    rt.frame(1.0);
    assert_eq!(hover_target(&rt, "btn"), 0.0);
    assert!(rt.state.hover_enters.is_empty());
    assert!(rt.help_tooltip().is_none());
    assert!(!rt.state.log.iter().any(|e| e.starts_with("btn:")), "btn on_hover_change suppressed: {:?}", rt.state.log);

    // 6. Release over right btn: Drag(Up) runs BEFORE btn:true, and hover + cursor + tooltip restore cleanly.
    rt.state.log.clear();
    rt.pointer_up(210.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.resizing);
    assert_eq!(hover_target(&rt, "btn"), 1.0, "btn hover tint restores immediately on mouse-up");
    assert_eq!(rt.state.hover_enters, ["btn"]);
    assert_eq!(rt.cursor(), Cursor::Pointer);
    assert_eq!(
        rt.state.log,
        ["drag:Up", "divider:false:false", "btn:true:false"],
        "Phase::Up must precede post-release hover sync so handlers see resizing=false",
    );
    // Resting past help delay after release opens btn's tooltip.
    rt.frame(2.0);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Button tooltip"));

    // 7. Releasing directly over a link restores on_link_hover immediately.
    rt.pointer_move(163.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(163.0, 20.0);
    rt.pointer_move(lx, ly);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.link_hovers.is_empty());
    rt.pointer_up(lx, ly);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.link_hovers, [(Some("https://example.com/docs".into()), false)]);
    assert!(rt.core().hovered_link().is_some());

    // 8. Jump-pressing directly on divider from hovered link settles link hover off immediately.
    rt.state.link_hovers.clear();
    rt.pointer_down(163.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.link_hovers, [(None, true)], "prior unrelated link hover leaves on jump press");
    rt.pointer_up(163.0, 20.0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn escape_cancel_drag_restores_hover_and_tracks_bounds_and_secondary_capture() {
    use crate::el::{Cursor, Phase, row};
    use crate::{Key, KeyEvent, Mods, PointerButton};

    #[derive(Default)]
    struct State {
        cancelled: Vec<(bool, bool)>,
        handle_hover: Vec<bool>,
        sib_hover: Vec<bool>,
        sib_enters: usize,
        sec_drags: Vec<Phase>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        row()
            .size(220.0, 60.0)
            .child(
                el().key("handle")
                    .size(40.0, 60.0)
                    .cursor(Cursor::ResizeEw)
                    .hover(Color::WHITE.alpha(0.3))
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .hover_tracks_bounds()
                    .pointer_buttons([PointerButton::Primary, PointerButton::Secondary])
                    .on_hover_change(|s: &mut State, on, _| s.handle_hover.push(on))
                    .on_secondary_press(|_: &mut State, _, _| {})
                    .on_drag(|s: &mut State, d, tx| {
                        if tx.button() == PointerButton::Secondary {
                            s.sec_drags.push(d.phase);
                        } else if d.phase == Phase::Up {
                            s.cancelled.push((d.cancelled(), d.escaped()));
                        }
                    }),
            )
            .child(
                el().key("sib")
                    .size(160.0, 60.0)
                    .cursor(Cursor::Pointer)
                    .hover(Color::WHITE.alpha(0.3))
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|_: &mut State| {})
                    .on_hover(|s: &mut State| s.sib_enters += 1)
                    .on_hover_change(|s: &mut State, on, _| s.sib_hover.push(on)),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (220.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Drag handle (with hover_tracks_bounds) off onto sib, back onto handle, then back onto sib.
    rt.pointer_move(20.0, 30.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(20.0, 30.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(100.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.handle_hover, [true, false], "hover_tracks_bounds reports leave");
    assert!(rt.state.sib_hover.is_empty(), "unrelated sib suppressed during drag");
    assert_eq!(rt.state.sib_enters, 0);
    assert_eq!(hover_target(&rt, "sib"), 0.0);

    rt.pointer_move(20.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.handle_hover, [true, false, true], "hover_tracks_bounds re-enters captured handle");

    rt.pointer_move(100.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.handle_hover, [true, false, true, false]);
    assert!(rt.state.sib_hover.is_empty());

    // Pressing Escape cancels drag and immediately restores hover on sib underneath.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.cancelled, [(true, true)]);
    assert_eq!(rt.state.sib_hover, [true], "Escape cancel restores on_hover_change under pointer");
    assert_eq!(rt.state.sib_enters, 1, "Escape cancel restores on_hover under pointer");
    assert_eq!(hover_target(&rt, "sib"), 1.0, "Escape cancel restores P_HOVER under pointer");
    assert_eq!(rt.cursor(), Cursor::Pointer);

    // Secondary-button drag also suppresses sib hover and restores cleanly on secondary_up.
    rt.pointer_move(20.0, 30.0);
    rt.frame(1.0 / 60.0);
    rt.state.sib_hover.clear();
    rt.state.sib_enters = 0;
    rt.secondary_down(20.0, 30.0);
    rt.pointer_move(100.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sib_hover.is_empty(), "secondary drag suppresses sib on_hover_change");
    assert_eq!(rt.state.sib_enters, 0, "secondary drag suppresses sib on_hover");
    assert_eq!(hover_target(&rt, "sib"), 0.0);

    rt.secondary_up(100.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sec_drags, [Phase::Down, Phase::Move, Phase::Up]);
    assert_eq!(rt.state.sib_hover, [true], "secondary_up restores sib on_hover_change");
    assert_eq!(rt.state.sib_enters, 1, "secondary_up restores sib on_hover");
    assert_eq!(hover_target(&rt, "sib"), 1.0);
}

#[test]
fn capture_prevents_unrelated_hover_alone_shadowing_and_shared_group_bleed() {
    use crate::el::row;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(260.0, 100.0)
            .child(
                row()
                    .key("band")
                    .size(200.0, 40.0)
                    .hover(Color::WHITE.alpha(0.2))
                    .hover_group_shared("g")
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(
                        el().key("handle")
                            .size(40.0, 40.0)
                            .on_drag(|_: &mut (), _, _| {}),
                    )
                    .child(
                        el().key("alone-sib")
                            .size(40.0, 40.0)
                            .hover(Color::WHITE.alpha(0.4))
                            .hover_alone()
                            .hover_motion(Anim::INSTANT, Anim::INSTANT),
                    ),
            )
            .child(
                el().key("outside-peer")
                    .size(200.0, 40.0)
                    .hover(Color::WHITE.alpha(0.2))
                    .hover_group_shared("g")
                    .hover_motion(Anim::INSTANT, Anim::INSTANT),
            )
    }

    let mut rt = Runtime::new((), view, (260.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Start dragging handle inside `band`: `band` is lit.
    rt.pointer_move(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "band"), 1.0);
    rt.pointer_down(20.0, 20.0);
    rt.frame(1.0 / 60.0);

    // Sweeping across sibling `alone-sib` inside `band` must NOT light `alone-sib` or flicker `band` off.
    rt.pointer_move(60.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "alone-sib"), 0.0, "hover_alone sibling stays unlit under capture");
    assert_eq!(hover_target(&rt, "band"), 1.0, "blocked hover_alone sibling must not shadow ancestor band");

    // Sweeping outside `band` onto `outside-peer` (same hover_group_shared key) must NOT light `band` or `outside-peer`.
    rt.pointer_move(60.0, 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "outside-peer"), 0.0);
    assert_eq!(hover_target(&rt, "band"), 0.0, "unrelated shared peer must not bleed into captured ancestor");

    // Releasing over `outside-peer` lights both peers via shared group.
    rt.pointer_up(60.0, 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(hover_target(&rt, "outside-peer"), 1.0);
    assert_eq!(hover_target(&rt, "band"), 1.0);
}
#[test]
fn escape_drag_after_pointer_leave_leaves_no_phantom_hover() {
    use crate::el::{Cursor, Phase, row};
    use crate::{Key, KeyEvent, Mods};

    #[derive(Default)]
    struct State {
        cancelled: Vec<(bool, bool)>,
        sib_hover: Vec<bool>,
        sib_enters: usize,
        handle_hover: Vec<bool>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        row()
            .size(220.0, 60.0)
            .child(
                el().key("handle")
                    .size(40.0, 60.0)
                    .cursor(Cursor::ResizeEw)
                    .hover(Color::WHITE.alpha(0.3))
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_hover_change(|s: &mut State, on, _| s.handle_hover.push(on))
                    .on_drag(|s: &mut State, d, _| {
                        if d.phase == Phase::Up {
                            s.cancelled.push((d.cancelled(), d.escaped()));
                        }
                    }),
            )
            .child(
                el().key("sib")
                    .size(160.0, 60.0)
                    .hover(Color::WHITE.alpha(0.3))
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|_: &mut State| {})
                    .on_hover(|s: &mut State| s.sib_enters += 1)
                    .on_hover_change(|s: &mut State, on, _| s.sib_hover.push(on)),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (220.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_move(20.0, 30.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(20.0, 30.0);
    rt.pointer_move(100.0, 30.0);
    rt.frame(1.0 / 60.0);
    // Pointer leaves window while drag holds capture (stale pos stays over `sib`).
    rt.pointer_leave();
    rt.frame(1.0 / 60.0);
    assert!(rt.pressing());

    // Escape cancels the drag: must NOT light phantom hover at stale pre-leave coords!
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.cancelled, [(true, true)]);
    assert_eq!(rt.pointer(), None, "deferred leave clears pointer position on Escape");
    assert!(rt.pointer.hovered.is_none());
    assert!(rt.pointer.hover_hit.is_none());
    assert!(rt.state.sib_hover.is_empty(), "no phantom on_hover_change on sib: {:?}", rt.state.sib_hover);
    assert_eq!(rt.state.sib_enters, 0, "no phantom on_hover on sib");
    assert_eq!(hover_target(&rt, "sib"), 0.0, "no phantom P_HOVER on sib");
    assert_eq!(rt.state.handle_hover, [true, false], "captured handle hears leave cleanly");
    assert_eq!(rt.cursor(), Cursor::Default);
}

#[test]
fn paintless_hover_alone_child_does_not_flash_parent_on_ancestor_press() {
    use crate::el::row;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .key("parent-row")
            .size(200.0, 40.0)
            .hover(Color::WHITE.alpha(0.2))
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(|_: &mut ()| {})
            // Paintless hover_alone child: NO .hover(...) and NO .hover_group() -> no P_HOVER track!
            .child(el().key("alone").size(40.0, 40.0).hover_alone())
    }

    for same_frame in [false, true] {
        let mut rt = Runtime::new((), view, (200.0, 40.0), Env::new(true, 1.0));
        rt.frame(0.0);

        rt.pointer_move(20.0, 20.0);
        if !same_frame {
            rt.frame(1.0 / 60.0);
            assert_eq!(hover_target(&rt, "parent-row"), 0.0, "paintless hover_alone shadows row");
        }

        // Pressing over the paintless hover_alone child: parent captures, must NOT flash lit!
        rt.pointer_down(20.0, 20.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            hover_target(&rt, "parent-row"),
            0.0,
            "same_frame={same_frame}: parent-row must not flash lit on press over paintless hover_alone",
        );

        // Dragging off `alone` onto `parent-row` lights `parent-row`.
        rt.pointer_move(120.0, 20.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "parent-row"), 1.0, "dragging off alone lights captured parent");

        // Dragging back over `alone` while still held keeps `alone` suppressed (no re-shadow).
        rt.pointer_move(20.0, 20.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "parent-row"), 1.0, "capture gates paintless hover_alone re-entry");

        // Releasing over `alone` restores shadowing immediately.
        rt.pointer_up(20.0, 20.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(hover_target(&rt, "parent-row"), 0.0, "release restores paintless hover_alone shadowing");
    }
}

#[test]
fn secondary_up_syncs_hover_once_after_actions_and_respects_leave() {
    use crate::PointerButton;
    use crate::el::{Phase, row};

    #[derive(Default)]
    struct State {
        log: Vec<&'static str>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        row()
            .size(200.0, 40.0)
            .child(
                el().key("src")
                    .size(80.0, 40.0)
                    .pointer_buttons([PointerButton::Primary, PointerButton::Secondary])
                    .on_secondary_press(|s: &mut State, _, _| s.log.push("sec-press"))
                    .on_drag(|s: &mut State, d, tx| {
                        if tx.button() == PointerButton::Secondary && d.phase == Phase::Up {
                            s.log.push("sec-drag-up");
                        }
                    }),
            )
            .child(
                el().key("sib")
                    .size(80.0, 40.0)
                    .on_press(|_: &mut State| {})
                    .on_hover(|s: &mut State| s.log.push("sib-hover"))
                    .on_hover_change(|s: &mut State, on, _| {
                        s.log.push(if on { "sib-enter" } else { "sib-leave" });
                    }),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Secondary drag onto `sib` and release: single hover sync strictly AFTER sec-drag-up.
    rt.pointer_move(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.secondary_down(20.0, 20.0);
    rt.pointer_move(120.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.log.is_empty(), "suppressed during secondary drag: {:?}", rt.state.log);

    rt.secondary_up(120.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, ["sec-drag-up", "sib-enter", "sib-hover"]);

    // Leaving the window during secondary drag and releasing at stale coords must NOT hover `sib`.
    rt.pointer_move(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.state.log.clear();
    rt.secondary_down(20.0, 20.0);
    rt.pointer_move(120.0, 20.0);
    rt.pointer_leave();
    rt.secondary_up(120.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, ["sec-drag-up"], "stale release after pointer_leave must not hover sib");
    assert_eq!(rt.pointer(), None);
}

#[test]
fn hovered_link_and_link_states_align_with_capture_under_ancestor_secondary_capture() {
    use crate::{Link, TextStyle};

    #[derive(Default)]
    struct State {
        hovers: Vec<Option<String>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col()
            .key("card")
            .size(280.0, 60.0)
            .on_secondary_press(|_: &mut State, _, _| {})
            .child(
                text("one mid two")
                    .key("doc")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .size(260.0, 40.0)
                    .link(Link::new(0..3, "https://example.com/1"))
                    .link(Link::new(8..11, "https://example.com/2"))
                    .on_link_hover(|s: &mut State, url, _, _| s.hovers.push(url.map(str::to_owned))),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (280.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let doc_i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("doc")).unwrap();
    let (l1x, l1y) = rt.find("https://example.com/1").unwrap();
    let (l2x, l2y) = rt.find("https://example.com/2").unwrap();
    let mid_x = (l1x + l2x) * 0.5;

    // 1. Hover link 1, then secondary-down (`card` captures `cap != doc`): link 1 stays hovered.
    rt.pointer_move(l1x, l1y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().hovered_link().map(|(_, k)| k), Some(0));
    assert_eq!(rt.core().link_states(doc_i).0, Some(0));

    rt.secondary_down(l1x, l1y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().hovered_link().map(|(_, k)| k), Some(0), "stationary capture keeps link 1");
    assert_eq!(rt.core().link_states(doc_i).0, Some(0));

    // 2. Drag onto link 2 while `card` still holds secondary capture: both callback and paint suppress!
    rt.state.hovers.clear();
    rt.pointer_move(l2x, l2y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hovers, [None], "link 1 leaves, link 2 must not fire on_link_hover");
    assert_eq!(rt.core().hovered_link(), None, "hovered_link() suppressed on link 2 under ancestor capture");
    assert_eq!(rt.core().link_states(doc_i).0, None, "link_states() underline suppressed on link 2");

    // 3. Release over link 2: restores callback and underline immediately.
    rt.state.hovers.clear();
    rt.secondary_up(l2x, l2y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hovers, [Some("https://example.com/2".into())]);
    assert_eq!(rt.core().hovered_link().map(|(_, k)| k), Some(1));
    assert_eq!(rt.core().link_states(doc_i).0, Some(1));

    // 4. Secondary-down on plain middle text (`doc` has no hovered link), drag onto link 1: suppressed!
    rt.pointer_move(mid_x, l1y);
    rt.frame(1.0 / 60.0);
    rt.state.hovers.clear();
    rt.secondary_down(mid_x, l1y);
    rt.pointer_move(l1x, l1y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.hovers.is_empty());
    assert_eq!(rt.core().hovered_link(), None);
    assert_eq!(rt.core().link_states(doc_i).0, None);
    rt.secondary_up(l1x, l1y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().hovered_link().map(|(_, k)| k), Some(0));
}