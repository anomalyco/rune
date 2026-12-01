use winit::dpi::PhysicalSize;
use winit::event::{DeviceId, MouseScrollDelta, TouchPhase};

use super::*;
use crate::tooling::{Kind, Pos, load_script};

fn script(events: serde_json::Value) -> WindowScript { WindowScript::new(load_script(&events), crate::time::now()) }
fn secs(s: f64) -> Duration { Duration::from_secs_f64(s) }
fn times(due: &[Ev]) -> Vec<f64> { due.iter().map(|e| e.t).collect() }

#[test]
fn events_fire_at_their_wall_clock_time_from_the_first_frame() {
    let t0 = crate::time::now();
    let mut s = WindowScript::new(load_script(&serde_json::json!([
        {"t": 0.0, "type": "move", "x": 10, "y": 20},
        {"t": 0.5, "type": "move", "x": 30, "y": 40},
        {"t": 1.25, "type": "mark", "name": "end"},
    ])), t0);
    assert_eq!(s.next_at(), Some(t0 + NO_FRAME), "before the first frame the loop wakes only for the no-frame check");
    assert!(s.take_due(t0 + secs(5.0)).is_empty(), "nothing runs before the first frame");

    s.start(t0);
    s.start(t0 + secs(3.0));
    assert_eq!(times(&s.take_due(t0)), vec![0.0]);
    assert_eq!(s.next_at(), Some(t0 + secs(0.5)));
    assert!(s.take_due(t0 + secs(0.49)).is_empty(), "no event runs early");
    assert_eq!(times(&s.take_due(t0 + secs(0.5))), vec![0.5]);
    assert_eq!(s.take_done(), None, "the script is not done while an event waits");
    assert_eq!(times(&s.take_due(t0 + secs(2.0))), vec![1.25]);
    assert_eq!(s.next_at(), None);
    assert_eq!(s.take_done(), Some(1.25));
    assert_eq!(s.take_done(), None, "done is told once");
}

#[test]
fn an_idle_gap_asks_for_nothing_until_the_next_event() {
    // The window sleeps across the gap: no event is due, and the loop's only wake from the
    // replay is the next event's time.
    let mut s = script(serde_json::json!([
        {"t": 0.0, "type": "move", "x": 1, "y": 1},
        {"t": 6.2, "type": "move", "x": 2, "y": 2},
    ]));
    let t0 = crate::time::now();
    s.start(t0);
    assert_eq!(s.take_due(t0).len(), 1);
    for step in 1..62 {
        let now = t0 + secs(f64::from(step) * 0.1 - 0.05);
        assert!(s.take_due(now).is_empty(), "nothing is due at {now:?}");
        assert_eq!(s.next_at(), Some(t0 + secs(6.2)));
    }
    assert_eq!(s.take_due(t0 + secs(6.2)).len(), 1);
}

#[test]
fn a_stopped_replay_runs_nothing_more_and_is_never_done() {
    let mut s = script(serde_json::json!([
        {"t": 0.0, "type": "move", "key": "missing"},
        {"t": 0.1, "type": "move", "x": 1, "y": 1},
    ]));
    let t0 = crate::time::now();
    s.start(t0);
    let due = s.take_due(t0);
    assert!(matches!(due[0].pos, Pos::Key(ref k) if k == "missing"));
    s.stop();
    assert_eq!(s.next_at(), None);
    assert!(s.take_due(t0 + secs(1.0)).is_empty());
    assert_eq!(s.take_done(), None, "an error is not a done");
}

#[test]
fn a_tap_replays_as_its_move_down_and_up() {
    let mut s = script(serde_json::json!([{"t": 0.0, "type": "tap", "x": 5, "y": 6}]));
    let t0 = crate::time::now();
    s.start(t0);
    let kinds: Vec<_> = s.take_due(t0 + secs(1.0)).into_iter().map(|e| e.kind).collect();
    assert!(matches!(kinds.as_slice(), [Kind::Move, Kind::Down, Kind::Up]), "{kinds:?}");
}

#[test]
fn only_the_flag_turns_it_on_and_the_run_keeps_its_window() {
    let off = crate::tooling::Args::parse_from(vec!["--size".into(), "1280x800".into(), "--theme".into(), "light".into()]);
    assert!(off.window_script.is_none());
    assert!(crate::tooling::read_window_script(&off).is_none(), "no flag, no script");
    // The file is read and parsed with the arguments, before any window opens.
    let file = std::env::temp_dir().join(format!("rune-window-script-{}.json", std::process::id()));
    std::fs::write(&file, r#"[{"t": 0.5, "type": "move", "x": 1, "y": 2}]"#).unwrap();
    let on = crate::tooling::Args::parse_from(vec!["--window-script".into(), file.to_string_lossy().into_owned()]);
    assert_eq!(on.window_script.as_deref(), Some(file.as_path()));
    assert!(!on.headless(), "a real window replays it: it is not a headless run");
    assert_eq!(crate::tooling::read_window_script(&on).map(|events| times(&events)), Some(vec![0.5]));
    std::fs::remove_file(&file).ok();
}

#[test]
fn an_event_no_clock_can_reach_ends_the_replay_instead_of_panicking() {
    // Parsing holds a script's times to a day, so this one is built directly: a finite
    // 1e25 s is still no duration or instant, and scheduling it reports none.
    let t0 = crate::time::now();
    let events = vec![Ev { t: 1e25, kind: Kind::Move, pos: Pos::Xy(1.0, 1.0) }];
    let mut s = WindowScript::new(events, t0);
    s.start(t0);
    assert_eq!(s.next_at(), None);
    assert!(s.take_due(t0).is_empty());
    assert_eq!(s.take_done(), None, "an unreachable event never reads as done");
}

#[test]
fn a_relaunch_takes_the_real_pointer_again() {
    let os = |a: &[&str]| a.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
    let strip = |a: &[&str]| crate::tooling::without_relaunch_drops(os(a));
    let kept = os(&["--server", "http://127.0.0.1:1", "--size", "1280x800"]);
    assert_eq!(strip(&["--server", "http://127.0.0.1:1", "--window-script", "s.json", "--size", "1280x800"]), kept);
    assert_eq!(strip(&["--window-script=s.json", "--server", "http://127.0.0.1:1", "--size", "1280x800"]), kept);
    assert_eq!(strip(&["--server", "http://127.0.0.1:1", "--size", "1280x800", "--window-script"]), kept, "a flag with no value");
    assert_eq!(strip(&["--window", "main", "--window-scripts", "x"]), os(&["--window", "main", "--window-scripts", "x"]), "other flags stay");
    assert_eq!(strip(&["--harness-writes", "--dirs-root", "r", "--trace", "t.json"]), os(&["--harness-writes", "--dirs-root", "r", "--trace", "t.json"]), "isolating and trace flags stay");
    assert!(crate::tooling::RELAUNCH_DROPS.contains(&"--window-script"));
    for flag in crate::tooling::RELAUNCH_DROPS {
        assert_eq!(strip(&["--size", "1280x800", *flag, "v"]), os(&["--size", "1280x800"]), "{flag} VALUE");
        assert_eq!(strip(&[format!("{flag}=v").as_str(), "--size", "1280x800"]), os(&["--size", "1280x800"]), "{flag}=VALUE");
        assert_eq!(strip(&["--", *flag, "v"]), os(&["--"]), "{flag} after a bare --");
    }
}

#[test]
fn the_system_pointer_passes_without_a_script_and_is_dropped_with_one() {
    let left = WindowEvent::CursorLeft { device_id: DeviceId::dummy() };
    assert!(!drops(false, &left), "no script: the system's pointer reaches the app as today");
    assert!(drops(true, &left), "a script replays: the hidden desktop's instant leave cannot clear its hover");
    assert!(!drops(true, &WindowEvent::Focused(true)), "focus, keys and the rest still come from the system");
}

#[test]
fn a_window_that_never_draws_says_so_instead_of_staying_silent() {
    let t0 = crate::time::now();
    let mut s = WindowScript::new(load_script(&serde_json::json!([{"t": 0.0, "type": "move", "x": 1, "y": 1}])), t0);
    let mut fed = 0;
    assert_eq!(s.replay(t0 + secs(9.9), |_, _, _| { fed += 1; Ok(((0.0, 0.0), true)) }), Turn::default(), "still waiting for a frame");
    let turn = s.replay(t0 + secs(10.0), |_, _, _| { fed += 1; Ok(((0.0, 0.0), true)) });
    assert_eq!(turn.lines, vec![String::from("rune-script-error 0 10.000 no frame was drawn within 10 s: the script never started")]);
    assert_eq!(fed, 0, "nothing was fed");
    assert_eq!(s.next_at(), None, "the replay has ended");
    s.start(t0 + secs(11.0));
    assert!(s.replay(t0 + secs(12.0), |_, _, _| Ok(((0.0, 0.0), true))).lines.is_empty(), "a late frame does not restart it");
}

#[test]
fn a_hover_the_script_set_survives_the_system_s_leave() {
    // The window host feeds a system event to the runtime only if `drops` lets it through: on
    // the hidden desktop a `CursorLeft` comes right after every move.
    fn view(_: &u32, _: &mut crate::Cx<u32>) -> crate::El {
        crate::el().key("box").size(40.0, 40.0).fill(crate::Color::WHITE)
    }
    let left = WindowEvent::CursorLeft { device_id: DeviceId::dummy() };
    for replaying in [true, false] {
        let mut rt = crate::runtime::Runtime::new(0u32, view, (100.0, 80.0), crate::runtime::Env::new(true, 1.0));
        rt.frame(0.0);
        let (x, y) = rt.find("box").unwrap();
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.pointer(), Some((x, y)));
        if !drops(replaying, &left) { rt.pointer_leave(); }
        rt.frame(1.0 / 60.0);
        if replaying {
            assert_eq!(rt.pointer(), Some((x, y)), "replaying: the script's pointer stays over the box");
        } else {
            assert_eq!(rt.pointer(), None, "no script: the system's leave clears it, as today");
        }
    }
}

#[test]
fn a_turn_prints_marks_done_and_errors_with_both_times() {
    let mut s = script(serde_json::json!([
        {"t": 0.0, "type": "move", "x": 4, "y": 4},
        {"t": 0.0, "type": "mark", "name": "moved"},
        {"t": 0.2, "type": "move", "x": 6, "y": 6},
    ]));
    let t0 = crate::time::now();
    s.start(t0);
    let mut fed = Vec::new();
    let mut step = |e: &Ev, _: (f32, f32), _: &mut Option<(f32, f32)>| -> Result<((f32, f32), bool), String> { fed.push(e.t); Ok(((1.0, 1.0), true)) };
    assert_eq!(s.replay(t0, &mut step), Turn { lines: vec!["rune-mark moved 0 0.000".into()], ran: true });
    assert_eq!(s.replay(t0 + secs(0.25), &mut step), Turn { lines: vec!["rune-script-done 0.2 0.250".into()], ran: true });
    assert_eq!(fed, vec![0.0, 0.2], "the mark feeds nothing");

    let mut s = script(serde_json::json!([{"t": 0.0, "type": "move", "key": "gone"}, {"t": 0.1, "type": "move", "x": 1, "y": 1}]));
    s.start(t0);
    let turn = s.replay(t0 + secs(1.0), |_, _, _| Err("no element with key \"gone\"".into()));
    assert_eq!(turn, Turn { lines: vec!["rune-script-error 0 1.000 no element with key \"gone\"".into()], ran: false });
    assert_eq!(s.next_at(), None, "an error ends the replay");

    let mut s = script(serde_json::json!([{"t": 0.0, "menu": "Edit/Copy"}]));
    s.start(t0);
    let turn = s.replay(t0, |_, _, _| Ok(((0.0, 0.0), false)));
    assert!(turn.lines[0].starts_with("rune-script-error 0 0.000 a window does not replay Menu("), "{:?}", turn.lines);
}

#[test]
fn events_land_where_a_headless_run_lands_them() {
    // Both hosts resolve through `script_point`: an element's centre, a point over the zoom,
    // an offset from the last press, and the pointer for a wheel without a point.
    fn view(_: &u32, _: &mut crate::Cx<u32>) -> crate::El {
        crate::el().key("box").size(20.0, 20.0).fill(crate::Color::WHITE)
    }
    let mut rt = crate::runtime::Runtime::new(0u32, view, (100.0, 80.0), crate::runtime::Env::new(true, 1.0));
    rt.frame(0.0);
    let at = |pos: Pos, kind: Kind| crate::tooling::script_point(rt.core(), &Ev { t: 0.0, kind, pos }, (30.0, 40.0), &mut None);
    assert_eq!(at(Pos::Key("box".into()), Kind::Move), Ok(rt.find("box").expect("the box is laid out")));
    assert_eq!(at(Pos::Key("nothing".into()), Kind::Move), Err(String::from("no element with key \"nothing\"")));
    assert_eq!(at(Pos::Xy(12.0, 7.0), Kind::Move), Ok((12.0, 7.0)), "zoom 1: the window's points");
    assert_eq!(at(Pos::Rel(5.0, -5.0), Kind::Up), Ok((35.0, 35.0)), "a release lands from the last press");
    assert_eq!(at(Pos::Rel(0.0, 0.0), Kind::Wheel(0.0, 10.0)), Ok((0.0, 0.0)), "a wheel without a point lands at the pointer");

    // At zoom 2 a script's window points are half as many view points.
    fn zoomed(_: &u32, cx: &mut crate::Cx<u32>) -> crate::El {
        cx.zoom(2.0);
        crate::el().key("box").size(20.0, 20.0).fill(crate::Color::WHITE)
    }
    let mut rt = crate::runtime::Runtime::new(0u32, zoomed, (100.0, 80.0), crate::runtime::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().zoom(), 2.0);
    let at = crate::tooling::script_point(rt.core(), &Ev { t: 0.0, kind: Kind::Move, pos: Pos::Xy(12.0, 8.0) }, (0.0, 0.0), &mut None);
    assert_eq!(at, Ok((6.0, 4.0)));
}

#[test]
fn an_event_aimed_at_a_key_lands_on_the_part_that_is_shown() {
    // A list 800 high in a scroll viewport 50 high: the list's centre is far below the window.
    // A script's wheel aimed at the list must land where the list can be seen.
    fn view(_: &u32, _: &mut crate::Cx<u32>) -> crate::El {
        let list = crate::col().key("list").children((0..40).map(|i| crate::el().key(format!("row-{i}")).size(100.0, 20.0).fill(crate::Color::WHITE)));
        crate::col()
            .child(crate::el().key("top").size(100.0, 20.0).fill(crate::Color::WHITE))
            .child(crate::col().key("viewport").size(100.0, 50.0).scroll(crate::ScrollSpec::default()).child(list))
    }
    let mut rt = crate::runtime::Runtime::new(0u32, view, (100.0, 80.0), crate::runtime::Env::new(true, 1.0));
    rt.frame(0.0);
    let at = |key: &str| crate::tooling::script_point(rt.core(), &Ev { t: 0.0, kind: Kind::Move, pos: Pos::Key(key.into()) }, (0.0, 0.0), &mut None);
    let rect = |key: &str| rt.core().presented(key).expect("laid out").0;
    let (viewport, list, row2, row30) = (rect("viewport"), rect("list"), rect("row-2"), rect("row-30"));
    let bottom = viewport[1] + viewport[3];
    // The centre of what the viewport shows of a box `[x, y, w, h]`.
    let shown = |r: [f32; 4]| (r[0] + r[2] * 0.5, (r[1].max(viewport[1]) + (r[1] + r[3]).min(bottom)) * 0.5);
    // Wholly shown: the centre, as before.
    assert_eq!(at("top"), Ok(rt.find("top").expect("laid out")));
    assert_eq!(at("row-1"), Ok(rt.find("row-1").expect("laid out")));
    // The list's own centre is below the window; the event lands on the part the viewport shows.
    assert!(list[1] + list[3] * 0.5 > 80.0, "the list's centre is outside the window: {list:?}");
    assert_eq!(at("list"), Ok(shown(list)));
    assert!(shown(list).1 < bottom, "inside the viewport: {:?}", shown(list));
    // Row 2 straddles the viewport's bottom edge: its upper part shows.
    assert!(row2[1] < bottom && row2[1] + row2[3] > bottom, "row 2 is cut by the viewport: {row2:?} in {viewport:?}");
    assert_eq!(at("row-2"), Ok(shown(row2)));
    // Row 30 is scrolled out: an error naming the key, not an event sent into nothing.
    assert!(row30[1] >= bottom, "row 30 is below the viewport: {row30:?}");
    let err = at("row-30").expect_err("no part of row 30 is shown");
    assert!(err.starts_with("the element with key \"row-30\" is not shown: its box ["), "{err}");
    assert!(err.contains("\"x\" and \"y\""), "{err}");
    assert_eq!(at("nothing"), Err(String::from("no element with key \"nothing\"")));
}
#[test]
fn the_system_pointer_is_dropped_and_everything_else_passes() {
    let device = DeviceId::dummy();
    for pointer in [
        WindowEvent::CursorLeft { device_id: device },
        WindowEvent::CursorEntered { device_id: device },
        WindowEvent::CursorMoved { device_id: device, position: (1.0, 2.0).into() },
        WindowEvent::MouseWheel { device_id: device, delta: MouseScrollDelta::LineDelta(0.0, 1.0), phase: TouchPhase::Moved },
        WindowEvent::MouseInput { device_id: device, state: winit::event::ElementState::Pressed, button: winit::event::MouseButton::Left },
    ] {
        assert!(is_system_pointer(&pointer), "{pointer:?}");
    }
    for other in [WindowEvent::Focused(true), WindowEvent::Resized(PhysicalSize::new(10, 10)), WindowEvent::RedrawRequested, WindowEvent::CloseRequested] {
        assert!(!is_system_pointer(&other), "{other:?}");
    }
}
#[test]
fn window_script_ignores_await_key_and_replays_following_event() {
    let t0 = crate::time::now();
    let mut s = WindowScript::new(load_script(&serde_json::json!([
        {"t": 0.1, "type": "move", "key": "btn", "wait_s": 5.0}
    ])), t0);
    s.start(t0);
    let mut seen = Vec::new();
    let turn = s.replay(t0 + Duration::from_millis(150), |e, _, _| {
        seen.push(format!("{:?}", e.kind));
        Ok(((10.0, 20.0), true))
    });
    assert!(turn.ran);
    assert_eq!(seen, ["Move"]);
    assert!(turn.lines.iter().all(|l| !l.contains("rune-script-error")), "{:?}", turn.lines);
}

#[test]
fn window_script_replays_drag_toward_and_resets_cached_target_between_drags() {
    fn view(_: &u32, _: &mut crate::Cx<u32>) -> crate::El {
        crate::el()
            .w_full()
            .h_full()
            .child(crate::el().key("a").absolute(0.0, 0.0).size(20.0, 20.0).fill(crate::Color::WHITE))
            .child(crate::el().key("b").absolute(100.0, 40.0).size(20.0, 20.0).fill(crate::Color::WHITE))
            .child(crate::el().key("c").absolute(40.0, 120.0).size(20.0, 20.0).fill(crate::Color::WHITE))
    }
    let mut rt = crate::runtime::Runtime::new(0u32, view, (200.0, 200.0), crate::runtime::Env::new(true, 1.0));
    rt.frame(0.0);
    let t0 = crate::time::now();
    let mut s = WindowScript::new(
        load_script(&serde_json::json!([
            {"t": 0.0, "type": "drag", "key": "a", "to": "b", "dur": 0.02},
            {"t": 0.1, "type": "drag", "key": "b", "to": "c", "dur": 0.02},
        ])),
        t0,
    );
    s.start(t0);
    let mut ups = Vec::new();
    let turn = s.replay(t0 + secs(0.5), |e, last_down, drag_target| {
        let at = crate::tooling::script_point(rt.core(), e, last_down, drag_target)?;
        if e.kind.is_up() { ups.push(at); }
        Ok((at, true))
    });
    assert!(turn.ran);
    assert!(turn.lines.iter().any(|l| l.starts_with("rune-script-done")), "{:?}", turn.lines);
    assert_eq!(ups, vec![(110.0, 50.0), (50.0, 130.0)]);
}
