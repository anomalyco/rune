use std::cell::Cell;

use rune::{Cx, El, Env, GesturePhase, MagnifyEvent, Mods, Runtime, ScrollSpec, TouchPhase, WheelEvent, col, el};
use rune_kit::{Canvas, ZoomPan};

struct App {
    zoom: ZoomPan,
    min_scale: f32,
    builds: Cell<u32>,
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    s.builds.set(s.builds.get() + 1);
    let content = el().key("content").fill(rune::Color::WHITE);
    el().w_full().h_full().child(Canvas::new(|s: &mut App| &mut s.zoom, [800.0, 600.0], content).min_scale(s.min_scale).build(&s.zoom, [400.0, 300.0]))
}

/// An 800 × 600 content at its own size in a 400 × 300 pane: it pans 200 points each way across
/// and 150 down.
fn held() -> Runtime<App> {
    let mut rt = runtime(0.25);
    rt.update(|s, tx| s.zoom.zoom_by(2.0, tx));
    rt.frame(0.1);
    assert_eq!(rt.state.zoom.scale(), 1.0);
    assert!(!rt.state.zoom.fitted());
    rt
}

fn runtime(min_scale: f32) -> Runtime<App> {
    let mut rt = Runtime::new(App { zoom: ZoomPan::new(), min_scale, builds: Cell::new(0) }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn content(rt: &Runtime<App>) -> [f32; 4] {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("content")).expect("content").rect
}

#[test]
fn dragging_a_held_view_moves_the_content_without_building_the_view() {
    let mut rt = held();
    rt.check_live_only(false);
    let start = content(&rt);
    rt.pointer_down(200.0, 150.0);
    rt.frame(1.0);
    let builds = rt.state.builds.get();
    rt.pointer_move(210.0, 150.0);
    rt.frame(1.01);
    assert!(rt.state.builds.get() > builds, "the first move of a drag shows the closed hand");
    assert!(rt.state.zoom.panning());

    let (builds, skips) = (rt.state.builds.get(), rt.live_only_events());
    rt.pointer_move(230.0, 160.0);
    rt.frame(1.02);
    rt.pointer_move(250.0, 170.0);
    rt.frame(1.03);
    assert_eq!(rt.state.builds.get(), builds, "a pan of a held view moves a live offset");
    assert_eq!(rt.live_only_events(), skips + 2);
    let now = content(&rt);
    assert_eq!([now[0], now[1]], [start[0] + 50.0, start[1] + 20.0], "the content follows the pointer");
    assert_eq!(rt.state.zoom.content_rect()[..2], now[..2]);
    let picked = rt.element_at(10.0, 10.0).expect("the content under the pointer");
    assert_eq!((picked.key(), picked.rect()), (Some("content"), now), "and takes presses where it draws");
    rt.pointer_up(250.0, 170.0);
    rt.frame(1.04);
    assert!(!rt.state.zoom.panning());
}

#[test]
fn a_live_pan_leaves_on_screen_what_the_view_builds() {
    let mut rt = held();
    rt.pointer_down(200.0, 150.0);
    rt.frame(1.0);
    rt.pointer_move(210.0, 150.0);
    rt.frame(1.01);
    // A quarter second after the last commit, debug builds commit anyway and compare.
    for (x, t) in [(240.0, 2.0), (270.0, 3.0)] {
        rt.frame(t);
        rt.pointer_move(x, 150.0);
        rt.frame(t + 0.01);
    }
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
    assert_eq!(content(&rt)[0], rt.state.zoom.content_rect()[0]);
}

#[test]
fn zooming_and_a_first_pan_from_the_fit_still_build_the_view() {
    let mut rt = held();
    rt.check_live_only(false);
    let builds = rt.state.builds.get();
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(200.0, 150.0).mods(Mods { cmd: true, ..Mods::default() }));
    rt.frame(1.0);
    assert!(rt.state.builds.get() > builds, "a zoom changes the scale the view reads");
    assert!(rt.state.zoom.scale() < 1.0);

    // A fit held at the content's own size overflows the pane: the first pan leaves the fit,
    // which the view reads.
    let mut rt = runtime(1.0);
    rt.check_live_only(false);
    assert!(rt.state.zoom.fitted());
    let (builds, skips) = (rt.state.builds.get(), rt.live_only_events());
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(200.0, 150.0));
    rt.frame(1.0);
    assert!(!rt.state.zoom.fitted());
    assert!(rt.state.builds.get() > builds);
    assert_eq!(rt.live_only_events(), skips);
}

#[test]
fn canvas_accepts_phased_pinch_magnify_on_every_platform() {
    let mut rt = held();
    assert_eq!(rt.state.zoom.scale(), 1.0);
    rt.magnify_event(MagnifyEvent::new(0.0).at(200.0, 150.0).phase(GesturePhase::Began));
    rt.magnify_event(MagnifyEvent::new(0.5).at(200.0, 150.0).phase(GesturePhase::Moved));
    rt.magnify_event(MagnifyEvent::new(0.0).at(200.0, 150.0).phase(GesturePhase::Ended));
    rt.frame(0.2);
    assert!((rt.state.zoom.scale() - 1.5).abs() < 1e-4, "Canvas must zoom on phased MagnifyEvent: {}", rt.state.zoom.scale());
}

#[test]
fn canvas_touch_pan_survives_zero_delta_began_and_leaves_mouse_wheel_to_scroll() {
    // 1. Fitted Canvas: zero-delta touch Began keeps ownership so a pinch + pan moves content.
    let mut rt = runtime(0.25);
    assert!(rt.state.zoom.fitted());
    let builds = rt.state.builds.get();
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Began).precise(true).touch(true));
    rt.frame(0.05);
    assert!(rt.state.zoom.fitted(), "zero-delta touch Began must keep Canvas fitted");
    assert_eq!(rt.state.builds.get(), builds, "zero-delta touch Began must not rebuild the view");

    rt.magnify_event(MagnifyEvent::new(0.0).at(200.0, 150.0).phase(GesturePhase::Began));
    rt.magnify_event(MagnifyEvent::new(1.0).at(200.0, 150.0).phase(GesturePhase::Moved));
    rt.wheel_event(WheelEvent::new(40.0, -25.0).at(200.0, 150.0).phase(GesturePhase::Moved).precise(true).touch(true));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Ended).precise(true).touch(true));
    rt.magnify_event(MagnifyEvent::new(0.0).at(200.0, 150.0).phase(GesturePhase::Ended));
    rt.frame(0.1);
    assert!((rt.state.zoom.scale() - 1.0).abs() < 1e-3, "scale: {}", rt.state.zoom.scale());
    let now = content(&rt);
    // At scale 1.0, 800x600 content in 400x300 pane centers at (-200, -150); pan (+40, -25) -> (-160, -175).
    assert!(
        (now[0] - (-160.0)).abs() < 0.5 && (now[1] - (-175.0)).abs() < 0.5,
        "Canvas must pan after zero-delta touch Began: {now:?}",
    );

    // 2. End-to-end two-finger touch pinch then drift pans the Canvas.
    let mut rt = runtime(0.25);
    rt.touch(1, TouchPhase::Started, 150.0, 150.0, 0.0);
    rt.touch(2, TouchPhase::Started, 250.0, 150.0, 0.01);
    // Spread symmetrically past SPAN_SLOP (16 pt) without moving midpoint: starts pinch + zero-delta touch pan.
    rt.touch(1, TouchPhase::Moved, 110.0, 150.0, 0.02);
    rt.touch(2, TouchPhase::Moved, 290.0, 150.0, 0.03);
    rt.frame(0.04);
    let after_pinch = content(&rt);
    assert!(rt.state.zoom.scale() > 0.5, "two-finger pinch must zoom Canvas");
    // Now drift both fingers by (+30, +20) keeping span constant.
    rt.touch(1, TouchPhase::Moved, 140.0, 170.0, 0.05);
    rt.touch(2, TouchPhase::Moved, 320.0, 170.0, 0.06);
    rt.touch(2, TouchPhase::Ended, 320.0, 170.0, 0.07);
    rt.touch(1, TouchPhase::Ended, 140.0, 170.0, 0.08);
    rt.frame(0.1);
    let after_drift = content(&rt);
    assert!(
        (after_drift[0] - (after_pinch[0] + 30.0)).abs() < 1.0
            && (after_drift[1] - (after_pinch[1] + 20.0)).abs() < 1.0,
        "two-finger drift must pan Canvas: before={after_pinch:?} after={after_drift:?}",
    );

    // 3. Clamped move during a held Canvas touch pan keeps ownership so reversing still pans.
    let mut rt = held();
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Began).precise(true).touch(true));
    // Hit the left clamp (+200 max), then push further past the clamp (returns false from pan_live), then reverse.
    rt.wheel_event(WheelEvent::new(250.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Moved).precise(true).touch(true));
    rt.wheel_event(WheelEvent::new(50.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Moved).precise(true).touch(true));
    rt.wheel_event(WheelEvent::new(-60.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Moved).precise(true).touch(true));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Ended).precise(true).touch(true));
    rt.frame(0.2);
    let after_edge = content(&rt);
    // Pan-zero x = -200, clamped at +200 -> x = 0, then reversed by -60 -> x = -60.
    assert!(
        (after_edge[0] - (-60.0)).abs() < 0.5,
        "clamped touch move must not drop Canvas pan ownership: {after_edge:?}",
    );

    // 4. Mouse wheel on a fitted Canvas still falls through to an outer scroll view.
    struct Scrolled {
        zoom: ZoomPan,
    }
    fn scrolled_view(s: &Scrolled, _: &mut Cx<Scrolled>) -> El {
        let pane = Canvas::new(|s: &mut Scrolled| &mut s.zoom, [800.0, 600.0], el().key("content").fill(rune::Color::WHITE))
            .min_scale(0.25)
            .build(&s.zoom, [400.0, 300.0]);
        col()
            .key("outer-scroll")
            .size(400.0, 300.0)
            .scroll(ScrollSpec::default())
            .child(col().size(400.0, 300.0).child(pane))
            .child(el().key("below").size(400.0, 600.0))
    }
    let mut rt = Runtime::new(Scrolled { zoom: ZoomPan::new() }, scrolled_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let before_scroll = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("below")).unwrap().scrolled[1];
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(200.0, 150.0));
    rt.frame(0.1);
    let after_scroll = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("below")).unwrap().scrolled[1];
    assert!(rt.state.zoom.fitted(), "mouse wheel must leave fitted Canvas untouched");
    assert!(after_scroll > before_scroll, "mouse wheel on fitted Canvas must scroll outer view: {before_scroll} -> {after_scroll}");
}
