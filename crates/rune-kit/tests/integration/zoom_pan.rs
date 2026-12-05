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
fn canvas_touch_pan_survives_zero_delta_began_pinch_and_clamped_edges() {
    // 1. Fitted Canvas: zero-delta touch Began stays fitted, skips view build, and keeps ownership
    //    through a subsequent pinch zoom, pan delta, and clamped-edge pushback.
    let mut rt = runtime(0.25);
    rt.check_live_only(false);
    assert!(rt.state.zoom.fitted());
    let (builds, skips) = (rt.state.builds.get(), rt.live_only_events());
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Began).touch(true));
    rt.frame(0.05);
    assert!(rt.state.zoom.fitted(), "zero-delta touch Began must not leave fit");
    assert_eq!(rt.state.builds.get(), builds, "no-op touch Began must not rebuild the view");
    assert_eq!(rt.live_only_events(), skips + 1);

    rt.magnify_event(MagnifyEvent::new(0.0).at(200.0, 150.0).phase(GesturePhase::Began));
    rt.magnify_event(MagnifyEvent::new(1.0).at(200.0, 150.0).phase(GesturePhase::Moved));
    rt.wheel_event(WheelEvent::new(40.0, -25.0).at(200.0, 150.0).phase(GesturePhase::Moved).touch(true));
    rt.frame(0.1);
    assert!((rt.state.zoom.scale() - 1.0).abs() < 1e-4);
    assert_eq!(content(&rt), [-160.0, -175.0, 800.0, 600.0], "touch pan must apply after zero-delta Began");

    // Push to left edge, push further (clamped no-op), then pan back inside the same gesture.
    rt.wheel_event(WheelEvent::new(500.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Moved).touch(true));
    rt.frame(0.12);
    assert_eq!(content(&rt)[0], 0.0);
    let (builds, skips) = (rt.state.builds.get(), rt.live_only_events());
    rt.wheel_event(WheelEvent::new(15.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Moved).touch(true));
    rt.frame(0.14);
    assert_eq!(rt.state.builds.get(), builds, "clamped touch pan must not rebuild the view");
    assert_eq!(rt.live_only_events(), skips + 1);
    rt.wheel_event(WheelEvent::new(-30.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Moved).touch(true));
    rt.frame(0.16);
    assert_eq!(content(&rt)[0], -30.0, "touch pan must remain owned after hitting a clamped edge");
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Ended).touch(true));
    rt.magnify_event(MagnifyEvent::new(0.0).at(200.0, 150.0).phase(GesturePhase::Ended));
    rt.frame(0.18);

    // 2. Already-zoomed Canvas: plain two-finger touch pan starting with zero-delta Began.
    let mut rt = held();
    rt.check_live_only(false);
    let (builds, skips) = (rt.state.builds.get(), rt.live_only_events());
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Began).touch(true));
    rt.frame(0.12);
    rt.wheel_event(WheelEvent::new(25.0, -15.0).at(200.0, 150.0).phase(GesturePhase::Moved).touch(true));
    rt.frame(0.14);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Ended).touch(true));
    rt.frame(0.16);
    assert_eq!(rt.state.builds.get(), builds);
    assert_eq!(rt.live_only_events(), skips + 3);
    assert_eq!(content(&rt), [-175.0, -165.0, 800.0, 600.0]);

    // 3. End-to-end two-finger touch pinch from fit followed by midpoint drift (+30, +20).
    let mut rt = runtime(0.25);
    rt.touch(1, TouchPhase::Started, 160.0, 150.0, 0.0);
    rt.touch(2, TouchPhase::Started, 240.0, 150.0, 0.01);
    rt.touch(1, TouchPhase::Moved, 150.0, 150.0, 0.02);
    rt.touch(2, TouchPhase::Moved, 250.0, 150.0, 0.03);
    rt.frame(0.04);
    rt.touch(1, TouchPhase::Moved, 120.0, 150.0, 0.05);
    rt.touch(2, TouchPhase::Moved, 280.0, 150.0, 0.06);
    rt.frame(0.07);
    let before = content(&rt);
    rt.touch(1, TouchPhase::Moved, 150.0, 150.0, 0.08);
    rt.touch(2, TouchPhase::Moved, 310.0, 150.0, 0.09);
    rt.touch(1, TouchPhase::Moved, 150.0, 170.0, 0.10);
    rt.touch(2, TouchPhase::Moved, 310.0, 170.0, 0.11);
    rt.frame(0.4);
    let after = content(&rt);
    assert!(
        (after[0] - (before[0] + 30.0)).abs() < 0.25 && (after[1] - (before[1] + 20.0)).abs() < 0.25,
        "two-finger drift after pinch must pan by (+30, +20): before={before:?}, after={after:?}",
    );
    rt.touch(2, TouchPhase::Ended, 310.0, 170.0, 0.12);
    rt.touch(1, TouchPhase::Ended, 150.0, 170.0, 0.13);
    rt.frame(0.4);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn mouse_wheel_on_fitted_canvas_still_scrolls_outer_scroll_view() {
    struct ScrollApp { zoom: ZoomPan }
    fn scroll_view(s: &ScrollApp, _: &mut Cx<ScrollApp>) -> El {
        let canvas = Canvas::new(|s: &mut ScrollApp| &mut s.zoom, [800.0, 600.0], el().key("content").fill(rune::Color::WHITE))
            .build(&s.zoom, [400.0, 300.0]);
        col()
            .key("scroller")
            .size(400.0, 300.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key("tall")
                    .size(400.0, 900.0)
                    .child(col().size(400.0, 300.0).child(canvas))
                    .child(el().size(400.0, 600.0)),
            )
    }
    let scroll_y = |rt: &Runtime<ScrollApp>| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("tall")).map_or(-1.0, |e| e.scrolled[1])
    };
    let mut rt = Runtime::new(ScrollApp { zoom: ZoomPan::new() }, scroll_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Began).touch(true));
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(200.0, 150.0).phase(GesturePhase::Moved).touch(true));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Ended).touch(true));
    for _ in 0..5 { rt.frame(1.0 / 60.0); }
    assert_eq!(scroll_y(&rt), 0.0, "touch wheel must not scroll outer scroll view");

    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(200.0, 150.0).precise(true));
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!((scroll_y(&rt) - 60.0).abs() < 0.5, "mouse wheel on fitted Canvas must scroll outer view: {}", scroll_y(&rt));
}
