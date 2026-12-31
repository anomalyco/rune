use super::*;
use crate::{Cx, El, Env};
use std::time::Duration;

const FRAME: Duration = Duration::from_micros(16_667);

#[test]
fn running_motion_keeps_real_time_and_new_motion_takes_one_small_step() {
    let start = crate::time::now();
    let ms = |n: u64| Duration::from_millis(n);
    let mut clock = FrameClock::new(start);
    let fresh = Step { catch_up: 0.0, dt: RESUME_STEP };
    let first = clock.frame_step(start + ms(5), false);
    assert!((first.dt - 0.005).abs() < 1e-9 && first.catch_up == 0.0, "a short rest frame steps its gap: {first:?}");
    assert_eq!(clock.frame_step(start + ms(2005), false), fresh, "after idle, however long");
    let late = clock.frame_step(start + ms(2054), true);
    assert!((late.total() - 0.049).abs() < 1e-9 && late.dt == RESUME_STEP, "a late running frame keeps its time: {late:?}");
    let short = clock.frame_step(start + ms(2058), true);
    assert!((short.dt - 0.004).abs() < 1e-9 && short.catch_up == 0.0, "a short frame steps its gap: {short:?}");
    let suspended = clock.frame_step(start + ms(5058), true);
    assert!((suspended.total() - MAX_GAP).abs() < 1e-9 && suspended.dt == RESUME_STEP,
        "a suspension moves running motion at most MAX_GAP: {suspended:?}");
    clock.hold(start + ms(6000));
    assert_eq!(clock.frame_step(start + ms(6000), false), Step { catch_up: 0.0, dt: 0.0 });
    assert_eq!(clock.frame_step(start + ms(6000), true), Step { catch_up: 0.0, dt: 0.0 });
    // A display-link target ran ahead; a later `now` before it must not rewind the clock.
    clock.hold(start + ms(6010));
    clock.hold(start + ms(6002));
    let next = clock.frame_step(start + ms(6018), true);
    assert!((next.total() - 0.008).abs() < 1e-9, "the gap counts from the latest target: {next:?}");
}

#[derive(Clone, Copy, Default)]
struct Pair { a: f32, b: f32, polls: u32 }

/// `a` and `b` stack in a column, so both share x and snap alike.
fn view(s: &Pair, _: &mut Cx<Pair>) -> El {
    crate::col().children([crate::el().key("a").size(s.a, 8.0), crate::el().key("b").size(s.b, 8.0)])
}

fn runtime() -> Runtime<Pair> {
    let mut rt = Runtime::new(Pair { a: 12.0, b: 12.0, polls: 0 }, view, (400.0, 50.0), Env::default());
    rt.poll = Some(|s, _, _| { s.polls += 1; false });
    rt
}

fn width(rt: &Runtime<Pair>, key: &str) -> f32 {
    rt.presented(key).unwrap().0[2]
}

/// The window host's path: `a` springs from `FRAME`, frames present at `times` and `on`
/// runs just before the frame at `at`. Returns `(time, a, b)` after each frame.
fn run(times: &[Duration], at: Duration, on: fn(&mut Runtime<Pair>)) -> Vec<(Duration, f32, f32)> {
    let start = crate::time::now();
    let mut clock = FrameClock::new(start);
    let mut rt = runtime();
    times.iter().map(|&t| {
        if t == FRAME { rt.update(|s, _| s.a = 212.0); }
        if t == at { on(&mut rt); }
        clock.advance(&mut rt, start + t, false);
        (t, width(&rt, "a"), width(&rt, "b"))
    }).collect()
}

fn at(frames: &[(Duration, f32, f32)], t: Duration) -> (f32, f32) {
    frames.iter().find(|f| f.0 == t).map(|f| (f.1, f.2)).unwrap()
}

const LATE: Duration = Duration::from_micros(6 * 16_667 + 49_300);

fn cadence() -> Vec<Duration> {
    (0..=6).map(|k| k * FRAME).collect()
}

#[test]
fn window_late_frame_lands_where_an_unbroken_cadence_would() {
    let after = [LATE, LATE + FRAME, LATE + 2 * FRAME];
    let mut steady: Vec<_> = (0..=8).map(|k| k * FRAME).collect();
    steady.extend(after);
    let mut hitched = cadence();
    hitched.extend(after);
    let steady = run(&steady, Duration::MAX, |_| {});
    let hitched = run(&hitched, Duration::MAX, |_| {});
    for t in after {
        let (expected, _) = at(&steady, t);
        let (got, _) = at(&hitched, t);
        assert!(expected < 211.0, "the spring must still be moving at {t:?}: {expected}");
        assert!((got - expected).abs() < 0.01, "at {t:?} width={got}, unbroken cadence={expected}");
    }
}

#[test]
fn window_motion_starting_after_idle_takes_one_frame_step() {
    let first_pose = |idle: Duration| {
        let start = crate::time::now();
        let mut clock = FrameClock::new(start);
        let mut rt = runtime();
        clock.advance(&mut rt, start, false);
        assert!(!clock.advance(&mut rt, start + FRAME, false).0);
        rt.update(|s, _| s.b = 212.0);
        clock.advance(&mut rt, start + FRAME + idle, false);
        width(&rt, "b")
    };
    let short = first_pose(FRAME);
    let long = first_pose(Duration::from_secs(2));
    assert!(short > 12.0 && short < 20.0, "the first frame shows one step of motion: {short}");
    assert!((long - short).abs() < 0.001, "idle time must not age motion that starts after it: {long} vs {short}");
}

#[test]
fn motion_starting_on_a_late_frame_takes_one_small_step_while_running_motion_catches_up() {
    let fresh = {
        let start = crate::time::now();
        let mut clock = FrameClock::new(start);
        let mut rt = runtime();
        clock.advance(&mut rt, start, false);
        rt.update(|s, _| s.b = 212.0);
        clock.advance(&mut rt, start + FRAME, false);
        width(&rt, "b")
    };
    let mut plain = cadence();
    plain.push(LATE);
    let (expected, _) = at(&run(&plain, Duration::MAX, |_| {}), LATE);
    let (a, b) = at(&run(&plain, LATE, |rt| rt.update(|s, _| s.b = 212.0)), LATE);
    assert!(expected < 211.0 && (a - expected).abs() < 0.01, "running motion catches up the whole gap: a={a}, expected={expected}");
    assert!((b - fresh).abs() < 0.01, "new motion takes one 1/120 s step, not the 49 ms gap: b={b}, one step={fresh}");
}

#[test]
fn motion_a_frame_starts_and_runs_late_on_moves_one_frame_next_while_running_motion_keeps_time() {
    // `a` springs from FRAME; `b` starts on the frame at 3 × FRAME, whose own work then runs
    // 50 ms past its target. The next frame comes a frame after that.
    let overrun = Duration::from_millis(50);
    let starts = 3 * FRAME;
    let next = starts + overrun + FRAME;
    let poses = |late: bool| {
        let start = crate::time::now();
        let mut clock = FrameClock::new(start);
        let mut rt = runtime();
        for t in [Duration::ZERO, FRAME, 2 * FRAME, starts, next] {
            if t == FRAME { rt.update(|s, _| s.a = 212.0); }
            if t == starts { rt.update(|s, _| s.b = 212.0); }
            clock.advance(&mut rt, start + t, false);
            clock.presented(&mut rt, start + t + if late && t == starts { overrun } else { Duration::ZERO });
        }
        (width(&rt, "a"), width(&rt, "b"))
    };
    let one_frame_on = {
        let start = crate::time::now();
        let mut clock = FrameClock::new(start);
        let mut rt = runtime();
        clock.advance(&mut rt, start, false);
        rt.update(|s, _| s.b = 212.0);
        clock.advance(&mut rt, start + FRAME, false);
        clock.advance(&mut rt, start + 2 * FRAME, false);
        width(&rt, "b")
    };
    let (a, b) = poses(true);
    let (on_time_a, on_time_b) = poses(false);
    assert!((b - one_frame_on).abs() < 0.01, "b moved one frame from its first pose: b={b}, one frame on={one_frame_on}");
    assert!(on_time_b - b > 5.0, "without the overrun, b moves the whole gap: {on_time_b} vs {b}");
    assert!(a < 211.0 && (a - on_time_a).abs() < 0.01, "running motion keeps real time: a={a}, on time={on_time_a}");
}

#[test]
fn a_spring_retargeted_on_a_late_frame_turns_from_its_pose_at_that_time() {
    let back = |rt: &mut Runtime<Pair>| rt.update(|s, _| s.a = 12.0);
    let mut hitched = cadence();
    hitched.extend([LATE, LATE + FRAME, LATE + 2 * FRAME]);
    // The same frames with one more presented just before the late one's new-motion step:
    // the spring reaches that time on its old curve, then turns.
    let turn = LATE - Duration::from_secs_f64(RESUME_STEP);
    let mut reference = cadence();
    reference.extend([turn, LATE, LATE + FRAME, LATE + 2 * FRAME]);
    let hitched = run(&hitched, LATE, back);
    let reference = run(&reference, LATE, back);
    for t in [LATE, LATE + FRAME, LATE + 2 * FRAME] {
        let (got, _) = at(&hitched, t);
        let (expected, _) = at(&reference, t);
        assert!((got - expected).abs() < 0.01, "at {t:?} a={got}, turning on its old curve gives {expected}");
    }
}

#[test]
fn one_presented_frame_is_one_runtime_pass() {
    let start = crate::time::now();
    let mut clock = FrameClock::new(start);
    let mut rt = runtime();
    let (trace, buffer) = rune_motion::MotionTrace::in_memory(&rune_motion::TraceHeader {
        launch: "frames".into(), width: 400.0, height: 50.0, hz: 60.0, scale: 1.0,
    });
    rt.set_trace(Some(trace));
    clock.advance(&mut rt, start, false);
    rt.update(|s, _| s.a = 212.0);
    for k in 1..=3 { clock.advance(&mut rt, start + k * FRAME, false); }
    let polls = rt.state.polls;
    // `Window::show` settles everything, then the next frame is late with motion running.
    rt.settle_all();
    assert!(rt.animating);
    clock.advance(&mut rt, start + 3 * FRAME + Duration::from_millis(49), false);
    assert_eq!(rt.state.polls - polls, 1, "poll runs once per presented frame");
    assert!(rt.settled, "the settle cut must survive into the presented frame");
    rt.scene.take_trace().unwrap().flush().unwrap();
    let frames = buffer.contents().lines().filter(|line| line.starts_with(r#"{"t":"#)).count();
    assert_eq!(frames, 5, "the motion trace records one frame per presented frame");
}

#[test]
fn headless_frames_start_new_motion_with_a_small_step_after_idle() {
    let mut rt = runtime();
    rt.frame(0.0);
    let clock = rt.clock;
    rt.update(|s, _| s.b = 212.0);
    advance_by(&mut rt, 1.0);
    let b = width(&rt, "b");
    assert!(b > 12.0 && b < 20.0, "a tap after a second of idle starts with one small step: {b}");
    assert!((rt.clock - clock - 1.0).abs() < 1e-9, "timers still see the whole second: {}", rt.clock - clock);
    // Then running motion keeps real time.
    let mut steady = runtime();
    steady.frame(0.0);
    steady.update(|s, _| s.b = 212.0);
    steady.frame(RESUME_STEP);
    steady.frame(0.049);
    advance_by(&mut rt, 0.049);
    assert!((width(&rt, "b") - width(&steady, "b")).abs() < 0.01, "a late headless frame keeps its time");
}

#[test]
fn rapid_rest_frames_track_wall_clock_and_long_idle_caps_at_resume_step() {
    let dt_240 = 1.0 / 240.0;
    assert_eq!(split(dt_240, false), Step { catch_up: 0.0, dt: dt_240 });
    assert_eq!(split(0.0, false), Step { catch_up: 0.0, dt: 0.0 });
    assert_eq!(split(-0.01, false), Step { catch_up: 0.0, dt: 0.0 });
    assert_eq!(split(2.0, false), Step { catch_up: 0.0, dt: RESUME_STEP });

    #[derive(Default)]
    struct HoverState {
        hovered: u8,
        samples: Vec<(f64, f64)>,
    }
    fn hover_view(_: &HoverState, _: &mut Cx<HoverState>) -> El {
        crate::row().size(200.0, 40.0).children([
            crate::el()
                .key("a")
                .size(100.0, 40.0)
                .on_hover_change(|s: &mut HoverState, inside, tx| {
                    if inside {
                        s.hovered = 1;
                        s.samples.push((tx.clock(), tx.t()));
                    }
                }),
            crate::el()
                .key("b")
                .size(100.0, 40.0)
                .on_hover_change(|s: &mut HoverState, inside, tx| {
                    if inside {
                        s.hovered = 2;
                        s.samples.push((tx.clock(), tx.t()));
                    }
                }),
        ])
    }

    let start = crate::time::now();
    let mut clock = FrameClock::new(start);
    let mut rt = Runtime::new(HoverState::default(), hover_view, (200.0, 40.0), Env::default());
    rt.wall_start = Some(start);
    rt.frame.set_test_clock(crate::ManualClock::new(240.0));
    clock.advance(&mut rt, start, false);
    assert!(!rt.animating);

    let step_ns = 4_166_667u64;
    let step_secs = Duration::from_nanos(step_ns).as_secs_f64();
    for k in 1..=240u64 {
        let elapsed = Duration::from_nanos(k * step_ns);
        rt.frame.test_clock_mut().unwrap().seek(elapsed.as_secs_f64());
        let x = if k % 2 == 1 { 20.0 } else { 140.0 };
        rt.pointer_move(x, 20.0);
        let (animating, stepped) = clock.advance(&mut rt, start + elapsed, false);
        assert!(!animating, "hover without transitions must remain at rest");
        assert!((stepped - step_secs).abs() < 1e-9, "240 Hz rest step must match gap: {stepped}");
    }

    assert_eq!(rt.state.hovered, 2);
    assert_eq!(rt.state.samples.len(), 240, "each 240 Hz pointer flip fired on_hover_change");
    assert!(
        (rt.t - rt.clock).abs() < 1e-3,
        "240 Hz rest frames must advance animation time at 1x wall clock, not 2x: t={}, clock={}",
        rt.t,
        rt.clock
    );
    for &(clk, anim_t) in &rt.state.samples {
        assert!(
            (clk - anim_t).abs() <= RESUME_STEP + 1e-6,
            "Tx::t() must track wall clock across 240 Hz hover: clock={clk}, t={anim_t}"
        );
    }

    // After a 2 s idle pause, the next rest frame still caps at RESUME_STEP.
    let idle_end = Duration::from_nanos(240 * step_ns) + Duration::from_secs(2);
    rt.frame.test_clock_mut().unwrap().seek(idle_end.as_secs_f64());
    let t_before_idle = rt.t;
    let (_, idle_step) = clock.advance(&mut rt, start + idle_end, false);
    assert_eq!(idle_step, RESUME_STEP, "long idle rest frame must cap dt at RESUME_STEP");
    assert!((rt.t - t_before_idle - RESUME_STEP).abs() < 1e-9);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn animated_image_playback_tracks_wall_clock_with_and_without_high_rate_hover() {
    // Minimal 1x1 3-frame infinite-loop GIF: red 100 ms, green 100 ms, blue 100 ms.
    const THREE_FRAME_GIF: &[u8] = &[
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61,
        0x01, 0x00, 0x01, 0x00, 0x91, 0x00, 0x00,
        0xFF, 0x00, 0x00,
        0x00, 0xFF, 0x00,
        0x00, 0x00, 0xFF,
        0x00, 0x00, 0x00,
        0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0',
        0x03, 0x01, 0x00, 0x00, 0x00,
        0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00,
        0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
        0x02, 0x02, 0x44, 0x01, 0x00,
        0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00,
        0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
        0x02, 0x02, 0x4C, 0x01, 0x00,
        0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00,
        0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
        0x02, 0x02, 0x54, 0x01, 0x00,
        0x3B,
    ];
    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    struct SceneState {
        img: crate::Pixels,
        hovered: u8,
    }
    fn scene_view(s: &SceneState, _: &mut Cx<SceneState>) -> El {
        crate::row().size(200.0, 40.0).children([
            crate::el().key("gif").size(16.0, 16.0).pixels(&s.img),
            crate::el()
                .key("a")
                .size(80.0, 40.0)
                .on_hover_change(|s: &mut SceneState, inside, _| {
                    if inside { s.hovered = 1; }
                }),
            crate::el()
                .key("b")
                .size(80.0, 40.0)
                .on_hover_change(|s: &mut SceneState, inside, _| {
                    if inside { s.hovered = 2; }
                }),
        ])
    }
    let image_color = |rt: &Runtime<SceneState>| -> [u8; 4] {
        let inst = rt
            .instances
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Image))
            .expect("animated GIF emits a KIND_IMAGE instance");
        let page = &rt.images.pages[inst.params[0] as usize];
        let x = inst.uv[0] as u32;
        let y = inst.uv[1] as u32;
        let off = ((y * page.width + x) * 4) as usize;
        [page.data()[off], page.data()[off + 1], page.data()[off + 2], page.data()[off + 3]]
    };
    let make_rt = |start: Instant| {
        let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
        let img = cache.load(THREE_FRAME_GIF.to_vec());
        assert_eq!(img.wait(), Ok([1, 1]));
        assert_eq!(img.frame_count(), 3);
        let mut rt = Runtime::new(
            SceneState { img: img.pixels().clone(), hovered: 0 },
            scene_view,
            (200.0, 40.0),
            Env::new(true, 1.0),
        );
        rt.wall_start = Some(start);
        rt.frame.set_test_clock(crate::ManualClock::new(240.0));
        let mut clock = FrameClock::new(start);
        clock.advance(&mut rt, start, false);
        assert!(!rt.animating);
        assert_eq!(image_color(&rt), RED);
        (rt, clock)
    };

    // 1. High-rate 240 Hz hover over hoverable elements while !running must stay at 1.0x speed.
    let start = crate::time::now();
    let (mut rt_240, mut clock_240) = make_rt(start);
    let step_240_ns = 4_166_667u64;
    for k in 1..=72u64 {
        let elapsed = Duration::from_nanos(k * step_240_ns);
        rt_240.frame.test_clock_mut().unwrap().seek(elapsed.as_secs_f64());
        rt_240.pointer_move(if k % 2 == 1 { 40.0 } else { 130.0 }, 20.0);
        assert!(!clock_240.advance(&mut rt_240, start + elapsed, false).0);
        match k {
            12 | 23 => assert_eq!(image_color(&rt_240), RED, "frame {k} must still show red"),
            24 => assert_eq!(image_color(&rt_240), GREEN, "100 ms must switch to green"),
            48 => assert_eq!(image_color(&rt_240), BLUE, "200 ms must switch to blue"),
            72 => assert_eq!(image_color(&rt_240), RED, "300 ms must loop back to red"),
            _ => {}
        }
    }
    assert_eq!(rt_240.state.hovered, 2);
    assert!((rt_240.t - 0.3).abs() < 1e-3, "240 Hz hover GIF t={}", rt_240.t);

    // 2. Idle wakes on the GIF's 100 ms deadline (> RESUME_STEP) still play at 1.0x speed.
    let (mut rt_idle, mut clock_idle) = make_rt(start);
    for (step, expected) in [(1, GREEN), (2, BLUE), (3, RED)] {
        let due = rt_idle.wake_deadline().expect("GIF arms next image wake");
        let wake_secs = due + 1e-6;
        rt_idle.frame.test_clock_mut().unwrap().seek(wake_secs);
        assert!(!clock_idle.advance(&mut rt_idle, start + Duration::from_secs_f64(wake_secs), false).0);
        assert_eq!(image_color(&rt_idle), expected, "idle wake {step} must show expected frame");
        let expected_t = step as f64 * 0.1;
        assert!((rt_idle.t - expected_t).abs() < 1e-3, "idle wake {step}: t={}, expected={expected_t}", rt_idle.t);
    }

    // 3. 60 Hz hover (> RESUME_STEP) beside an animated GIF also stays locked to 1.0x wall clock.
    let (mut rt_60, mut clock_60) = make_rt(start);
    for k in 1..=18u64 {
        let elapsed = Duration::from_micros(k * 16_667);
        rt_60.frame.test_clock_mut().unwrap().seek(elapsed.as_secs_f64());
        rt_60.pointer_move(if k % 2 == 1 { 40.0 } else { 130.0 }, 20.0);
        assert!(!clock_60.advance(&mut rt_60, start + elapsed, false).0);
        match k {
            5 => assert_eq!(image_color(&rt_60), RED, "83 ms must still show red"),
            6 => assert_eq!(image_color(&rt_60), GREEN, "100 ms must switch to green"),
            12 => assert_eq!(image_color(&rt_60), BLUE, "200 ms must switch to blue"),
            18 => assert_eq!(image_color(&rt_60), RED, "300 ms must loop back to red"),
            _ => {}
        }
    }
    assert_eq!(rt_60.state.hovered, 2);
    assert!((rt_60.t - 0.3).abs() < 1e-3, "60 Hz hover GIF t={}", rt_60.t);
}

#[test]
fn resample_after_stall_catches_up_running_motion_without_rebuilding_or_jumping_new_tracks() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct State {
        a: f32,
        b: f32,
        polls: u32,
        builds: Rc<Cell<u32>>,
    }

    fn counted_view(s: &State, _: &mut Cx<State>) -> El {
        s.builds.set(s.builds.get() + 1);
        crate::col().children([
            crate::el().key("a").size(s.a, 8.0),
            crate::el().key("b").size(s.b, 8.0),
        ])
    }

    let make = || {
        let builds = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            State { a: 12.0, b: 12.0, polls: 0, builds: Rc::clone(&builds) },
            counted_view,
            (400.0, 50.0),
            Env::default(),
        );
        rt.poll = Some(|s, _, _| { s.polls += 1; false });
        (rt, builds)
    };
    let w = |rt: &Runtime<State>, key: &str| rt.presented(key).unwrap().0[2];

    let start = crate::time::now();
    let stall = Duration::from_millis(150);
    let step_at = start + 3 * FRAME;
    let resample_at = step_at + stall;

    // Reference: unbroken cadence for `a` up to `resample_at`.
    let (mut ref_rt, _) = make();
    let mut ref_clock = FrameClock::new(start);
    ref_clock.advance(&mut ref_rt, start, false);
    ref_rt.update(|s, _| s.a = 212.0);
    ref_clock.advance(&mut ref_rt, start + FRAME, false);
    ref_clock.advance(&mut ref_rt, start + 2 * FRAME, false);
    ref_clock.advance(&mut ref_rt, step_at, false);
    ref_clock.advance(&mut ref_rt, resample_at, false);
    let expected_a = w(&ref_rt, "a");

    // Stalled frame: `a` is already moving; `b` starts on the frame at `step_at` that blocks for
    // 150 ms while the off-thread stall worker keeps presenting.
    let (mut rt, builds) = make();
    let mut clock = FrameClock::new(start);
    assert!(clock.resample_after_stall(&mut rt, start + FRAME).is_none(), "idle clock is a no-op");
    clock.advance(&mut rt, start, false);
    rt.update(|s, _| s.a = 212.0);
    clock.advance(&mut rt, start + FRAME, false);
    clock.advance(&mut rt, start + 2 * FRAME, false);
    rt.update(|s, _| s.b = 212.0);
    clock.advance(&mut rt, step_at, false);

    let a_before = w(&rt, "a");
    let b_before = w(&rt, "b");
    let builds_before = builds.get();
    let polls_before = rt.state.polls;

    assert!(clock.resample_after_stall(&mut rt, step_at).is_none(), "at <= last is a no-op");
    let (animating, extra_dt) = clock
        .resample_after_stall(&mut rt, resample_at)
        .expect("resample advances stepped frame");
    assert!(animating);
    assert!((extra_dt - stall.as_secs_f64()).abs() < 1e-9);
    assert_eq!(clock.last(), resample_at);
    assert_eq!(builds.get(), builds_before, "resample must not re-run view()");
    assert_eq!(rt.state.polls, polls_before, "resample must not re-run poll()");

    let a_after = w(&rt, "a");
    let b_after = w(&rt, "b");
    assert!(a_after > a_before + 10.0, "running track must advance: {a_before} -> {a_after}");
    assert!(
        (a_after - expected_a).abs() < 0.05,
        "running track {a_after} should match unbroken cadence {expected_a}",
    );
    assert!(
        (b_after - b_before).abs() < 0.05,
        "newly started track must hold its first pose: {b_before} -> {b_after}",
    );

    // Once presented, resample is a no-op until the next frame steps.
    clock.presented(&mut rt, resample_at);
    assert!(clock.resample_after_stall(&mut rt, resample_at + FRAME).is_none());
}
