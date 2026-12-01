use super::*;
use crate::{Phase, ScrollSpec, col, el, memo, row};

#[derive(Default)]
struct ListState {
    drags: Vec<(Phase, f32, f32, bool)>,
    taps: usize,
}

fn vertical_list_view(_: &ListState, _: &mut Cx<ListState>) -> El {
    col().key("list").size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).children(
        (0..20).map(|i| {
            el().key(format!("row{i}"))
                .w_full()
                .h(40.0)
                .on_press(|s: &mut ListState| s.taps += 1)
                .on_drag(|s: &mut ListState, d: &mut Drag, _| {
                    s.drags.push((d.phase, d.dx, d.dy, d.cancelled()));
                })
                .touch_drag_axis(true)
        }),
    )
}

fn vertical_list_rig() -> Runtime<ListState> {
    let mut rt = Runtime::new(ListState::default(), vertical_list_view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    rt
}

fn list_scroll_y(rt: &Runtime<ListState>) -> f64 {
    let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("list")).unwrap().id;
    rt.scroll.scrolls[&id].offset
}

#[test]
fn horizontal_touch_drag_axis_drags_horizontally_and_yields_vertically_to_scroll_view() {
    let mut rt = vertical_list_rig();

    // 1. Horizontal swipe drags the row and keeps the vertical list still.
    rt.touch(1, TouchPhase::Started, 100.0, 60.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 140.0, 64.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 140.0, 64.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(list_scroll_y(&rt), 0.0, "horizontal drag must not pan vertical list");
    assert_eq!(rt.state.taps, 0, "drag must not fire on_press");
    assert!(
        rt.state.drags.iter().any(|&(p, dx, _, c)| p == Phase::Move && dx == 40.0 && !c),
        "horizontal swipe must drag row: {:?}",
        rt.state.drags
    );
    assert_eq!(rt.state.drags.last().map(|&(p, _, _, c)| (p, c)), Some((Phase::Up, false)));

    // 2. Vertical swipe pans the vertical list and delivers one cancelled Phase::Up to on_drag.
    rt.state.drags.clear();
    rt.touch(2, TouchPhase::Started, 100.0, 120.0, 0.10);
    for i in 1..=5 {
        let t = 0.10 + i as f64 * 0.01;
        rt.touch(2, TouchPhase::Moved, 100.0 + i as f32, 120.0 - 15.0 * i as f32, t);
    }
    rt.touch(2, TouchPhase::Ended, 105.0, 45.0, 0.155);
    rt.frame(1.0 / 60.0);
    let lifted = list_scroll_y(&rt);
    assert!(lifted >= 65.0, "vertical swipe must pan list, got {lifted}");
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert!(list_scroll_y(&rt) > lifted + 20.0, "vertical pan must fling with momentum");
    assert_eq!(rt.state.taps, 0, "panned touch must not fire on_press");
    assert!(
        !rt.state.drags.iter().any(|&(p, ..)| p == Phase::Move),
        "yielded drag must hear no Move events: {:?}",
        rt.state.drags
    );
    let ups: Vec<_> = rt.state.drags.iter().filter(|&&(p, ..)| p == Phase::Up).collect();
    assert_eq!(ups.len(), 1, "yielded drag must hear exactly one Up: {:?}", rt.state.drags);
    assert!(ups[0].3, "yielded drag Up must be cancelled: {:?}", rt.state.drags);

    // 3. Tap within slop still fires on_press and non-cancelled Up.
    rt.state.drags.clear();
    rt.touch(3, TouchPhase::Started, 100.0, 60.0, 1.0);
    rt.touch(3, TouchPhase::Moved, 102.0, 61.0, 1.01);
    rt.touch(3, TouchPhase::Ended, 102.0, 61.0, 1.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 1, "tap within slop must click");
    assert_eq!(rt.state.drags.last().map(|&(p, _, _, c)| (p, c)), Some((Phase::Up, false)));
}

#[test]
fn vertical_touch_drag_axis_drags_vertically_and_yields_horizontally_to_scroll_x() {
    #[derive(Default)]
    struct StripState {
        drags: Vec<(Phase, f32, f32, bool)>,
    }
    fn strip_view(_: &StripState, _: &mut Cx<StripState>) -> El {
        row().key("strip").size(200.0, 120.0).scroll_x().children((0..10).map(|i| {
            el().key(format!("card{i}"))
                .size(80.0, 120.0)
                .on_drag(|s: &mut StripState, d: &mut Drag, _| {
                    s.drags.push((d.phase, d.dx, d.dy, d.cancelled()));
                })
                .touch_drag_axis(false)
        }))
    }
    let mut rt = Runtime::new(StripState::default(), strip_view, (200.0, 120.0), Env::default());
    rt.frame(0.0);
    let strip = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("strip")).unwrap().id;

    // Vertical swipe drags the card; horizontal strip stays at 0.
    rt.touch(1, TouchPhase::Started, 60.0, 60.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 63.0, 100.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 63.0, 100.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll.scrolls[&strip].x.offset, 0.0);
    assert!(rt.state.drags.iter().any(|&(p, _, dy, c)| p == Phase::Move && dy == 40.0 && !c));
    assert_eq!(rt.state.drags.last().map(|&(p, _, _, c)| (p, c)), Some((Phase::Up, false)));

    // Horizontal swipe pans the horizontal strip and cancels the vertical drag.
    rt.state.drags.clear();
    rt.touch(2, TouchPhase::Started, 150.0, 60.0, 0.1);
    rt.touch(2, TouchPhase::Moved, 80.0, 62.0, 0.12);
    rt.touch(2, TouchPhase::Ended, 80.0, 62.0, 0.14);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.scroll.scrolls[&strip].x.offset >= 60.0,
        "horizontal swipe must pan scroll_x, got {}",
        rt.scroll.scrolls[&strip].x.offset
    );
    assert!(!rt.state.drags.iter().any(|&(p, ..)| p == Phase::Move));
    assert_eq!(rt.state.drags.last().map(|&(p, _, _, c)| (p, c)), Some((Phase::Up, true)));
}

#[test]
fn axis_drag_without_perpendicular_scroller_cancels_drag_on_off_axis_swipe() {
    #[derive(Default)]
    struct Solo {
        drags: Vec<(Phase, bool)>,
        taps: usize,
    }
    fn solo_view(_: &Solo, _: &mut Cx<Solo>) -> El {
        el().key("card")
            .size(200.0, 120.0)
            .on_press(|s: &mut Solo| s.taps += 1)
            .on_drag(|s: &mut Solo, d: &mut Drag, _| s.drags.push((d.phase, d.cancelled())))
            .touch_drag_axis(true)
    }
    let mut rt = Runtime::new(Solo::default(), solo_view, (200.0, 120.0), Env::default());
    rt.frame(0.0);

    rt.touch(1, TouchPhase::Started, 100.0, 60.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 102.0, 100.0, 0.01);
    rt.touch(1, TouchPhase::Moved, 102.0, 115.0, 0.02);
    rt.touch(1, TouchPhase::Ended, 102.0, 115.0, 0.03);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 0);
    assert_eq!(rt.state.drags, vec![(Phase::Down, false), (Phase::Up, true)]);
    assert!(!rt.touching());
}

#[test]
fn mouse_drag_ignores_touch_drag_axis() {
    let mut rt = vertical_list_rig();
    rt.pointer_move(100.0, 60.0);
    rt.pointer_down(100.0, 60.0);
    rt.pointer_move(100.0, 105.0);
    rt.pointer_up(100.0, 105.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(list_scroll_y(&rt), 0.0);
    assert!(
        rt.state.drags.iter().any(|&(p, _, dy, c)| p == Phase::Move && dy == 45.0 && !c),
        "mouse drag must still work along perpendicular axis: {:?}",
        rt.state.drags
    );
    assert_eq!(rt.state.drags.last().map(|&(p, _, _, c)| (p, c)), Some((Phase::Up, false)));
}

#[test]
fn long_press_on_drag_without_own_secondary_press_opens_no_menu_while_own_secondary_press_does() {
    #[derive(Default)]
    struct HoldCards {
        ancestor_menus: usize,
        card_menus: usize,
        plain_drags: Vec<(Phase, bool)>,
        menu_drags: Vec<(Phase, bool)>,
    }
    fn cards_view(_: &HoldCards, _: &mut Cx<HoldCards>) -> El {
        col().key("root")
            .size(200.0, 200.0)
            .on_secondary_press(|s: &mut HoldCards, _, _| s.ancestor_menus += 1)
            .child(
                el().key("plain_drag")
                    .size(200.0, 80.0)
                    .on_drag(|s: &mut HoldCards, d: &mut Drag, _| s.plain_drags.push((d.phase, d.cancelled()))),
            )
            .child(
                el().key("menu_drag")
                    .size(200.0, 80.0)
                    .on_drag(|s: &mut HoldCards, d: &mut Drag, _| s.menu_drags.push((d.phase, d.cancelled())))
                    .on_secondary_press(|s: &mut HoldCards, _, _| s.card_menus += 1),
            )
    }
    let mut rt = Runtime::new(HoldCards::default(), cards_view, (200.0, 200.0), Env::default());
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.frame(0.0);

    // 1. Holding still on plain_drag (no own on_secondary_press) must arm no hold, open no
    // ancestor menu, and keep the drag alive so moving afterwards picks up and drags.
    rt.touch(1, TouchPhase::Started, 100.0, 40.0, 0.0);
    assert_eq!(rt.wake_deadline(), None, "on_drag without own on_secondary_press must not arm hold wake");
    rt.frame.test_clock_mut().unwrap().seek(0.70);
    rt.frame(0.70);
    assert_eq!(rt.state.ancestor_menus, 0, "ancestor context menu must not open on on_drag hold");
    assert!(!rt.core().touch_in_menu());
    assert_eq!(rt.state.plain_drags, vec![(Phase::Down, false)], "drag must remain live after hold duration");

    // Host live contextmenu (web Android/Linux/ChromeOS) must also be ignored.
    let host_fired = {
        let (core, app) = rt.split_mut();
        core.host_touch_hold(&app, 1)
    };
    assert!(!host_fired, "host_touch_hold must not fire on on_drag without own on_secondary_press");

    // Moving after the long hold drags normally.
    rt.touch(1, TouchPhase::Moved, 140.0, 40.0, 0.72);
    rt.touch(1, TouchPhase::Ended, 140.0, 40.0, 0.74);
    rt.frame(0.02);
    assert!(rt.state.plain_drags.contains(&(Phase::Move, false)));
    assert_eq!(rt.state.plain_drags.last(), Some(&(Phase::Up, false)));

    // 2. Holding still on menu_drag (has its own on_secondary_press) still opens its menu and
    // cancels the drag.
    rt.frame.test_clock_mut().unwrap().seek(1.0);
    rt.touch(2, TouchPhase::Started, 100.0, 120.0, 1.0);
    assert_eq!(rt.wake_deadline(), Some(1.0 + LONG_PRESS));
    rt.frame.test_clock_mut().unwrap().seek(1.60);
    rt.frame(0.60);
    assert_eq!(rt.state.card_menus, 1, "on_drag with its own on_secondary_press must still open its menu");
    assert_eq!(rt.state.ancestor_menus, 0);
    assert!(rt.core().touch_in_menu());
    assert_eq!(rt.state.menu_drags, vec![(Phase::Down, false), (Phase::Up, true)]);
    rt.touch(2, TouchPhase::Ended, 100.0, 120.0, 1.65);
    rt.frame(0.02);
    assert!(!rt.touching());
}

#[test]
fn memo_reuse_updates_when_touch_drag_axis_changes() {
    #[derive(Default)]
    struct MemoAxis {
        axis: Option<bool>,
        drags: Vec<(Phase, bool)>,
    }
    fn memo_view(s: &MemoAxis, _: &mut Cx<MemoAxis>) -> El {
        let axis = s.axis;
        // Build on_drag once inside the memo so its Rc matches built.root.handlers.on_drag, and
        // attach only touch_drag_axis on the memo placeholder so memo_reuse::same_handlers reaches
        // the touch_drag_axis comparison when `axis` flips while the memo version stays constant.
        let mut row_el = memo("row", 0u32, || {
            el().size(200.0, 40.0)
                .on_drag(|s: &mut MemoAxis, d: &mut Drag, _| s.drags.push((d.phase, d.cancelled())))
        })
        .key("row");
        if let Some(horizontal) = axis {
            row_el = row_el.touch_drag_axis(horizontal);
        }
        col().key("list")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(row_el)
            .children((1..15).map(|i| el().key(format!("r{i}")).w_full().h(40.0)))
    }
    let mut rt = Runtime::new(MemoAxis::default(), memo_view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    let list = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("list")).unwrap().id;

    // Initially axis = None: vertical drag drags the element (does not pan list).
    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 60.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 100.0, 60.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll.scrolls[&list].offset, 0.0);
    assert_eq!(rt.state.drags.last(), Some(&(Phase::Up, false)));

    // Flip to Some(true) without bumping the memo version: memo reuse must notice touch_drag_axis
    // changed so a vertical swipe now pans the list and cancels the drag.
    rt.state.drags.clear();
    rt.update(|s, _| s.axis = Some(true));
    rt.frame(1.0 / 60.0);
    rt.touch(2, TouchPhase::Started, 100.0, 35.0, 0.1);
    rt.touch(2, TouchPhase::Moved, 100.0, 5.0, 0.12);
    rt.touch(2, TouchPhase::Ended, 100.0, 5.0, 0.14);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.scroll.scrolls[&list].offset >= 20.0,
        "after touch_drag_axis(true), vertical swipe must pan list, got {}",
        rt.scroll.scrolls[&list].offset
    );
    assert_eq!(rt.state.drags, vec![(Phase::Down, false), (Phase::Up, true)]);
}
