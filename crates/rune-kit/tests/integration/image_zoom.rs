use std::cell::Cell;

use rune::{Cursor, Cx, El, Env, GesturePhase, Key, KeyEvent, MagnifyEvent, Mods, Runtime, ScrollSpec, TouchPhase, WheelEvent, col, el};
use rune_kit::{ImageZoom, Kit, Preview, Stage, StageZoom, image_zoom};

struct App { zoom: ImageZoom, open: bool, hooked: bool, stepped: u32 }

fn view(s: &App, _: &mut Cx<App>) -> El {
    let root = el().w_full().h_full();
    if !s.open { return root; }
    let mut preview = Preview::new(|s: &mut App| &mut s.zoom, [800.0, 600.0], el().key("picture"))
        .on_close(|s: &mut App, _| s.open = false);
    if s.hooked {
        preview = preview.on_key(|s: &mut App, ev: &KeyEvent, _| {
            let right = matches!(ev.key, Key::Right);
            s.stepped += u32::from(right);
            right
        });
    }
    root.child(preview.build(&s.zoom, &Kit::neutral(true), [1000.0, 700.0], false))
}

fn zoomed_in() -> Runtime<App> { opened(false) }

fn opened(hooked: bool) -> Runtime<App> {
    let mut rt = Runtime::new(App { zoom: ImageZoom::new(), open: true, hooked, stepped: 0 }, view, (1000.0, 700.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| { tx.focus(image_zoom::KEY, false); s.zoom.zoom_in(tx) });
    rt.frame(0.0);
    assert!(rt.state.zoom.owns_escape());
    rt
}

fn escape(rt: &mut Runtime<App>) {
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
}

#[test]
fn escape_on_a_zoomed_image_fits_it_before_closing() {
    let mut rt = zoomed_in();
    escape(&mut rt);
    assert!(rt.state.open && !rt.state.zoom.owns_escape(), "the first Escape fits");
    escape(&mut rt);
    assert!(!rt.state.open, "the second closes");
}

/// A glide's frames land the image at once, but a close in the same frame still leaves on the
/// app's transitions: an Escape while the fit still glides fades the preview out rather than
/// vanishing it.
#[test]
fn closing_mid_glide_still_animates_the_close() {
    let mut rt = zoomed_in();
    rt.poll = Some(|s: &mut App, now, tx| s.zoom.poll(now, tx));
    escape(&mut rt);
    for _ in 0..3 { rt.frame(1.0 / 60.0); }
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open, "the second Escape closes it mid-glide");
    let leaving = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(image_zoom::KEY));
    assert!(leaving.as_ref().is_some_and(|e| e.exiting), "the preview leaves on its exit: {leaving:?}");
}

/// An app's key hook hears a key first and takes what it consumes; a key it declines still
/// reaches the preview's own zoom keys and Escape.
#[test]
fn on_key_runs_before_the_preview_keys_and_declined_keys_still_zoom() {
    let mut rt = opened(true);
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.stepped, 1, "the hook took the arrow");
    rt.update(|s, tx| s.zoom.fit(tx));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Command('='), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(0.0);
    assert!(rt.state.zoom.owns_escape(), "⌘ = still zooms in through the preview");
    escape(&mut rt);
    assert!(rt.state.open && !rt.state.zoom.owns_escape(), "Escape still fits first");
    escape(&mut rt);
    assert!(!rt.state.open, "then closes");
    assert_eq!(rt.state.stepped, 1);
}

/// A zoomed image shows the open hand unless the app turns the pan cursors off: then the
/// preview sets no cursor and the arrow shows, as over a fitted image.
#[test]
fn pan_cursors_off_leaves_a_zoomed_image_on_the_arrow() {
    struct Plain { zoom: ImageZoom, hands: bool }
    fn plain_view(s: &Plain, _: &mut Cx<Plain>) -> El {
        let preview = Preview::new(|s: &mut Plain| &mut s.zoom, [800.0, 600.0], el().key("picture")).pan_cursors(s.hands);
        el().w_full().h_full().child(preview.build(&s.zoom, &Kit::neutral(true), [1000.0, 700.0], true))
    }
    for (hands, shape) in [(true, Cursor::Grab), (false, Cursor::Default)] {
        let mut rt = Runtime::new(Plain { zoom: ImageZoom::new(), hands }, plain_view, (1000.0, 700.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.pointer_move(500.0, 300.0);
        assert_eq!(rt.cursor(), Cursor::Default, "a fitted image, pan cursors {hands}");
        rt.update(|s, tx| { tx.focus(image_zoom::KEY, false); s.zoom.zoom_in(tx) });
        rt.frame(0.0);
        rt.pointer_move(501.0, 300.0);
        assert_eq!(rt.cursor(), shape, "a zoomed image, pan cursors {hands}");
    }
}

struct StageApp {
    zoom: StageZoom,
    size: [f32; 2],
    builds: Cell<u32>,
}

fn stage_view(s: &StageApp, _: &mut Cx<StageApp>) -> El {
    s.builds.set(s.builds.get() + 1);
    let image = el().key("stage-picture").fill(rune::Color::WHITE);
    el().w_full().h_full().child(
        Stage::new(|s: &mut StageApp| &mut s.zoom, [1600.0, 1200.0], image)
            .build(&s.zoom, &Kit::neutral(true), s.size),
    )
}

fn stage_rt(size: [f32; 2]) -> Runtime<StageApp> {
    let mut rt = Runtime::new(
        StageApp { zoom: StageZoom::default(), size, builds: Cell::new(0) },
        stage_view,
        (size[0], size[1]),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

fn rect_of<S>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).expect(key).rect
}

fn approx4(a: [f32; 4], b: [f32; 4]) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() < 1e-2)
}

#[test]
fn stage_click_drag_pan_wheel_and_resize_keep_coordinates_and_cursors() {
    let mut rt = stage_rt([400.0, 300.0]);
    let fitted = rect_of(&rt, "stage-picture");
    assert!(approx4(fitted, [32.0, 24.0, 336.0, 252.0]), "fitted rect: {fitted:?}");

    // Plain wheel while fitted is ignored and does not move the image.
    rt.wheel_event(WheelEvent::new(20.0, 15.0).at(200.0, 150.0));
    rt.frame(0.1);
    assert!(approx4(rect_of(&rt, "stage-picture"), fitted));
    assert!(!rt.state.zoom.zoomed());

    // Zoom to 2x: image is 672x504 centered at (-136, -102), pan bounds +/- (168, 126).
    rt.update(|s, tx| s.zoom.zoom_by(2.0, tx));
    rt.frame(0.2);
    assert!(rt.state.zoom.zoomed());
    let zoomed = rect_of(&rt, "stage-picture");
    assert!(approx4(zoomed, [-136.0, -102.0, 672.0, 504.0]), "zoomed rect: {zoomed:?}");
    rt.pointer_move(200.0, 150.0);
    assert_eq!(rt.cursor(), Cursor::Grab);

    // Drag pan moves by exact delta, switches cursor Grab -> Grabbing -> Grab, and suppresses click.
    rt.pointer_down(200.0, 150.0);
    rt.frame(0.3);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.pointer_move(210.0, 155.0);
    rt.frame(0.31);
    rt.pointer_move(230.0, 165.0);
    rt.frame(0.32);
    let panned = rect_of(&rt, "stage-picture");
    assert!(approx4(panned, [-106.0, -87.0, 672.0, 504.0]), "panned rect: {panned:?}");
    rt.pointer_up(230.0, 165.0);
    rt.frame(0.33);
    assert!(rt.state.zoom.zoomed(), "a drag suppresses the toggle click");
    assert_eq!(rt.cursor(), Cursor::Grab);

    // Wheel pan shifts within bounds and clamps at limit (168, 126).
    rt.wheel_event(WheelEvent::new(1000.0, -1000.0).at(200.0, 150.0));
    rt.frame(0.4);
    let clamped = rect_of(&rt, "stage-picture");
    assert!(approx4(clamped, [-136.0 + 168.0, -102.0 - 126.0, 672.0, 504.0]), "clamped rect: {clamped:?}");

    // Resize updates fit and clamps pan to the new bounds.
    rt.update(|s, tx| { s.size = [300.0, 200.0]; tx.instant(); });
    rt.frame(0.5);
    let fit2 = ((300.0f32 - 48.0) / 1600.0).min((200.0 - 48.0) / 1200.0);
    let (w2, h2) = (1600.0 * fit2 * 2.0, 1200.0 * fit2 * 2.0);
    let lim_x2 = 1600.0 * fit2 * 0.5;
    let lim_y2 = 1200.0 * fit2 * 0.5;
    let resized = rect_of(&rt, "stage-picture");
    assert!(
        approx4(resized, [150.0 - w2 / 2.0 + lim_x2, 100.0 - h2 / 2.0 - lim_y2, w2, h2]),
        "resized clamped rect: {resized:?}",
    );

    // Click without dragging resets back to fit.
    rt.update(|s, tx| { s.size = [400.0, 300.0]; tx.instant(); });
    rt.frame(0.6);
    rt.pointer_down(200.0, 150.0);
    rt.frame(0.61);
    rt.pointer_up(200.0, 150.0);
    rt.frame(0.62);
    assert!(!rt.state.zoom.zoomed());
    assert!(approx4(rect_of(&rt, "stage-picture"), fitted));
}

struct PreviewPanApp {
    zoom: ImageZoom,
    window: [f32; 2],
    builds: Cell<u32>,
}

fn preview_pan_view(s: &PreviewPanApp, _: &mut Cx<PreviewPanApp>) -> El {
    s.builds.set(s.builds.get() + 1);
    let preview = Preview::new(|s: &mut PreviewPanApp| &mut s.zoom, [1600.0, 1200.0], el().key("picture").fill(rune::Color::WHITE));
    el().w_full().h_full().child(preview.build(&s.zoom, &Kit::neutral(true), s.window, true))
}

fn preview_zoomed_rt() -> Runtime<PreviewPanApp> {
    let mut rt = Runtime::new(
        PreviewPanApp { zoom: ImageZoom::new(), window: [1000.0, 700.0], builds: Cell::new(0) },
        preview_pan_view,
        (1000.0, 700.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.zoom.zoom_in(tx);
        s.zoom.zoom_in(tx);
    });
    rt.frame(0.1);
    assert!(rt.state.zoom.zoomed());
    rt
}

#[test]
fn preview_drag_pan_wheel_and_fit_keep_coordinates_and_cursors() {
    let mut rt = preview_zoomed_rt();
    let start = rect_of(&rt, "picture");
    rt.pointer_move(500.0, 350.0);
    assert_eq!(rt.cursor(), Cursor::Grab);

    rt.pointer_down(500.0, 350.0);
    rt.frame(0.2);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.pointer_move(530.0, 370.0);
    rt.frame(0.21);
    rt.pointer_move(555.0, 385.0);
    rt.frame(0.22);
    let panned = rect_of(&rt, "picture");
    assert!(approx4(panned, [start[0] + 55.0, start[1] + 35.0, start[2], start[3]]), "panned: {panned:?} vs {start:?}");
    rt.pointer_up(555.0, 385.0);
    rt.frame(0.23);
    assert_eq!(rt.cursor(), Cursor::Grab);

    // Wheel pan shifts from current pan.
    rt.wheel_event(WheelEvent::new(-25.0, -15.0).at(500.0, 350.0));
    rt.frame(0.3);
    let wheeled = rect_of(&rt, "picture");
    assert!(approx4(wheeled, [start[0] + 30.0, start[1] + 20.0, start[2], start[3]]), "wheeled: {wheeled:?}");

    // Fit restores pan to zero and unzooms.
    rt.update(|s, tx| s.zoom.fit(tx));
    rt.frame(0.4);
    assert!(!rt.state.zoom.zoomed());
    assert_eq!(rt.state.zoom.view().x, 0.0);
    assert_eq!(rt.state.zoom.view().y, 0.0);
}

#[test]
fn stage_dragging_and_wheeling_a_zoomed_image_move_without_building_the_view() {
    let mut rt = stage_rt([400.0, 300.0]);
    rt.check_live_only(false);
    rt.update(|s, tx| s.zoom.zoom_by(2.0, tx));
    rt.frame(0.1);
    let start = rect_of(&rt, "stage-picture");

    // Pointer down commits once so the cursor switches from Grab to Grabbing.
    let builds_before_down = rt.state.builds.get();
    rt.pointer_down(200.0, 150.0);
    rt.frame(1.0);
    assert_eq!(rt.state.builds.get(), builds_before_down + 1, "down commits for Grabbing cursor");
    assert_eq!(rt.cursor(), Cursor::Grabbing);

    // Active drag pans move the live offset with zero view builds.
    let (builds, skips) = (rt.state.builds.get(), rt.live_only_events());
    rt.pointer_move(210.0, 155.0);
    rt.frame(1.01);
    rt.pointer_move(230.0, 165.0);
    rt.frame(1.02);
    // Two rapid moves before one frame paint follow exact pointer travel without double-counting.
    rt.pointer_move(240.0, 170.0);
    rt.pointer_move(250.0, 175.0);
    rt.frame(1.03);
    assert_eq!(rt.state.builds.get(), builds, "active drag pans must not rebuild the view");
    assert_eq!(rt.live_only_events(), skips + 4);
    let after_drag = rect_of(&rt, "stage-picture");
    assert!(
        approx4(after_drag, [start[0] + 50.0, start[1] + 25.0, start[2], start[3]]),
        "dragged rect: {after_drag:?} vs {start:?}",
    );
    let picked = rt.element_at(200.0, 150.0).expect("image under pointer");
    assert_eq!(picked.key(), Some("stage-picture"));

    // Pointer up commits once to restore the Grab cursor.
    rt.pointer_up(250.0, 175.0);
    rt.frame(1.04);
    assert_eq!(rt.state.builds.get(), builds + 1, "up commits for Grab cursor");
    assert_eq!(rt.cursor(), Cursor::Grab);

    // Wheel pan while zoomed also skips view builds.
    let (builds, skips) = (rt.state.builds.get(), rt.live_only_events());
    rt.wheel_event(WheelEvent::new(-20.0, -10.0).at(200.0, 150.0));
    rt.frame(1.05);
    assert_eq!(rt.state.builds.get(), builds, "wheel pan must not rebuild the view");
    assert_eq!(rt.live_only_events(), skips + 1);
    let after_wheel = rect_of(&rt, "stage-picture");
    assert!(
        approx4(after_wheel, [start[0] + 30.0, start[1] + 15.0, start[2], start[3]]),
        "wheeled rect: {after_wheel:?}",
    );

    // Pinch zoom and reset still rebuild the view and keep coordinates exact.
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(200.0, 150.0).mods(Mods { cmd: true, ..Mods::default() }));
    rt.frame(1.1);
    assert!(rt.state.builds.get() > builds, "pinch zoom commits");

    let builds = rt.state.builds.get();
    rt.update(|s, tx| s.zoom.reset(tx));
    rt.frame(1.2);
    assert!(rt.state.builds.get() > builds, "reset commits");
    assert!(!rt.state.zoom.zoomed());
    assert!(approx4(rect_of(&rt, "stage-picture"), [32.0, 24.0, 336.0, 252.0]));
}

#[test]
fn stage_live_pan_leaves_on_screen_what_the_view_builds() {
    let mut rt = stage_rt([400.0, 300.0]);
    rt.update(|s, tx| s.zoom.zoom_by(2.0, tx));
    rt.frame(0.1);
    let start = rect_of(&rt, "stage-picture");

    rt.pointer_down(200.0, 150.0);
    rt.frame(1.0);
    // Advance past the 0.25 s debug live-only check interval so Rune rebuilds and compares.
    for (x, y, t) in [(220.0, 160.0, 2.0), (245.0, 170.0, 3.0)] {
        rt.frame(t);
        rt.pointer_move(x, y);
        rt.frame(t + 0.01);
    }
    rt.pointer_up(245.0, 170.0);
    rt.frame(3.05);
    rt.frame(4.0);
    rt.wheel_event(WheelEvent::new(-15.0, -5.0).at(200.0, 150.0));
    rt.frame(4.01);

    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
    let now = rect_of(&rt, "stage-picture");
    assert!(approx4(now, [start[0] + 30.0, start[1] + 15.0, start[2], start[3]]), "now: {now:?}");
}

#[test]
fn preview_dragging_and_wheeling_a_zoomed_image_move_without_building_the_view() {
    let mut rt = preview_zoomed_rt();
    rt.check_live_only(false);
    let start = rect_of(&rt, "picture");

    let builds_before_down = rt.state.builds.get();
    rt.pointer_down(500.0, 350.0);
    rt.frame(1.0);
    assert_eq!(rt.state.builds.get(), builds_before_down + 1, "down commits for focus and Grabbing cursor");
    assert_eq!(rt.cursor(), Cursor::Grabbing);

    let (builds, skips) = (rt.state.builds.get(), rt.live_only_events());
    rt.pointer_move(525.0, 365.0);
    rt.frame(1.01);
    rt.pointer_move(560.0, 380.0);
    rt.frame(1.02);
    assert_eq!(rt.state.builds.get(), builds, "active preview drag pans must not rebuild the view");
    assert_eq!(rt.live_only_events(), skips + 2);
    let after_drag = rect_of(&rt, "picture");
    assert!(
        approx4(after_drag, [start[0] + 60.0, start[1] + 30.0, start[2], start[3]]),
        "dragged rect: {after_drag:?} vs {start:?}",
    );

    rt.pointer_up(560.0, 380.0);
    rt.frame(1.03);
    assert_eq!(rt.state.builds.get(), builds + 1, "up commits for Grab cursor");
    assert_eq!(rt.cursor(), Cursor::Grab);

    let (builds, skips) = (rt.state.builds.get(), rt.live_only_events());
    rt.wheel_event(WheelEvent::new(-20.0, -10.0).at(500.0, 350.0));
    rt.frame(1.04);
    assert_eq!(rt.state.builds.get(), builds, "preview wheel pan must not rebuild the view");
    assert_eq!(rt.live_only_events(), skips + 1);
    let after_wheel = rect_of(&rt, "picture");
    assert!(
        approx4(after_wheel, [start[0] + 40.0, start[1] + 20.0, start[2], start[3]]),
        "wheeled rect: {after_wheel:?}",
    );

    // Pinch zoom and fit still rebuild the view.
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(500.0, 350.0).mods(Mods { cmd: true, ..Mods::default() }));
    rt.frame(1.1);
    assert!(rt.state.builds.get() > builds, "pinch zoom commits");

    let builds = rt.state.builds.get();
    rt.update(|s, tx| s.zoom.fit(tx));
    rt.frame(1.2);
    assert!(rt.state.builds.get() > builds, "fit commits");
    assert!(!rt.state.zoom.zoomed());
}

#[test]
fn preview_live_pan_leaves_on_screen_what_the_view_builds() {
    let mut rt = preview_zoomed_rt();
    let start = rect_of(&rt, "picture");

    rt.pointer_down(500.0, 350.0);
    rt.frame(1.0);
    for (x, y, t) in [(530.0, 365.0, 2.0), (550.0, 380.0, 3.0)] {
        rt.frame(t);
        rt.pointer_move(x, y);
        rt.frame(t + 0.01);
    }
    rt.pointer_up(550.0, 380.0);
    rt.frame(3.05);
    rt.frame(4.0);
    rt.wheel_event(WheelEvent::new(-10.0, -10.0).at(500.0, 350.0));
    rt.frame(4.01);

    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
    let now = rect_of(&rt, "picture");
    assert!(approx4(now, [start[0] + 40.0, start[1] + 20.0, start[2], start[3]]), "now: {now:?}");
}

#[test]
fn preview_and_stage_accept_phased_pinch_magnify_on_every_platform() {
    // 1. Preview zooms on phased non-wheel MagnifyEvent.
    let mut rt = Runtime::new(
        PreviewPanApp { zoom: ImageZoom::new(), window: [1000.0, 700.0], builds: Cell::new(0) },
        preview_pan_view,
        (1000.0, 700.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.state.zoom.zoomed());
    rt.magnify_event(MagnifyEvent::new(0.0).at(500.0, 350.0).phase(GesturePhase::Began));
    rt.magnify_event(MagnifyEvent::new(0.25).at(500.0, 350.0).phase(GesturePhase::Moved));
    rt.magnify_event(MagnifyEvent::new(0.0).at(500.0, 350.0).phase(GesturePhase::Ended));
    rt.frame(0.1);
    assert!(rt.state.zoom.zoomed(), "Preview must zoom on phased MagnifyEvent");

    // 2. Stage zooms on phased non-wheel MagnifyEvent and telescopes exact scale.
    let mut rt = stage_rt([400.0, 300.0]);
    assert!(!rt.state.zoom.zoomed());
    rt.magnify_event(MagnifyEvent::new(0.0).at(200.0, 150.0).phase(GesturePhase::Began));
    rt.magnify_event(MagnifyEvent::new(0.5).at(200.0, 150.0).phase(GesturePhase::Moved));
    rt.magnify_event(MagnifyEvent::new(2.0 / 1.5 - 1.0).at(200.0, 150.0).phase(GesturePhase::Moved));
    rt.magnify_event(MagnifyEvent::new(0.0).at(200.0, 150.0).phase(GesturePhase::Ended));
    rt.frame(0.1);
    assert!(rt.state.zoom.zoomed(), "Stage must zoom on phased MagnifyEvent");
    let zoomed = rect_of(&rt, "stage-picture");
    assert!(approx4(zoomed, [-136.0, -102.0, 672.0, 504.0]), "2x pinched stage rect: {zoomed:?}");
}

#[test]
fn stage_touch_pan_survives_zero_delta_began_when_unzoomed_and_mouse_wheel_scrolls_outer() {
    // 1. Unzoomed Stage: zero-delta touch Began stays unzoomed, skips view build, and keeps
    //    ownership across a pinch zoom, pan delta, temporary zoom back to fit, and second zoom.
    let mut rt = stage_rt([400.0, 300.0]);
    rt.check_live_only(false);
    let fitted = rect_of(&rt, "stage-picture");
    let (builds, skips) = (rt.state.builds.get(), rt.live_only_events());
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Began).touch(true));
    rt.frame(0.05);
    assert!(!rt.state.zoom.zoomed());
    assert_eq!(rt.state.builds.get(), builds, "no-op touch Began must not rebuild the view");
    assert_eq!(rt.live_only_events(), skips + 1);

    rt.magnify_event(MagnifyEvent::new(0.0).at(200.0, 150.0).phase(GesturePhase::Began));
    rt.magnify_event(MagnifyEvent::new(1.0).at(200.0, 150.0).phase(GesturePhase::Moved));
    rt.wheel_event(WheelEvent::new(40.0, -25.0).at(200.0, 150.0).phase(GesturePhase::Moved).touch(true));
    rt.frame(0.1);
    assert!(rt.state.zoom.zoomed());
    let panned = rect_of(&rt, "stage-picture");
    assert!(approx4(panned, [-96.0, -127.0, 672.0, 504.0]), "panned stage rect after zero-delta Began: {panned:?}");

    // Temporarily pinch back to fit (zoom == 1.0), send a touch move, then pinch back to 2x.
    rt.magnify_event(MagnifyEvent::new(-0.5).at(200.0, 150.0).phase(GesturePhase::Moved));
    rt.wheel_event(WheelEvent::new(10.0, 10.0).at(200.0, 150.0).phase(GesturePhase::Moved).touch(true));
    rt.frame(0.15);
    assert!(!rt.state.zoom.zoomed());
    assert!(approx4(rect_of(&rt, "stage-picture"), fitted));

    rt.magnify_event(MagnifyEvent::new(1.0).at(200.0, 150.0).phase(GesturePhase::Moved));
    rt.wheel_event(WheelEvent::new(-20.0, 15.0).at(200.0, 150.0).phase(GesturePhase::Moved).touch(true));
    rt.frame(0.2);
    let repanned = rect_of(&rt, "stage-picture");
    assert!(approx4(repanned, [-156.0, -87.0, 672.0, 504.0]), "stage touch pan must survive dipping to fit: {repanned:?}");

    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Ended).touch(true));
    rt.magnify_event(MagnifyEvent::new(0.0).at(200.0, 150.0).phase(GesturePhase::Ended));
    rt.frame(0.25);

    // 2. End-to-end two-finger touch pinch from fit followed by midpoint drift (+30, +20).
    let mut rt = stage_rt([400.0, 300.0]);
    rt.touch(1, TouchPhase::Started, 160.0, 150.0, 0.0);
    rt.touch(2, TouchPhase::Started, 240.0, 150.0, 0.01);
    rt.touch(1, TouchPhase::Moved, 150.0, 150.0, 0.02);
    rt.touch(2, TouchPhase::Moved, 250.0, 150.0, 0.03);
    rt.frame(0.04);
    rt.touch(1, TouchPhase::Moved, 120.0, 150.0, 0.05);
    rt.touch(2, TouchPhase::Moved, 280.0, 150.0, 0.06);
    rt.frame(0.07);
    assert!(rt.state.zoom.zoomed());
    let before = rect_of(&rt, "stage-picture");
    rt.touch(1, TouchPhase::Moved, 150.0, 150.0, 0.08);
    rt.touch(2, TouchPhase::Moved, 310.0, 150.0, 0.09);
    rt.touch(1, TouchPhase::Moved, 150.0, 170.0, 0.10);
    rt.touch(2, TouchPhase::Moved, 310.0, 170.0, 0.11);
    rt.frame(0.4);
    let after = rect_of(&rt, "stage-picture");
    assert!(
        (after[0] - (before[0] + 30.0)).abs() < 0.25 && (after[1] - (before[1] + 20.0)).abs() < 0.25,
        "two-finger drift after pinch must pan Stage by (+30, +20): before={before:?}, after={after:?}",
    );
    rt.touch(2, TouchPhase::Ended, 310.0, 170.0, 0.12);
    rt.touch(1, TouchPhase::Ended, 150.0, 170.0, 0.13);
    rt.frame(0.4);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    // 3. Unzoomed Stage inside a scroll view: touch wheel does not scroll, mouse wheel does.
    struct ScrollStageApp { zoom: StageZoom }
    fn scroll_stage_view(s: &ScrollStageApp, _: &mut Cx<ScrollStageApp>) -> El {
        let stage = Stage::new(
            |s: &mut ScrollStageApp| &mut s.zoom,
            [1600.0, 1200.0],
            el().key("stage-picture").fill(rune::Color::WHITE),
        )
        .build(&s.zoom, &Kit::neutral(true), [400.0, 300.0]);
        col()
            .key("scroller")
            .size(400.0, 300.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key("tall")
                    .size(400.0, 900.0)
                    .child(col().size(400.0, 300.0).child(stage))
                    .child(el().size(400.0, 600.0)),
            )
    }
    let scroll_y = |rt: &Runtime<ScrollStageApp>| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("tall")).map_or(-1.0, |e| e.scrolled[1])
    };
    let mut rt = Runtime::new(ScrollStageApp { zoom: StageZoom::default() }, scroll_stage_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Began).touch(true));
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(200.0, 150.0).phase(GesturePhase::Moved).touch(true));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(200.0, 150.0).phase(GesturePhase::Ended).touch(true));
    for _ in 0..5 { rt.frame(1.0 / 60.0); }
    assert_eq!(scroll_y(&rt), 0.0, "touch wheel must not scroll outer scroll view");

    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(200.0, 150.0).precise(true));
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!((scroll_y(&rt) - 60.0).abs() < 0.5, "mouse wheel on unzoomed Stage must scroll outer view: {}", scroll_y(&rt));
}
