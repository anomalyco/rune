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
    let id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("list")).unwrap().id;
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

    // 3. Once the fling settles (tapping mid-fling catches it), a tap within slop still fires on_press and non-cancelled Up.
    let (mut prev_y, mut still) = (list_scroll_y(&rt), 0);
    for _ in 0..600 {
        rt.frame(1.0 / 60.0);
        let cur_y = list_scroll_y(&rt);
        if (cur_y - prev_y).abs() < 1e-6 {
            still += 1;
            if still >= 4 { break; }
        } else {
            still = 0;
            prev_y = cur_y;
        }
    }
    rt.state.drags.clear();
    rt.touch(3, TouchPhase::Started, 100.0, 60.0, 12.0);
    rt.touch(3, TouchPhase::Moved, 102.0, 61.0, 12.01);
    rt.touch(3, TouchPhase::Ended, 102.0, 61.0, 12.02);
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
    let strip = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("strip")).unwrap().id;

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
    let list = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("list")).unwrap().id;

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

#[test]
fn horizontal_touch_drag_axis_child_hands_off_vertically_to_claims_drag_axis_ancestor() {
    #[derive(Default)]
    struct SheetSlider {
        order: Vec<(&'static str, Phase, bool)>,
        slider: Vec<(Phase, f32, f32, bool, bool)>,
        sheet: Vec<(Phase, f32, f32, bool, bool)>,
        slider_up_data: Option<f32>,
        sheet_down_data: Option<f32>,
        slider_taps: usize,
        sheet_taps: usize,
    }
    fn view(_: &SheetSlider, _: &mut Cx<SheetSlider>) -> El {
        col().key("sheet")
            .size(200.0, 200.0)
            .on_press(|s: &mut SheetSlider| s.sheet_taps += 1)
            .on_drag(|s: &mut SheetSlider, d: &mut Drag, _| {
                if d.phase == Phase::Down {
                    s.sheet_down_data = Some(d.data);
                }
                s.order.push(("sheet", d.phase, d.cancelled()));
                s.sheet.push((d.phase, d.dx, d.dy, d.cancelled(), d.touch()));
            })
            .claims_drag_axis(false)
            .child(
                el().key("slider")
                    .size(200.0, 80.0)
                    .on_press(|s: &mut SheetSlider| s.slider_taps += 1)
                    .on_drag(|s: &mut SheetSlider, d: &mut Drag, _| {
                        if d.phase == Phase::Down {
                            d.data = 42.0;
                        } else if d.phase == Phase::Up {
                            s.slider_up_data = Some(d.data);
                        }
                        s.order.push(("slider", d.phase, d.cancelled()));
                        s.slider.push((d.phase, d.dx, d.dy, d.cancelled(), d.escaped()));
                    })
                    .touch_drag_axis(true),
            )
    }
    let mut rt = Runtime::new(SheetSlider::default(), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);

    // 1. Horizontal touch swipe drags the slider; vertical claiming sheet stays untouched.
    rt.touch(1, TouchPhase::Started, 100.0, 40.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 145.0, 43.0, 0.01);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Drag));
    rt.touch(1, TouchPhase::Ended, 145.0, 43.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sheet.is_empty(), "horizontal swipe must not claim vertical sheet");
    assert!(rt.state.slider.iter().any(|&(p, dx, _, c, _)| p == Phase::Move && dx == 45.0 && !c));
    assert_eq!(rt.state.slider.last().map(|&(p, _, _, c, e)| (p, c, e)), Some((Phase::Up, false, false)));
    assert_eq!((rt.state.slider_taps, rt.state.sheet_taps), (0, 0));

    // 2. Vertical touch swipe cancels slider (preserving its d.data) and hands off to sheet.
    rt.state = SheetSlider::default();
    rt.touch(2, TouchPhase::Started, 100.0, 40.0, 0.10);
    rt.frame(1.0 / 60.0);
    rt.touch(2, TouchPhase::Moved, 103.0, 95.0, 0.12);
    assert_eq!(
        rt.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Drag),
        "orthogonal touch swipe must hand off to Mode::Drag, not Mode::Cancelled"
    );
    rt.touch(2, TouchPhase::Moved, 103.0, 125.0, 0.14);
    rt.touch(2, TouchPhase::Ended, 103.0, 125.0, 0.16);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching());
    assert_eq!((rt.state.slider_taps, rt.state.sheet_taps), (0, 0));
    assert_eq!(rt.state.slider_up_data, Some(42.0), "slider cancelled Up must keep slider's d.data");
    assert_eq!(rt.state.sheet_down_data, Some(0.0), "sheet Down must start with fresh d.data");
    assert_eq!(
        rt.state.slider,
        vec![(Phase::Down, 0.0, 0.0, false, false), (Phase::Up, 0.0, 0.0, true, false)],
        "slider must hear exactly Down and one cancelled non-escaped Up with no Move"
    );
    assert_eq!(rt.state.sheet.first(), Some(&(Phase::Down, 0.0, 0.0, false, true)));
    assert!(rt.state.sheet.iter().any(|&(p, dx, dy, c, t)| p == Phase::Move && dx == 3.0 && dy == 55.0 && !c && t));
    assert!(rt.state.sheet.iter().any(|&(p, dx, dy, c, t)| p == Phase::Move && dx == 3.0 && dy == 85.0 && !c && t));
    assert_eq!(rt.state.sheet.last(), Some(&(Phase::Up, 3.0, 85.0, false, true)));
    assert_eq!(
        &rt.state.order[..3],
        &[("slider", Phase::Down, false), ("slider", Phase::Up, true), ("sheet", Phase::Down, false)],
        "slider cancelled Up must precede sheet Down"
    );

    // 3. Tap within TOUCH_SLOP clicks slider and leaves sheet untouched.
    rt.state = SheetSlider::default();
    rt.touch(3, TouchPhase::Started, 100.0, 40.0, 0.20);
    rt.touch(3, TouchPhase::Moved, 102.0, 41.0, 0.21);
    rt.touch(3, TouchPhase::Ended, 102.0, 41.0, 0.22);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.slider_taps, rt.state.sheet_taps), (1, 0));
    assert!(rt.state.sheet.is_empty());
    assert_eq!(rt.state.slider.last().map(|&(p, _, _, c, _)| (p, c)), Some((Phase::Up, false)));

    // 4. TouchCancelled mid-claimed-drag cancels sheet without sending a duplicate Up to slider.
    rt.state = SheetSlider::default();
    rt.touch(4, TouchPhase::Started, 100.0, 40.0, 0.30);
    rt.touch(4, TouchPhase::Moved, 102.0, 95.0, 0.32);
    rt.touch(4, TouchPhase::Cancelled, 102.0, 95.0, 0.34);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching());
    assert_eq!(rt.state.slider.iter().filter(|&&(p, ..)| p == Phase::Up).count(), 1);
    assert_eq!(rt.state.sheet.last().map(|&(p, _, _, c, t)| (p, c, t)), Some((Phase::Up, true, true)));

    // 5. Mouse vertical drag ignores touch_drag_axis and stays with slider.
    rt.state = SheetSlider::default();
    rt.pointer_move(100.0, 40.0);
    rt.pointer_down(100.0, 40.0);
    rt.pointer_move(100.0, 95.0);
    rt.pointer_up(100.0, 95.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sheet.is_empty(), "mouse drag must not claim touch_drag_axis child");
    assert!(rt.state.slider.iter().any(|&(p, _, dy, c, _)| p == Phase::Move && dy == 55.0 && !c));
    assert_eq!(rt.state.slider.last().map(|&(p, _, _, c, _)| (p, c)), Some((Phase::Up, false)));
}

#[test]
fn vertical_touch_drag_axis_child_hands_off_horizontally_to_claims_drag_axis_ancestor() {
    #[derive(Default)]
    struct PagerVSlider {
        child: Vec<(Phase, f32, f32, bool, bool)>,
        pager: Vec<(Phase, f32, f32, bool, bool)>,
        child_taps: usize,
        pager_taps: usize,
    }
    fn view(_: &PagerVSlider, _: &mut Cx<PagerVSlider>) -> El {
        row().key("pager")
            .size(200.0, 200.0)
            .on_press(|s: &mut PagerVSlider| s.pager_taps += 1)
            .on_drag(|s: &mut PagerVSlider, d: &mut Drag, _| {
                s.pager.push((d.phase, d.dx, d.dy, d.cancelled(), d.touch()));
            })
            .claims_drag_axis(true)
            .child(
                el().key("vslider")
                    .size(200.0, 200.0)
                    .on_press(|s: &mut PagerVSlider| s.child_taps += 1)
                    .on_drag(|s: &mut PagerVSlider, d: &mut Drag, _| {
                        s.child.push((d.phase, d.dx, d.dy, d.cancelled(), d.escaped()));
                    })
                    .touch_drag_axis(false),
            )
    }
    let mut rt = Runtime::new(PagerVSlider::default(), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);

    // 1. Vertical touch swipe drags the child; horizontal claiming pager stays untouched.
    rt.touch(1, TouchPhase::Started, 100.0, 60.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 102.0, 120.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 102.0, 120.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.pager.is_empty());
    assert!(rt.state.child.iter().any(|&(p, _, dy, c, _)| p == Phase::Move && dy == 60.0 && !c));
    assert_eq!(rt.state.child.last().map(|&(p, _, _, c, _)| (p, c)), Some((Phase::Up, false)));

    // 2. Horizontal touch swipe cancels vertical child and hands off to horizontal pager.
    rt.state = PagerVSlider::default();
    rt.touch(2, TouchPhase::Started, 60.0, 100.0, 0.10);
    rt.touch(2, TouchPhase::Moved, 120.0, 103.0, 0.12);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Drag));
    rt.touch(2, TouchPhase::Ended, 120.0, 103.0, 0.14);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching());
    assert_eq!((rt.state.child_taps, rt.state.pager_taps), (0, 0));
    assert_eq!(
        rt.state.child,
        vec![(Phase::Down, 0.0, 0.0, false, false), (Phase::Up, 0.0, 0.0, true, false)]
    );
    assert_eq!(rt.state.pager.first(), Some(&(Phase::Down, 0.0, 0.0, false, true)));
    assert!(rt.state.pager.iter().any(|&(p, dx, dy, c, t)| p == Phase::Move && dx == 60.0 && dy == 3.0 && !c && t));
    assert_eq!(rt.state.pager.last(), Some(&(Phase::Up, 60.0, 3.0, false, true)));
}

#[test]
fn same_axis_and_scroll_arbitration_with_touch_drag_axis_and_claims_drag_axis() {
    #[derive(Default)]
    struct Arb {
        same_anc: Vec<Phase>,
        same_child: Vec<(Phase, bool)>,
        free_anc: Vec<Phase>,
        free_child: Vec<(Phase, bool)>,
        outer_claim: Vec<Phase>,
        outer_claim_child: Vec<(Phase, bool)>,
        inner_claim: Vec<(Phase, bool)>,
        inner_claim_child: Vec<(Phase, bool)>,
    }
    fn view(_: &Arb, _: &mut Cx<Arb>) -> El {
        col().key("root")
            .size(200.0, 400.0)
            // [0..100]: same-axis touch_drag_axis(true) inside claims_drag_axis(true).
            .child(
                row().key("same-anc")
                    .size(200.0, 100.0)
                    .on_drag(|s: &mut Arb, d: &mut Drag, _| s.same_anc.push(d.phase))
                    .claims_drag_axis(true)
                    .child(
                        el().key("same-child")
                            .size(200.0, 100.0)
                            .on_drag(|s: &mut Arb, d: &mut Drag, _| s.same_child.push((d.phase, d.cancelled())))
                            .touch_drag_axis(true),
                    ),
            )
            // [100..200]: unconstrained on_drag inside claims_drag_axis(false).
            .child(
                col().key("free-anc")
                    .size(200.0, 100.0)
                    .on_drag(|s: &mut Arb, d: &mut Drag, _| s.free_anc.push(d.phase))
                    .claims_drag_axis(false)
                    .child(
                        el().key("free-child")
                            .size(200.0, 100.0)
                            .on_drag(|s: &mut Arb, d: &mut Drag, _| s.free_child.push((d.phase, d.cancelled()))),
                    ),
            )
            // [200..300]: outer claims_drag_axis(false) -> inner vertical scroll -> horizontal child.
            .child(
                col().key("outer-claim")
                    .size(200.0, 100.0)
                    .on_drag(|s: &mut Arb, d: &mut Drag, _| s.outer_claim.push(d.phase))
                    .claims_drag_axis(false)
                    .child(
                        col().key("inner-vscroll")
                            .size(200.0, 100.0)
                            .scroll(ScrollSpec { stick_bottom: false })
                            .child(
                                el().key("outer-claim-child")
                                    .size(200.0, 400.0)
                                    .on_drag(|s: &mut Arb, d: &mut Drag, _| {
                                        s.outer_claim_child.push((d.phase, d.cancelled()));
                                    })
                                    .touch_drag_axis(true),
                            ),
                    ),
            )
            // [300..400]: outer vertical scroll -> inner claims_drag_axis(false) -> horizontal child.
            .child(
                col().key("outer-vscroll")
                    .size(200.0, 100.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col().key("inner-claim")
                            .size(200.0, 400.0)
                            .on_drag(|s: &mut Arb, d: &mut Drag, _| s.inner_claim.push((d.phase, d.cancelled())))
                            .claims_drag_axis(false)
                            .child(
                                el().key("inner-claim-child")
                                    .size(200.0, 400.0)
                                    .on_drag(|s: &mut Arb, d: &mut Drag, _| {
                                        s.inner_claim_child.push((d.phase, d.cancelled()));
                                    })
                                    .touch_drag_axis(true),
                            ),
                    ),
            )
    }
    let mut rt = Runtime::new(Arb::default(), view, (200.0, 400.0), Env::default());
    rt.frame(0.0);
    let inner_v = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("inner-vscroll")).unwrap().id;
    let outer_v = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("outer-vscroll")).unwrap().id;

    // 1a. Same-axis horizontal swipe stays with child.
    rt.touch(1, TouchPhase::Started, 60.0, 50.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 120.0, 52.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 120.0, 52.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.same_anc.is_empty());
    assert!(rt.state.same_child.contains(&(Phase::Move, false)));
    assert_eq!(rt.state.same_child.last(), Some(&(Phase::Up, false)));

    // 1b. Vertical swipe on horizontal child inside horizontal claimer cancels without claiming.
    rt.state.same_child.clear();
    rt.touch(2, TouchPhase::Started, 60.0, 20.0, 0.10);
    rt.touch(2, TouchPhase::Moved, 62.0, 80.0, 0.11);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Cancelled));
    rt.touch(2, TouchPhase::Ended, 62.0, 80.0, 0.12);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.same_anc.is_empty());
    assert_eq!(rt.state.same_child, vec![(Phase::Down, false), (Phase::Up, true)]);

    // 2. Unconstrained on_drag child keeps vertical swipe inside vertical claimer.
    rt.touch(3, TouchPhase::Started, 100.0, 120.0, 0.20);
    rt.touch(3, TouchPhase::Moved, 100.0, 180.0, 0.21);
    rt.touch(3, TouchPhase::Ended, 100.0, 180.0, 0.22);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.free_anc.is_empty());
    assert!(rt.state.free_child.contains(&(Phase::Move, false)));
    assert_eq!(rt.state.free_child.last(), Some(&(Phase::Up, false)));

    // 3. Inner vertical scroll strictly inside outer vertical claimer pans first.
    rt.touch(4, TouchPhase::Started, 100.0, 280.0, 0.30);
    rt.touch(4, TouchPhase::Moved, 101.0, 220.0, 0.32);
    rt.touch(4, TouchPhase::Ended, 101.0, 220.0, 0.34);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.scroll.scrolls[&inner_v].offset >= 50.0,
        "inner vertical scroll must win over outer claimer, got {}",
        rt.scroll.scrolls[&inner_v].offset
    );
    assert!(rt.state.outer_claim.is_empty());
    assert_eq!(rt.state.outer_claim_child, vec![(Phase::Down, false), (Phase::Up, true)]);

    // 4. Inner vertical claimer strictly inside outer vertical scroll claims first.
    rt.touch(5, TouchPhase::Started, 100.0, 380.0, 0.40);
    rt.touch(5, TouchPhase::Moved, 101.0, 320.0, 0.42);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Drag));
    rt.touch(5, TouchPhase::Ended, 101.0, 320.0, 0.44);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll.scrolls[&outer_v].offset, 0.0, "outer scroll must yield to inner claimer");
    assert_eq!(rt.state.inner_claim.first(), Some(&(Phase::Down, false)));
    assert!(rt.state.inner_claim.contains(&(Phase::Move, false)));
    assert_eq!(rt.state.inner_claim.last(), Some(&(Phase::Up, false)));
    assert_eq!(rt.state.inner_claim_child, vec![(Phase::Down, false), (Phase::Up, true)]);
}

#[test]
fn direct_hit_claims_drag_axis_yields_off_axis_to_inner_scroll_and_cancels_on_padding() {
    #[derive(Default)]
    struct DrawerState {
        drags: Vec<(Phase, bool)>,
    }
    fn view(_: &DrawerState, _: &mut Cx<DrawerState>) -> El {
        el().key("root")
            .size(240.0, 240.0)
            .on_drag(|s: &mut DrawerState, d: &mut Drag, _| s.drags.push((d.phase, d.cancelled())))
            .claims_drag_axis(true)
            .child(
                col().key("vlist")
                    .absolute(20.0, 20.0)
                    .size(200.0, 200.0)
                    .gap(16.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..20).map(|i| {
                        let item = el().key(format!("row{i}")).w_full().h(30.0);
                        if i % 2 == 0 { item.on_press(|_: &mut DrawerState| {}) } else { item }
                    })),
            )
    }
    let mut rt = Runtime::new(DrawerState::default(), view, (240.0, 240.0), Env::default());
    rt.frame(0.0);
    let vlist = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("vlist")).unwrap().id;

    // 1. Vertical swipe starting in a gap between rows inside vlist pans vlist and cancels root.
    rt.touch(1, TouchPhase::Started, 100.0, 150.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 101.0, 80.0, 0.02);
    rt.touch(1, TouchPhase::Ended, 101.0, 80.0, 0.04);
    rt.frame(1.0 / 60.0);
    let after_gap = rt.scroll.scrolls[&vlist].offset;
    assert!(after_gap >= 50.0, "vertical swipe on gap must pan vlist, got {after_gap}");
    assert_eq!(rt.state.drags, vec![(Phase::Down, false), (Phase::Up, true)]);

    // 2. Vertical swipe starting on a non-pressable row inside vlist pans vlist and cancels root.
    rt.update(|_, tx| tx.scroll_to_instant("vlist", 0.0, 0.0));
    rt.frame(1.0 / 60.0);
    rt.state.drags.clear();
    rt.touch(2, TouchPhase::Started, 100.0, 172.0, 0.10);
    rt.touch(2, TouchPhase::Moved, 101.0, 102.0, 0.12);
    rt.touch(2, TouchPhase::Ended, 101.0, 102.0, 0.14);
    rt.frame(1.0 / 60.0);
    let after_row = rt.scroll.scrolls[&vlist].offset;
    assert!(after_row >= 50.0, "vertical swipe on non-pressable row must pan vlist, got {after_row}");
    assert_eq!(rt.state.drags, vec![(Phase::Down, false), (Phase::Up, true)]);

    // 3. Vertical swipe on root's outer padding cancels root's drag without panning vlist.
    rt.update(|_, tx| tx.scroll_to_instant("vlist", 0.0, 0.0));
    rt.frame(1.0 / 60.0);
    rt.state.drags.clear();
    rt.touch(3, TouchPhase::Started, 10.0, 120.0, 0.20);
    rt.touch(3, TouchPhase::Moved, 11.0, 60.0, 0.22);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Cancelled));
    rt.touch(3, TouchPhase::Ended, 11.0, 60.0, 0.24);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching());
    assert_eq!(rt.scroll.scrolls[&vlist].offset, 0.0);
    assert_eq!(rt.state.drags, vec![(Phase::Down, false), (Phase::Up, true)]);

    // 4. Horizontal swipe inside vlist (gap and non-pressable row) and on outer padding drags root.
    for (id, x0, y0, t0) in [(4, 100.0, 150.0, 0.30), (5, 100.0, 172.0, 0.40), (6, 10.0, 120.0, 0.50)] {
        rt.state.drags.clear();
        rt.touch(id, TouchPhase::Started, x0, y0, t0);
        rt.touch(id, TouchPhase::Moved, x0 + 60.0, y0 + 2.0, t0 + 0.02);
        rt.touch(id, TouchPhase::Ended, x0 + 60.0, y0 + 2.0, t0 + 0.04);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.scroll.scrolls[&vlist].offset, 0.0);
        assert_eq!(rt.state.drags.first(), Some(&(Phase::Down, false)));
        assert!(rt.state.drags.contains(&(Phase::Move, false)));
        assert_eq!(rt.state.drags.last(), Some(&(Phase::Up, false)));
    }
}

#[test]
fn direct_hit_same_axis_claims_drag_axis_yields_to_inner_scroll_but_drags_from_header() {
    #[derive(Default)]
    struct SheetState {
        drags: Vec<(Phase, bool)>,
    }
    fn view(_: &SheetState, _: &mut Cx<SheetState>) -> El {
        col().key("sheet")
            .size(200.0, 200.0)
            .on_drag(|s: &mut SheetState, d: &mut Drag, _| s.drags.push((d.phase, d.cancelled())))
            .claims_drag_axis(false)
            .child(el().key("header").size(200.0, 50.0))
            .child(
                col().key("list")
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..15).map(|i| el().key(format!("item{i}")).w_full().h(40.0))),
            )
    }
    let mut rt = Runtime::new(SheetState::default(), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    let list = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("list")).unwrap().id;

    // 1. Vertical swipe on non-pressable row inside inner vertical scroll pans the list first.
    rt.touch(1, TouchPhase::Started, 100.0, 150.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 90.0, 0.02);
    rt.touch(1, TouchPhase::Ended, 100.0, 90.0, 0.04);
    rt.frame(1.0 / 60.0);
    let scrolled = rt.scroll.scrolls[&list].offset;
    assert!(scrolled >= 45.0, "inner vertical scroll must pan first, got {scrolled}");
    assert_eq!(rt.state.drags, vec![(Phase::Down, false), (Phase::Up, true)]);

    // 2. Vertical swipe on non-pressable header outside inner scroll drags the sheet.
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 0.0));
    rt.frame(1.0 / 60.0);
    rt.state.drags.clear();
    rt.touch(2, TouchPhase::Started, 100.0, 25.0, 0.10);
    rt.touch(2, TouchPhase::Moved, 100.0, 85.0, 0.12);
    rt.touch(2, TouchPhase::Ended, 100.0, 85.0, 0.14);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll.scrolls[&list].offset, 0.0);
    assert_eq!(rt.state.drags.first(), Some(&(Phase::Down, false)));
    assert!(rt.state.drags.contains(&(Phase::Move, false)));
    assert_eq!(rt.state.drags.last(), Some(&(Phase::Up, false)));

    // 3. Horizontal swipe on non-pressable header cancels the vertical-only sheet drag.
    rt.state.drags.clear();
    rt.touch(3, TouchPhase::Started, 100.0, 25.0, 0.20);
    rt.touch(3, TouchPhase::Moved, 160.0, 26.0, 0.22);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Cancelled));
    rt.touch(3, TouchPhase::Ended, 160.0, 26.0, 0.24);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drags, vec![(Phase::Down, false), (Phase::Up, true)]);
}
