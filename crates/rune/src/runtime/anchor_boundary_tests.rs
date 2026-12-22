//! Boundary-clamped anchored overlays (`El::anchored_in`) and the pure `anchor_rect_in` helper:
//! flipping, align-flipping, shifting, `anchored_fit` sizing, scrolled and forward-declared
//! boundaries, window intersection, and fallbacks.
use std::cell::Cell;

use super::*;
use crate::el::{Align, ScrollSpec, Side, anchor_rect, anchor_rect_in};
use crate::{Cx, El, Env, col, el, row};

#[test]
fn anchor_rect_in_flips_clamps_and_matches_window_helper() {
    let win = (800.0, 600.0);
    let win_bounds = [0.0, 0.0, win.0, win.1];
    // Matches anchor_rect identically when bounds equal the window.
    for (t, side, align) in [
        ([20.0, 550.0, 60.0, 570.0], Side::Bottom, Align::Start),
        ([740.0, 100.0, 780.0, 130.0], Side::Right, Align::Start),
        ([12.0, 20.0, 52.0, 40.0], Side::Bottom, Align::End),
        ([200.0, 200.0, 260.0, 224.0], Side::Top, Align::Center),
    ] {
        assert_eq!(
            anchor_rect_in(t, (120.0, 80.0), side, align, 4.0, win_bounds),
            anchor_rect(t, (120.0, 80.0), side, align, 4.0, win),
        );
    }

    // List pane [100, 0, 500, 600]: card anchored Right near x=480 flips Left to x=120..376.
    let r = anchor_rect_in([380.0, 100.0, 480.0, 130.0], (256.0, 80.0), Side::Right, Align::Start, 4.0, [100.0, 0.0, 500.0, 600.0]);
    assert_eq!(r, [120.0, 100.0, 376.0, 180.0]);

    // Shift clamp along cross axis inside a boundary [100, 50, 300, 250].
    let r = anchor_rect_in([105.0, 80.0, 125.0, 100.0], (100.0, 40.0), Side::Bottom, Align::Center, 4.0, [100.0, 50.0, 300.0, 250.0]);
    assert_eq!(r[0], 108.0, "clamped 8pt inside boundary left edge: {r:?}");
    assert_eq!(r[1], 104.0);

    // Degenerate / zero / huge sizes never panic and stay finite.
    for (size, bounds) in [
        ((0.0, 0.0), [100.0, 50.0, 400.0, 300.0]),
        ((2000.0, 2000.0), [100.0, 50.0, 400.0, 300.0]),
        ((80.0, 40.0), [100.0, 100.0, 100.0, 100.0]),
    ] {
        let out = anchor_rect_in([150.0, 120.0, 190.0, 144.0], size, Side::Bottom, Align::Start, 4.0, bounds);
        assert!(out.iter().all(|v| v.is_finite()), "non-finite result {out:?}");
    }
}

#[test]
fn list_plus_drawer_repro_flips_left_inside_boundary_and_reports_placement() {
    struct S {
        bounded: bool,
        seen: Cell<Option<(Side, Align)>>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.seen.set(cx.anchor_placement("card"));
        // 400pt list at x=100..500 next to a 300pt drawer at x=500..800 in an 800x600 window.
        let list = col().key("list").absolute(100.0, 0.0).size(400.0, 600.0)
            .child(el().key("row-trigger").absolute(300.0, 100.0).size(90.0, 30.0));
        let drawer = col().key("drawer").absolute(500.0, 0.0).size(300.0, 600.0);
        let mut card = col().key("card").size(256.0, 80.0)
            .anchored("row-trigger", Side::Right, Align::Start, 8.0);
        if s.bounded {
            card = card.anchored_in("list");
        }
        col().size(800.0, 600.0).child(list).child(drawer).child(card)
    }

    // Without anchored_in: lands at x = 498 (overlaps the drawer at x = 500..800).
    let mut rt_unbounded = Runtime::new(S { bounded: false, seen: Cell::new(None) }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt_unbounded.frame(0.0);
    let r = rt_unbounded.presented("card").unwrap().0;
    assert_eq!(r, [498.0, 100.0, 256.0, 80.0]);
    assert_eq!(rt_unbounded.state.seen.get(), Some((Side::Right, Align::Start)));

    // With anchored_in("list"): flips Left to x = 400 - 256 - 8 = 136, staying inside [108, 492].
    let mut rt_bounded = Runtime::new(S { bounded: true, seen: Cell::new(None) }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt_bounded.frame(0.0);
    let r = rt_bounded.presented("card").unwrap().0;
    assert_eq!(r, [136.0, 100.0, 256.0, 80.0]);
    assert!(r[0] >= 108.0 && r[0] + r[2] <= 492.0, "stays inside list boundary: {r:?}");
    assert_eq!(rt_bounded.state.seen.get(), Some((Side::Left, Align::Start)));
}

#[test]
fn alignment_flip_and_shift_clamping_inside_boundary() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let pane = col().key("pane").absolute(100.0, 80.0).size(260.0, 200.0)
            // Near pane's right edge -> Bottom/Start flips align to End (x = 340 - 120 = 220).
            .child(el().key("t-right").absolute(200.0, 20.0).size(40.0, 24.0))
            // Near pane's left edge -> Bottom/Center shifts right to pane_left + 8 = 108.
            .child(el().key("t-left").absolute(4.0, 100.0).size(20.0, 24.0));
        let pop_flip = col().key("pop-flip").size(120.0, 50.0)
            .anchored("t-right", Side::Bottom, Align::Start, 4.0)
            .anchored_in("pane");
        let pop_shift = col().key("pop-shift").size(120.0, 50.0)
            .anchored("t-left", Side::Bottom, Align::Center, 4.0)
            .anchored_in("pane");
        col().size(600.0, 400.0).child(pane).child(pop_flip).child(pop_shift)
    }

    let mut rt = Runtime::new((), view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.presented("pop-flip").unwrap().0, [220.0, 128.0, 120.0, 50.0]);
    assert_eq!(rt.presented("pop-shift").unwrap().0, [108.0, 208.0, 120.0, 50.0]);
}

#[test]
fn anchored_fit_clamps_max_size_inside_boundary() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Pane at y=100..320 (220pt tall), x=80..360 (280pt wide) inside a large 800x600 window.
        let pane = col().key("pane").absolute(80.0, 100.0).size(280.0, 220.0)
            .child(el().key("v-trig").absolute(20.0, 150.0).size(80.0, 24.0))
            .child(el().key("h-trig").absolute(210.0, 40.0).size(50.0, 24.0));
        let rows = col().key("rows").children((0..30).map(|i| el().key(format!("r{i}")).w(100.0).h(20.0)));
        let list = col().key("scroll").shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(rows);
        // Above v-trig (y=250) inside pane (y0=100): 250 - 4 - (100 + 8) = 138pt -> fitted height = 137pt.
        // Below v-trig (y=274) inside pane (y1=320): 320 - 8 - (274 + 4) = 34pt.
        let v_menu = col().key("v-menu").w(100.0).child(list)
            .anchored_fit("v-trig", Side::Bottom, Align::Start, 4.0)
            .anchored_in("pane");
        // Left of h-trig (x=290) inside pane (x0=80): 290 - 4 - (80 + 8) = 198pt -> fitted width = 197pt.
        let h_card = col().key("h-card").h(40.0)
            .child(el().key("wide").w(400.0).h(40.0).shrink())
            .anchored_fit("h-trig", Side::Right, Align::Start, 4.0)
            .anchored_in("pane");
        col().size(800.0, 600.0).child(pane).child(v_menu).child(h_card)
    }

    let mut rt = Runtime::new((), view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let vr = rt.presented("v-menu").unwrap().0;
    assert_eq!(vr[3], 137.0, "vertical anchored_fit bounded to pane room above: {vr:?}");
    assert!(vr[1] >= 108.0 && vr[1] + vr[3] <= 246.0, "flipped above inside pane: {vr:?}");

    let hr = rt.presented("h-card").unwrap().0;
    assert_eq!(hr[2], 197.0, "horizontal anchored_fit bounded to pane room left: {hr:?}");
    assert!(hr[0] >= 88.0 && hr[0] + hr[2] <= 286.0, "flipped left inside pane: {hr:?}");
}

#[test]
fn scrolled_boundary_updates_flip_and_clamp() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // A tall scrolling column holding a 260pt-tall pane at y = 200..460 initially.
        let pane = col().key("pane").w(300.0).h(260.0)
            .child(el().key("trig").absolute(20.0, 170.0).size(80.0, 24.0));
        let scroller = col().key("scroller").size(400.0, 400.0).scroll(ScrollSpec { stick_bottom: false })
            .child(el().w(300.0).h(200.0))
            .child(pane)
            .child(el().w(300.0).h(300.0));
        // Card 80pt tall below trig: inside pane, space below trig is 260 - 194 - 4 - 8 = 54pt -> flips Above!
        // When scroller is at 0, pane's bottom is 460 (clamped to window 400), trig is at y=370..394,
        // so card flips above to y = 370 - 80 - 4 = 286.
        // After scrolling down 150pt, pane moves to y=50..310 and trig moves to y=220..244;
        // card still flips above inside the scrolled pane to y = 220 - 80 - 4 = 136!
        let card = col().key("card").size(100.0, 80.0)
            .anchored("trig", Side::Bottom, Align::Start, 4.0)
            .anchored_in("pane");
        col().size(600.0, 400.0).child(scroller).child(card)
    }

    let mut rt = Runtime::new((), view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.presented("card").unwrap().0, [20.0, 286.0, 100.0, 80.0]);

    rt.wheel(100.0, 100.0, -150.0);
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    let pane_r = rt.presented("pane").unwrap().0;
    let card_r = rt.presented("card").unwrap().0;
    assert_eq!(pane_r, [0.0, 50.0, 300.0, 260.0]);
    assert_eq!(card_r, [20.0, 136.0, 100.0, 80.0]);
    assert!(card_r[1] >= pane_r[1] + 8.0 && card_r[1] + card_r[3] <= pane_r[1] + pane_r[3] - 8.0);
}

#[test]
fn forward_declared_boundary_defers_and_resolves() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Mount overlay BEFORE both its anchor and its boundary.
        let card = col().key("card").size(200.0, 60.0)
            .anchored("trig", Side::Right, Align::Start, 4.0)
            .anchored_in("later-pane");
        let pane = col().key("later-pane").absolute(100.0, 50.0).size(320.0, 200.0)
            .child(el().key("trig").absolute(240.0, 40.0).size(60.0, 24.0));
        col().size(700.0, 400.0).child(card).child(pane)
    }

    let mut rt = Runtime::new((), view, (700.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Trigger sits at x = 340..400 inside pane [100, 50, 420, 250].
    // Right would end at 604 > 412, so flips Left to x = 340 - 200 - 4 = 136 >= 108.
    assert_eq!(rt.presented("card").unwrap().0, [136.0, 90.0, 200.0, 60.0]);
}

#[test]
fn boundary_exceeding_window_is_intersected_with_window() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Boundary extends past the right edge of a 400pt window (x = 50..700).
        let wide_pane = col().key("wide-pane").absolute(50.0, 20.0).size(650.0, 260.0)
            .child(el().key("trig").absolute(290.0, 60.0).size(40.0, 24.0));
        // Trigger is at x = 340..380; window ends at 400 so right overflows even though pane extends to 700.
        let card = col().key("card").size(120.0, 50.0)
            .anchored("trig", Side::Right, Align::Start, 4.0)
            .anchored_in("wide-pane");
        col().size(400.0, 300.0).child(wide_pane).child(card)
    }

    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Flips Left to x = 340 - 120 - 4 = 216 instead of escaping past x = 400.
    assert_eq!(rt.presented("card").unwrap().0, [216.0, 80.0, 120.0, 50.0]);
}

#[test]
fn missing_and_self_boundary_keys_fall_back_to_window() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let trig = el().key("trig").absolute(300.0, 60.0).size(40.0, 24.0);
        let missing = col().key("missing-b").size(120.0, 50.0)
            .anchored("trig", Side::Right, Align::Start, 4.0)
            .anchored_in("no-such-pane");
        let self_b = col().key("self-b").size(120.0, 50.0)
            .anchored("trig", Side::Right, Align::Start, 4.0)
            .anchored_in("self-b");
        let plain = col().key("plain").size(120.0, 50.0)
            .anchored("trig", Side::Right, Align::Start, 4.0);
        col().size(600.0, 300.0).child(trig).child(missing).child(self_b).child(plain)
    }

    let mut rt = Runtime::new((), view, (600.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let expected = rt.presented("plain").unwrap().0;
    assert_eq!(expected, [344.0, 60.0, 120.0, 50.0]);
    assert_eq!(rt.presented("missing-b").unwrap().0, expected);
    assert_eq!(rt.presented("self-b").unwrap().0, expected);
}

#[test]
fn wrap_scroll_area_preserves_anchored_in_boundary() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let pane = col().key("pane").absolute(100.0, 0.0).size(300.0, 400.0)
            .child(el().key("trig").absolute(220.0, 60.0).size(60.0, 24.0));
        let inner = col().key("card-scroll").size(160.0, 60.0)
            .anchored("trig", Side::Right, Align::Start, 4.0)
            .anchored_in("pane");
        let (_, _, outer, inner) = inner.wrap_scroll_area(("test", 1, 1));
        let card = outer.child(inner);
        row().size(800.0, 400.0).child(pane).child(card)
    }

    let mut rt = Runtime::new((), view, (800.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Trigger is at x = 320..380 inside pane [100, 0, 400, 400].
    // Card flips Left to x = 320 - 160 - 4 = 156 because wrap_scroll_area carried above_boundary.
    assert_eq!(rt.presented("card-scroll-scroll-area").unwrap().0, [156.0, 60.0, 160.0, 60.0]);
}

#[test]
fn span_y_of_tracks_descendant_across_relayout_and_clip_in_scroll_stays_stationary() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let head = crate::text("Header words that wrap onto more lines when the window narrows")
            .key("head")
            .wrap()
            .w_full();
        let body = col()
            .key("body")
            .w(600.0)
            .clip_rounded(4.0)
            .clip_in_scroll()
            .child(el().key("row0").w(600.0).h(32.0).fill(crate::Color::WHITE));
        col()
            .key("decor")
            .w_full()
            .padding(2.0)
            .child(el().key("bg").pin(Some(2.0), Some(0.0), Some(2.0), None).span_y_of("body"))
            .child(head)
            .child(
                col()
                    .key("scroll")
                    .w_full()
                    .scroll_x()
                    .clip_corners([4.0; 4])
                    .child(body),
            )
    }

    let mut rt = Runtime::new((), view, (460.0, 300.0), Env::new(true, 1.5));
    rt.frame(0.0);
    let bg0 = rt.presented("bg").unwrap().0;
    let body0 = rt.presented("body").unwrap().0;
    assert!((bg0[1] - body0[1]).abs() < 0.05 && (bg0[3] - body0[3]).abs() < 0.05);

    // Viewport resize triggers CommitKind::Relayout without re-running `view`; `head` wraps taller.
    rt.set_viewport((140.0, 300.0), 1.5);
    rt.frame(0.0);
    let bg1 = rt.presented("bg").unwrap().0;
    let body1 = rt.presented("body").unwrap().0;
    assert!(body1[1] > body0[1] + 8.0, "wrapped header pushed body down: {body0:?} -> {body1:?}");
    assert!((bg1[1] - body1[1]).abs() < 0.05 && (bg1[3] - body1[3]).abs() < 0.05);

    // Sideways scroll shifts `row0`, while `clip_in_scroll` keeps `row0`'s rounded clip on `bg1`.
    rt.wheel_xy(60.0, body1[1] + 8.0, -160.0, 0.0);
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let inst = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).unwrap();
    let sx = rt.spatial_nodes().get(usize::from(inst.spatial_id())).map_or(0.0, |n| n.offset[0]);
    assert!(((inst.clip[0] + sx) - bg1[0] * 1.5).abs() < 1.0 && ((inst.clip[2] + sx) - (bg1[0] + bg1[2]) * 1.5).abs() < 1.0);
}

#[test]
fn anchored_overlays_respect_safe_area_keyboard_inset_and_backdrop() {
    struct S {
        seen_top: Cell<Option<(Side, Align)>>,
        seen_mid: Cell<Option<(Side, Align)>>,
    }
    fn portrait_view(s: &S, cx: &mut Cx<S>) -> El {
        s.seen_top.set(cx.anchor_placement("top-pop"));
        s.seen_mid.set(cx.anchor_placement("mid-pop"));
        col()
            .size(390.0, 844.0)
            .child(el().key("top-trig").absolute(20.0, 70.0).size(80.0, 24.0))
            .child(el().key("bot-trig").absolute(20.0, 740.0).size(80.0, 24.0))
            .child(el().key("mid-trig").absolute(20.0, 440.0).size(80.0, 24.0))
            .child(el().key("exact-trig").absolute(200.0, 400.0).size(80.0, 24.0))
            .child(
                col()
                    .key("top-pop")
                    .size(120.0, 60.0)
                    .anchored("top-trig", Side::Top, Align::Start, 4.0),
            )
            .child(
                col()
                    .key("bot-pop")
                    .size(120.0, 60.0)
                    .anchored("bot-trig", Side::Bottom, Align::Start, 4.0),
            )
            .child(
                col()
                    .key("mid-pop")
                    .size(120.0, 80.0)
                    .anchored("mid-trig", Side::Bottom, Align::Start, 4.0),
            )
            .child(
                col()
                    .key("exact-pop")
                    .size(120.0, 72.0)
                    .anchored("exact-trig", Side::Bottom, Align::Start, 4.0),
            )
            .child(el().key("scrim").size(390.0, 844.0).anchored_backdrop("mid-trig"))
    }

    let mut rt = Runtime::new(
        S { seen_top: Cell::new(None), seen_mid: Cell::new(None) },
        portrait_view,
        (390.0, 844.0),
        Env::new(true, 1.0),
    );
    // Portrait iPhone safe area: Dynamic Island (59pt top) + Home Indicator (34pt bottom).
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);

    // Top popover flips below trigger to stay clear of the 59pt Dynamic Island (top_min = 67).
    assert_eq!(rt.presented("top-pop").unwrap().0, [20.0, 98.0, 120.0, 60.0]);
    assert_eq!(rt.state.seen_top.get(), Some((Side::Bottom, Align::Start)));
    // Bottom popover flips above trigger to stay clear of the 34pt Home Indicator (bottom_max = 802).
    assert_eq!(rt.presented("bot-pop").unwrap().0, [20.0, 676.0, 120.0, 60.0]);
    // Mid popover fits below while keyboard is closed.
    assert_eq!(rt.presented("mid-pop").unwrap().0, [20.0, 468.0, 120.0, 80.0]);
    assert_eq!(rt.state.seen_mid.get(), Some((Side::Bottom, Align::Start)));
    // Full-window backdrop scrim stays pinned at (0, 0) covering behind safe areas.
    assert_eq!(rt.presented("scrim").unwrap().0, [0.0, 0.0, 390.0, 844.0]);

    // Opening a 336pt virtual keyboard uses effective_bottom = max(34, 336) = 336 (bottom_max = 500),
    // never double-subtracting safe_area[2] + keyboard_inset.
    rt.set_keyboard_inset(336.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented("mid-pop").unwrap().0, [20.0, 356.0, 120.0, 80.0]);
    assert_eq!(rt.state.seen_mid.get(), Some((Side::Top, Align::Start)));
    // exact-pop ends at y = 428 + 72 = 500 == bottom_max, proving safe_area[2] was not double-subtracted.
    assert_eq!(rt.presented("exact-pop").unwrap().0, [200.0, 428.0, 120.0, 72.0]);
    assert_eq!(rt.presented("scrim").unwrap().0, [0.0, 0.0, 390.0, 844.0]);

    // Landscape iPhone safe area: 59pt notches on left and right, 21pt bottom indicator.
    fn landscape_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(852.0, 393.0)
            .child(el().key("r-trig").absolute(720.0, 100.0).size(40.0, 24.0))
            .child(el().key("l-trig").absolute(60.0, 100.0).size(40.0, 24.0))
            .child(
                col()
                    .key("r-pop")
                    .size(120.0, 40.0)
                    .anchored("r-trig", Side::Right, Align::Start, 4.0),
            )
            .child(
                col()
                    .key("l-pop")
                    .size(120.0, 40.0)
                    .anchored("l-trig", Side::Bottom, Align::Center, 4.0),
            )
    }
    let mut rt_land = Runtime::new((), landscape_view, (852.0, 393.0), Env::new(true, 1.0));
    rt_land.set_safe_area([0.0, 59.0, 21.0, 59.0]);
    rt_land.frame(0.0);
    // Right popover flips Left to clear the right notch (right_max = 852 - 59 - 8 = 785).
    assert_eq!(rt_land.presented("r-pop").unwrap().0, [596.0, 100.0, 120.0, 40.0]);
    // Centered popover near left notch shifts right to left_min = 59 + 8 = 67.
    assert_eq!(rt_land.presented("l-pop").unwrap().0, [67.0, 128.0, 120.0, 40.0]);

    // Chained submenu anchored to an item inside a parent menu that flipped above due to
    // keyboard_inset stays attached to the flipped parent menu (never detaches behind keyboard).
    struct Chained {
        sub_rect: Cell<Option<[f32; 4]>>,
    }
    fn chained_view(s: &Chained, cx: &mut Cx<Chained>) -> El {
        s.sub_rect.set(cx.layout("submenu"));
        let parent_menu = col()
            .key("parent-menu")
            .size(120.0, 80.0)
            .anchored("btn", Side::Bottom, Align::Start, 4.0)
            .child(el().key("sub-item").size(120.0, 30.0));
        let submenu = col()
            .key("submenu")
            .size(100.0, 50.0)
            .anchored("sub-item", Side::Right, Align::Start, 4.0);
        col()
            .size(390.0, 844.0)
            .child(el().key("btn").absolute(20.0, 440.0).size(80.0, 24.0))
            .child(parent_menu)
            .child(submenu)
    }
    let mut rt_chain = Runtime::new(
        Chained { sub_rect: Cell::new(None) },
        chained_view,
        (390.0, 844.0),
        Env::new(true, 1.0),
    );
    rt_chain.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt_chain.set_keyboard_inset(336.0);
    rt_chain.frame(0.0);
    // parent-menu flips above btn to [20, 356, 120, 80]; submenu attaches beside sub-item at [144, 356, 100, 50].
    assert_eq!(rt_chain.presented("parent-menu").unwrap().0, [20.0, 356.0, 120.0, 80.0]);
    assert_eq!(rt_chain.presented("submenu").unwrap().0, [144.0, 356.0, 100.0, 50.0]);
    assert_eq!(rt_chain.state.sub_rect.get(), Some([144.0, 356.0, 100.0, 50.0]));
}
