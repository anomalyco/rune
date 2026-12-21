use std::cell::Cell;

use rune::{Color, Cx, Direction, El, Env, Runtime, Tx, col};

use super::stack::{ToastEffect, ToastEvent, ToastStack, ToastTimer};
use super::{Toast, ToastRegion};
use crate::{Kit, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

#[track_caller]
fn assert_paced_running<S: 'static>(rt: &Runtime<S>, continuous: bool, context: &str) {
    assert!(!continuous, "{context}: paced countdown must not request continuous frames");
    let expected = 1.0 / f64::from(rune_motion::AnimRate::DEFAULT_ICON_FPS);
    let wait = rt.wake_deadline().expect(context) - rt.clock();
    assert!((wait - expected).abs() < 1e-6, "{context}: expected ~{expected} s wake, got {wait} s");
}

#[track_caller]
fn step_paced_running<S: 'static>(rt: &mut Runtime<S>, dt: f64, context: &str) {
    let continuous = rt.frame(dt);
    assert_paced_running(rt, continuous, context);
}

#[test]
fn countdown_fraction_clamps_and_handles_forever_and_non_finite() {
    assert_eq!(Toast::countdown_fraction(ToastTimer::Forever, 5.0, 0.0), None);
    assert_eq!(Toast::countdown_fraction(ToastTimer::Running { due: 5.0 }, 5.0, 0.0), Some(1.0));
    assert_eq!(Toast::countdown_fraction(ToastTimer::Running { due: 5.0 }, 5.0, 2.5), Some(0.5));
    assert_eq!(Toast::countdown_fraction(ToastTimer::Running { due: 5.0 }, 5.0, 5.0), Some(0.0));
    assert_eq!(Toast::countdown_fraction(ToastTimer::Running { due: 5.0 }, 5.0, 9.0), Some(0.0));
    assert_eq!(Toast::countdown_fraction(ToastTimer::Running { due: 12.0 }, 5.0, 0.0), Some(1.0));

    assert_eq!(Toast::countdown_fraction(ToastTimer::Paused { left: 3.0 }, 6.0, 99.0), Some(0.5));
    assert_eq!(Toast::countdown_fraction(ToastTimer::Paused { left: -1.0 }, 5.0, 0.0), Some(0.0));
    assert_eq!(Toast::countdown_fraction(ToastTimer::Paused { left: 10.0 }, 5.0, 0.0), Some(1.0));

    // Zero, negative, or non-finite inputs stay safely clamped to 0.0.
    assert_eq!(Toast::countdown_fraction(ToastTimer::Running { due: 5.0 }, 0.0, 1.0), Some(0.0));
    assert_eq!(Toast::countdown_fraction(ToastTimer::Running { due: 5.0 }, -3.0, 1.0), Some(0.0));
    assert_eq!(Toast::countdown_fraction(ToastTimer::Running { due: 5.0 }, f64::NAN, 1.0), Some(0.0));
    assert_eq!(Toast::countdown_fraction(ToastTimer::Running { due: 5.0 }, 5.0, f64::NAN), Some(0.0));
    assert_eq!(Toast::countdown_fraction(ToastTimer::Running { due: f64::INFINITY }, 5.0, 0.0), Some(0.0));
    assert_eq!(Toast::countdown_fraction(ToastTimer::Paused { left: f64::NAN }, 5.0, 0.0), Some(0.0));
}

#[test]
fn toast_progress_default_off_clamps_and_stays_a11y_hidden_and_click_through() {
    const BAR_COLOR: Color = Color { r: 0.2, g: 0.7, b: 0.9, a: 1.0 };

    struct App {
        progress: Option<f32>,
        height: f32,
        closed: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut t = Toast::new("job", "Uploading")
            .width(300.0)
            .description("Working…")
            .on_close(|a: &mut App| a.closed += 1)
            .progress_color(BAR_COLOR)
            .progress_height(s.height);
        if let Some(p) = s.progress {
            t = t.progress(p);
        }
        root(col(), [ToastRegion::new().toast(t.build(&k)).build(&k)])
    }

    let mut rt = Runtime::new(
        App { progress: None, height: 3.0, closed: 0 },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Default off: no progress elements emitted.
    assert!(find_el(&rt, "progress").is_none());
    assert!(find_el(&rt, "progress-fill").is_none());
    assert!(find_el(&rt, "progress-clip").is_none());
    let base_h = find_el(&rt, "job").expect("toast").target[3];

    // Fractional progress renders pinned bottom strip without changing card height.
    rt.update(|s, _| s.progress = Some(0.4));
    settle(&mut rt);
    let card = find_el(&rt, "job").expect("toast").target;
    let track = find_el(&rt, "progress").expect("track");
    let fill = find_el(&rt, "progress-fill").expect("fill");
    assert!((card[3] - base_h).abs() < 0.5, "bottom progress bar must not grow toast height");
    assert!((track.target[2] - 300.0).abs() < 0.5);
    assert!((track.target[3] - 3.0).abs() < 0.5);
    assert!(((track.target[1] + track.target[3]) - (card[1] + card[3])).abs() < 0.5);
    assert!((fill.target[2] - 120.0).abs() < 0.5);
    assert_eq!(fill.fill, BAR_COLOR);

    // Clamping: < 0, NaN, -inf -> 0.0; > 1, +inf -> 1.0.
    for (input, expected_w) in [
        (-0.5, 0.0),
        (f32::NAN, 0.0),
        (f32::NEG_INFINITY, 0.0),
        (1.8, 300.0),
        (f32::INFINITY, 300.0),
    ] {
        rt.update(|s, _| s.progress = Some(input));
        settle(&mut rt);
        let w = find_el(&rt, "progress-fill").expect("fill").target[2];
        assert!((w - expected_w).abs() < 0.5, "input={input}: expected width {expected_w}, got {w}");
    }

    // Height clamps negative to 0 and ignores non-finite.
    rt.update(|s, _| s.height = 5.0);
    settle(&mut rt);
    assert!((find_el(&rt, "progress").expect("track").target[3] - 5.0).abs() < 0.5);
    rt.update(|s, _| s.height = -4.0);
    settle(&mut rt);
    assert!((find_el(&rt, "progress").expect("track").target[3] - 0.0).abs() < 0.5);
    rt.update(|s, _| s.height = f32::NAN);
    settle(&mut rt);
    assert!((find_el(&rt, "progress").expect("track").target[3] - 3.0).abs() < 0.5);

    // Decorative countdown stays hidden from the accessibility tree.
    let a11y = rt.accessibility_json().to_string();
    assert!(!a11y.contains("progress-fill"));
    assert!(!a11y.contains("progress-clip"));

    // Pinned clip overlay does not block clicking the toast's close button.
    rt.click("close");
    settle(&mut rt);
    assert_eq!(rt.state.closed, 1);
}

#[test]
fn toast_countdown_pauses_on_hover_resumes_on_leave_and_resets_on_reshow() {
    const TOTAL: f64 = 4.0;

    struct App {
        stack: ToastStack<&'static str>,
        now: f64,
        closed: Vec<u64>,
    }

    fn apply(s: &mut App, ev: ToastEvent<&'static str>, tx: &mut Tx) {
        for eff in s.stack.step(ev) {
            match eff {
                ToastEffect::Closed(id) => s.closed.push(id),
                ToastEffect::WakeAt(due) => tx.wake_at(due),
                ToastEffect::Pulse(_) => {}
            }
        }
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut region = ToastRegion::new();
        for entry in s.stack.entries() {
            let t = Toast::new(entry.key.clone(), entry.options)
                .width(200.0)
                .countdown(entry.timer, TOTAL, s.now)
                .on_hover_change(|a: &mut App, over, tx| {
                    let ev = if over {
                        ToastEvent::PointerOver { now: a.now }
                    } else {
                        ToastEvent::PointerLeft { now: a.now }
                    };
                    apply(a, ev, tx);
                })
                .build(&k);
            region = region.toast(t);
        }
        root(col(), [region.build(&k)])
    }

    let mut stack = ToastStack::default();
    let initial_fx: Vec<_> = stack
        .step(ToastEvent::Shown { key: "saved".into(), options: "Saved", secs: Some(TOTAL), now: 0.0 })
        .into_iter()
        .collect();
    assert_eq!(initial_fx, vec![ToastEffect::WakeAt(4.0)]);

    let mut rt = Runtime::new(
        App { stack, now: 0.0, closed: Vec::new() },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // At t=0.0 -> 100% (200 pt).
    assert!((find_el(&rt, "progress-fill").expect("fill").target[2] - 200.0).abs() < 0.5);

    // At t=1.0 -> 75% (150 pt).
    rt.update(|s, _| s.now = 1.0);
    settle(&mut rt);
    assert!((find_el(&rt, "progress-fill").expect("fill").target[2] - 150.0).abs() < 0.5);

    // Hover the toast at t=1.0 -> pauses countdown at 3.0s left (75%).
    let card = find_el(&rt, "saved").expect("saved").target;
    rt.pointer_move(card[0] + 10.0, card[1] + 10.0);
    settle(&mut rt);
    assert_eq!(rt.state.stack.front().expect("front").timer, ToastTimer::Paused { left: 3.0 });

    // Clock advances to t=10.0 while hovered -> width stays frozen at 150 pt, toast stays open.
    rt.update(|s, tx| {
        s.now = 10.0;
        apply(s, ToastEvent::Tick { now: 10.0 }, tx);
    });
    settle(&mut rt);
    assert!(rt.state.closed.is_empty());
    assert!((find_el(&rt, "progress-fill").expect("fill").target[2] - 150.0).abs() < 0.5);

    // Pointer leaves at t=10.0 -> resumes with 3.0s remaining (due at 13.0).
    rt.pointer_move(5.0, 5.0);
    settle(&mut rt);
    assert_eq!(rt.state.stack.front().expect("front").timer, ToastTimer::Running { due: 13.0 });

    // Advance to t=12.0 -> 1.0s remaining = 25% (50 pt).
    rt.update(|s, _| s.now = 12.0);
    settle(&mut rt);
    assert!((find_el(&rt, "progress-fill").expect("fill").target[2] - 50.0).abs() < 0.5);

    // Re-showing the same key resets the countdown back to 100% (200 pt).
    rt.update(|s, tx| {
        apply(
            s,
            ToastEvent::Shown { key: "saved".into(), options: "Saved again", secs: Some(TOTAL), now: 12.0 },
            tx,
        );
    });
    settle(&mut rt);
    assert!((find_el(&rt, "progress-fill").expect("fill").target[2] - 200.0).abs() < 0.5);

    // Persistent toast (`ToastTimer::Forever`) omits the countdown bar.
    rt.update(|s, tx| {
        apply(
            s,
            ToastEvent::Shown { key: "saved".into(), options: "Pinned", secs: None, now: 12.0 },
            tx,
        );
    });
    settle(&mut rt);
    assert!(find_el(&rt, "progress").is_none());
}

#[test]
fn toast_countdown_animates_linearly_with_zero_view_rebuilds_between_mount_and_dismiss() {
    const TOTAL: f64 = 4.0;
    const DT: f64 = 1.0 / 64.0;

    struct App {
        stack: ToastStack<&'static str>,
        toast_clock: f64,
        views: Cell<usize>,
        closed: Vec<u64>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        let k = Kit::neutral(true);
        let mut region = ToastRegion::new();
        for entry in s.stack.entries() {
            let t = Toast::new(entry.key.clone(), entry.options)
                .width(200.0)
                .countdown(entry.timer, TOTAL, s.toast_clock)
                .build(&k);
            region = region.toast(t);
        }
        root(col(), [region.build(&k)])
    }

    let mut stack = ToastStack::default();
    let initial_fx: Vec<_> = stack
        .step(ToastEvent::Shown { key: "saved".into(), options: "Saved", secs: Some(TOTAL), now: 0.0 })
        .into_iter()
        .collect();
    assert_eq!(initial_fx, vec![ToastEffect::WakeAt(TOTAL)]);

    let mut rt = Runtime::new(
        App { stack, toast_clock: 0.0, views: Cell::new(0), closed: Vec::new() },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );

    // Mount frame (build #1): full 200 pt visible width, animating on render clock.
    step_paced_running(&mut rt, 0.0, "running countdown must arm 30 Hz timer wake");
    assert_eq!(rt.state.views.get(), 1, "mount takes exactly 1 view() build");
    let track = find_el(&rt, "progress").expect("track");
    let fill0 = find_el(&rt, "progress-fill").expect("fill at t=0");
    assert!((fill0.visible[0] - track.rect[0]).abs() < 0.5);
    assert!((fill0.visible[2] - 200.0).abs() < 0.5);

    // Advance 2.0 s (128 exact 1/64 s frames) with zero view() rebuilds -> ~50% (100 pt).
    for _ in 0..128 {
        step_paced_running(&mut rt, DT, "countdown remains paced through t=2.0 s");
    }
    assert_eq!(rt.state.views.get(), 1, "zero view() rebuilds while countdown runs to midpoint");
    let fill_mid = find_el(&rt, "progress-fill").expect("fill at t=2");
    assert!((fill_mid.visible[0] - track.rect[0]).abs() < 0.5, "stays anchored to left/start edge");
    assert!(
        (fill_mid.visible[2] - 100.0).abs() < 1.0,
        "expected ~100 pt visible width at t=2.0 s, got {:?}",
        fill_mid.visible
    );

    // Advance remaining 2.0 s (128 frames -> exact t=4.0 s) with zero view() rebuilds -> 0 pt and idle.
    for step in 0..128 {
        if step < 127 {
            step_paced_running(&mut rt, DT, "countdown stays paced before t=4.0 s");
        } else {
            assert!(!rt.frame(DT) && rt.wake_deadline().is_none(), "countdown finishes and goes idle at t=4.0 s");
        }
    }
    assert_eq!(rt.state.views.get(), 1, "zero view() rebuilds across entire 4 s countdown");
    assert!(!rt.animating());
    assert_eq!(rt.wake_deadline(), None);
    let fill_end = find_el(&rt, "progress-fill").expect("fill at t=4");
    assert!(fill_end.visible[2] < 0.5, "expected 0 pt visible width at t=4.0 s, got {:?}", fill_end.visible);

    // Dismiss at t=4.0 s (build #2): only 2 view() builds total for mount + dismiss.
    rt.update(|s, tx| {
        let now = tx.clock();
        s.toast_clock = now;
        for eff in s.stack.step(ToastEvent::Tick { now }) {
            if let ToastEffect::Closed(id) = eff {
                s.closed.push(id);
            }
        }
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 2, "expected exactly 2 view() builds total (mount + dismiss)");
    assert_eq!(rt.state.closed, vec![1]);
}

#[test]
fn toast_countdown_unrelated_view_rebuild_does_not_restart_bar() {
    const TOTAL: f64 = 4.0;
    const DT: f64 = 1.0 / 64.0;

    struct App {
        timer: ToastTimer,
        counter: usize,
        views: Cell<usize>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        let k = Kit::neutral(true);
        let t = Toast::new("saved", format!("Saved ({})", s.counter))
            .width(200.0)
            .countdown(s.timer, TOTAL, 0.0)
            .build(&k);
        root(col(), [ToastRegion::new().toast(t).build(&k)])
    }

    let mut rt = Runtime::new(
        App { timer: ToastTimer::Running { due: TOTAL }, counter: 0, views: Cell::new(0) },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    step_paced_running(&mut rt, 0.0, "mount paced countdown");

    // Advance 1.5 s (96 frames): 62.5% = 125 pt remaining.
    for _ in 0..96 {
        step_paced_running(&mut rt, DT, "countdown paced before unrelated commit");
    }
    let before = find_el(&rt, "progress-fill").expect("fill before unrelated commit").visible[2];
    assert!((before - 125.0).abs() < 1.0, "expected ~125 pt at t=1.5 s, got {before}");

    // Unrelated view rebuild with unchanged timer + now must not restart the countdown.
    rt.update(|s, _| s.counter += 1);
    step_paced_running(&mut rt, 0.0, "countdown stays paced after unrelated commit");
    assert_eq!(rt.state.views.get(), 2);
    let after = find_el(&rt, "progress-fill").expect("fill after unrelated commit").visible[2];
    assert!((after - 125.0).abs() < 1.0, "unrelated view rebuild restarted countdown: {after}");

    // Remaining 2.5 s (160 frames) reaches 0.0 and settles cleanly.
    for _ in 0..160 {
        rt.frame(DT);
    }
    assert!(!rt.animating() && rt.wake_deadline().is_none());
    assert!(find_el(&rt, "progress-fill").expect("fill at t=4").visible[2] < 0.5);
}

#[test]
fn toast_countdown_hover_pause_freezes_immediately_and_resume_continues_without_snap() {
    const TOTAL: f64 = 4.0;
    const DT: f64 = 1.0 / 64.0;

    struct App {
        stack: ToastStack<&'static str>,
        toast_clock: f64,
        views: Cell<usize>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        let k = Kit::neutral(true);
        let mut region = ToastRegion::new();
        for entry in s.stack.entries() {
            let t = Toast::new(entry.key.clone(), entry.options)
                .width(200.0)
                .countdown(entry.timer, TOTAL, s.toast_clock)
                .on_hover_change(|a: &mut App, over, tx| {
                    let now = tx.clock();
                    a.toast_clock = now;
                    let ev = if over {
                        ToastEvent::PointerOver { now }
                    } else {
                        ToastEvent::PointerLeft { now }
                    };
                    let _ = a.stack.step(ev);
                })
                .build(&k);
            region = region.toast(t);
        }
        root(col(), [region.build(&k)])
    }

    let mut stack = ToastStack::default();
    let _ = stack.step(ToastEvent::Shown {
        key: "saved".into(),
        options: "Saved",
        secs: Some(TOTAL),
        now: 0.0,
    });

    let mut rt = Runtime::new(
        App { stack, toast_clock: 0.0, views: Cell::new(0) },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    step_paced_running(&mut rt, 0.0, "mount hover countdown");
    assert_eq!(rt.state.views.get(), 1);

    // Run 1.0 s (64 frames, 0 extra view() calls): 75% (150 pt) remaining.
    for _ in 0..64 {
        step_paced_running(&mut rt, DT, "hover countdown paced before pause");
    }
    assert_eq!(rt.state.views.get(), 1);
    let fill_1s = find_el(&rt, "progress-fill").expect("fill at 1s");
    assert!((fill_1s.visible[2] - 150.0).abs() < 1.0, "got {:?}", fill_1s.visible);

    // Hover at t=1.0 s -> pauses cleanly at exact 150 pt with no cooling spring or animation.
    let card = find_el(&rt, "saved").expect("saved").rect;
    rt.pointer_move(card[0] + 10.0, card[1] + 10.0);
    assert!(!rt.frame(0.0) && rt.wake_deadline().is_none(), "paused countdown bar must stop animating immediately");
    assert_eq!(rt.state.views.get(), 2);
    assert_eq!(rt.state.stack.front().expect("front").timer, ToastTimer::Paused { left: 3.0 });
    let fill_paused = find_el(&rt, "progress-fill").expect("paused fill");
    assert!((fill_paused.visible[2] - 150.0).abs() < 0.5, "paused visible width: {:?}", fill_paused.visible);
    assert!((fill_paused.rect[2] - 150.0).abs() < 0.5, "paused rect width: {:?}", fill_paused.rect);

    // Advance 5.0 s while hovered: zero view() rebuilds, bar stays frozen at 150 pt.
    for _ in 0..5 {
        assert!(!rt.frame(1.0) && rt.wake_deadline().is_none(), "hovered countdown stays idle");
    }
    assert_eq!(rt.state.views.get(), 2);
    let fill_still = find_el(&rt, "progress-fill").expect("still paused fill");
    assert!((fill_still.visible[2] - 150.0).abs() < 0.5);

    // Pointer leaves at t=6.0 s -> resumes with 3.0 s remaining (due at 9.0) from 150 pt (not 200 pt!).
    rt.pointer_move(5.0, 5.0);
    step_paced_running(&mut rt, 0.0, "resumed countdown starts animating again");
    assert_eq!(rt.state.views.get(), 3);
    assert_eq!(rt.state.stack.front().expect("front").timer, ToastTimer::Running { due: 9.0 });
    let fill_resumed = find_el(&rt, "progress-fill").expect("resumed fill");
    assert!(
        (fill_resumed.visible[2] - 150.0).abs() < 0.5,
        "resuming must start from paused 150 pt, not snap back to 200 pt: {:?}",
        fill_resumed.visible
    );

    // Advance 1.5 s (96 frames, 0 extra view() calls) -> halfway through 3.0 s remaining = 75 pt.
    for _ in 0..96 {
        step_paced_running(&mut rt, DT, "resumed countdown stays paced");
    }
    assert_eq!(rt.state.views.get(), 3);
    let fill_half = find_el(&rt, "progress-fill").expect("half remaining fill");
    assert!((fill_half.visible[2] - 75.0).abs() < 1.0, "got {:?}", fill_half.visible);

    // Advance final 1.5 s (96 frames, 0 extra view() calls) -> 0 pt and idle.
    for step in 0..96 {
        if step < 95 {
            step_paced_running(&mut rt, DT, "resumed countdown stays paced before end");
        } else {
            assert!(!rt.frame(DT) && rt.wake_deadline().is_none());
        }
    }
    assert_eq!(rt.state.views.get(), 3);
    assert!(find_el(&rt, "progress-fill").expect("finished fill").visible[2] < 0.5);
}

#[test]
fn toast_countdown_reshow_with_new_deadline_restarts_from_full_width() {
    const TOTAL: f64 = 4.0;
    const DT: f64 = 1.0 / 64.0;

    struct App {
        timer: ToastTimer,
        now: f64,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let t = Toast::new("saved", "Saved")
            .width(200.0)
            .countdown(s.timer, TOTAL, s.now)
            .build(&k);
        root(col(), [ToastRegion::new().toast(t).build(&k)])
    }

    let mut rt = Runtime::new(
        App { timer: ToastTimer::Running { due: 4.0 }, now: 0.0 },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    step_paced_running(&mut rt, 0.0, "mount reshow countdown");
    for _ in 0..128 {
        step_paced_running(&mut rt, DT, "reshow countdown paced before reset");
    }
    assert!((find_el(&rt, "progress-fill").expect("mid").visible[2] - 100.0).abs() < 1.0);

    // Re-showing the same toast key at t=2.0 with a new deadline due=6.0 (same 4.0 s remaining)
    // must restart the countdown bar cleanly at 200 pt.
    rt.update(|s, _| {
        s.now = 2.0;
        s.timer = ToastTimer::Running { due: 6.0 };
    });
    step_paced_running(&mut rt, 0.0, "reshow countdown paced at reset");
    let reset = find_el(&rt, "progress-fill").expect("reset fill").visible[2];
    assert!((reset - 200.0).abs() < 0.5, "re-show must restart at 200 pt, got {reset}");

    for _ in 0..128 {
        step_paced_running(&mut rt, DT, "reshow countdown paced after reset");
    }
    let mid2 = find_el(&rt, "progress-fill").expect("second mid").visible[2];
    assert!((mid2 - 100.0).abs() < 1.0, "expected ~100 pt 2 s after re-show, got {mid2}");
}

#[test]
fn toast_countdown_rtl_shrinks_toward_start_edge() {
    const TOTAL: f64 = 4.0;
    const DT: f64 = 1.0 / 64.0;

    struct App {
        timer: ToastTimer,
        views: Cell<usize>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        let k = Kit::neutral(true);
        let t = Toast::new("rtl-saved", "Saved")
            .width(200.0)
            .countdown(s.timer, TOTAL, 0.0)
            .build(&k);
        root(col(), [ToastRegion::new().toast(t).build(&k)]).dir(Direction::Rtl)
    }

    let mut rt = Runtime::new(
        App { timer: ToastTimer::Running { due: TOTAL }, views: Cell::new(0) },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    step_paced_running(&mut rt, 0.0, "mount rtl countdown");
    let track = find_el(&rt, "progress").expect("rtl track").rect;
    let right_edge = track[0] + track[2];

    let fill0 = find_el(&rt, "progress-fill").expect("rtl fill t=0").visible;
    assert!((fill0[2] - 200.0).abs() < 0.5);
    assert!(((fill0[0] + fill0[2]) - right_edge).abs() < 0.5);

    // At t=2.0 s (0 extra view() builds): 100 pt visible, flush against the right/start edge.
    for _ in 0..128 {
        step_paced_running(&mut rt, DT, "rtl countdown paced");
    }
    assert_eq!(rt.state.views.get(), 1);
    let fill_mid = find_el(&rt, "progress-fill").expect("rtl fill t=2").visible;
    assert!((fill_mid[2] - 100.0).abs() < 1.0, "RTL midpoint width: {fill_mid:?}");
    assert!(
        ((fill_mid[0] + fill_mid[2]) - right_edge).abs() < 0.5,
        "RTL countdown must shrink toward right/start edge {right_edge}: {fill_mid:?}"
    );
    assert!(
        (fill_mid[0] - (track[0] + 100.0)).abs() < 1.0,
        "RTL left edge of remaining bar should sit at track_x + 100: {fill_mid:?}"
    );

    // At t=4.0 s: 0 pt visible and idle.
    for _ in 0..128 {
        rt.frame(DT);
    }
    assert!(!rt.animating() && rt.wake_deadline().is_none());
    assert!(find_el(&rt, "progress-fill").expect("rtl fill t=4").visible[2] < 0.5);
}

#[test]
fn toast_countdown_reduced_motion_and_edge_cases_stay_quiet_and_finite() {
    struct App {
        timer: ToastTimer,
        total: f64,
        now: f64,
        reduced: bool,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        cx.reduced_motion(s.reduced);
        let k = Kit::neutral(true);
        let t = Toast::new("edge", "Notice")
            .width(200.0)
            .countdown(s.timer, s.total, s.now)
            .build(&k);
        root(col(), [ToastRegion::new().toast(t).build(&k)])
    }

    // 1. Reduced motion: running countdown lands quietly without animating frames; paused stays visible.
    let mut reduced = Runtime::new(
        App { timer: ToastTimer::Running { due: 4.0 }, total: 4.0, now: 0.0, reduced: true },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    assert!(!reduced.frame(0.0), "reduced motion must not animate running countdown");
    assert_eq!(reduced.wake_deadline(), None);
    let rm_fill = find_el(&reduced, "progress-fill").expect("rm fill");
    assert!(rm_fill.visible.iter().all(|v| v.is_finite()));
    assert!(rm_fill.visible[2] < 0.5);

    reduced.update(|s, _| s.timer = ToastTimer::Paused { left: 2.0 });
    assert!(!reduced.frame(0.0));
    assert!((find_el(&reduced, "progress-fill").expect("rm paused").visible[2] - 100.0).abs() < 0.5);

    // 2. Expired, zero/negative total, and non-finite inputs render safely at 0 width with no motion.
    for (timer, total, now) in [
        (ToastTimer::Running { due: 4.0 }, 4.0, 4.0),
        (ToastTimer::Running { due: 4.0 }, 4.0, 9.0),
        (ToastTimer::Running { due: 4.0 }, 0.0, 1.0),
        (ToastTimer::Running { due: 4.0 }, -2.0, 1.0),
        (ToastTimer::Running { due: 4.0 }, f64::NAN, 1.0),
        (ToastTimer::Running { due: 4.0 }, 4.0, f64::NAN),
        (ToastTimer::Running { due: f64::INFINITY }, 4.0, 0.0),
        (ToastTimer::Running { due: f64::NEG_INFINITY }, 4.0, 0.0),
        (ToastTimer::Paused { left: f64::NAN }, 4.0, 0.0),
    ] {
        let mut rt = Runtime::new(
            App { timer, total, now, reduced: false },
            view,
            (600.0, 400.0),
            Env::new(true, 1.0),
        );
        assert!(!rt.frame(0.0), "edge case ({timer:?}, {total}, {now}) must not animate");
        let fill = find_el(&rt, "progress-fill").expect("edge fill");
        assert!(fill.visible.iter().all(|v| v.is_finite()));
        assert!(fill.visible[2] < 0.5, "expected 0 width for ({timer:?}, {total}, {now}), got {:?}", fill.visible);
    }

    // 3. Remaining > total_secs holds full width until due - total_secs, then drains linearly to 0.
    let mut delayed = Runtime::new(
        App { timer: ToastTimer::Running { due: 6.0 }, total: 4.0, now: 0.0, reduced: false },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    delayed.frame(0.0);
    assert!((find_el(&delayed, "progress-fill").expect("delayed t=0").visible[2] - 200.0).abs() < 0.5);
    delayed.frame(1.5);
    assert!((find_el(&delayed, "progress-fill").expect("delayed t=1.5").visible[2] - 200.0).abs() < 0.5);
    delayed.frame(2.5); // t = 4.0 -> 2.0 s into the 4.0 s drain -> 50% (100 pt).
    assert!((find_el(&delayed, "progress-fill").expect("delayed t=4.0").visible[2] - 100.0).abs() < 1.0);
    assert!(!delayed.frame(2.0), "delayed countdown finishes at t=6.0 s");
    assert!(find_el(&delayed, "progress-fill").expect("delayed t=6.0").visible[2] < 0.5);
}

#[test]
fn toast_countdown_same_deadline_rebuilds_with_advancing_now_do_not_double_advance() {
    const TOTAL: f64 = 4.0;
    const DT: f64 = 1.0 / 64.0;

    struct App {
        timer: ToastTimer,
        now: f64,
        counter: usize,
        views: Cell<usize>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        let k = Kit::neutral(true);
        let trigger = rune::el().key("rebuild").size(40.0, 24.0).on_press(|a: &mut App, tx: &mut Tx| {
            a.now = tx.clock();
            a.counter += 1;
        });
        let t = Toast::new("saved", format!("Saved ({})", s.counter))
            .width(200.0)
            .countdown(s.timer, TOTAL, s.now)
            .build(&k);
        root(col().child(trigger), [ToastRegion::new().toast(t).build(&k)])
    }

    let mut rt = Runtime::new(
        App { timer: ToastTimer::Running { due: TOTAL }, now: 0.0, counter: 0, views: Cell::new(0) },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    step_paced_running(&mut rt, 0.0, "mount same-deadline countdown");
    assert!((find_el(&rt, "progress-fill").expect("t=0").visible[2] - 200.0).abs() < 0.5);
    let btn = find_el(&rt, "rebuild").expect("rebuild button").rect;
    let (bx, by) = (btn[0] + btn[2] * 0.5, btn[1] + btn[3] * 0.5);

    // Run 1.0 s with zero rebuilds -> 75% (150 pt).
    for _ in 0..64 {
        step_paced_running(&mut rt, DT, "same-deadline countdown paced before rebuild");
    }
    assert_eq!(rt.state.views.get(), 1);
    assert!((find_el(&rt, "progress-fill").expect("t=1").visible[2] - 150.0).abs() < 0.5);

    // Trigger a same-deadline view rebuild from an in-frame handler (`now = tx.clock()`) during
    // a nonzero 0.5 s frame. The bar must land at exact 62.5% (125 pt), NOT 50% (100 pt).
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    step_paced_running(&mut rt, 0.5, "same-deadline countdown paced after 0.5 s rebuild");
    assert_eq!(rt.state.views.get(), 2);
    assert!((rt.state.now - 1.5).abs() < 1e-9);
    let w_1_5 = find_el(&rt, "progress-fill").expect("t=1.5").visible[2];
    assert!(
        (w_1_5 - 125.0).abs() < 0.5,
        "same-deadline rebuild with advancing now must not double-advance (expected ~125 pt at t=1.5, got {w_1_5})"
    );

    // Advance 0.5 s more with zero rebuilds -> exact 50% (100 pt) at t=2.0 s.
    step_paced_running(&mut rt, 0.5, "same-deadline countdown paced at t=2.0 s");
    assert_eq!(rt.state.views.get(), 2);
    let w_2_0 = find_el(&rt, "progress-fill").expect("t=2.0").visible[2];
    assert!((w_2_0 - 100.0).abs() < 0.5, "expected ~100 pt at t=2.0 s, got {w_2_0}");

    // Rebuild via in-frame `now = tx.clock()` on every nonzero-dt frame for 1.0 s (16 frames of 1/16 s).
    // Even legacy per-frame rebuilds stay exact without running at 2x speed.
    for step in 0..16 {
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        step_paced_running(&mut rt, 1.0 / 16.0, "per-frame rebuild countdown paced");
        let expected = ((TOTAL - rt.clock()) / TOTAL) as f32 * 200.0;
        let got = find_el(&rt, "progress-fill").expect("per-frame rebuild").visible[2];
        assert!(
            (got - expected).abs() < 0.5,
            "step {step} at clock={}: expected {expected} pt, got {got} pt",
            rt.clock()
        );
    }

    // Stop rebuilding and finish the final 1.0 s on the render clock with zero extra rebuilds.
    let views_at_3 = rt.state.views.get();
    for step in 0..64 {
        if step < 63 {
            step_paced_running(&mut rt, DT, "same-deadline countdown paced before t=4.0 s");
        } else {
            assert!(!rt.frame(DT) && rt.wake_deadline().is_none(), "countdown must finish at exact t=4.0 s");
        }
    }
    assert_eq!(rt.state.views.get(), views_at_3);
    assert!(find_el(&rt, "progress-fill").expect("t=4.0").visible[2] < 0.5);
}

#[test]
fn toast_countdown_catches_up_after_one_second_stall_without_drifting_from_dismissal() {
    const TOTAL: f64 = 4.0;
    const DT: f64 = 1.0 / 64.0;

    struct App {
        stack: ToastStack<&'static str>,
        toast_clock: f64,
        views: Cell<usize>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        let k = Kit::neutral(true);
        let mut region = ToastRegion::new();
        for entry in s.stack.entries() {
            let t = Toast::new(entry.key.clone(), entry.options)
                .width(200.0)
                .countdown(entry.timer, TOTAL, s.toast_clock)
                .on_hover_change(|a: &mut App, over, tx| {
                    let now = tx.clock();
                    a.toast_clock = now;
                    let ev = if over {
                        ToastEvent::PointerOver { now }
                    } else {
                        ToastEvent::PointerLeft { now }
                    };
                    let _ = a.stack.step(ev);
                })
                .build(&k);
            region = region.toast(t);
        }
        root(col(), [region.build(&k)])
    }

    let make_rt = || {
        let mut stack = ToastStack::default();
        let _ = stack.step(ToastEvent::Shown {
            key: "saved".into(),
            options: "Saved",
            secs: Some(TOTAL),
            now: 0.0,
        });
        Runtime::new(
            App { stack, toast_clock: 0.0, views: Cell::new(0) },
            view,
            (600.0, 400.0),
            Env::new(true, 1.0),
        )
    };

    // 1. After a 1.0 s host stall (animation dt capped at 250 ms while clock advances 1.0 s),
    // the countdown catches up to 50% (100 pt) with zero view rebuilds and finishes at clock=4.0 s.
    let mut rt = make_rt();
    step_paced_running(&mut rt, 0.0, "mount stall countdown");
    for _ in 0..64 {
        step_paced_running(&mut rt, DT, "stall countdown paced before gap");
    }
    assert!((rt.clock() - 1.0).abs() < 1e-9);
    assert!((find_el(&rt, "progress-fill").expect("pre-stall").visible[2] - 150.0).abs() < 0.5);

    let continuous = rt.frame_after_gap(1.0);
    assert_paced_running(&rt, continuous, "still has 2.0 s remaining after 1.0 s stall");
    assert_eq!(rt.state.views.get(), 1, "stall catch-up requires zero view() rebuilds");
    assert!((rt.clock() - 2.0).abs() < 1e-9);
    let post_stall = find_el(&rt, "progress-fill").expect("post-stall").visible[2];
    assert!(
        (post_stall - 100.0).abs() < 1.0,
        "1.0 s stall must catch countdown bar up to ~100 pt (50%), got {post_stall}"
    );

    // Remaining 2.0 s finishes cleanly at clock == 4.0 s (locked to dismissal deadline).
    for step in 0..128 {
        if step < 127 {
            step_paced_running(&mut rt, DT, "stall countdown paced before clock=4.0");
        } else {
            assert!(!rt.frame(DT) && rt.wake_deadline().is_none(), "finishes right at clock=4.0");
        }
    }
    assert_eq!(rt.state.views.get(), 1);
    assert!((rt.clock() - 4.0).abs() < 1e-9);
    assert!(find_el(&rt, "progress-fill").expect("post-stall end").visible[2] < 0.5);

    // 2. Hovering right after a 1.0 s stall freezes at the exact caught-up width (no jump).
    let mut hover_rt = make_rt();
    step_paced_running(&mut hover_rt, 0.0, "mount hover stall countdown");
    for _ in 0..64 {
        step_paced_running(&mut hover_rt, DT, "hover stall countdown paced before gap");
    }
    let continuous = hover_rt.frame_after_gap(1.0);
    assert_paced_running(&hover_rt, continuous, "hover stall countdown paced after gap");
    let before_hover = find_el(&hover_rt, "progress-fill").expect("before hover").visible[2];
    let card = find_el(&hover_rt, "saved").expect("card").rect;
    hover_rt.pointer_move(card[0] + 10.0, card[1] + 10.0);
    assert!(!hover_rt.frame(0.0) && hover_rt.wake_deadline().is_none());
    let after_hover = find_el(&hover_rt, "progress-fill").expect("after hover").visible[2];
    assert!(
        (after_hover - before_hover).abs() < 0.5 && (after_hover - 100.0).abs() < 0.5,
        "hover after 1.0 s stall must not jump: before={before_hover}, after={after_hover}"
    );
}

#[test]
fn toast_custom_omits_title_row_and_preserves_surface_and_hooks() {
    fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if v["key"] == key {
            return Some(v);
        }
        v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
    }

    struct App {
        closable: bool,
        role: &'static str,
        hovered: Vec<bool>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let body = col().w_full().h(40.0).key("custom-body").child(rune::text("Update ready"));
        let mut toast = Toast::custom("upd", body)
            .role(s.role)
            .on_hover_change(|a: &mut App, over, _| a.hovered.push(over));
        if s.closable {
            toast = toast.closable();
        }
        root(col(), [ToastRegion::new().toast(toast.build(&k)).build(&k)])
    }

    let mut rt = Runtime::new(
        App { closable: false, role: "status", hovered: Vec::new() },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    assert!(find_el(&rt, "top").is_none());
    assert!(find_el(&rt, "title").is_none());
    assert!(find_el(&rt, "content").is_none());
    let card = find_el(&rt, "upd").expect("card").target;
    let body = find_el(&rt, "custom-body").expect("body").target;
    assert!((card[2] - 320.0).abs() < 0.5, "default width 320 pt, got {}", card[2]);
    assert!((card[3] - 64.0).abs() < 0.5, "no title row: expected 64 pt, got {}", card[3]);
    assert!((body[0] - (card[0] + 12.0)).abs() < 0.5);
    assert!((body[1] - (card[1] + 12.0)).abs() < 0.5);
    assert!((body[2] - 296.0).abs() < 0.5);

    let tree = rt.accessibility_json();
    let upd = find_a11y(&tree, "upd").expect("toast a11y");
    assert_eq!(upd["role"], "status");
    assert!(upd["states"].as_array().is_some_and(|s| s.iter().any(|v| v == "live-polite")));

    rt.pointer_move(card[0] + 10.0, card[1] + 10.0);
    settle(&mut rt);
    assert_eq!(rt.state.hovered, vec![true]);

    // Adding a close button places it beside `body` without an empty title row above it.
    rt.update(|s, _| {
        s.closable = true;
        s.role = "alert";
    });
    settle(&mut rt);
    assert!(find_el(&rt, "title").is_none());
    assert!(find_el(&rt, "content").is_none());
    let card2 = find_el(&rt, "upd").expect("card").target;
    let body2 = find_el(&rt, "custom-body").expect("body").target;
    let close = find_el(&rt, "close").expect("close").target;
    assert!((body2[1] - (card2[1] + 12.0)).abs() < 0.5);
    assert!(body2[0] + body2[2] <= close[0] + 0.5);
    let tree2 = rt.accessibility_json();
    let upd2 = find_a11y(&tree2, "upd").expect("alert a11y");
    assert_eq!(upd2["role"], "alert");
    assert!(upd2["states"].as_array().is_some_and(|s| s.iter().any(|v| v == "live-assertive")));
}

#[test]
fn toast_action_row_indents_only_when_icon_is_present() {
    struct App {
        custom: bool,
        icon: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut toast = if s.custom {
            Toast::custom("t", col().w_full().h(20.0).key("body"))
        } else {
            Toast::new("t", "Saved")
        };
        if s.icon {
            toast = toast.icon(&k, k.glyph.check);
        }
        toast = toast.action(&k, "Undo", true, |_: &mut App, _: &mut Tx| {});
        root(col(), [ToastRegion::new().toast(toast.build(&k)).build(&k)])
    }

    for (custom, icon) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut rt = Runtime::new(App { custom, icon }, view, (600.0, 400.0), Env::new(true, 1.0));
        settle(&mut rt);
        let card = find_el(&rt, "t").expect("card").target;
        let btn = rt
            .elements()
            .into_iter()
            .find(|e| e.role == "button")
            .expect("action button")
            .target;
        let expected_x = card[0] + 12.0 + if icon { 28.0 } else { 0.0 };
        assert!(
            (btn[0] - expected_x).abs() < 0.5,
            "custom={custom} icon={icon}: expected action x={expected_x}, got {}",
            btn[0]
        );
    }
}
