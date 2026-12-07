use rune::{Color, Cx, El, Env, Runtime, Tx, col};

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
