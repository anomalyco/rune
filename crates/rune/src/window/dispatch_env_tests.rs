//! Tests the keyboard, pointer, resize-sync and CPU-first modes share: their `RUNE_*` environment
//! overrides, read in child processes, and keyboard and pointer immediate dispatch.

use std::fmt::Debug;
use std::time::Duration;

use super::cpu_first::CpuFirst;
use super::keyboard_dispatch::{KeyboardDispatch, step_immediate_core};
use super::pointer_dispatch::{PointerDispatch, step_immediate_pointer_core};
use super::resize_sync::ResizeSync;
use crate::frame::clock::{FrameClock, RESUME_STEP};
use crate::runtime::Runtime;
use crate::time::Instant;
use crate::{El, Env, Key, KeyEvent, Mods, col, el};

fn check_parse_env<T: Copy + PartialEq + Debug>(parse: fn(&str) -> Option<T>, immediate: T, batched: T) {
    for raw in ["immediate", "IMMEDIATE", " 1 ", "true", "TRUE", "yes", "on", "On"] {
        assert_eq!(parse(raw), Some(immediate), "raw={raw:?}");
    }
    for raw in ["batched", "BATCHED", " 0 ", "false", "FALSE", "no", "off", "Off"] {
        assert_eq!(parse(raw), Some(batched), "raw={raw:?}");
    }
    for raw in ["", "   ", "2", "auto", "sync", "bogus"] {
        assert_eq!(parse(raw), None, "raw={raw:?}");
    }
}

#[test]
fn parse_env_accepts_documented_values_and_rejects_unknown() {
    check_parse_env(KeyboardDispatch::parse_env, KeyboardDispatch::Immediate, KeyboardDispatch::Batched);
    check_parse_env(PointerDispatch::parse_env, PointerDispatch::Immediate, PointerDispatch::Batched);
}

fn check_resolve<T: Copy + PartialEq + Debug>(resolve: fn(T, Option<&str>) -> T, immediate: T, batched: T) {
    for configured in [batched, immediate] {
        assert_eq!(resolve(configured, None), configured);
        assert_eq!(resolve(configured, Some("")), configured);
        assert_eq!(resolve(configured, Some("unknown")), configured);
        for raw in ["immediate", "1", "true", "yes", "on"] {
            assert_eq!(resolve(configured, Some(raw)), immediate);
        }
        // Kill switch disables even an app built with Immediate.
        for raw in ["batched", "0", "false", "no", "off"] {
            assert_eq!(resolve(configured, Some(raw)), batched);
        }
    }
}

#[test]
fn resolve_env_override_and_kill_switch() {
    check_resolve(KeyboardDispatch::resolve, KeyboardDispatch::Immediate, KeyboardDispatch::Batched);
    check_resolve(PointerDispatch::resolve, PointerDispatch::Immediate, PointerDispatch::Batched);
}

/// A case label (what the child expects) and the value set for the variable (`None` removes it).
type Case = (&'static str, Option<&'static str>);

/// `RUNE_KEYBOARD_DISPATCH` and `RUNE_POINTER_DISPATCH` values.
const DISPATCH_CASES: [Case; 12] = [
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
];

/// `RUNE_RESIZE_SYNC` values.
const RESIZE_SYNC_CASES: [Case; 11] = [
    ("unset", None),
    ("one", Some("1")),
    ("on", Some("on")),
    ("true", Some("TRUE")),
    ("yes", Some("yes")),
    ("zero", Some("0")),
    ("off", Some("off")),
    ("false", Some("false")),
    ("no", Some("NO")),
    ("auto", Some("auto")),
    ("bogus", Some("bogus")),
];

/// `RUNE_CPU_FIRST` values.
const CPU_FIRST_CASES: [Case; 6] = [
    ("unset", None),
    ("zero", Some("0")),
    ("off", Some("off")),
    ("only", Some("only")),
    ("auto", Some("auto")),
    ("bogus", Some("bogus")),
];

/// One child process per row, as many as the longest case list.
const ROWS: usize = DISPATCH_CASES.len();

/// The four variables and the case each takes in child `row`. Each list starts at a different
/// offset, so no two variables share a value in the same child and a mode reading another
/// mode's variable fails.
fn env_row(row: usize) -> [(&'static str, Case); 4] {
    [
        (KeyboardDispatch::ENV_VAR, DISPATCH_CASES[row % DISPATCH_CASES.len()]),
        (PointerDispatch::ENV_VAR, DISPATCH_CASES[(row + 6) % DISPATCH_CASES.len()]),
        (ResizeSync::ENV_VAR, RESIZE_SYNC_CASES[(row + 3) % RESIZE_SYNC_CASES.len()]),
        ("RUNE_CPU_FIRST", CPU_FIRST_CASES[(row + 1) % CPU_FIRST_CASES.len()]),
    ]
}

#[test]
fn env_rows_cover_every_case_of_every_variable() {
    let lists: [&[Case]; 4] = [&DISPATCH_CASES, &DISPATCH_CASES, &RESIZE_SYNC_CASES, &CPU_FIRST_CASES];
    for (column, list) in lists.into_iter().enumerate() {
        for case in list {
            assert!((0..ROWS).any(|row| env_row(row)[column].1 == *case), "column {column} never runs {case:?}");
        }
    }
}

/// `(Batched.effective(), Immediate.effective())` for a keyboard or pointer case.
#[cfg(not(target_arch = "wasm32"))]
fn dispatch_expected<T: Copy>(case: &str, batched: T, immediate: T) -> (T, T) {
    match case {
        "unset" | "bogus" => (batched, immediate),
        "immediate" | "one" | "on" | "true" | "yes" => (immediate, immediate),
        "batched" | "zero" | "off" | "false" | "no" => (batched, batched),
        other => panic!("unexpected dispatch case: {other:?}"),
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "invoked by effective_reads_process_env_override_without_mutating_parent"]
fn effective_env_child() {
    let row = crate::env::var("RUNE_TEST_DISPATCH_ENV_ROW")
        .and_then(|raw| raw.parse::<usize>().ok())
        .expect("RUNE_TEST_DISPATCH_ENV_ROW names a row");
    let [(_, (keyboard, _)), (_, (pointer, _)), (_, (resize, _)), (_, (cpu, _))] = env_row(row);

    let expected = dispatch_expected(keyboard, KeyboardDispatch::Batched, KeyboardDispatch::Immediate);
    assert_eq!(KeyboardDispatch::Batched.effective(), expected.0, "keyboard case={keyboard}");
    assert_eq!(KeyboardDispatch::Immediate.effective(), expected.1, "keyboard case={keyboard}");

    let expected = dispatch_expected(pointer, PointerDispatch::Batched, PointerDispatch::Immediate);
    assert_eq!(PointerDispatch::Batched.effective(), expected.0, "pointer case={pointer}");
    assert_eq!(PointerDispatch::Immediate.effective(), expected.1, "pointer case={pointer}");

    let expected = match resize {
        "unset" | "bogus" => (ResizeSync::Auto, ResizeSync::On, ResizeSync::Off),
        "one" | "on" | "true" | "yes" => (ResizeSync::On, ResizeSync::On, ResizeSync::On),
        "zero" | "off" | "false" | "no" => (ResizeSync::Off, ResizeSync::Off, ResizeSync::Off),
        "auto" => (ResizeSync::Auto, ResizeSync::Auto, ResizeSync::Auto),
        other => panic!("unexpected resize_sync case: {other:?}"),
    };
    assert_eq!(ResizeSync::Auto.effective(), expected.0, "resize_sync case={resize}");
    assert_eq!(ResizeSync::On.effective(), expected.1, "resize_sync case={resize}");
    assert_eq!(ResizeSync::Off.effective(), expected.2, "resize_sync case={resize}");

    let expected = match cpu {
        "unset" => (CpuFirst::Auto, CpuFirst::Only, CpuFirst::Off),
        "zero" | "off" => (CpuFirst::Off, CpuFirst::Off, CpuFirst::Off),
        "only" => (CpuFirst::Only, CpuFirst::Only, CpuFirst::Only),
        "auto" => (CpuFirst::Auto, CpuFirst::Auto, CpuFirst::Auto),
        "bogus" => (CpuFirst::Auto, CpuFirst::Only, CpuFirst::Off),
        other => panic!("unexpected cpu_first case: {other:?}"),
    };
    assert_eq!(CpuFirst::Auto.effective(), expected.0, "cpu_first case={cpu}");
    assert_eq!(CpuFirst::Only.effective(), expected.1, "cpu_first case={cpu}");
    assert_eq!(CpuFirst::Off.effective(), expected.2, "cpu_first case={cpu}");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn effective_reads_process_env_override_without_mutating_parent() {
    let exe = std::env::current_exe().expect("test binary path");
    for row in 0..ROWS {
        let vars = env_row(row);
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("--exact")
            .arg("window::dispatch_env_tests::effective_env_child")
            .arg("--ignored")
            .arg("--nocapture")
            .env("RUNE_TEST_DISPATCH_ENV_ROW", row.to_string());
        for (var, (_, value)) in vars {
            match value {
                Some(v) => { cmd.env(var, v); }
                None => { cmd.env_remove(var); }
            }
        }
        let output = cmd.output().expect("spawn dispatch env child");
        assert!(
            output.status.success(),
            "row={row} env={vars:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

/// One immediate keyboard or pointer step, as the window's event loop takes it.
type Step = fn(&mut Runtime<bool>, &mut FrameClock, Instant) -> bool;

fn step_keyboard<S: 'static>(rt: &mut Runtime<S>, clock: &mut FrameClock, now: Instant) -> bool {
    let (core, mut app) = rt.split_mut();
    step_immediate_core(KeyboardDispatch::Immediate, core, &mut app, clock, now, false)
}

fn step_pointer<S: 'static>(rt: &mut Runtime<S>, clock: &mut FrameClock, now: Instant) -> bool {
    let (core, mut app) = rt.split_mut();
    step_immediate_pointer_core(PointerDispatch::Immediate, core, &mut app, clock, now, false)
}

/// A box that grows when open, with `on_key` as the app's key handler.
fn key_box(on_key: fn(&mut bool, &KeyEvent, &mut crate::Tx) -> bool) -> Runtime<bool> {
    let view = |open: &bool, _: &mut crate::Cx<bool>| -> El {
        col().children([el().key("box").size(if *open { 200.0 } else { 40.0 }, 40.0)])
    };
    let mut rt = Runtime::new(false, view, (300.0, 100.0), Env::default());
    rt.on_key = Some(on_key);
    rt
}

/// A box that grows when open and, pressed down, opens (`toggle == false`) or toggles.
fn press_box(toggle: bool) -> Runtime<bool> {
    let open_on_press = |open: &bool, _: &mut crate::Cx<bool>| -> El {
        col().children([
            el().key("box")
                .size(if *open { 200.0 } else { 40.0 }, 40.0)
                .press_on_down()
                .on_press(|open: &mut bool| *open = true),
        ])
    };
    let toggle_on_press = |open: &bool, _: &mut crate::Cx<bool>| -> El {
        col().children([
            el().key("box")
                .size(if *open { 200.0 } else { 40.0 }, 40.0)
                .press_on_down()
                .on_press(|open: &mut bool| *open = !*open),
        ])
    };
    let view: fn(&bool, &mut crate::Cx<bool>) -> El = if toggle { toggle_on_press } else { open_on_press };
    Runtime::new(false, view, (300.0, 100.0), Env::default())
}

fn press_down(rt: &mut Runtime<bool>) {
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
}

/// Five idle seconds after the first frame, `input` opens the box in one immediate step: the
/// clock holds at receipt so the idle gap isn't charged to the motion that step starts.
fn holds_frame_clock_when_idle_starts_animation(mut rt: Runtime<bool>, input: fn(&mut Runtime<bool>), step: Step) {
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    clock.presented(&mut rt, t0);
    assert!(!rt.animating);

    let input_at = t0 + Duration::from_secs(5);
    input(&mut rt);
    assert!(step(&mut rt, &mut clock, input_at));
    assert!(rt.state, "input handled immediately before the next frame");
    assert!(rt.animating, "view commit started the layout spring animation");
    assert_eq!(clock.last(), input_at, "clock held at input receipt so idle gap is not charged to new motion");

    // Next display-paced frame 8 ms later must step only ~8 ms, NOT MAX_GAP (250 ms).
    let draw_at = input_at + Duration::from_millis(8);
    let (_, dt) = clock.advance(&mut rt, draw_at, false);
    assert!((dt - 0.008).abs() < 1e-6, "expected ~8 ms step on next paced frame, got {dt:.6}s");
    assert!(dt <= RESUME_STEP + 1e-6, "must not charge idle gap to newly started animation");
}

#[test]
fn immediate_dispatch_holds_frame_clock_when_idle_starts_animation() {
    holds_frame_clock_when_idle_starts_animation(
        key_box(|open, ev, _| {
            if ev.key == Key::Enter {
                *open = true;
                return true;
            }
            false
        }),
        |rt| rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() }),
        step_keyboard,
    );
    holds_frame_clock_when_idle_starts_animation(press_box(false), press_down, step_pointer);
}

/// An animation runs from the frame at t1, and `input` lands 4 ms later: the step keeps the
/// clock at t1 so the running motion still gets the full 16 ms on the next frame.
fn preserves_frame_clock_when_already_animating(mut rt: Runtime<bool>, input: fn(&mut Runtime<bool>), step: Step) {
    let t0 = crate::time::now();
    let mut clock = FrameClock::new(t0);
    clock.advance(&mut rt, t0, false);
    clock.presented(&mut rt, t0);

    // Start an animation on frame 1 at t1.
    let t1 = t0 + Duration::from_millis(16);
    rt.update(|open, _| *open = true);
    let (animating, _) = clock.advance(&mut rt, t1, false);
    clock.presented(&mut rt, t1);
    assert!(animating && rt.animating);

    // Mid-frame input at t1 + 4ms while the animation is already running.
    let mid = t1 + Duration::from_millis(4);
    input(&mut rt);
    assert!(step(&mut rt, &mut clock, mid));
    assert_eq!(clock.last(), t1, "already-running motion must not lose elapsed time");

    // Next paced frame at t1 + 16ms receives the full 16ms step.
    let t2 = t1 + Duration::from_millis(16);
    let (_, dt) = clock.advance(&mut rt, t2, false);
    assert!((dt - 0.016).abs() < 1e-6, "running animation must advance full 16 ms gap, got {dt:.6}s");
}

#[test]
fn immediate_dispatch_preserves_frame_clock_when_already_animating() {
    // Escape is queued and stepped, but only Enter toggles the box.
    preserves_frame_clock_when_already_animating(
        key_box(|open, ev, _| {
            if ev.key == Key::Enter {
                *open = !*open;
                return true;
            }
            false
        }),
        |rt| rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() }),
        step_keyboard,
    );
    preserves_frame_clock_when_already_animating(press_box(true), press_down, step_pointer);
}

#[test]
fn immediate_dispatch_noop_when_nothing_queued() {
    for step in [step_keyboard::<usize>, step_pointer::<usize>] {
        let mut rt = Runtime::new(0usize, |_, _| el().size(100.0, 100.0), (100.0, 100.0), Env::default());
        let t0 = crate::time::now();
        let mut clock = FrameClock::new(t0);
        clock.advance(&mut rt, t0, false);
        let commits_before = rt.stats.commits;

        assert!(!step(&mut rt, &mut clock, t0 + Duration::from_millis(5)));
        assert_eq!(rt.stats.commits, commits_before);
    }
}
