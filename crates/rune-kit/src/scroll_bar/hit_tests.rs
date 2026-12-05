use std::sync::atomic::{AtomicUsize, Ordering};

use rune::{Direction, Pick, ScrollBars, row};

use super::tests::{frames, opacity, rect};
use super::*;

#[derive(Default)]
struct ButtonList {
    rows: usize,
    clicks: Vec<usize>,
    style: Option<ScrollBarStyle>,
    dir: Option<Direction>,
}

fn button_list_view(s: &ButtonList, _: &mut rune::Cx<ButtonList>) -> El {
    let k = Kit::neutral(true);
    let style = s.style.unwrap_or_else(|| ScrollBarStyle::from_kit(&k));
    let dir = s.dir.unwrap_or(Direction::Ltr);
    let vp = col()
        .key("scroll")
        .w_full()
        .h(120.0)
        .scroll(rune::ScrollSpec { stick_bottom: false })
        .child(col().w_full().children((0..s.rows).map(|i| {
            row()
                .key(format!("row-{i}"))
                .w_full()
                .h(32.0)
                .items_center()
                .child(el().grow(1.0).h(32.0))
                .child(
                    el().key(format!("btn-{i}"))
                        .size(20.0, 20.0)
                        .on_press(move |st: &mut ButtonList| st.clicks.push(i)),
                )
        })))
        .scroll_bar_styled(style);
    col().size(340.0, 120.0).dir(dir).child(vp)
}

fn scrolled_y<S>(rt: &rune::Runtime<S>) -> f32 {
    let es = rt.elements();
    let vp = es.iter().position(|e| e.key.as_deref() == Some("scroll")).unwrap();
    es.iter().find(|c| c.parent == Some(vp)).unwrap().scrolled[1]
}

fn hover_and_click<S: 'static>(rt: &mut rune::Runtime<S>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn faded_out_overlay_bar_passes_right_edge_button_clicks_through() {
    let mut rt = rune::Runtime::new(
        ButtonList { rows: 3, ..Default::default() },
        button_list_view,
        (340.0, 120.0),
        rune::Env::new(true, 1.0),
    );
    assert_eq!(rt.system_scroll_bars(), ScrollBars::WhenScrolling);
    rt.frame(0.0);
    frames(&mut rt, 2);

    // Before overflow (3 * 32 = 96 pt <= 120 pt): clicks at 3, 8, and 12 pt from right hit btn-0.
    for inset in [3.0f32, 8.0, 12.0] {
        hover_and_click(&mut rt, 340.0 - inset, 16.0);
    }
    assert_eq!(rt.state.clicks, vec![0, 0, 0], "fitting list hits trailing button");
    rt.state.clicks.clear();
    rt.pointer_move(100.0, 16.0);
    frames(&mut rt, 2);

    // Transition to overflow (5 * 32 = 160 pt > 120 pt): bar starts faded out at opacity 0.
    rt.update(|s, _| s.rows = 5);
    frames(&mut rt, 2);
    assert_eq!(opacity(&rt, "scroll-bar"), 0.0, "overflowing overlay bar starts faded out");

    // Interactive picking skips the hidden overlay track and resolves the trailing button.
    for inset in [3.0f32, 8.0, 12.0] {
        let picked = rt
            .element_at_with(340.0 - inset, 16.0, Pick::new().interactive(true))
            .expect("interactive target at right edge");
        assert_eq!(picked.key(), Some("btn-0"), "inset {inset} pt picks btn-0, not scroll-bar");
    }

    // Direct presses (without prior pointer_move) hit btn-0 at 3, 8, and 12 pt from right edge.
    for inset in [3.0f32, 8.0, 12.0] {
        let x = 340.0 - inset;
        rt.pointer_down(x, 16.0);
        rt.pointer_up(x, 16.0);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.clicks, vec![0, 0, 0], "direct clicks pass through faded-out bar");
    rt.state.clicks.clear();
    rt.pointer_move(100.0, 60.0);
    frames(&mut rt, 90);
    assert_eq!(opacity(&rt, "scroll-bar"), 0.0, "rested again before hover-then-click checks");

    // Realistic hover-then-click across 3, 8, and 12 pt from the right edge (all inside the 14 pt
    // track 326..340) must NOT be intercepted while the edge-hover reveal is still fading in.
    for inset in [3.0f32, 8.0, 12.0] {
        hover_and_click(&mut rt, 340.0 - inset, 16.0);
    }
    assert_eq!(rt.state.clicks, vec![0, 0, 0], "hover-then-click at 3, 8, 12 pt hits btn-0");
    assert_eq!(scrolled_y(&rt), 0.0, "clicks on btn-0 must not scroll the list");

    // Leaving the edge before REVEAL_HIT_DELAY cancels pending hover-hit so right-edge buttons
    // remain immediately clickable even during the let-go visual fade.
    rt.state.clicks.clear();
    rt.pointer_move(100.0, 60.0);
    frames(&mut rt, 5);
    let x = 337.0;
    rt.pointer_down(x, 110.0);
    rt.pointer_up(x, 110.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, vec![3], "leaving early does not leave a lingering press strip");
    assert_eq!(scrolled_y(&rt), 0.0, "click below thumb must not page viewport");
    assert!(rt.live_only_warnings().is_empty(), "{:#?}", rt.live_only_warnings());
}

#[test]
fn visible_overlay_bar_drags_thumb_and_pages_track_then_passes_through_after_fade_out() {
    let mut rt = rune::Runtime::new(
        ButtonList { rows: 20, ..Default::default() },
        button_list_view,
        (340.0, 120.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    frames(&mut rt, 2);
    assert_eq!(opacity(&rt, "scroll-bar"), 0.0);

    // 1. Wheel scroll reveals the overlay bar and arms hit-testing immediately.
    rt.wheel(100.0, 60.0, -32.0);
    frames(&mut rt, 10);
    assert!(opacity(&rt, "scroll-bar") > 0.9, "wheel scroll reveals bar");

    // Drag the visible thumb downward.
    let tr = rect(&rt, "thumb");
    let tx = tr[0] + tr[2] * 0.5;
    let ty = tr[1] + tr[3] * 0.5;
    let before_drag = scrolled_y(&rt);
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    rt.pointer_move(tx, ty + 36.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(tx, ty + 36.0);
    frames(&mut rt, 2);
    let after_drag = scrolled_y(&rt);
    assert!(after_drag > before_drag + 100.0, "dragging visible overlay thumb scrolls: {before_drag} -> {after_drag}");

    // Click visible track above the thumb to page back up.
    rt.pointer_move(tx, 6.0);
    rt.pointer_down(tx, 6.0);
    rt.pointer_up(tx, 6.0);
    frames(&mut rt, 2);
    assert!(scrolled_y(&rt) < after_drag - 50.0, "clicking visible overlay track pages viewport");
    assert!(rt.state.clicks.is_empty(), "visible overlay bar handles thumb drag and track click");

    // Scroll back to top and move pointer off the edge so the bar holds then fades out.
    rt.wheel(100.0, 60.0, 10_000.0);
    rt.pointer_move(100.0, 60.0);
    frames(&mut rt, 2);
    assert_eq!(scrolled_y(&rt), 0.0);

    // 2. Just past HOLD (750 ms = 45 frames @ 60 Hz), LEAVE spring is still fading out
    //    (0.001 < opacity < 1.0): hit gate already snapped off so clicks pass straight through.
    frames(&mut rt, 52);
    let fading_op = opacity(&rt, "scroll-bar");
    assert!(fading_op > 0.001 && fading_op < 0.9, "expected mid-fade-out opacity, got {fading_op}");
    rt.pointer_down(337.0, 16.0);
    rt.pointer_up(337.0, 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, vec![0], "fading-out overlay tail passes clicks through");
    rt.state.clicks.clear();

    // Move pointer off the edge so the bar finishes fading out to 0.
    rt.pointer_move(100.0, 60.0);
    frames(&mut rt, 90);
    assert_eq!(opacity(&rt, "scroll-bar"), 0.0, "faded back out to 0");
    for inset in [3.0f32, 8.0, 12.0] {
        hover_and_click(&mut rt, 340.0 - inset, 16.0);
    }
    assert_eq!(rt.state.clicks, vec![0, 0, 0], "post-scroll faded bar passes clicks through again");
    assert_eq!(scrolled_y(&rt), 0.0);

    // 4. Settled edge-hover reveal (past REVEAL_HIT_DELAY) makes thumb drag & track click active.
    rt.state.clicks.clear();
    rt.pointer_move(335.0, 16.0);
    frames(&mut rt, 20);
    assert!(opacity(&rt, "scroll-bar") > 0.95, "settled edge hover reveals overlay bar");
    let tr = rect(&rt, "thumb");
    let (hx, hy) = (tr[0] + tr[2] * 0.5, tr[1] + tr[3] * 0.5);
    rt.pointer_down(hx, hy);
    rt.pointer_move(hx, hy + 48.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(hx, hy + 48.0);
    frames(&mut rt, 2);
    assert!(scrolled_y(&rt) > 100.0, "settled hover-revealed thumb drags smoothly: {}", scrolled_y(&rt));
    assert!(rt.state.clicks.is_empty(), "settled hover-revealed drag does not trigger button");
    assert!(rt.live_only_warnings().is_empty(), "{:#?}", rt.live_only_warnings());
}

#[test]
fn always_visible_bar_keeps_thumb_drag_and_track_page_interactive() {
    let mut rt = rune::Runtime::new(
        ButtonList { rows: 20, ..Default::default() },
        button_list_view,
        (340.0, 120.0),
        rune::Env::new(true, 1.0),
    );
    rt.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut rt, 2);
    assert_eq!(opacity(&rt, "scroll-bar"), 1.0);

    // Immediate track page click below thumb with no dwell delay.
    rt.pointer_move(335.0, 108.0);
    rt.pointer_down(335.0, 108.0);
    rt.pointer_up(335.0, 108.0);
    frames(&mut rt, 2);
    assert!(scrolled_y(&rt) > 90.0, "Always bar pages on immediate track click: {}", scrolled_y(&rt));
    assert!(rt.state.clicks.is_empty());

    // Live switch Always -> WhenScrolling drops hit-testing immediately as the bar fades out.
    rt.wheel(100.0, 60.0, 10_000.0);
    rt.pointer_move(100.0, 60.0);
    frames(&mut rt, 2);
    rt.set_system_scroll_bars(ScrollBars::WhenScrolling);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(337.0, 16.0);
    rt.pointer_up(337.0, 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, vec![0], "switching Always -> WhenScrolling releases press strip");
}

#[test]
fn overlay_hit_pass_through_works_in_rtl_and_horizontal_bars() {
    // Vertical RTL: scroll bar sits on the left edge (x: 0..14), trailing button at x: 0..20.
    let mut rtl = rune::Runtime::new(
        ButtonList { rows: 12, dir: Some(Direction::Rtl), ..Default::default() },
        button_list_view,
        (340.0, 120.0),
        rune::Env::new(true, 1.0),
    );
    frames(&mut rtl, 2);
    assert_eq!(opacity(&rtl, "scroll-bar"), 0.0);
    for inset in [3.0f32, 8.0, 12.0] {
        hover_and_click(&mut rtl, inset, 16.0);
    }
    assert_eq!(rtl.state.clicks, vec![0, 0, 0], "RTL faded overlay bar passes left-edge clicks through");

    // Scroll to reveal RTL bar, then drag its thumb.
    rtl.wheel(170.0, 60.0, -32.0);
    frames(&mut rtl, 10);
    let tr = rect(&rtl, "thumb");
    let (tx, ty) = (tr[0] + tr[2] * 0.5, tr[1] + tr[3] * 0.5);
    rtl.pointer_move(tx, ty);
    rtl.pointer_down(tx, ty);
    rtl.pointer_move(tx, ty + 40.0);
    rtl.frame(1.0 / 60.0);
    rtl.pointer_up(tx, ty + 40.0);
    frames(&mut rtl, 2);
    assert!(scrolled_y(&rtl) > 80.0, "revealed RTL overlay thumb drags smoothly");

    // Horizontal bar along bottom edge (y: 106..120) over a bottom-aligned button (y: 100..120).
    fn h_view(_: &usize, _: &mut rune::Cx<usize>) -> El {
        let k = Kit::neutral(true);
        col().size(240.0, 120.0).child(
            row()
                .key("hscroll")
                .w_full()
                .h(120.0)
                .scroll_x()
                .child(
                    col()
                        .w(800.0)
                        .h(120.0)
                        .child(el().grow(1.0))
                        .child(el().key("bottom-btn").size(40.0, 20.0).on_press(|c: &mut usize| *c += 1)),
                )
                .scroll_bar_styled(ScrollBarStyle::from_kit(&k).horizontal()),
        )
    }
    let mut hrt = rune::Runtime::new(0usize, h_view, (240.0, 120.0), rune::Env::new(true, 1.0));
    frames(&mut hrt, 2);
    assert_eq!(opacity(&hrt, "scroll-bar"), 0.0);
    for inset in [3.0f32, 8.0, 12.0] {
        hover_and_click(&mut hrt, 20.0, 120.0 - inset);
    }
    assert_eq!(hrt.state, 3, "horizontal faded overlay bar passes bottom-edge clicks through");
    hrt.wheel_xy(120.0, 60.0, -40.0, 0.0);
    frames(&mut hrt, 10);
    let ht = rect(&hrt, "thumb");
    let (hx, hy) = (ht[0] + ht[2] * 0.5, ht[1] + ht[3] * 0.5);
    hrt.pointer_move(hx, hy);
    hrt.pointer_down(hx, hy);
    hrt.pointer_move(hx + 80.0, hy);
    hrt.frame(1.0 / 60.0);
    hrt.pointer_up(hx + 80.0, hy);
    frames(&mut hrt, 2);
    assert!(rect(&hrt, "bottom-btn")[0] < -100.0, "revealed horizontal overlay thumb drags smoothly");
}

#[test]
fn style_builders_thumb_only_scroll_only_and_gutter_behave_as_documented() {
    let k = Kit::neutral(true);

    // 1. thumb_only(): even while fully visible (Always), empty track below thumb passes clicks through.
    let mut to = rune::Runtime::new(
        ButtonList { rows: 20, style: Some(ScrollBarStyle::from_kit(&k).thumb_only()), ..Default::default() },
        button_list_view,
        (340.0, 120.0),
        rune::Env::new(true, 1.0),
    );
    to.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut to, 2);
    let tr = rect(&to, "thumb");
    assert!(tr[1] + tr[3] < 96.0, "thumb stops above row 3: {tr:?}");
    hover_and_click(&mut to, 337.0, 110.0);
    assert_eq!(to.state.clicks, vec![3], "thumb_only lets non-thumb track clicks reach btn-3");
    assert_eq!(scrolled_y(&to), 0.0);
    // Dragging the thumb itself still scrolls.
    let (tx, ty) = (tr[0] + tr[2] * 0.5, tr[1] + tr[3] * 0.5);
    to.pointer_move(tx, ty);
    to.pointer_down(tx, ty);
    to.pointer_move(tx, ty + 40.0);
    to.frame(1.0 / 60.0);
    to.pointer_up(tx, ty + 40.0);
    frames(&mut to, 2);
    assert!(scrolled_y(&to) > 100.0, "thumb_only thumb drag still scrolls");

    // 2. scroll_only(): hovering the right edge indefinitely never reveals the bar or steals clicks.
    let mut so = rune::Runtime::new(
        ButtonList { rows: 12, style: Some(ScrollBarStyle::from_kit(&k).scroll_only()), ..Default::default() },
        button_list_view,
        (340.0, 120.0),
        rune::Env::new(true, 1.0),
    );
    frames(&mut so, 2);
    so.pointer_move(335.0, 16.0);
    frames(&mut so, 60);
    assert_eq!(opacity(&so, "scroll-bar"), 0.0, "scroll_only does not reveal on idle edge hover");
    so.click("btn-0");
    so.click("btn-0");
    so.click("btn-1");
    assert_eq!(so.state.clicks, vec![0, 0, 1], "repeated rt.click hits trailing buttons under scroll_only");
    // Scrolling reveals scroll_only bar; hovering its thumb holds it open past HOLD.
    so.wheel(100.0, 60.0, -20.0);
    frames(&mut so, 6);
    assert!(opacity(&so, "scroll-bar") > 0.5);
    let tr = rect(&so, "thumb");
    so.pointer_move(tr[0] + tr[2] * 0.5, tr[1] + tr[3] * 0.5);
    frames(&mut so, 90);
    assert!(opacity(&so, "scroll-bar") > 0.99, "hovering shown thumb holds scroll_only bar up");
    // Moving below the thumb lets scroll_only bar fade back out (even inside the right strip).
    so.pointer_move(335.0, 110.0);
    frames(&mut so, 90);
    assert_eq!(opacity(&so, "scroll-bar"), 0.0, "below-thumb strip hover does not hold scroll_only bar");

    // 3. gutter(): places track beside viewport (leaving right-edge content uncovered).
    fn gutter_view(s: &ButtonList, _: &mut rune::Cx<ButtonList>) -> El {
        let k = Kit::neutral(true);
        let style = ScrollBarStyle::from_kit(&k).gutter().always_visible();
        row().size(340.0, 120.0).child(
            col()
                .key("scroll")
                .w(326.0)
                .h(120.0)
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .child(col().w_full().children((0..s.rows).map(|i| {
                    row()
                        .key(format!("row-{i}"))
                        .w_full()
                        .h(32.0)
                        .items_center()
                        .child(el().grow(1.0).h(32.0))
                        .child(
                            el().key(format!("btn-{i}"))
                                .size(20.0, 20.0)
                                .on_press(move |st: &mut ButtonList| st.clicks.push(i)),
                        )
                })))
                .scroll_bar_styled(style),
        )
    }
    let mut gt = rune::Runtime::new(
        ButtonList { rows: 12, ..Default::default() },
        gutter_view,
        (340.0, 120.0),
        rune::Env::new(true, 1.0),
    );
    frames(&mut gt, 2);
    assert_eq!(rect(&gt, "scroll-bar")[0], 326.0, "gutter track sits beside 326 pt viewport");
    hover_and_click(&mut gt, 323.0, 16.0);
    assert_eq!(gt.state.clicks, vec![0], "right-edge button inside viewport stays clickable");

    // 4. scroll_view preset also drops thumb hit-testing as fade-out starts past its 800 ms hold.
    let mut sv = rune::Runtime::new(
        ButtonList { rows: 12, style: Some(ScrollBarStyle::scroll_view(&k)), ..Default::default() },
        button_list_view,
        (340.0, 120.0),
        rune::Env::new(true, 1.0),
    );
    frames(&mut sv, 2);
    sv.wheel(100.0, 60.0, -32.0);
    sv.frame(1.0 / 60.0);
    sv.wheel(100.0, 60.0, 32.0);
    frames(&mut sv, 52); // ~867 ms: past 800 ms hold, inside 200 ms CSS_FADE tail
    let sv_op = opacity(&sv, "scroll-bar");
    assert!(sv_op > 0.001 && sv_op < 0.99, "scroll_view mid fade-out: {sv_op}");
    sv.pointer_down(335.0, 16.0);
    sv.pointer_up(335.0, 16.0);
    sv.frame(1.0 / 60.0);
    assert_eq!(sv.state.clicks, vec![0], "scroll_view fading thumb passes press through");
}

#[test]
fn gated_overlay_hover_scroll_and_drag_commit_zero_views() {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    fn counted(_: &(), _: &mut rune::Cx<()>) -> El {
        RUNS.fetch_add(1, Ordering::Relaxed);
        let k = Kit::neutral(true);
        col().size(200.0, 100.0).child(
            col()
                .key("scroll")
                .w_full()
                .h(100.0)
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .child(col().children((0..24).map(|i| el().key(format!("r{i}")).w_full().h(20.0))))
                .scroll_bar(&k),
        )
    }
    RUNS.store(0, Ordering::Relaxed);
    let mut rt = rune::Runtime::new((), counted, (200.0, 100.0), rune::Env::new(true, 1.0));
    rt.check_live_only(false);
    frames(&mut rt, 2);
    let (runs, gen0) = (RUNS.load(Ordering::Relaxed), rune::commit_generation());

    // Early hover enter + leave before delay.
    rt.pointer_move(196.0, 12.0);
    frames(&mut rt, 2);
    rt.pointer_move(100.0, 50.0);
    frames(&mut rt, 90);

    // Settled hover enter + drag + release + fade-out.
    rt.pointer_move(196.0, 12.0);
    frames(&mut rt, 20);
    rt.pointer_down(196.0, 12.0);
    rt.pointer_move(196.0, 52.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(196.0, 52.0);
    rt.pointer_move(100.0, 50.0);
    frames(&mut rt, 90);

    assert_eq!(RUNS.load(Ordering::Relaxed), runs, "zero view re-runs");
    assert_eq!(rune::commit_generation(), gen0, "zero view commits");
    assert!(rt.live_only_warnings().is_empty(), "{:#?}", rt.live_only_warnings());
}