#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{Align, Live, Side, col, el, row};

#[derive(Default)]
struct FollowState {
    height: f32,
    removed: bool,
    hidden: bool,
    streaming: bool,
}

fn follow_view(s: &FollowState, _: &mut Cx<FollowState>) -> El {
    if s.hidden { return el(); }
    let mut stack = col().key("stack").w_full().growth(GrowthSpec::default())
        .child(el().key("lead").w_full().h(400.0))
        .child(el().key("grow").w_full().h(s.height).streaming(s.streaming));
    if !s.removed { stack = stack.child(el().key("tail").w_full().h(35.0)); }
    col().key("scroll").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
}

fn following(keep: bool) -> Runtime<FollowState> {
    let mut rt = Runtime::new(FollowState { height: 37.0, ..Default::default() }, follow_view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.update(move |s, tx| {
        s.height = 130.0;
        if keep { tx.keep_on_screen("tail"); } else { tx.scroll_into_view("tail"); }
    });
    rt.frame(1.0 / 120.0);
    rt
}

fn scroll(rt: &Runtime<FollowState>) -> &ScrollState {
    &rt.scroll.scrolls[&rt.node("scroll").unwrap().id]
}

#[test]
fn completed_reveal_and_keep_repin_the_end_and_go_idle() {
    for keep in [false, true] {
        let mut rt = following(keep);
        if !keep { assert!(!scroll(&rt).pinned()); }
        for _ in 0..240 { rt.frame(1.0 / 120.0); }
        assert!(rt.scroll.requests.is_empty());
        assert!(!rt.animating);
        assert!(scroll(&rt).pinned(), "the completed hold returns the end to stick_bottom");
        rt.update(|s, _| { s.height = 230.0; s.streaming = true; });
        for _ in 0..60 {
            rt.frame(1.0 / 120.0);
            assert!(scroll(&rt).pinned());
            assert!((scroll(&rt).offset - scroll(&rt).max).abs() < 0.05);
        }
    }
}

#[test]
fn all_scroll_input_and_later_destinations_cancel_a_reveal() {
    for input in 0..5 {
        let mut rt = following(false);
        assert!(rt.scroll.requests.reveals().next().is_some());
        match input {
            0 => rt.wheel_xy(100.0, 100.0, 0.0, 50.0),
            1 => { let i = rt.tree.slot_of_id(rt.node("scroll").unwrap().id).unwrap(); rt.page_to(i, |_, _, _| 0.0); }
            2 => rt.wheel(100.0, 100.0, 50.0),
            3 => rt.fling(100.0, 100.0, 100.0),
            _ => rt.update(|_, tx| { tx.scroll_into_view("tail"); tx.scroll_to_y("scroll", 0.0); }),
        }
        if input != 4 { assert!(rt.scroll.requests.reveals().next().is_none(), "input {input} cancels at arrival, even before wheel dispatch"); }
        rt.frame(1.0 / 120.0);
        assert!(rt.scroll.requests.reveals().next().is_none(), "input {input} cancels the reveal");
        let offset = scroll(&rt).offset;
        if input != 3 {
            for _ in 0..60 { rt.frame(1.0 / 120.0); }
            assert!((scroll(&rt).offset - offset).abs() < 0.05, "no reveal fights input {input}");
        }
    }
}

#[test]
fn a_missing_reveal_target_or_viewport_is_pruned_during_other_growth() {
    for hidden in [false, true] {
        let mut rt = following(false);
        rt.update(move |s, _| { s.removed = true; s.hidden = hidden; s.height = 300.0; });
        rt.frame(1.0 / 120.0);
        assert!(rt.scroll.requests.reveals().next().is_none(), "missing targets must not wait for unrelated growth");
        for _ in 0..240 { rt.frame(1.0 / 120.0); }
        assert!(!rt.animating);
    }
}

#[test]
fn instant_only_overrides_scroll_requests_in_that_commit() {
    let mut rt = Runtime::new(FollowState { height: 37.0, ..Default::default() }, follow_view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to("scroll", 0.0, 0.0));
    rt.frame(1.0 / 120.0);
    assert!(scroll(&rt).glide_to().is_some());
    rt.update(|_, tx| tx.instant());
    rt.frame(1.0 / 120.0);
    assert!(scroll(&rt).glide_to().is_some(), "an unrelated instant commit leaves an existing glide alone");
    rt.update(|_, tx| { tx.instant(); tx.scroll_to("scroll", 0.0, 100.0); });
    rt.frame(1.0 / 120.0);
    assert!(scroll(&rt).glide_to().is_none());
    assert!((scroll(&rt).offset - 100.0).abs() < 0.05);
    rt.update(|_, tx| { tx.instant(); tx.scroll_to_bottom("scroll"); });
    rt.frame(1.0 / 120.0);
    assert!(scroll(&rt).glide().is_none());
    assert!((scroll(&rt).offset - scroll(&rt).max).abs() < 0.05);
}

#[test]
fn revealing_an_already_visible_row_stops_a_running_glide() {
    let mut rt = Runtime::new(FollowState { height: 37.0, ..Default::default() }, follow_view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to("scroll", 0.0, 0.0));
    rt.frame(0.0);
    assert!(scroll(&rt).glide_to().is_some());
    rt.update(|_, tx| tx.scroll_into_view("tail"));
    rt.frame(1.0 / 120.0);
    assert!(scroll(&rt).glide().is_none() && scroll(&rt).glide_to().is_none());
    assert!((scroll(&rt).offset - scroll(&rt).max).abs() < 0.05);
    assert!(!rt.animating);
}

#[test]
fn revealing_another_viewport_does_not_move_a_virtual_reading_anchor() {
    fn view(_: &[f32; 2], _: &mut Cx<[f32; 2]>) -> El {
        row().size(600.0, 200.0).children((0..2).map(|list| {
            col().key(format!("scroll{list}")).size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false })
                .child(col().key(format!("stack{list}")).w_full().growth(GrowthSpec::default())
                    .virtual_rows(12, 50.0,
                        move |_: &[f32; 2], i| format!("r{list}-{i}").into(),
                        move |s: &[f32; 2], i| el().w_full().h(if i == 1 { s[list] } else { 50.0 })))
        }))
    }
    let mut rt = Runtime::new([50.0; 2], view, (600.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_y("scroll1", 150.0));
    for _ in 0..30 { rt.frame(1.0 / 120.0); }
    let y = |rt: &Runtime<[f32; 2]>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("r1-3")).unwrap().rect[1];
    let was = y(&rt);
    for height in [100.0, 30.0] {
        rt.update(move |s, tx| { s[1] = height; tx.scroll_into_view("r0-4"); });
        for _ in 0..60 {
            rt.frame(1.0 / 120.0);
            assert!((y(&rt) - was).abs() < 0.05, "the reader's row moved after height {height}: {} vs {was}", y(&rt));
        }
    }
}

#[test]
fn sticky_left_holds_a_header_to_the_viewport_while_content_scrolls_sideways() {
    struct S {
        pressed: usize,
        offset: Live<[f32; 2]>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(300.0, 200.0)
            .child(col().key("scroll").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).scroll_xy()
                .child(col().key("content").min_w(1000.0)
                    .child(row().key("header").w(300.0).h(30.0).justify_end().items_center().fill(Color::WHITE).sticky_left(0.0)
                        .live_offset(&s.offset)
                        .child(el().key("action").size(40.0, 20.0).focusable(true).help("Run action").on_press(|s: &mut S| s.pressed += 1)))
                    .child(el().w_full().h(600.0))))
            .child(el().key("pop").size(50.0, 20.0).anchored("action", Side::Bottom, Align::End, 0.0))
    }
    let mut rt = Runtime::new(S { pressed: 0, offset: Live::new([0.0, 0.0]) }, view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.wheel_xy(100.0, 100.0, -250.0, 0.0);
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    let els = rt.elements();
    let h = els.iter().find(|e| e.key.as_deref() == Some("header")).unwrap();
    assert_eq!(h.rect[0], 0.0);
    assert_eq!(h.stuck, 250.0);

    // A control at the trailing end of the shifted header is clickable, focusable and anchors
    // overlays and tooltips at its shifted viewport coordinates.
    let action = els.iter().find(|e| e.key.as_deref() == Some("action")).unwrap();
    assert_eq!(action.rect, [260.0, 5.0, 40.0, 20.0]);
    let pop = els.iter().find(|e| e.key.as_deref() == Some("pop")).unwrap();
    assert_eq!(pop.rect[0], 242.0, "anchored overlay follows sticky_left shift (kept 8pt inside viewport)");

    rt.pointer_move(280.0, 15.0);
    rt.frame(0.0);
    rt.frame(rt.help_delay);
    assert!(rt.help_tooltip().is_some(), "tooltip shows on shifted sticky_left child");
    rt.pointer_down(280.0, 15.0);
    rt.pointer_up(280.0, 15.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, 1, "shifted header action takes press after sideways scroll");

    // `live_offset` on a sticky_left element translates from the stuck position rather than
    // being clamped away by the sticky edge.
    rt.state.offset.set([-12.0, 4.0]);
    rt.frame(0.0);
    let h = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("header")).unwrap();
    assert_eq!((h.rect[0], h.rect[1], h.stuck), (-12.0, 4.0, 250.0));
}

#[test]
fn sticky_left_inside_nested_scrollers_moves_vertically_and_stops_at_parent_right() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("vscroll").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full()
                .child(el().w_full().h(50.0))
                .child(col().key("hscroll").w(300.0).h(100.0).scroll(ScrollSpec { stick_bottom: false }).scroll_x()
                    .child(row().key("band").w(500.0).h(40.0).pr(20.0)
                        .child(el().key("pin").w(100.0).h(40.0).sticky_left(10.0))))
                .child(el().w_full().h(400.0)))
    }
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    // Scroll horizontally inside `hscroll` and vertically in `vscroll`.
    rt.wheel_xy(150.0, 80.0, -120.0, 0.0);
    rt.wheel(150.0, 80.0, -30.0);
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    let pin = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("pin")).unwrap();
    assert_eq!(pin.rect[0], 10.0, "held at inset from horizontal viewport's left");
    assert_eq!(pin.rect[1], 20.0, "scrolled vertically with its outer row");
    assert_eq!(pin.stuck, 130.0);
}

#[test]
fn cached_section_with_sticky_descendant_stays_live_on_scroll() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("scroll").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).scroll_xy()
            .child(col().key("cached").w_full().cache()
                .child(el().key("header").w_full().h(30.0).fill(Color::WHITE).sticky_top(0.0))
                .child(el().key("left").w(300.0).h(30.0).fill(Color::WHITE).sticky_left(0.0))
                .child(el().w_full().h(600.0)))
    }
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.wheel_xy(100.0, 100.0, -80.0, -100.0);
    rt.frame(0.0);
    let cached = rt.tree.find_slot(|n| n.key.as_deref() == Some("cached")).unwrap();
    assert!(rt.paint.cache_live_scratch[cached], "sticky contents must not reuse a frozen raster");
    assert!(!rt.paint.node_caches.or_init().contains_key(&rt.tree.node(cached).id));
    let h = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("header")).unwrap();
    assert_eq!(h.rect[1], 0.0);
    assert_eq!(h.stuck, 100.0);
}

#[test]
fn scoped_reveal_stuck_cover_stays_within_its_scope() {
    // 1. A same-keyed node inside another list's stuck header must not suppress a scoped reveal
    //    (on the initial reveal or while follow_keeps tracks growth).
    fn two_lists(grow: &f32, _: &mut Cx<f32>) -> El {
        let left = col().key("left").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full()
                .child(col().key("left_hdr").w_full().h(30.0).sticky_top(0.0)
                    .child(el().key("row").w_full().h(20.0)))
                .child(el().w_full().h(600.0)));
        let right = col().key("right").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full()
                .child(el().key("right_hdr").w_full().h(30.0).sticky_top(0.0))
                .child(col().key("stack").w_full().growth(GrowthSpec::default())
                    .child(el().key("lead").w_full().h(400.0))
                    .child(el().key("grow").w_full().h(*grow))
                    .child(el().key("row").w_full().h(20.0))
                    .child(el().key("tail").w_full().h(400.0))));
        row().size(600.0, 200.0).child(left).child(right)
    }
    let mut rt = Runtime::new(0.0f32, two_lists, (600.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to_y("left", 100.0);
        tx.scroll_to_y("right", 60.0);
    });
    rt.frame(1.0 / 120.0);
    let right_y = |rt: &Runtime<f32>| rt.scroll.scrolls[&rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("right")).unwrap().id].offset;
    let right_row_rect = |rt: &Runtime<f32>| {
        rt.elements().into_iter().find(|e| e.path.contains("right") && e.key.as_deref() == Some("row")).unwrap().rect
    };

    // Initial reveal scrolls right down to show right's "row" (laid at y=430..450).
    rt.update(|_, tx| tx.scroll_into_view_in("right", "row"));
    rt.frame(1.0 / 120.0);
    assert!(right_y(&rt) >= 250.0, "right must reveal its own row despite left's stuck row: {}", right_y(&rt));

    // Scrolling up to right's "row" lands it clear of right's 30pt stuck header.
    rt.update(|_, tx| { tx.instant(); tx.scroll_to_y("right", 500.0); });
    rt.frame(1.0 / 120.0);
    rt.update(|_, tx| tx.scroll_into_view_in("right", "row"));
    rt.frame(1.0 / 120.0);
    let r = right_row_rect(&rt);
    assert!((r[1] - 30.0).abs() < 0.5, "row must clear right's 30pt stuck header, got y={}", r[1]);

    // While growth pushes right's "row" down, follow_keeps keeps following it in right.
    rt.update(|grow, tx| {
        *grow = 200.0;
        tx.scroll_into_view_in("right", "row");
    });
    for _ in 0..240 { rt.frame(1.0 / 120.0); }
    let r = right_row_rect(&rt);
    assert!(r[1] >= 30.0 - 0.5 && r[1] + r[3] <= 200.0 + 0.5, "follow_keeps must keep right's row in view after growth: {r:?}");

    // 2. A same-keyed non-stuck row in another list must not make a scoped reveal jump away from
    //    a sticky header that is already stuck in view in its own list.
    fn stuck_target(_: &(), _: &mut Cx<()>) -> El {
        let left = col().key("left").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full()
                .child(el().key("hdr").w_full().h(30.0))
                .child(el().w_full().h(600.0)));
        let right = col().key("right").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full()
                .child(el().key("hdr").w_full().h(30.0).sticky_top(0.0))
                .child(el().w_full().h(600.0)));
        row().size(600.0, 200.0).child(left).child(right)
    }
    let mut rt2 = Runtime::new((), stuck_target, (600.0, 200.0), Env::default());
    rt2.frame(0.0);
    rt2.update(|_, tx| { tx.instant(); tx.scroll_to_y("right", 100.0); });
    rt2.frame(1.0 / 120.0);
    rt2.update(|_, tx| tx.scroll_into_view_in("right", "hdr"));
    rt2.frame(1.0 / 120.0);
    let offset = rt2.scroll.scrolls[&rt2.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("right")).unwrap().id].offset;
    assert!((offset - 100.0).abs() < 0.5, "right's stuck hdr is already in view; must stay at 100, got {offset}");
}

#[test]
fn keep_clamped_by_bottom_end_repins_stick_bottom_and_follows_new_growth() {
    struct S {
        collapsed: bool,
        extra: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut group = col().key("group").w_full()
            .child(el().key("hdr").w_full().h(30.0).sticky_top(0.0));
        if !s.collapsed {
            group = group.child(el().key("body").w_full().h(400.0));
        }
        let mut stack = col().key("stack").w_full().growth(GrowthSpec::default())
            .child(el().key("before").w_full().h(200.0))
            .child(group)
            .child(el().key("after").w_full().h(120.0));
        for i in 0..s.extra {
            stack = stack.child(el().key(format!("extra-{i}")).w_full().h(50.0));
        }
        col().key("scroll").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }

    // Both appending during the collapse spring tail (120 frames) and after full settle (360 frames)
    // must stay pinned to the bottom and follow newly appended growth rows.
    for settle_frames in [120usize, 360] {
        let mut rt = Runtime::new(S { collapsed: false, extra: 0 }, view, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_y("scroll", 400.0));
        for _ in 0..40 { rt.frame(1.0 / 60.0); }
        let scroll_id = rt.node("scroll").unwrap().id;
        assert!(!rt.scroll.scrolls[&scroll_id].pinned());

        rt.update(|s, tx| {
            s.collapsed = true;
            tx.keep_on_screen("hdr");
        });
        for _ in 0..settle_frames { rt.frame(1.0 / 120.0); }
        assert!(rt.scroll.scrolls[&scroll_id].pinned(), "settle={settle_frames}: end clamp re-pins stick_bottom");
        assert!(!rt.scroll.requests.has_keeps(), "settle={settle_frames}: end clamp releases stale keep");

        rt.update(|s, _| s.extra = 2);
        for _ in 0..60 { rt.frame(1.0 / 60.0); }
        let last = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("extra-1")).unwrap();
        assert!((last.rect[1] + last.rect[3] - 200.0).abs() < 1.0, "settle={settle_frames}: followed new rows: {:?}", last.rect);
        assert!(rt.scroll.scrolls[&scroll_id].pinned(), "settle={settle_frames}: remains pinned after growth");
    }
}

#[test]
fn sticky_right_clamps_before_during_and_past_containing_block() {
    struct S {
        pin_hits: usize,
        under_hits: usize,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(300.0, 200.0)
            .child(
                col().key("scroll").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).scroll_x()
                    .child(
                        col().key("track").w(1200.0).h(200.0)
                            .child(
                                col().key("band").absolute(400.0, 0.0).w(360.0).h(80.0).pl(20.0)
                                    .child(
                                        el().key("pin").absolute(300.0, 0.0).size(60.0, 40.0)
                                            .fill(Color::WHITE).sticky_right(10.0)
                                            .on_press(|s: &mut S| s.pin_hits += 1),
                                    )
                                    .child(
                                        el().key("under").absolute(0.0, 0.0).size(360.0, 80.0)
                                            .on_press(|s: &mut S| s.under_hits += 1),
                                    ),
                            )
                            .child(el().key("nan_pin").absolute(1140.0, 100.0).size(60.0, 20.0).sticky_right(f32::NAN)),
                    ),
            )
            .child(el().key("no_scroll").size(50.0, 20.0).sticky_right(12.0))
    }
    let mut rt = Runtime::new(S { pin_hits: 0, under_hits: 0 }, view, (300.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);

    // Before band enters the viewport: clamped to band's inner left edge (400 + 20 = 420).
    let find = |rt: &Runtime<S>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
    let pin = find(&rt, "pin");
    assert_eq!(pin.rect[0], 420.0, "clamped to parent left padding before entering viewport");
    assert_eq!(pin.stuck_xy, [-280.0, 0.0]);
    assert_eq!(pin.stuck, -280.0);
    // Non-finite inset normalizes to 0.0 (pins flush to x = 300 - 60 = 240).
    let nan_pin = find(&rt, "nan_pin");
    assert_eq!(nan_pin.rect[0], 240.0);
    assert_eq!(nan_pin.stuck_xy, [-900.0, 0.0]);
    // Without a horizontal scroll ancestor, sticky_right is a no-op.
    let no_scroll = find(&rt, "no_scroll");
    assert_eq!(no_scroll.stuck_xy, [0.0, 0.0]);
    assert_eq!(no_scroll.stuck, 0.0);

    // While band crosses the right edge: held 10 pt left of viewport right (300 - 10 - 60 = 230).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 300.0, 0.0));
    rt.frame(0.0);
    let pin = find(&rt, "pin");
    assert_eq!(pin.rect, [230.0, 0.0, 60.0, 40.0]);
    assert_eq!(pin.stuck_xy, [-170.0, 0.0]);
    assert_eq!(pin.stuck, -170.0);
    // Stuck sticky_right wins hit-testing above its later sibling.
    rt.pointer_down(260.0, 20.0);
    rt.pointer_up(260.0, 20.0);
    rt.frame(0.0);
    assert_eq!((rt.state.pin_hits, rt.state.under_hits), (1, 0));
    rt.pointer_down(150.0, 20.0);
    rt.pointer_up(150.0, 20.0);
    rt.frame(0.0);
    assert_eq!((rt.state.pin_hits, rt.state.under_hits), (1, 1));

    // At the release threshold (scroll_x = 470): rests naturally at x = 230 with zero shift.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 470.0, 0.0));
    rt.frame(0.0);
    let pin = find(&rt, "pin");
    assert_eq!(pin.rect[0], 230.0);
    assert_eq!(pin.stuck_xy, [0.0, 0.0]);
    assert_eq!(pin.stuck, 0.0);
    assert!(pin.stuck_xy[0].is_sign_positive(), "zero sticky_right shift must not be -0.0");

    // Past the containing block (scroll_x = 600): scrolls away leftward without pulling right.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 600.0, 0.0));
    rt.frame(0.0);
    let pin = find(&rt, "pin");
    assert_eq!(pin.rect[0], 100.0);
    assert_eq!(pin.stuck_xy, [0.0, 0.0]);
    assert_eq!(pin.stuck, 0.0);
}

#[test]
fn sticky_rtl_mirrors_left_and_right_unless_unmirrored() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("scroll").size(300.0, 120.0).dir(crate::Direction::Rtl)
            .scroll(ScrollSpec { stick_bottom: false }).scroll_x()
            .child(
                row().key("band").w(900.0).h(120.0)
                    .child(el().key("lead").w(100.0).h(40.0).fill(Color::WHITE).sticky_left(0.0))
                    .child(el().key("mid").w(700.0).h(40.0))
                    .child(el().key("trail").w(100.0).h(40.0).fill(Color::WHITE).sticky_right(0.0))
                    .child(el().key("phys_right").absolute(800.0, 40.0).size(100.0, 40.0).sticky_right(0.0).unmirrored())
                    .child(el().key("phys_left").absolute(0.0, 40.0).size(100.0, 40.0).sticky_left(0.0).unmirrored())
                    .child(el().key("ltr_island").dir(crate::Direction::Ltr).absolute(0.0, 80.0).size(100.0, 40.0).sticky_left(0.0)),
            )
    }
    let mut rt = Runtime::new((), view, (300.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let find = |rt: &Runtime<()>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap();

    // At RTL start (offset = 0): sticky_left rests at physical right; sticky_right pins to physical left.
    assert_eq!((find(&rt, "lead").rect[0], find(&rt, "lead").stuck_xy), (200.0, [0.0, 0.0]));
    assert_eq!((find(&rt, "trail").rect[0], find(&rt, "trail").stuck_xy), (0.0, [600.0, 0.0]));
    assert_eq!((find(&rt, "phys_right").rect[0], find(&rt, "phys_right").stuck_xy), (200.0, [0.0, 0.0]));
    assert_eq!((find(&rt, "phys_left").rect[0], find(&rt, "phys_left").stuck_xy), (0.0, [600.0, 0.0]));
    assert_eq!((find(&rt, "ltr_island").rect[0], find(&rt, "ltr_island").stuck_xy), (200.0, [0.0, 0.0]));

    // Scroll 250 pt forward in RTL (content shifts +250 right): lead sticks to right (-250), trail to left (+350).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 250.0, 0.0));
    rt.frame(0.0);
    let lead = find(&rt, "lead");
    assert_eq!((lead.rect[0], lead.stuck, lead.stuck_xy), (200.0, -250.0, [-250.0, 0.0]));
    let trail = find(&rt, "trail");
    assert_eq!((trail.rect[0], trail.stuck, trail.stuck_xy), (0.0, 350.0, [350.0, 0.0]));
    assert_eq!((find(&rt, "phys_right").rect[0], find(&rt, "phys_right").stuck_xy), (200.0, [-250.0, 0.0]));
    assert_eq!((find(&rt, "phys_left").rect[0], find(&rt, "phys_left").stuck_xy), (0.0, [350.0, 0.0]));
    assert_eq!((find(&rt, "ltr_island").rect[0], find(&rt, "ltr_island").stuck_xy), (200.0, [-250.0, 0.0]));

    // At RTL end (offset = 600): trail reaches rest at physical left (0 shift); lead holds right (-600).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 600.0, 0.0));
    rt.frame(0.0);
    assert_eq!((find(&rt, "lead").rect[0], find(&rt, "lead").stuck_xy), (200.0, [-600.0, 0.0]));
    assert_eq!((find(&rt, "trail").rect[0], find(&rt, "trail").stuck_xy), (0.0, [0.0, 0.0]));
}

#[test]
fn two_axis_sticky_corners_paint_hit_test_shadow_and_anchor_on_both_axes() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);

    // Chaining order independence and same-axis replacement without losing the other axis.
    let a = el().sticky_top(4.0).sticky_left(6.0);
    let b = el().sticky_left(6.0).sticky_top(4.0);
    assert_eq!(a.cold.sticky, b.cold.sticky);
    let rep_y = el().sticky_top(10.0).sticky_left(20.0).sticky_bottom(5.0);
    assert_eq!(rep_y.cold.sticky.as_deref().and_then(crate::el::Sticky::vertical), Some((StickyEdge::Bottom, 5.0, false)));
    assert_eq!(rep_y.cold.sticky.as_deref().and_then(crate::el::Sticky::horizontal), Some((StickyEdge::Left, 20.0)));
    let rep_x = el().sticky_top_showing(18.0).sticky_left(20.0).sticky_right(8.0);
    assert_eq!(rep_x.cold.sticky.as_deref().and_then(crate::el::Sticky::vertical), Some((StickyEdge::Top, 18.0, true)));
    assert_eq!(rep_x.cold.sticky.as_deref().and_then(crate::el::Sticky::horizontal), Some((StickyEdge::Right, 8.0)));

    #[derive(Default)]
    struct Hits {
        tl: usize,
        tr: usize,
        br: usize,
        under: usize,
    }
    const SHADOW: crate::Shadow = crate::Shadow {
        x: 0.0, y: 2.0, blur: 4.0, spread: 0.0,
        color: Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 },
        inset: false,
    };
    fn view(_: &Hits, _: &mut Cx<Hits>) -> El {
        col().size(300.0, 200.0)
            .child(
                col().key("scroll").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).scroll_xy()
                    .child(
                        col().key("canvas").size(900.0, 600.0)
                            .child(
                                el().key("tl").absolute(0.0, 0.0).size(80.0, 30.0).fill(Color::WHITE)
                                    .sticky_top(4.0).sticky_left(6.0).stuck_shadow(SHADOW)
                                    .on_press(|h: &mut Hits| h.tl += 1),
                            )
                            .child(
                                el().key("tl_zero").absolute(0.0, 0.0).size(40.0, 20.0)
                                    .sticky_top(0.0).sticky_left(0.0).stuck_shadow(SHADOW),
                            )
                            .child(
                                el().key("tr").absolute(820.0, 0.0).size(80.0, 30.0).fill(Color::WHITE)
                                    .sticky_top(4.0).sticky_right(6.0)
                                    .on_press(|h: &mut Hits| h.tr += 1),
                            )
                            .child(
                                el().key("br").absolute(820.0, 570.0).size(80.0, 30.0).fill(Color::WHITE)
                                    .sticky_bottom(5.0).sticky_right(6.0)
                                    .on_press(|h: &mut Hits| h.br += 1),
                            )
                            .child(
                                el().key("under").absolute(0.0, 0.0).size(900.0, 600.0)
                                    .on_press(|h: &mut Hits| h.under += 1),
                            ),
                    ),
            )
            .child(el().key("pop").size(40.0, 20.0).anchored("tr", Side::Bottom, Align::Start, 2.0))
    }
    let mut rt = Runtime::new(Hits::default(), view, (300.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let find = |rt: &Runtime<Hits>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap();

    // Horizontal-only scroll: stuck falls back to dx when dy == 0.0.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 100.0, 0.0));
    rt.frame(0.0);
    let tz = find(&rt, "tl_zero");
    assert_eq!((tz.rect[0], tz.rect[1], tz.stuck, tz.stuck_xy), (0.0, 0.0, 100.0, [100.0, 0.0]));

    // Small vertical scroll while already deeply stuck horizontally keeps stuck_shadow at full alpha.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 100.0, 2.0));
    rt.frame(0.0);
    let tz_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("tl_zero")).unwrap();
    assert_eq!(rt.core().stuck_shadow_alpha(tz_idx), 1.0);
    assert_eq!(find(&rt, "tl_zero").stuck, 2.0);
    assert_eq!(find(&rt, "tl_zero").stuck_xy, [100.0, 2.0]);

    // Diagonal scroll: all three corners hold both axes and win hit-testing over `under`.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 200.0, 150.0));
    rt.frame(0.0);
    let tl = find(&rt, "tl");
    let tr = find(&rt, "tr");
    let br = find(&rt, "br");
    assert_eq!((tl.rect, tl.stuck, tl.stuck_xy), ([6.0, 4.0, 80.0, 30.0], 154.0, [206.0, 154.0]));
    assert_eq!((tr.rect, tr.stuck, tr.stuck_xy), ([214.0, 4.0, 80.0, 30.0], 154.0, [-406.0, 154.0]));
    assert_eq!((br.rect, br.stuck, br.stuck_xy), ([214.0, 165.0, 80.0, 30.0], -255.0, [-406.0, -255.0]));

    // Anchored overlay tracks both axes of the stuck top-right corner.
    let pop = find(&rt, "pop");
    assert_eq!(pop.rect, [214.0, 36.0, 40.0, 20.0]);

    for (x, y) in [(40.0, 18.0), (254.0, 18.0), (254.0, 180.0), (150.0, 100.0)] {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    }
    assert_eq!((rt.state.tl, rt.state.tr, rt.state.br, rt.state.under), (1, 1, 1, 1));
}

#[test]
fn two_axis_sticky_paint_keep_and_shift_match_full_paint() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("scroll").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).scroll_xy()
            .child(
                col().key("canvas").size(900.0, 600.0)
                    .child(
                        col().key("band").absolute(150.0, 80.0).size(420.0, 260.0)
                            .child(
                                row().key("corner").absolute(340.0, 0.0).size(80.0, 32.0)
                                    .fill(Color::WHITE).sticky_top(0.0).sticky_right(0.0)
                                    .child(el().key("badge").size(20.0, 12.0).fill(Color::BLACK)),
                            )
                            .child(el().key("item").absolute(10.0, 60.0).size(100.0, 40.0).fill(Color::BLACK)),
                    )
                    .child(
                        el().key("trail").absolute(820.0, 400.0).size(80.0, 30.0)
                            .fill(Color::WHITE).sticky_bottom(0.0).sticky_right(0.0),
                    ),
            )
    }
    let mut rt_copy = Runtime::new((), view, (300.0, 200.0), Env::new(false, 1.0));
    let mut rt_fresh = Runtime::new((), view, (300.0, 200.0), Env::new(false, 1.0));
    rt_copy.core_mut().paint.keep_mut().force_copy = true;
    rt_copy.frame(0.0);
    rt_fresh.core_mut().paint.keep_mut().off_once = true;
    rt_fresh.frame(0.0);

    for (step, (sx, sy)) in [
        (0.0, 0.0),
        (120.0, 0.0),
        (120.0, 100.0),
        (240.0, 180.0),
        (450.0, 350.0),
        (600.0, 400.0),
        (180.0, 90.0),
    ]
    .into_iter()
    .enumerate()
    {
        rt_copy.update(move |_, tx| tx.scroll_to_instant("scroll", sx, sy));
        rt_fresh.update(move |_, tx| tx.scroll_to_instant("scroll", sx, sy));
        rt_copy.frame(1.0 / 60.0);
        rt_fresh.core_mut().paint.keep_mut().off_once = true;
        rt_fresh.frame(1.0 / 60.0);

        let a = bytemuck::cast_slice::<crate::render::Instance, u8>(&rt_copy.core().instances);
        let b = bytemuck::cast_slice::<crate::render::Instance, u8>(&rt_fresh.core().instances);
        assert_eq!(a, b, "step={step} ({sx},{sy}): PaintKeep instances differ from full paint");
        assert_eq!(rt_copy.core().hit.hits, rt_fresh.core().hit.hits, "step={step}: hits differ");
        assert_eq!(rt_copy.core().paint.drawn, rt_fresh.core().paint.drawn, "step={step}: drawn differs");
        assert_eq!(rt_copy.core().scroll.stuck, rt_fresh.core().scroll.stuck, "step={step}: stuck differs");
        assert_eq!(rt_copy.core().scroll.sticky_frame, rt_fresh.core().scroll.sticky_frame, "step={step}: sticky_frame differs");
    }
}

#[test]
fn two_axis_sticky_tracks_distinct_nested_scroll_viewports_and_exempts_both_fades() {
    fn nested(_: &(), _: &mut Cx<()>) -> El {
        col().key("vscroll").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false })
            .child(
                col().w_full().h(700.0)
                    .child(el().w_full().h(50.0))
                    .child(
                        col().key("hscroll").w(300.0).h(300.0).scroll(ScrollSpec { stick_bottom: false }).scroll_x()
                            .child(
                                col().w(700.0).h(300.0)
                                    .child(el().key("pin").absolute(620.0, 0.0).size(80.0, 30.0).sticky_top(0.0).sticky_right(0.0)),
                            ),
                    ),
            )
    }
    let mut rt = Runtime::new((), nested, (300.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.scroll_to_instant("vscroll", 0.0, 120.0);
        tx.scroll_to_instant("hscroll", 150.0, 0.0);
    });
    rt.frame(0.0);
    let pin = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("pin")).unwrap();
    // Outer vscroll moved hscroll from y=50 to y=-70 -> pin sticks to y=0 (dy=+70).
    // Inner hscroll moved pin from x=620 to x=470 -> pin sticks to x=220 (dx=-250).
    assert_eq!(pin.rect, [220.0, 0.0, 80.0, 30.0]);
    assert_eq!(pin.stuck_xy, [-250.0, 70.0]);
    assert_eq!(pin.stuck, 70.0);

    // Two-axis fade exemption clears both Top (slot 1) and Right (slot 2) while keeping Left (0) and Bottom (3).
    fn faded(_: &(), _: &mut Cx<()>) -> El {
        col().key("scroll").size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false }).scroll_xy().scroll_edge_fade(16.0)
            .child(
                col().size(600.0, 600.0)
                    .child(
                        el().key("corner").absolute(540.0, 40.0).size(40.0, 24.0)
                            .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })
                            .sticky_top(0.0).sticky_right(0.0),
                    ),
            )
    }
    let mut frt = Runtime::new((), faded, (200.0, 200.0), Env::new(false, 1.0));
    frt.frame(0.0);
    frt.update(|_, tx| tx.scroll_to_instant("scroll", 100.0, 100.0));
    frt.frame(0.0);
    let fill = frt.instances.iter().find(|p| p.fill[0] > 0.99 && p.fill[1] == 0.0).unwrap();
    let widths = crate::render::unpack_fade(fill.fade).0;
    assert_eq!(widths[1], 0.0, "top sticking edge must be exempt from scroll_edge_fade");
    assert_eq!(widths[2], 0.0, "right sticking edge must be exempt from scroll_edge_fade");
    assert!((widths[0] - 16.0).abs() < 0.05, "left non-sticking edge keeps fade: {widths:?}");
    assert!((widths[3] - 16.0).abs() < 0.05, "bottom non-sticking edge keeps fade: {widths:?}");
}

#[test]
fn explicit_keep_on_screen_fold_rearms_stick_bottom_when_closed_doc_fits_viewport() {
    struct Page {
        open: bool,
        tail: f32,
    }
    fn view(p: &Page, _: &mut Cx<Page>) -> El {
        let fold = col()
            .w_full()
            .key("fold")
            .fold_glide(rune_motion::Spring::new(0.2, 0.0))
            .child(el().key("head").h(28.0).sticky_top(0.0))
            .child(el().h(if p.open { 1600.0 } else { 0.0 }));
        let rows = col()
            .w_full()
            .growth(GrowthSpec::default())
            .child(el().key("above").h(300.0))
            .child(fold)
            .child(el().key("after").h(p.tail));
        col()
            .key("v")
            .size(400.0, 600.0)
            .scroll(ScrollSpec::stick_bottom())
            .child(rows)
    }
    let settle = |rt: &mut Runtime<Page>, dt: f64| {
        let frames = (2.0 / dt).ceil() as usize;
        for _ in 0..frames {
            rt.frame(dt);
        }
    };
    let head_y = |rt: &Runtime<Page>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("head"))
            .unwrap()
            .rect[1]
    };

    // Boundary table across 60 Hz and 30 Hz: closed documents that exhaust available space
    // beneath the kept header (428..=778 pt, including shorter-than-viewport st.max == 0)
    // re-arm `stick_bottom`, while the 1278 pt control (tail = 950) stays detached.
    for dt in [1.0_f64 / 60.0, 1.0_f64 / 30.0] {
        for (tail, expect_pin) in [
            (100.0_f32, true),
            (260.0, true),
            (272.0, true),
            (273.0, true),
            (450.0, true),
            (950.0, false),
        ] {
            let mut rt = Runtime::new(Page { open: true, tail }, view, (400.0, 600.0), Env::new(true, 1.25));
            rt.frame(0.0);
            settle(&mut rt, dt);
            rt.wheel(120.0, 220.0, 800.0);
            settle(&mut rt, dt);
            assert_eq!(rt.scroll_pinned("v"), Some(false), "dt={dt} tail={tail}: detached after wheel");
            assert!(head_y(&rt).abs() < 0.05, "dt={dt} tail={tail}: header stuck before close");

            rt.update(|p, tx| {
                p.open = false;
                tx.keep_on_screen("head");
                tx.animated();
            });
            settle(&mut rt, dt);
            let want_y = (600.0 - tail - 28.0).clamp(0.0, 300.0);
            assert!(
                (head_y(&rt) - want_y).abs() < 0.05,
                "dt={dt} tail={tail}: header landed at {}, expected {want_y}",
                head_y(&rt)
            );
            assert_eq!(
                rt.scroll_pinned("v"),
                Some(expect_pin),
                "dt={dt} tail={tail}: pinned after explicit keep_on_screen fold"
            );

            rt.update(|p, tx| {
                p.tail += 800.0;
                tx.animated();
            });
            settle(&mut rt, dt);
            assert_eq!(
                rt.scroll_pinned("v"),
                Some(expect_pin),
                "dt={dt} tail={tail}: pinned after subsequent growth"
            );
            assert_eq!(
                rt.scroll_at_bottom("v"),
                Some(expect_pin),
                "dt={dt} tail={tail}: at_bottom after subsequent growth"
            );
        }
    }

    // Same 428 pt vs 600 pt boundary after programmatic `scroll_to_instant` at offset 560.
    for tail in [100.0_f32, 272.0] {
        let mut rt = Runtime::new(Page { open: true, tail }, view, (400.0, 600.0), Env::new(true, 1.25));
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_instant("v", 0.0, 560.0));
        settle(&mut rt, 1.0 / 60.0);
        assert_eq!(rt.scroll_pinned("v"), Some(false));
        assert!(head_y(&rt).abs() < 0.05);

        rt.update(|p, tx| {
            p.open = false;
            tx.keep_on_screen("head");
            tx.animated();
        });
        settle(&mut rt, 1.0 / 60.0);
        assert_eq!(rt.scroll_pinned("v"), Some(true), "scroll_to_instant tail={tail}: re-arms stick_bottom");
    }

    // Ordinary shrink without `keep_on_screen` must still leave a detached reader unpinned.
    let mut rt = Runtime::new(Page { open: true, tail: 100.0 }, view, (400.0, 600.0), Env::new(true, 1.25));
    rt.frame(0.0);
    settle(&mut rt, 1.0 / 60.0);
    rt.wheel(120.0, 220.0, 800.0);
    settle(&mut rt, 1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("v"), Some(false));
    rt.update(|p, tx| {
        p.open = false;
        tx.instant();
    });
    settle(&mut rt, 1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("v"), Some(false), "ordinary shrink without keep_on_screen does not pin");
    rt.update(|p, tx| {
        p.tail += 800.0;
        tx.instant();
    });
    settle(&mut rt, 1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("v"), Some(false), "ordinary shrink stays detached on subsequent growth");
    assert_eq!(rt.scroll_at_bottom("v"), Some(false), "ordinary shrink does not jump to bottom on growth");

    // Mid-collapse upward wheel interruption to offset 0 (direct wheel and notched wheel ease)
    // cancels the keep and must remain detached after `max` shrinks to 0 and through subsequent
    // growth, until a downward wheel explicitly returns to the bottom.
    for notched in [false, true] {
        let mut rt = Runtime::new(Page { open: true, tail: 100.0 }, view, (400.0, 600.0), Env::new(true, 1.25));
        rt.frame(0.0);
        settle(&mut rt, 1.0 / 60.0);
        rt.wheel(120.0, 220.0, 800.0);
        settle(&mut rt, 1.0 / 60.0);
        assert_eq!(rt.scroll_pinned("v"), Some(false));

        rt.update(|p, tx| {
            p.open = false;
            tx.keep_on_screen("head");
            tx.animated();
        });
        for _ in 0..2 {
            rt.frame(1.0 / 60.0);
        }
        if notched {
            rt.wheel_event(crate::WheelEvent::new(0.0, 600.0).at(120.0, 220.0).notch(true));
        } else {
            rt.wheel(120.0, 220.0, 600.0);
        }
        assert!(!rt.scroll.requests.has_keeps(), "notched={notched}: upward wheel cancels keep");
        settle(&mut rt, 1.0 / 60.0);
        assert_eq!(
            rt.scroll_pinned("v"),
            Some(false),
            "notched={notched}: mid-collapse upward wheel must not re-pin when max reaches 0"
        );

        rt.update(|p, tx| {
            p.tail += 800.0;
            tx.animated();
        });
        settle(&mut rt, 1.0 / 60.0);
        assert_eq!(
            rt.scroll_pinned("v"),
            Some(false),
            "notched={notched}: remains detached after subsequent growth"
        );
        assert_eq!(
            rt.scroll_at_bottom("v"),
            Some(false),
            "notched={notched}: stays at top instead of following subsequent growth"
        );

        rt.wheel(120.0, 220.0, -900.0);
        settle(&mut rt, 1.0 / 60.0);
        assert_eq!(
            rt.scroll_pinned("v"),
            Some(true),
            "notched={notched}: explicit downward wheel to bottom re-arms stick_bottom"
        );
    }
}

#[test]
fn indexed_anchor_keeps_and_finish_keeps_parity_with_retained_and_growth() {
    use crate::RetainedRegion;

    struct AnchorRetainedState {
        prepend_h: f32,
        badge_tick: u32,
        region: RetainedRegion,
    }

    fn view(s: &AnchorRetainedState, _: &mut Cx<AnchorRetainedState>) -> El {
        let header = s
            .region
            .view("badge", |s: &AnchorRetainedState, _| {
                el().key("badge-inner")
                    .size(120.0, 20.0)
                    .child(crate::text(format!("b={}", s.badge_tick)))
            })
            .size(200.0, 24.0);
        let mut stack = col().key("stack").w_full().growth(GrowthSpec::default());
        if s.prepend_h > 0.0 {
            stack = stack.child(el().key("prep").w_full().h(s.prepend_h));
        }
        for i in 0..16 {
            stack = stack.child(el().key(format!("r-{i}")).w_full().h(40.0));
        }
        col()
            .key("root")
            .size(260.0, 240.0)
            .child(header)
            .child(
                col()
                    .key("vp")
                    .size(260.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .scroll_anchor()
                    .child(stack),
            )
    }

    let mut rt = Runtime::new(
        AnchorRetainedState {
            prepend_h: 0.0,
            badge_tick: 0,
            region: RetainedRegion::new(),
        },
        view,
        (260.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 160.0));
    rt.frame(1.0 / 60.0);
    let off0 = rt.scroll.scrolls[&rt.node("root/vp").unwrap().id].offset;
    assert!((off0 - 160.0).abs() < 1.0);

    let settle = |rt: &mut Runtime<AnchorRetainedState>, dt: f64| {
        let frames = (2.0 / dt).ceil() as usize;
        for _ in 0..frames {
            rt.frame(dt);
        }
    };

    // 1. Unrelated RetainedRegion splice preserves scroll offset and releases any resting keep.
    rt.update_retained(|s, tx| {
        s.badge_tick = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().splices, 1);
    assert!(!rt.scroll.requests.has_keeps());
    assert!((rt.scroll.scrolls[&rt.node("root/vp").unwrap().id].offset - off0).abs() < 0.5);

    // 2. Animated growth prepend inside the anchored viewport captures via NodeLists::scrolls,
    //    stays held while growth animates (finish_keeps sparse check), and compensates offset.
    rt.update(|s, tx| {
        s.prepend_h = 80.0;
        tx.animated();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.scroll.requests.has_keeps(), "active growth must keep scroll anchor alive");
    settle(&mut rt, 1.0 / 60.0);
    assert!(!rt.scroll.requests.has_keeps(), "settled growth must release scroll anchor");
    let off1 = rt.scroll.scrolls[&rt.node("root/vp").unwrap().id].offset;
    assert!(
        (off1 - (off0 + 80.0)).abs() < 1.5,
        "anchored viewport must compensate prepended growth (got {off1} vs {})",
        off0 + 80.0,
    );
}
