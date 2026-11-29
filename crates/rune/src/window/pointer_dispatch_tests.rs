use std::time::Duration;

use super::{PointerDispatch, step_immediate_pointer_core};
use crate::frame::clock::{FrameClock, RESUME_STEP};
use crate::runtime::Runtime;
use crate::{El, Env, Key, KeyEvent, Mods, Phase, PointerButton, TextEdit, TextStyle, TouchPhase, col, el, text_input};

fn step_rt<S: 'static>(
    policy: PointerDispatch,
    rt: &mut Runtime<S>,
    clock: &mut FrameClock,
    now: crate::time::Instant,
    compositing: bool,
) -> bool {
    let (core, mut app) = rt.split_mut();
    step_immediate_pointer_core(policy, core, &mut app, clock, now, compositing)
}

#[test]
fn pointer_dispatch_defaults_to_batched() {
    assert_eq!(PointerDispatch::default(), PointerDispatch::Batched);
    assert!(!PointerDispatch::Batched.is_immediate());
    assert!(PointerDispatch::Immediate.is_immediate());
}

#[test]
fn parse_env_accepts_documented_values_and_rejects_unknown() {
    for raw in ["immediate", "IMMEDIATE", " 1 ", "true", "TRUE", "yes", "on", "On"] {
        assert_eq!(PointerDispatch::parse_env(raw), Some(PointerDispatch::Immediate), "raw={raw:?}");
    }
    for raw in ["batched", "BATCHED", " 0 ", "false", "FALSE", "no", "off", "Off"] {
        assert_eq!(PointerDispatch::parse_env(raw), Some(PointerDispatch::Batched), "raw={raw:?}");
    }
    for raw in ["", "   ", "2", "auto", "sync", "bogus"] {
        assert_eq!(PointerDispatch::parse_env(raw), None, "raw={raw:?}");
    }
}

#[test]
fn resolve_env_override_and_kill_switch() {
    for configured in [PointerDispatch::Batched, PointerDispatch::Immediate] {
        assert_eq!(configured.resolve(None), configured);
        assert_eq!(configured.resolve(Some("")), configured);
        assert_eq!(configured.resolve(Some("unknown")), configured);
        for raw in ["immediate", "1", "true", "yes", "on"] {
            assert_eq!(configured.resolve(Some(raw)), PointerDispatch::Immediate);
        }
        // Kill switch disables even an app built with PointerDispatch::Immediate.
        for raw in ["batched", "0", "false", "no", "off"] {
            assert_eq!(configured.resolve(Some(raw)), PointerDispatch::Batched);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "invoked by effective_reads_process_env_override_without_mutating_parent"]
fn effective_env_child() {
    let expected = match crate::env::var("RUNE_TEST_PTR_DISPATCH_CASE").as_deref() {
        Some("unset") | Some("bogus") => (PointerDispatch::Batched, PointerDispatch::Immediate),
        Some("immediate") | Some("one") | Some("on") | Some("true") | Some("yes") => {
            (PointerDispatch::Immediate, PointerDispatch::Immediate)
        }
        Some("batched") | Some("zero") | Some("off") | Some("false") | Some("no") => {
            (PointerDispatch::Batched, PointerDispatch::Batched)
        }
        other => panic!("unexpected test case: {other:?}"),
    };
    assert_eq!(PointerDispatch::Batched.effective(), expected.0);
    assert_eq!(PointerDispatch::Immediate.effective(), expected.1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn effective_reads_process_env_override_without_mutating_parent() {
    let exe = std::env::current_exe().expect("test binary path");
    for (case, env_value) in [
        ("unset", None),
        ("immediate", Some("immediate")),
        ("one", Some("1")),
        ("on", Some("on")),
        ("true", Some("TRUE")),
        ("yes", Some("yes")),
        ("batched", Some("batched")),
        ("zero", Some("0")),
        ("off", Some("off")),
        ("false", Some("false")),
        ("no", Some("NO")),
        ("bogus", Some("bogus")),
    ] {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("--exact")
            .arg("window::pointer_dispatch::tests::effective_env_child")
            .arg("--ignored")
            .arg("--nocapture")
            .env("RUNE_TEST_PTR_DISPATCH_CASE", case);
        match env_value {
            Some(v) => { cmd.env(PointerDispatch::ENV_VAR, v); }
            None => { cmd.env_remove(PointerDispatch::ENV_VAR); }
        }
        let output = cmd.output().expect("spawn pointer_dispatch env child");
        assert!(
            output.status.success(),
            "case={case} env={env_value:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

#[test]
fn batched_policy_leaves_queued_press_and_release_for_next_frame() {
    #[derive(Default)]
    struct S {
        down_clicks: usize,
        up_clicks: usize,
    }
    let view = |_: &S, _: &mut crate::Cx<S>| -> El {
        col().size(200.0, 120.0).children([
            el().key("down-btn")
                .size(100.0, 50.0)
                .press_on_down()
                .on_press(|s: &mut S| s.down_clicks += 1),
            el().key("up-btn")
                .size(100.0, 50.0)
                .on_press(|s: &mut S| s.up_clicks += 1),
        ])
    };
    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::default());
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);

    // Press on press_on_down button stays queued under Batched.
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    assert!(rt.has_input_waiting());
    assert!(!step_rt(PointerDispatch::Batched, &mut rt, &mut clock, t0 + Duration::from_millis(2), false));
    assert_eq!(rt.state.down_clicks, 0, "Batched policy must not drain press_on_down before draw");
    rt.pointer_up(20.0, 20.0);

    // Normal release click also stays queued under Batched.
    rt.pointer_move(20.0, 75.0);
    rt.pointer_down(20.0, 75.0);
    rt.pointer_up(20.0, 75.0);
    assert!(!step_rt(PointerDispatch::Batched, &mut rt, &mut clock, t0 + Duration::from_millis(4), false));
    assert_eq!(rt.state.up_clicks, 0, "Batched policy must not drain release click before draw");
    assert!(rt.has_input_waiting());

    // Both land on the next paced frame.
    clock.advance(&mut rt, t0 + Duration::from_millis(16), false);
    assert_eq!(rt.state.down_clicks, 1);
    assert_eq!(rt.state.up_clicks, 1);
    assert!(!rt.has_input_waiting());
}

#[test]
fn immediate_policy_drains_press_on_down_and_release_without_double_delivery() {
    #[derive(Default)]
    struct S {
        log: Vec<&'static str>,
    }
    let view = |_: &S, _: &mut crate::Cx<S>| -> El {
        col()
            .size(200.0, 120.0)
            .on_any_press(|s: &mut S, _, _, _| s.log.push("any"))
            .children([
                el().key("down-btn")
                    .size(100.0, 50.0)
                    .press_on_down()
                    .on_press(|s: &mut S| s.log.push("down-press")),
                el().key("up-btn")
                    .size(100.0, 50.0)
                    .on_press(|s: &mut S| s.log.push("up-press")),
            ])
    };
    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::default());
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);

    // 1. press_on_down fires on receipt of mouse-down, never again on up or next frame.
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(2), false));
    assert_eq!(rt.state.log, vec!["any", "down-press"]);
    assert!(!rt.has_input_waiting());
    assert!(rt.pressing(), "capture remains held until mouse-up");

    rt.pointer_up(20.0, 20.0);
    let _ = step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(4), false);
    assert!(!rt.pressing());
    assert_eq!(rt.state.log, vec!["any", "down-press"]);

    clock.advance(&mut rt, t0 + Duration::from_millis(16), false);
    assert_eq!(rt.state.log, vec!["any", "down-press"], "next paced frame must not redeliver");

    // 2. Normal button: on_any_press runs on down, on_press runs immediately on up.
    rt.pointer_move(20.0, 75.0);
    rt.pointer_down(20.0, 75.0);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(18), false));
    assert_eq!(rt.state.log, vec!["any", "down-press", "any"]);
    assert!(rt.pressing(), "button stays pressed across immediate step on down");

    rt.pointer_up(20.0, 75.0);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(20), false));
    assert_eq!(rt.state.log, vec!["any", "down-press", "any", "up-press"]);
    assert!(!rt.has_input_waiting());

    clock.advance(&mut rt, t0 + Duration::from_millis(32), false);
    assert_eq!(rt.state.log, vec!["any", "down-press", "any", "up-press"]);
}

#[test]
fn immediate_policy_preserves_double_click_semantics() {
    #[derive(Default)]
    struct S {
        presses: usize,
        doubles: usize,
    }
    let view = |_: &S, _: &mut crate::Cx<S>| -> El {
        el().key("row")
            .size(140.0, 40.0)
            .on_press(|s: &mut S| s.presses += 1)
            .on_double_press(|s: &mut S| s.doubles += 1)
    };
    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::default());
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);

    rt.pointer_move(30.0, 20.0);
    // First click.
    rt.pointer_down(30.0, 20.0);
    let _ = step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(2), false);
    rt.pointer_up(30.0, 20.0);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(4), false));
    assert_eq!((rt.state.presses, rt.state.doubles), (1, 0));

    // Second click within double-click interval (still before next draw).
    rt.pointer_down(30.0, 20.0);
    let _ = step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(6), false);
    rt.pointer_up(30.0, 20.0);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(8), false));
    assert_eq!((rt.state.presses, rt.state.doubles), (2, 1));
    assert!(!rt.has_input_waiting());

    clock.advance(&mut rt, t0 + Duration::from_millis(16), false);
    assert_eq!((rt.state.presses, rt.state.doubles), (2, 1));
}

#[test]
fn immediate_policy_drains_secondary_middle_and_extra_buttons() {
    #[derive(Default)]
    struct S {
        secondary: usize,
        middle: usize,
        back: usize,
    }
    let view = |_: &S, _: &mut crate::Cx<S>| -> El {
        el().key("target")
            .size(160.0, 80.0)
            .pointer_buttons([PointerButton::Back])
            .on_press_tx(|s: &mut S, tx| {
                if tx.button() == PointerButton::Back {
                    s.back += 1;
                }
            })
            .on_secondary_press(|s: &mut S, _, _| s.secondary += 1)
            .on_middle_press(|s: &mut S, _| s.middle += 1)
    };
    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::default());
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);

    rt.pointer_move(40.0, 30.0);
    // Secondary press + release (fires on press on macOS/Linux, on release on Windows).
    rt.secondary_down(40.0, 30.0);
    let _ = step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(2), false);
    rt.secondary_up(40.0, 30.0);
    let _ = step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(4), false);
    assert_eq!(rt.state.secondary, 1);

    // Middle press + release.
    rt.button_down(40.0, 30.0, PointerButton::Middle);
    let _ = step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(6), false);
    rt.button_up(40.0, 30.0, PointerButton::Middle);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(8), false));
    assert_eq!(rt.state.middle, 1);

    // Extra button (Back).
    rt.button_down(40.0, 30.0, PointerButton::Back);
    let _ = step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(10), false);
    rt.button_up(40.0, 30.0, PointerButton::Back);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(12), false));
    assert_eq!(rt.state.back, 1);
    assert!(!rt.has_input_waiting());

    clock.advance(&mut rt, t0 + Duration::from_millis(16), false);
    assert_eq!((rt.state.secondary, rt.state.middle, rt.state.back), (1, 1, 1));
}

#[test]
fn immediate_policy_preserves_focus_capture_and_drag_semantics() {
    #[derive(Default)]
    struct S {
        phases: Vec<(Phase, f32, f32)>,
        focused: bool,
    }
    let view = |_: &S, _: &mut crate::Cx<S>| -> El {
        col().size(240.0, 140.0).children([
            el().key("slider")
                .size(180.0, 50.0)
                .focusable(true)
                .on_focus_change(|s: &mut S, f, _| s.focused = f)
                .on_drag(|s: &mut S, d, _| {
                    if d.phase == Phase::Down {
                        d.data = 42.0;
                    }
                    s.phases.push((d.phase, d.dx, d.data));
                }),
            el().key("plain").size(180.0, 50.0),
        ])
    };
    let mut rt = Runtime::new(S::default(), view, (240.0, 140.0), Env::default());
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);

    // Down drains FocusControl + Drag(Down) immediately.
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(2), false));
    assert!(rt.state.focused);
    assert_eq!(rt.state.phases, vec![(Phase::Down, 0.0, 42.0)]);
    assert!(rt.pressing());

    // Continuous CursorMoved stays queued until the next paced frame (or release).
    rt.pointer_move(60.0, 20.0);
    assert_eq!(rt.state.phases.len(), 1, "pointer_move alone is not immediately drained");
    clock.advance(&mut rt, t0 + Duration::from_millis(16), false);
    assert_eq!(rt.state.phases, vec![(Phase::Down, 0.0, 42.0), (Phase::Move, 40.0, 42.0)]);

    // Final move + release drains Move then Up in FIFO order with drag data intact.
    rt.pointer_move(90.0, 20.0);
    rt.pointer_up(90.0, 20.0);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(20), false));
    assert_eq!(
        rt.state.phases,
        vec![(Phase::Down, 0.0, 42.0), (Phase::Move, 40.0, 42.0), (Phase::Move, 70.0, 42.0), (Phase::Up, 70.0, 42.0)],
    );
    assert!(!rt.pressing());

    // Clicking plain content blurs immediately on mouse-down.
    rt.pointer_move(20.0, 80.0);
    rt.pointer_down(20.0, 80.0);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(22), false));
    assert!(!rt.state.focused);
}

#[test]
fn immediate_policy_uses_latest_cursor_position_and_preserves_fifo_order() {
    #[derive(Default)]
    struct S {
        events: Vec<&'static str>,
    }
    let view = |_: &S, _: &mut crate::Cx<S>| -> El {
        col().size(200.0, 120.0).children([
            el().key("a")
                .size(100.0, 50.0)
                .on_hover_change(|s: &mut S, inside, _| if inside { s.events.push("hover-a"); })
                .on_press(|s: &mut S| s.events.push("press-a")),
            el().key("b")
                .size(100.0, 50.0)
                .on_hover_change(|s: &mut S, inside, _| if inside { s.events.push("hover-b"); })
                .on_press(|s: &mut S| s.events.push("press-b")),
        ])
    };
    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::default());
    rt.on_key = Some(|s, ev, _| {
        if ev.key == Key::Enter {
            s.events.push("key");
            return true;
        }
        false
    });
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);

    // Batched key + cursor move to B + click on B drain in exact chronological FIFO order.
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.pointer_move(25.0, 75.0);
    rt.pointer_down(25.0, 75.0);
    rt.pointer_up(25.0, 75.0);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(3), false));
    assert_eq!(rt.state.events, vec!["key", "hover-b", "press-b"]);
    assert!(!rt.has_input_waiting());

    clock.advance(&mut rt, t0 + Duration::from_millis(16), false);
    assert_eq!(rt.state.events, vec!["key", "hover-b", "press-b"]);
}

#[test]
fn immediate_policy_drains_touch_tap_edges() {
    let mut rt = Runtime::new(
        0usize,
        |_, _| el().key("btn").size(120.0, 60.0).on_press(|n: &mut usize| *n += 1),
        (200.0, 120.0),
        Env::default(),
    );
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);

    rt.touch(1, TouchPhase::Started, 30.0, 20.0, 0.01);
    let _ = step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(10), false);
    assert_eq!(rt.state, 0, "touch tap fires on Ended, not Started");

    rt.touch(1, TouchPhase::Ended, 30.0, 20.0, 0.02);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(20), false));
    assert_eq!(rt.state, 1, "touch tap Ended drains immediately before next draw");
    assert!(!rt.has_input_waiting());

    clock.advance(&mut rt, t0 + Duration::from_millis(32), false);
    assert_eq!(rt.state, 1);
}

#[test]
fn immediate_dispatch_holds_frame_clock_when_idle_starts_animation() {
    let view = |open: &bool, _: &mut crate::Cx<bool>| -> El {
        col().children([
            el().key("box")
                .size(if *open { 200.0 } else { 40.0 }, 40.0)
                .press_on_down()
                .on_press(|open: &mut bool| *open = true),
        ])
    };
    let mut rt = Runtime::new(false, view, (300.0, 100.0), Env::default());
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    clock.presented(&mut rt, t0);
    assert!(!rt.animating);

    let click_at = t0 + Duration::from_secs(5);
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, click_at, false));
    assert!(rt.state);
    assert!(rt.animating);
    assert_eq!(clock.last(), click_at);

    let draw_at = click_at + Duration::from_millis(8);
    let (_, dt) = clock.advance(&mut rt, draw_at, false);
    assert!((dt - 0.008).abs() < 1e-6, "expected ~8 ms step, got {dt:.6}s");
    assert!(dt <= RESUME_STEP + 1e-6);
}

#[test]
fn immediate_dispatch_preserves_frame_clock_when_already_animating() {
    let view = |open: &bool, _: &mut crate::Cx<bool>| -> El {
        col().children([
            el().key("box")
                .size(if *open { 200.0 } else { 40.0 }, 40.0)
                .press_on_down()
                .on_press(|open: &mut bool| *open = !*open),
        ])
    };
    let mut rt = Runtime::new(false, view, (300.0, 100.0), Env::default());
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    clock.presented(&mut rt, t0);

    let t1 = t0 + Duration::from_millis(16);
    rt.update(|open, _| *open = true);
    let (animating, _) = clock.advance(&mut rt, t1, false);
    clock.presented(&mut rt, t1);
    assert!(animating && rt.animating);

    let mid = t1 + Duration::from_millis(4);
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, mid, false));
    assert_eq!(clock.last(), t1, "already-running motion must not lose elapsed time");

    let t2 = t1 + Duration::from_millis(16);
    let (_, dt) = clock.advance(&mut rt, t2, false);
    assert!((dt - 0.016).abs() < 1e-6, "expected full 16 ms step, got {dt:.6}s");
}

#[test]
fn immediate_dispatch_surfaces_clipboard_shell_urgent_and_ime_focus_before_draw() {
    let view = |edit: &TextEdit, _: &mut crate::Cx<TextEdit>| -> El {
        col().size(300.0, 120.0).children([
            el().key("btn")
                .size(120.0, 40.0)
                .on_press_tx(|_: &mut TextEdit, tx| {
                    tx.copy("copied-from-click");
                    tx.set_title("Clicked Title");
                    tx.request_urgent_frame();
                    tx.focus("editor", false);
                }),
            text_input(edit, TextStyle::new(14.0, 400.0))
                .key("editor")
                .size(240.0, 40.0)
                .on_edit(|s: &mut TextEdit| s),
        ])
    };
    let mut rt = Runtime::new(TextEdit::new("hello"), view, (300.0, 120.0), Env::default());
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    assert!(rt.ime_area.is_none());

    let memory = crate::clipboard::memory();
    let mut clipboard = crate::clipboard::Client::default();
    clipboard.use_memory(&memory);

    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    assert!(step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(1), false));
    clipboard.flush_core(rt.core_mut());
    assert_eq!(memory.text().as_deref().map(String::as_str), Some("copied-from-click"));
    assert_eq!(rt.core_mut().host.window_title.take_change(), Some("Clicked Title"));
    assert!(rt.core_mut().take_urgent_frame());
    assert!(rt.ime_area.is_some(), "Tx::focus during immediate pointer step updates IME cursor area before draw");
}

#[test]
fn immediate_dispatch_noop_when_nothing_queued() {
    let mut rt = Runtime::new(0usize, |_, _| el().size(100.0, 100.0), (100.0, 100.0), Env::default());
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    let commits_before = rt.stats.commits;

    assert!(!step_rt(PointerDispatch::Immediate, &mut rt, &mut clock, t0 + Duration::from_millis(5), false));
    assert_eq!(rt.stats.commits, commits_before);
}
