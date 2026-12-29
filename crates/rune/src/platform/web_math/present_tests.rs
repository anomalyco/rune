use std::time::Duration;

use super::*;
use crate::frame::clock::FrameClock;
use crate::platform::web_math::should_record_presented;
use crate::{Color, Curve, Cx, Easing, El, Env, Key, KeyEvent, Mods, Runtime, col, el};

#[test]
fn web_frame_touch_preserves_full_priority_over_scroll() {
    let mut touch = WebFrameTouch::default();
    assert!(touch.is_untouched());
    assert!(!touch.is_scroll_only());

    touch.mark_scroll();
    assert_eq!(touch, WebFrameTouch::ScrollOnly);
    assert!(touch.is_scroll_only());
    assert!(!touch.is_untouched());

    // Full always wins over ScrollOnly and cannot be downgraded back via mark_scroll or mark_wheel.
    touch.mark_full();
    assert_eq!(touch, WebFrameTouch::Full);
    touch.mark_scroll();
    assert_eq!(touch, WebFrameTouch::Full);
    touch.mark_wheel();
    assert_eq!(touch, WebFrameTouch::Full);

    assert_eq!(touch.take(), WebFrameTouch::Full);
    assert!(touch.is_untouched());

    // mark_wheel aliases mark_scroll cleanly.
    touch.mark_wheel();
    assert_eq!(touch, WebFrameTouch::ScrollOnly);
    assert!(should_record_presented(true, false, false, false));
}

fn slide_runtime(start: crate::time::Instant) -> Runtime<bool> {
    let view = |right: &bool, _: &mut Cx<bool>| -> El {
        let slide = Curve::tween(0.3, Easing::LINEAR);
        let x = if *right { 300.0 } else { 0.0 };
        let thumb = el()
            .key("box")
            .size(40.0, 40.0)
            .fill(Color::srgb(0xff0000))
            .offset(x, 0.0)
            .offset_motion(slide);
        let button = el()
            .key("track")
            .size(340.0, 40.0)
            .role("button")
            .label("Slide")
            .focusable(true)
            .on_press(|right: &mut bool| *right = !*right)
            .child(thumb);
        col().padding(40.0).child(button)
    };
    let mut rt = Runtime::new(false, view, (420.0, 120.0), Env::default());
    rt.set_system_reduced_motion(false);
    rt.wall_start = Some(start);
    rt
}

fn box_x(rt: &Runtime<bool>) -> f32 {
    rt.find("box").expect("box visible").0
}

fn commit_event<S: 'static>(
    rt: &mut Runtime<S>,
    clock: &mut FrameClock,
    now: crate::time::Instant,
    compositing_before: bool,
    compositing_after: bool,
) -> bool {
    let was_animating = rt.animating || compositing_before;
    commit_web_event_frame(
        clock,
        rt,
        was_animating,
        |rt| {
            rt.frame(0.0);
            let now_animating = rt.animating || compositing_after;
            (now_animating, rt.core())
        },
        || now,
    )
}

#[test]
fn commit_web_event_frame_holds_clock_after_idle_or_button_hold() {
    let t0 = crate::time::now();

    // Case 1: Space activation after 2 s of rest must not charge MAX_GAP (250 ms) on rAF 1.
    let mut rt = slide_runtime(t0);
    let mut clock = FrameClock::new(t0);
    let (anim, _) = clock.advance(&mut rt, t0, false);
    clock.presented(&mut rt, t0);
    assert!(!anim && !rt.animating);
    let x0 = box_x(&rt);

    // Focus the button with Tab, settle a frame, then rest for 2 s.
    let t_tab = t0 + Duration::from_millis(16);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    let _ = commit_event(&mut rt, &mut clock, t_tab, false, false);
    clock.advance(&mut rt, t_tab + Duration::from_millis(2), false);
    clock.presented(&mut rt, t_tab + Duration::from_millis(2));
    assert!(!rt.animating);

    let t_space = t_tab + Duration::from_secs(2);
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    let _ = rt.key_up(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    assert!(commit_event(&mut rt, &mut clock, t_space, false, false));
    assert!(rt.state, "Space release activated the button");
    assert!(rt.animating, "linear offset motion started from rest");
    assert_eq!(clock.last(), t_space, "clock held at event commit time");

    // Next rAF 2 ms later must advance ~2 ms (~2 pts), not 250 ms (MAX_GAP).
    let t_raf1 = t_space + Duration::from_millis(2);
    let (anim1, dt1) = clock.advance(&mut rt, t_raf1, false);
    clock.presented(&mut rt, t_raf1);
    assert!(anim1);
    assert!((dt1 - 0.002).abs() < 1e-6, "expected 2 ms step, got {dt1:.6}s");
    let dx1 = box_x(&rt) - x0;
    assert!((dx1 - 2.0).abs() < 0.5, "expected ~2 pt on frame 1, got {dx1:.2}");

    // Second rAF 16 ms later advances ~16 pts (total ~18 pts).
    let t_raf2 = t_raf1 + Duration::from_millis(16);
    let (anim2, dt2) = clock.advance(&mut rt, t_raf2, false);
    clock.presented(&mut rt, t_raf2);
    assert!(anim2);
    assert!((dt2 - 0.016).abs() < 1e-6, "expected 16 ms step, got {dt2:.6}s");
    let dx2 = box_x(&rt) - x0;
    assert!((dx2 - 18.0).abs() < 0.5, "expected ~18 pt on frame 2, got {dx2:.2}");

    // Case 2: Mouse press held 200 ms (with a drawn frame for the press) then released.
    let mut rt = slide_runtime(t0);
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    clock.presented(&mut rt, t0);
    let x0 = box_x(&rt);
    let (bx, by) = rt.find("track").expect("track visible");

    let t_down = t0 + Duration::from_secs(2);
    rt.pointer_move(bx, by);
    rt.pointer_down(bx, by);
    let _ = commit_event(&mut rt, &mut clock, t_down, false, false);
    let t_down_raf = t_down + Duration::from_millis(4);
    clock.advance(&mut rt, t_down_raf, false);
    clock.presented(&mut rt, t_down_raf);
    assert!(!rt.animating);

    let t_up = t_down_raf + Duration::from_millis(200);
    rt.pointer_up(bx, by);
    assert!(commit_event(&mut rt, &mut clock, t_up, false, false));
    assert!(rt.state, "mouse release activated the button");
    assert!(rt.animating);
    assert_eq!(clock.last(), t_up, "clock held at release commit time");

    let t_up_raf = t_up + Duration::from_millis(4);
    let (_, dt) = clock.advance(&mut rt, t_up_raf, false);
    clock.presented(&mut rt, t_up_raf);
    assert!((dt - 0.004).abs() < 1e-6, "expected 4 ms step after 200 ms hold, got {dt:.6}s");
    let dx = box_x(&rt) - x0;
    assert!((dx - 4.0).abs() < 0.5, "expected ~4 pt on frame 1 after 200 ms hold, got {dx:.2}");
}

#[test]
fn commit_web_event_frame_preserves_clock_when_already_animating_or_staying_idle() {
    let t0 = crate::time::now();
    let mut rt = slide_runtime(t0);
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    clock.presented(&mut rt, t0);

    // Staying idle: clock is untouched and `now` is not even consulted.
    let mut now_calls = 0u32;
    let animating = commit_web_event_frame(
        &mut clock,
        &mut rt,
        false,
        |rt| {
            rt.frame(0.0);
            let now_animating = rt.animating;
            (now_animating, rt.core())
        },
        || {
            now_calls += 1;
            t0 + Duration::from_secs(5)
        },
    );
    assert!(!animating);
    assert_eq!(now_calls, 0, "idle commit that starts no motion must not query now or hold clock");
    assert_eq!(clock.last(), t0);

    // Compositor starting animation from rest holds the clock even when `rt.animating` stays false.
    let t_comp = t0 + Duration::from_secs(2);
    assert!(commit_event(&mut rt, &mut clock, t_comp, false, true));
    assert_eq!(clock.last(), t_comp, "compositor animation starting from rest must hold clock");

    // Mid-frame event while a compositor is already animating leaves the clock untouched.
    let t_comp_mid = t_comp + Duration::from_millis(4);
    assert!(commit_event(&mut rt, &mut clock, t_comp_mid, true, true));
    assert_eq!(clock.last(), t_comp, "already-animating compositor must keep real elapsed time");

    // Start a runtime animation at t1, then commit an unrelated DOM event 4 ms later.
    let t1 = t_comp + Duration::from_millis(16);
    rt.update(|right, _| *right = true);
    let (anim, _) = clock.advance(&mut rt, t1, false);
    clock.presented(&mut rt, t1);
    assert!(anim && rt.animating);

    let mid = t1 + Duration::from_millis(4);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    assert!(commit_event(&mut rt, &mut clock, mid, false, false));
    assert_eq!(clock.last(), t1, "already-running runtime motion must not lose elapsed time");

    let t2 = t1 + Duration::from_millis(16);
    let (_, dt) = clock.advance(&mut rt, t2, false);
    assert!((dt - 0.016).abs() < 1e-6, "running motion must advance full 16 ms gap, got {dt:.6}s");
}

#[derive(Clone, Copy, Default)]
struct MultiBars {
    bg: bool,
    a: f32,
    b: f32,
}

fn multi_bar_runtime(start: crate::time::Instant) -> Runtime<MultiBars> {
    // Each bar moves at 1 pt/ms when given a 300 pt / 0.3 s (or 3000 pt / 3.0 s) linear tween.
    let view = |s: &MultiBars, _: &mut Cx<MultiBars>| -> El {
        let bar = |key: &'static str, target: f32, secs: f32| {
            el().key(key)
                .size(20.0, 20.0)
                .fill(Color::srgb(0x2266cc))
                .offset(target, 0.0)
                .offset_motion(Curve::tween(secs, Easing::LINEAR))
        };
        col()
            .child(bar("bg", if s.bg { 3000.0 } else { 0.0 }, 3.0))
            .child(bar("a", s.a, 0.3))
            .child(bar("b", s.b, 0.3))
    };
    let mut rt = Runtime::new(MultiBars::default(), view, (4000.0, 120.0), Env::default());
    rt.set_system_reduced_motion(false);
    rt.wall_start = Some(start);
    rt
}

fn bar_x(rt: &Runtime<MultiBars>, key: &str) -> f32 {
    rt.find(key).expect("bar visible").0
}

#[test]
fn commit_web_event_frame_delays_new_motion_while_other_motion_runs() {
    let t0 = crate::time::now();
    let mut rt = multi_bar_runtime(t0);
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    clock.presented(&mut rt, t0);

    // Start the background bar and draw one 16 ms frame.
    rt.update(|s, _| s.bg = true);
    assert!(commit_event(&mut rt, &mut clock, t0, false, false));
    let t1 = t0 + Duration::from_millis(16);
    clock.advance(&mut rt, t1, false);
    clock.presented(&mut rt, t1);
    assert!(rt.animating);
    let (bg1, a1) = (bar_x(&rt, "bg"), bar_x(&rt, "a"));

    // Late frame: an event starts `a` 100 ms after `t1`, 2 ms before the next rAF.
    let t_ev = t1 + Duration::from_millis(100);
    rt.update(|s, _| s.a = 300.0);
    assert!(commit_event(&mut rt, &mut clock, t_ev, false, false));
    assert_eq!(clock.last(), t1, "running motion keeps the previous frame timestamp");
    assert!(clock.has_event_starts());

    let t2 = t_ev + Duration::from_millis(2);
    let (anim, dt) = clock.advance(&mut rt, t2, false);
    clock.presented(&mut rt, t2);
    assert!(anim && !clock.has_event_starts());
    assert!((dt - 0.102).abs() < 1e-6);
    let (d_bg, d_a) = (bar_x(&rt, "bg") - bg1, bar_x(&rt, "a") - a1);
    assert!((d_bg - 102.0).abs() < 0.5, "running bar should move ~102 pt, got {d_bg:.2}");
    assert!((d_a - 2.0).abs() < 0.5, "new bar started 2 ms ago should move ~2 pt, got {d_a:.2}");

    // Subsequent 16 ms frame advances both bars normally.
    let t3 = t2 + Duration::from_millis(16);
    clock.advance(&mut rt, t3, false);
    clock.presented(&mut rt, t3);
    let (d_bg3, d_a3) = (bar_x(&rt, "bg") - bg1, bar_x(&rt, "a") - a1);
    assert!((d_bg3 - 118.0).abs() < 0.5, "running bar should reach ~118 pt, got {d_bg3:.2}");
    assert!((d_a3 - 18.0).abs() < 0.5, "new bar should reach ~18 pt, got {d_a3:.2}");
}

#[test]
fn commit_web_event_frame_handles_max_gap_post_event_hitch_and_retarget() {
    let t0 = crate::time::now();

    // Case 1: gap exceeds MAX_GAP (250 ms); new bar must still move ~2 ms, not stall in the future.
    let mut rt = multi_bar_runtime(t0);
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    clock.presented(&mut rt, t0);
    rt.update(|s, _| s.bg = true);
    commit_event(&mut rt, &mut clock, t0, false, false);
    let t1 = t0 + Duration::from_millis(16);
    clock.advance(&mut rt, t1, false);
    clock.presented(&mut rt, t1);
    let (bg1, a1) = (bar_x(&rt, "bg"), bar_x(&rt, "a"));

    let t_ev = t1 + Duration::from_millis(500);
    rt.update(|s, _| s.a = 300.0);
    commit_event(&mut rt, &mut clock, t_ev, false, false);
    let t2 = t_ev + Duration::from_millis(2);
    clock.advance(&mut rt, t2, false);
    clock.presented(&mut rt, t2);
    assert!((bar_x(&rt, "bg") - bg1 - 250.0).abs() < 0.5, "running bar clamps to MAX_GAP");
    let d_a = bar_x(&rt, "a") - a1;
    assert!((d_a - 2.0).abs() < 0.5, "new bar after >MAX_GAP stall should move ~2 pt, got {d_a:.2}");

    // Case 2: two events before one late rAF: `a` starts early (capped at RESUME_STEP after a
    // post-event hitch), and `b` is started then retargeted (delayed once using the later commit).
    let mut rt = multi_bar_runtime(t0);
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    clock.presented(&mut rt, t0);
    rt.update(|s, _| s.bg = true);
    commit_event(&mut rt, &mut clock, t0, false, false);
    clock.advance(&mut rt, t1, false);
    clock.presented(&mut rt, t1);
    let (bg1, a1, b1) = (bar_x(&rt, "bg"), bar_x(&rt, "a"), bar_x(&rt, "b"));

    let ev1 = t1 + Duration::from_millis(2);
    rt.update(|s, _| {
        s.a = 300.0;
        s.b = 150.0;
    });
    commit_event(&mut rt, &mut clock, ev1, false, false);

    let ev2 = t1 + Duration::from_millis(100);
    rt.update(|s, _| s.b = 300.0);
    commit_event(&mut rt, &mut clock, ev2, false, false);

    // An unrelated event that starts no tracks must not query `now`.
    let mut now_calls = 0u32;
    commit_web_event_frame(
        &mut clock,
        &mut rt,
        true,
        |rt| {
            rt.frame(0.0);
            let anim = rt.animating;
            (anim, rt.core())
        },
        || {
            now_calls += 1;
            ev2 + Duration::from_millis(1)
        },
    );
    assert_eq!(now_calls, 0, "unrelated event while animating must not query now");

    let t2 = ev2 + Duration::from_millis(2);
    clock.advance(&mut rt, t2, false);
    clock.presented(&mut rt, t2);
    let resume_ms = (crate::frame::clock::RESUME_STEP * 1000.0) as f32;
    assert!((bar_x(&rt, "bg") - bg1 - 102.0).abs() < 0.5);
    let d_a = bar_x(&rt, "a") - a1;
    assert!((d_a - resume_ms).abs() < 0.5, "early event should cap at RESUME_STEP, got {d_a:.2}");
    let d_b = bar_x(&rt, "b") - b1;
    assert!((d_b - 2.0).abs() < 0.5, "retargeted bar must not be double-delayed, got {d_b:.2}");

    // Case 3: compositor-only animation keeps its clock while new runtime motion skips the gap,
    // and a late presentation overrun delays the newly started track on the following frame.
    let mut rt = multi_bar_runtime(t0);
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    clock.presented(&mut rt, t0);
    let a0 = bar_x(&rt, "a");
    let t_ev = t0 + Duration::from_millis(80);
    rt.update(|s, _| s.a = 300.0);
    assert!(commit_event(&mut rt, &mut clock, t_ev, true, true));
    assert_eq!(clock.last(), t0);
    let t_raf = t_ev + Duration::from_millis(3);
    let (_, dt) = clock.advance(&mut rt, t_raf, true);
    assert!((dt - 0.083).abs() < 1e-6);
    assert!((bar_x(&rt, "a") - a0 - 3.0).abs() < 0.5);
    // Present finishes 40 ms late; next frame 56 ms after `t_raf` advances `a` only ~16 ms more.
    clock.presented(&mut rt, t_raf + Duration::from_millis(40));
    clock.advance(&mut rt, t_raf + Duration::from_millis(56), false);
    let d_after = bar_x(&rt, "a") - a0;
    assert!((d_after - 19.0).abs() < 0.5, "overrun should hold new track, got {d_after:.2}");
}

#[test]
fn reconcile_web_page_scroll_clears_band_cache_and_marks_covered_dirty() {
    // Normal scroll inside the current band: keeps cached band and skips redraw.
    let mut band = Some(1275.0);
    assert_eq!(
        reconcile_web_page_scroll(&mut band, false, false, false),
        WebPageScrollAction { request_redraw: false, mark_covered_dirty: false }
    );
    assert_eq!(band, Some(1275.0));

    // Normal scroll to a new band while visible: requests redraw without discarding band cache
    // (sync_band compares against the new page_offset()).
    assert_eq!(
        reconcile_web_page_scroll(&mut band, true, false, false),
        WebPageScrollAction { request_redraw: true, mark_covered_dirty: false }
    );
    assert_eq!(band, Some(1275.0));

    // #13492: canvas landed offscreen -> Occluded(true), then scroll arrives with canvas_moved=true.
    // Must clear cached_band so sync_band always rewrites transform on reveal, and mark covered
    // dirty instead of firing a suppressed occluded rAF.
    assert_eq!(
        reconcile_web_page_scroll(&mut band, true, true, true),
        WebPageScrollAction { request_redraw: false, mark_covered_dirty: true }
    );
    assert_eq!(band, None);

    // Preemptive visible jump where keepPageCanvasInView temporarily moved transform, even if
    // page_offset() did not change (band_moved=false): must clear cached_band and request redraw
    // so sync_band restores the exact band transform.
    band = Some(0.0);
    assert_eq!(
        reconcile_web_page_scroll(&mut band, false, true, false),
        WebPageScrollAction { request_redraw: true, mark_covered_dirty: false }
    );
    assert_eq!(band, None);

    // Covered scroll where canvas moved even if page_offset() matched: still marks covered dirty.
    band = Some(0.0);
    assert_eq!(
        reconcile_web_page_scroll(&mut band, false, true, true),
        WebPageScrollAction { request_redraw: false, mark_covered_dirty: true }
    );
    assert_eq!(band, None);
}
