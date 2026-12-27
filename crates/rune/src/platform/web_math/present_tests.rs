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
        was_animating,
        || {
            rt.frame(0.0);
            rt.animating || compositing_after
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
        false,
        || {
            rt.frame(0.0);
            rt.animating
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
