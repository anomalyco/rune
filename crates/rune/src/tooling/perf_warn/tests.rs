use std::time::Duration;

use super::*;
use crate::el::{col, row};
use crate::runtime::Runtime;
use crate::{Cx, El, Env, GrowthSpec, ScrollSpec};

fn list(key: &'static str, rows: usize) -> El {
    col().size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
        col().key(key).w_full().growth(GrowthSpec::default()).virtualize(20.0)
            .children((0..rows).map(|i| row().key(format!("r{i}")).w_full().h(20.0))),
    )
}

#[test]
fn a_virtualize_list_that_builds_far_more_rows_than_it_mounts_warns_once() {
    let _clock = FakeStallClock::new();
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El { list("overbuilt-rows", 1000) }
    let mut rt = Runtime::new(0u32, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|n, _| *n += 1);
    rt.frame(1.0 / 60.0);
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("overbuilt-rows") && log[0].contains("virtual_rows") && log[0].contains("built 1000 rows"), "{}", log[0]);
}

#[test]
fn a_short_virtualize_list_stays_quiet() {
    let _clock = FakeStallClock::new();
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El { list("short-rows", 150) }
    let mut rt = Runtime::new(0u32, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(take_log(), Vec::<String>::new());
}

#[test]
fn reveal_selected_on_virtual_rows_warns_once() {
    let _clock = FakeStallClock::new();
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        col().size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("vr-reveal").w_full().growth(GrowthSpec::default()).reveal_selected(true)
                .virtual_rows(100, 20.0, |_: &u32, i| format!("r{i}").into(), |n: &u32, i| {
                    row().w_full().h(20.0).focus_selected(i == *n as usize)
                }),
        )
    }
    let mut rt = Runtime::new(0u32, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|n, _| *n = 60);
    rt.frame(1.0 / 60.0);
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].contains("vr-reveal")
            && log[0].contains("scroll_into_view")
            && log[0].contains("tests.rs")
            && !log[0].contains("virtual_rows.rs"),
        "{}",
        log[0]
    );
}

#[test]
fn virtual_rows_without_reveal_selected_and_virtualize_with_reveal_selected_stay_quiet() {
    let _clock = FakeStallClock::new();
    take_log();
    fn vr_view(_: &u32, _: &mut Cx<u32>) -> El {
        col().size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("vr-quiet").w_full().growth(GrowthSpec::default())
                .virtual_rows(100, 20.0, |_: &u32, i| format!("r{i}").into(), |n: &u32, i| {
                    row().w_full().h(20.0).focus_selected(i == *n as usize)
                }),
        )
    }
    let mut rt = Runtime::new(0u32, vr_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|n, _| *n = 60);
    rt.frame(1.0 / 60.0);
    assert_eq!(take_log(), Vec::<String>::new());

    fn vz_view(n: &u32, _: &mut Cx<u32>) -> El {
        let sel = *n as usize;
        col().size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("vz-reveal").w_full().growth(GrowthSpec::default()).virtualize(20.0).reveal_selected(true)
                .children((0..50).map(|i| row().key(format!("r{i}")).w_full().h(20.0).focus_selected(i == sel))),
        )
    }
    let mut rt = Runtime::new(0u32, vz_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|n, _| *n = 40);
    rt.frame(1.0 / 60.0);
    assert_eq!(take_log(), Vec::<String>::new());
}

#[test]
fn a_callback_blocked_past_its_cpu_time_warns_once_per_site() {
    let _clock = FakeStallClock::new();
    take_log();
    for _ in 0..2 {
        let stall = Stall::start();
        FakeStallClock::advance(30.0, 0.0, Some(0.0));
        stall.end(|| ("test-blocked".into(), "`poll`".into()));
    }
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].starts_with("rune: `poll` blocked ") && log[0].contains("on the main thread: move IO off it with `rune::Latest` or a thread"), "{}", log[0]);
}

#[test]
fn a_callback_that_computes_is_not_a_stall() {
    let _clock = FakeStallClock::new();
    take_log();
    let stall = Stall::start();
    FakeStallClock::advance(30.0, 30.0, Some(0.0));
    stall.end(|| ("test-computing".into(), "`poll`".into()));
    let quick = Stall::start();
    quick.end(|| ("test-quick".into(), "`poll`".into()));
    assert_eq!(take_log(), Vec::<String>::new());
}

#[test]
fn a_blocking_poll_names_poll() {
    let _clock = FakeStallClock::new();
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El { col() }
    let mut rt = Runtime::new(0u32, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.poll = Some(|_, _, _| { FakeStallClock::advance(30.0, 0.0, Some(0.0)); false });
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let log = take_log();
    assert!(log.len() == 1 && log[0].starts_with("rune: `poll` blocked "), "{log:?}");
}

#[test]
fn a_blocking_update_names_update() {
    let _clock = FakeStallClock::new();
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El { col() }
    let mut rt = Runtime::new(0u32, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.update(|_, _| FakeStallClock::advance(30.0, 0.0, Some(0.0)));
    rt.update(|_, _| FakeStallClock::advance(30.0, 0.0, Some(0.0)));
    let log = take_log();
    assert!(log.len() == 1 && log[0].starts_with("rune: an `update` closure blocked "), "{log:?}");
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn a_first_blocking_callback_before_cpu_rate_is_known_still_warns() {
    take_log();
    let stall = Stall::start();
    std::thread::sleep(Duration::from_millis(30));
    stall.end(|| ("first-blocked-real".into(), "`init`".into()));
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].starts_with("rune: `init` blocked "), "{}", log[0]);
}

#[test]
fn fast_updates_do_not_probe_the_run_queue() {
    fn view(_: &u32, _: &mut Cx<u32>) -> El { col() }
    let mut rt = Runtime::new(0u32, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let _ = runq::take_probe_calls();
    let mut slow = 0;
    for _ in 0..100 {
        let started = crate::time::now();
        rt.update(|n, _| *n += 1);
        if started.elapsed().as_secs_f64() * 1000.0 > STALL_MS { slow += 1; }
    }
    assert!(slow < 100, "at least one update finished within STALL_MS");
    assert!(runq::take_probe_calls() <= slow, "updates within STALL_MS must not probe the run queue");

    if let Some(mark) = crate::frame::profile::thread_cpu_mark() {
        end_slow(STALL_MS, mark, None, &mut || ("test-slow-probe".into(), "`update`".into()));
        assert_eq!(runq::take_probe_calls(), 1, "judging a slow callback consults the load probe");
    }
}

#[test]
fn a_callback_delayed_by_major_page_faults_does_not_warn_as_app_io() {
    let _clock = FakeStallClock::new();
    take_log();
    for (site, name, wall, cpu, faults) in [
        ("test-majflt-key", "`on_key`", 12.0, 1.0, 1),
        ("test-majflt-press", "`on_press` on \"#0/btn\"", 18.0, 2.0, 3),
        ("test-majflt-wheel", "`on_wheel`", 9.5, 0.5, 1),
    ] {
        let stall = Stall::start();
        FakeStallClock::advance_with_major_faults(wall, cpu, Some(0.0), faults);
        stall.end(|| (site.into(), name.into()));
    }
    assert_eq!(take_log(), Vec::<String>::new());

    fn view(_: &u32, _: &mut Cx<u32>) -> El { col() }
    let mut rt = Runtime::new(0u32, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.poll = Some(|n, _, _| {
        *n += 1;
        if *n == 1 {
            FakeStallClock::advance_with_major_faults(16.0, 1.0, Some(0.0), 2);
        } else {
            FakeStallClock::advance(25.0, 0.0, Some(0.0));
        }
        false
    });
    rt.frame(0.0);
    assert_eq!(take_log(), Vec::<String>::new(), "poll delayed by major page faults must stay quiet");
    rt.frame(1.0 / 60.0);
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].starts_with("rune: `poll` blocked 25 ms (CPU 0 ms) on the main thread: move IO off it"),
        "{}",
        log[0]
    );
}

#[test]
fn major_page_fault_suppression_does_not_silence_later_real_blocking_at_same_site() {
    let _clock = FakeStallClock::new();
    take_log();
    let faulted = Stall::start();
    FakeStallClock::advance_with_major_faults(15.0, 1.0, Some(0.0), 2);
    faulted.end(|| ("test-fault-then-io".into(), "`on_press` on \"#0/save\"".into()));
    assert_eq!(take_log(), Vec::<String>::new());

    // Once code pages are resident, genuine blocking at the same site still warns once.
    for _ in 0..2 {
        let blocked = Stall::start();
        FakeStallClock::advance(30.0, 0.0, Some(0.0));
        blocked.end(|| ("test-fault-then-io".into(), "`on_press` on \"#0/save\"".into()));
    }
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].starts_with("rune: `on_press` on \"#0/save\" blocked 30 ms (CPU 0 ms) on the main thread: move IO off it with `rune::Latest` or a thread"),
        "{}",
        log[0]
    );
}

#[test]
fn prior_major_page_faults_and_missing_counters_still_warn_on_real_blocking() {
    let _clock = FakeStallClock::new();
    take_log();
    // Faults accumulated before the callback starts must not suppress a fault-free stall.
    FakeStallClock::advance_with_major_faults(2.0, 0.5, Some(0.0), 10);
    let after_prior = Stall::start();
    FakeStallClock::advance(25.0, 0.0, Some(0.0));
    after_prior.end(|| ("test-prior-majflt".into(), "`on_drag`".into()));
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].starts_with("rune: `on_drag` blocked 25 ms"), "{}", log[0]);

    // Missing major-fault reading (e.g. failed getrusage or unsupported OS) preserves warnings.
    let unmeasured = Stall::start();
    FakeStallClock::advance_without_major_faults(28.0, 0.0, Some(0.0));
    unmeasured.end(|| ("test-no-majflt-counter".into(), "`on_press`".into()));
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].starts_with("rune: `on_press` blocked 28 ms"), "{}", log[0]);
}

#[test]
fn nested_stalls_track_independent_major_page_fault_windows() {
    let _clock = FakeStallClock::new();
    take_log();
    let outer = Stall::start();
    FakeStallClock::advance_with_major_faults(12.0, 1.0, Some(0.0), 1);
    let inner = Stall::start();
    FakeStallClock::advance(24.0, 0.0, Some(0.0));
    inner.end(|| ("test-nested-inner".into(), "`on_key`".into()));
    outer.end(|| ("test-nested-outer".into(), "`update`".into()));

    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].starts_with("rune: `on_key` blocked 24 ms"), "{}", log[0]);
}

#[test]
fn a_slow_callback_without_a_cpu_reading_does_not_invent_a_stall() {
    let _clock = FakeStallClock::new();
    take_log();
    let stall = Stall::start();
    FakeStallClock::advance_without_cpu(15.0);
    stall.end(|| ("test-no-cpu".into(), "`poll`".into()));
    assert_eq!(take_log(), Vec::<String>::new());
}

#[test]
fn rows_of_one_list_share_a_handler_site() {
    assert_eq!(handler_site("on_press", "#0/list/r12"), handler_site("on_press", "#0/list/r7"));
    assert_ne!(handler_site("on_press", "#0/list/r12"), handler_site("on_hover", "#0/list/r12"));
}

fn titled<S: 'static>(state: S, view: fn(&S, &mut Cx<S>) -> El, title: &str, poll: fn(&mut S, f64, &mut crate::Tx) -> bool) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.host.window_title.start(title);
    rt.poll = Some(poll);
    rt
}

fn still(_: &u32, _: &mut Cx<u32>) -> El {
    col().size(200.0, 200.0).child(row().size(20.0, 20.0).fill(crate::Color::WHITE))
}

#[test]
fn a_poll_that_always_says_changed_but_changes_nothing_warns_after_30_frames() {
    let _clock = FakeStallClock::new();
    take_log();
    let mut rt = titled(0u32, still, "poll-noop", |n, _, _| { *n += 1; true });
    for _ in 0..29 { rt.frame(1.0 / 60.0); }
    assert_eq!(take_log(), Vec::<String>::new(), "not before 30 frames that change nothing");
    for _ in 0..40 { rt.frame(1.0 / 60.0); }
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].starts_with("rune: `poll` of window \"poll-noop\" returned true but nothing changed")
        && log[0].contains("return true only when visible state changed"), "{}", log[0]);
}

#[test]
fn a_frame_whose_poll_does_not_say_changed_breaks_the_run() {
    let _clock = FakeStallClock::new();
    take_log();
    // 29 quiet identical frames whose `poll` returns true, one whose `poll` returns false, one
    // more that returns true: the false frame ends the run, so 30 in a row never happened.
    let mut rt = titled(0u32, still, "poll-gap", |n, _, _| { *n += 1; *n != 31 });
    for _ in 0..32 { rt.frame(1.0 / 60.0); }
    assert_eq!(take_log(), Vec::<String>::new(), "a frame whose `poll` returned false breaks the run");
    // The run starts over on the other side of the gap: 29 more true frames stay quiet, the
    // 30th warns as before.
    for _ in 0..28 { rt.frame(1.0 / 60.0); }
    assert_eq!(take_log(), Vec::<String>::new(), "not before 30 frames in a row after the gap");
    rt.frame(1.0 / 60.0);
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("returned true but nothing changed (30 frames in a row)"), "{}", log[0]);
}

#[test]
fn a_poll_that_changes_what_shows_stays_quiet() {
    let _clock = FakeStallClock::new();
    take_log();
    fn view(n: &u32, _: &mut Cx<u32>) -> El {
        col().size(200.0, 200.0).child(crate::el::text(format!("tick {n}")))
    }
    let mut rt = titled(0u32, view, "poll-real", |n, _, tx| { *n += 1; tx.wake_after(Duration::from_millis(16)); true });
    for _ in 0..300 { rt.frame(1.0 / 60.0); }
    assert_eq!(take_log(), Vec::<String>::new());
}

#[test]
fn an_endless_16_ms_wake_after_loop_on_an_idle_window_warns() {
    let _clock = FakeStallClock::new();
    take_log();
    let mut rt = titled(0u32, still, "idle-loop", |_, _, tx| { tx.wake_after(Duration::from_millis(16)); false });
    for _ in 0..100 { rt.frame(1.0 / 60.0); }
    assert_eq!(take_log(), Vec::<String>::new(), "not before 120 frames");
    for _ in 0..100 { rt.frame(1.0 / 60.0); }
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].starts_with("rune: idle window \"idle-loop\" still drawing: check `wake_after` loops (120 frames in ")
        && log[0].contains("woken by a `wake_after` loop)"), "{}", log[0]);
}

#[test]
fn a_wake_after_loop_that_always_says_changed_names_poll_too() {
    let _clock = FakeStallClock::new();
    take_log();
    let mut rt = titled(0u32, still, "idle-poll-loop", |_, _, tx| { tx.wake_after(Duration::from_millis(16)); true });
    for _ in 0..200 { rt.frame(1.0 / 60.0); }
    let log = take_log();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(log[0].contains("`poll` of window \"idle-poll-loop\" returned true"), "{}", log[0]);
    assert!(log[1].contains("woken by a `wake_after` loop whose `poll` returns true"), "{}", log[1]);
}

#[test]
fn a_wake_after_loop_that_stops_stays_quiet() {
    let _clock = FakeStallClock::new();
    take_log();
    let mut rt = titled(0u32, still, "loop-stops", |n, _, tx| {
        *n += 1;
        if *n < 100 { tx.wake_after(Duration::from_millis(16)); }
        false
    });
    for _ in 0..400 { rt.frame(1.0 / 60.0); }
    assert_eq!(take_log(), Vec::<String>::new());
}

#[test]
fn a_wake_after_loop_under_running_motion_stays_quiet() {
    let _clock = FakeStallClock::new();
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        col().size(200.0, 200.0).child(row().size(20.0, 20.0).fill(crate::Color::WHITE)
            .looping(rune_motion::LoopSpec::opacity(1.0, 0.0, 0.2, 1.0)))
    }
    let mut rt = titled(0u32, view, "loop-moving", |_, _, tx| { tx.wake_after(Duration::from_millis(16)); false });
    for _ in 0..300 { rt.frame(1.0 / 60.0); }
    assert_eq!(take_log(), Vec::<String>::new());

    fn spring(x: &f32, _: &mut Cx<f32>) -> El {
        col().size(200.0, 200.0).child(row().key("box").size(20.0, 20.0).absolute(*x, 0.0).fill(crate::Color::WHITE)
            .motion(rune_motion::Spring::new(3.0, 0.0)))
    }
    let mut rt = titled(0.0f32, spring, "spring-moving", |_, clock, tx| {
        if clock < 2.5 { tx.wake_after(Duration::from_millis(16)); }
        false
    });
    rt.frame(0.0);
    rt.update(|x, _| *x = 150.0);
    let moving = (0..150).filter(|_| rt.frame(1.0 / 60.0)).count();
    assert!(moving >= 140, "the spring runs through the loop: {moving}");
    for _ in 0..100 { rt.frame(1.0 / 60.0); }
    assert_eq!(take_log(), Vec::<String>::new());
}

#[test]
fn a_slow_launch_names_its_slowest_part_and_rune_s_own_time_stays_quiet() {
    assert_eq!(launch::report(5.0, 40.0, 20.0, 400.0), None, "Rune's own window and GPU time doesn't count");
    let message = launch::report(10.0, 180.0, 12.0, 260.0).unwrap();
    assert_eq!(message, "first frame took 260 ms (setup 10 ms, init 180 ms, first view 12 ms, window and GPU 58 ms); \
        the slowest is `init`: start slow work from `on_ready`");
    assert!(launch::report(150.0, 0.0, 0.0, 200.0).unwrap().contains("the slowest is setup in `main` before `run`"));
}

#[test]
fn linux_process_age_excludes_inherited_pre_execve_time() {
    // Repro from #4079: cargo forked at 1000.00 s, built for ~110.8 s, then execvp'd the binary.
    // `.init_array` ran 2 ms after execvp, and `App::run` ran 1.5 ms after `.init_array`.
    let start_ticks = 100_000.0; // 1000.00 s at 100 Hz
    let ticks = 100.0;
    let image_start_ns = 1_110_822_000_000;
    let now_ns = 1_110_823_500_000;
    let age = launch::linux_process_age(
        Some((start_ticks, ticks)),
        Some(42.0),
        false,
        now_ns,
        Some(image_start_ns),
    )
    .expect("age from image entry");
    assert_eq!(age, Duration::from_micros(1_500));
    let setup_ms = age.as_secs_f64() * 1000.0;
    assert_eq!(launch::report(setup_ms, 0.0, 5.0, setup_ms + 415.0), None);

    // Real slow setup inside `main` after `cargo run` execve is still reported accurately.
    let slow_main_now_ns = image_start_ns + 250_000_000;
    let slow_age = launch::linux_process_age(
        Some((start_ticks, ticks)),
        Some(42.0),
        false,
        slow_main_now_ns,
        Some(image_start_ns),
    )
    .expect("age includes slow main setup");
    assert_eq!(slow_age, Duration::from_millis(250));
    assert!(launch::report(250.0, 0.0, 5.0, 400.0)
        .expect("slow main warns")
        .contains("setup in `main` before `run`"));

    // Fast no-op `cargo run` (120 ms before execve) also switches to image entry time.
    let noop_init_ns = 1_000_120_000_000;
    let noop_age = launch::linux_process_age(
        Some((start_ticks, ticks)),
        Some(0.08),
        false,
        noop_init_ns + 3_000_000,
        Some(noop_init_ns),
    )
    .expect("age from fast execve");
    assert_eq!(noop_age, Duration::from_millis(3));
}

#[test]
fn linux_process_age_preserves_sub_ms_proc_estimate_on_direct_launch() {
    // Direct fork+execve at 1000.00 s: `.init_array` ran 1.2 ms later, `main` 0.3 ms after that.
    let start_ticks = 100_000.0;
    let ticks = 100.0;
    let image_start_ns = 1_000_001_200_000;
    let now_ns = 1_000_001_500_000;
    let age = launch::linux_process_age(
        Some((start_ticks, ticks)),
        Some(0.001_43),
        true,
        now_ns,
        Some(image_start_ns),
    )
    .expect("sub-ms schedstat age");
    assert!((age.as_secs_f64() - 0.001_43).abs() < 1e-9, "got {age:?}");

    // Cold direct launch still below MAX_DIRECT_PRE_INIT_SECS keeps /proc loader time.
    let cold_init_ns = 1_000_040_000_000; // tick end is 1000.01 s -> earliest gap 30 ms < 50 ms
    let cold_now_ns = 1_000_042_000_000;
    let cold_age = launch::linux_process_age(
        Some((start_ticks, ticks)),
        None,
        false,
        cold_now_ns,
        Some(cold_init_ns),
    )
    .expect("midpoint age within tick");
    assert!((cold_age.as_secs_f64() - 0.037).abs() < 1e-9, "got {cold_age:?}");

    // Without `.init_array` timestamp, falls back to the /proc estimate unchanged.
    let fallback = launch::linux_process_age(Some((start_ticks, ticks)), Some(0.001_43), true, now_ns, None)
        .expect("fallback proc age");
    assert!((fallback.as_secs_f64() - 0.001_43).abs() < 1e-9, "got {fallback:?}");
}

#[test]
fn linux_process_age_handles_missing_stat_boundary_and_edge_inputs() {
    let start_ticks = 100_000.0; // tick end = 1000.01 s
    let ticks = 100.0;

    // Missing or invalid /proc/self/stat falls back to image_start_ns when available.
    assert_eq!(
        launch::linux_process_age(None, None, false, 5_000_000, Some(2_000_000)),
        Some(Duration::from_millis(3))
    );
    assert_eq!(
        launch::linux_process_age(Some((start_ticks, 0.0)), None, false, 5_000_000, Some(2_000_000)),
        Some(Duration::from_millis(3))
    );
    assert_eq!(launch::linux_process_age(None, None, false, 5_000_000, None), None);

    // Non-monotonic clock / image_start after now saturates cleanly at zero.
    assert_eq!(
        launch::linux_process_age(None, None, false, 1_000_000, Some(2_000_000)),
        Some(Duration::ZERO)
    );

    // Just below vs just above MAX_DIRECT_PRE_INIT_SECS past the tick end (1000.01 s).
    let tick_end_ns = 1_000_010_000_000u64;
    let threshold_ns = (launch::MAX_DIRECT_PRE_INIT_SECS * 1e9) as u64;
    let below_init = tick_end_ns + threshold_ns - 1_000_000;
    let below = launch::linux_process_age(Some((start_ticks, ticks)), None, false, below_init + 2_000_000, Some(below_init))
        .expect("below threshold uses /proc");
    assert!(below > Duration::from_millis(50), "expected /proc age, got {below:?}");

    let above_init = tick_end_ns + threshold_ns + 1_000_000;
    let above = launch::linux_process_age(Some((start_ticks, ticks)), None, false, above_init + 2_000_000, Some(above_init))
        .expect("above threshold uses image start");
    assert_eq!(above, Duration::from_millis(2));

    // Non-finite schedstat is ignored safely; parser tolerates spaces and `)` inside comm.
    let stat_line = "1234 (my (app) name) R 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 987654 20";
    assert_eq!(launch::parse_linux_stat_start_ticks(stat_line), Some(987_654.0));
    assert_eq!(launch::parse_linux_stat_start_ticks("1234 (short) R 1 2"), None);
    let with_nan_ran = launch::linux_process_age(
        Some((start_ticks, ticks)),
        Some(f64::NAN),
        true,
        1_000_004_000_000,
        Some(1_000_001_000_000),
    );
    assert_eq!(with_nan_ran, Some(Duration::from_millis(2)));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_init_array_records_image_start_boottime() {
    assert!(launch::image_start_boottime_ns().is_some(), ".init_array constructor should record CLOCK_BOOTTIME");
    assert!(launch::process_age().is_some(), "process_age should return Some on Linux");
}

#[test]
fn a_memo_over_a_differently_keyed_root_warns_once_per_site() {
    let _clock = FakeStallClock::new();
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        let same = crate::memo("same", 0, || col().key("same"));
        let renamed = crate::memo("outer", 0, || col().key("inner"));
        col().child(same).child(renamed)
    }
    let mut rt = Runtime::new(0u32, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|n, _| *n += 1);
    rt.frame(1.0 / 60.0);
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("\"outer\"") && log[0].contains("\"inner\""), "{}", log[0]);
    assert!(rt.find("outer").is_some() && rt.find("inner").is_none());
}

#[test]
fn a_memo_id_reused_in_one_build_warns_once_per_site() {
    let _clock = FakeStallClock::new();
    take_log();
    let dup_line = line!() + 4;
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        col().children([
            col().key("a").child(crate::memo("dup", 0, || col().key("dup"))),
            col().key("b").child(crate::memo("dup", 0, || col().key("dup"))),
        ])
    }
    let mut rt = Runtime::new(0u32, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|n, _| *n += 1);
    rt.frame(1.0 / 60.0);
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].contains("\"dup\"")
            && log[0].contains("uncached")
            && log[0].contains(&format!("{}:{dup_line}:", file!()))
            && !log[0].contains("memo.rs")
            && log[0].contains("RUNE_PERF_WARN=0"),
        "{}",
        log[0]
    );
}

#[test]
fn a_memo_id_reused_in_a_loop_warns_once_and_distinct_sites_warn_separately() {
    let _clock = FakeStallClock::new();
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        let mut children: Vec<El> = (0..4)
            .map(|i| col().key(format!("r{i}")).child(crate::memo("loop-dup", 0, col)))
            .collect();
        children.push(col().key("extra").child(crate::memo("loop-dup", 0, || col().key("other"))));
        col().children(children)
    }
    let mut rt = Runtime::new(0u32, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|n, _| *n += 1);
    rt.frame(1.0 / 60.0);
    let log = take_log();
    // 1 warning for the loop call site, 1 for the extra call site's id collision, and 1 for the
    // extra call site's root key replacement (proving memo_id_reused and memo_key_replaced use
    // distinct deduplication keys).
    assert_eq!(log.len(), 3, "{log:?}");
    assert_eq!(log.iter().filter(|m| m.contains("already used in this build")).count(), 2, "{log:?}");
    assert_eq!(log.iter().filter(|m| m.contains("replaced its root's key")).count(), 1, "{log:?}");
}

#[test]
fn memo_id_reused_respects_rune_perf_warn_zero() {
    use std::ffi::OsStr;
    assert!(enabled_for(None));
    assert!(enabled_for(Some(OsStr::new("1"))));
    assert!(!enabled_for(Some(OsStr::new("0"))));

    let _clock = FakeStallClock::new();
    take_log();
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        col().children([
            col().key("a").child(crate::memo("silenced-dup", 0, col)),
            col().key("b").child(crate::memo("silenced-dup", 0, col)),
        ])
    }
    let mut rt = Runtime::new(0u32, view, (200.0, 200.0), Env::new(true, 1.0));
    {
        let _off = FakeEnabled::new(enabled_for(Some(OsStr::new("0"))));
        rt.frame(0.0);
        assert_eq!(take_log(), Vec::<String>::new(), "RUNE_PERF_WARN=0 silences memo_id_reused");
    }
    {
        let _on = FakeEnabled::new(true);
        rt.update(|n, _| *n += 1);
        rt.frame(1.0 / 60.0);
        let log = take_log();
        assert_eq!(log.len(), 1, "being silenced once does not suppress future enabled runs: {log:?}");
        assert!(log[0].contains("\"silenced-dup\""), "{}", log[0]);
    }
}

#[test]
fn equal_memo_ids_under_distinct_enclosing_memos_stay_quiet_and_same_scope_warns() {
    let _clock = FakeStallClock::new();
    take_log();
    fn quiet_view(_: &u32, _: &mut Cx<u32>) -> El {
        col().children([
            crate::memo("first", 0, || col().child(crate::memo("header", 0, col))),
            crate::memo("second", 0, || col().child(crate::memo("header", 0, col))),
        ])
    }
    let mut rt = Runtime::new(0u32, quiet_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|n, _| *n += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(take_log(), Vec::<String>::new());

    let nested_line = line!() + 5;
    fn nested_dup_view(_: &u32, _: &mut Cx<u32>) -> El {
        crate::memo("outer-scope", 0, || {
            col().children([
                col().key("a").child(crate::memo("header", 0, col)),
                col().key("b").child(crate::memo("header", 0, col)),
            ])
        })
    }
    let mut rt = Runtime::new(0u32, nested_dup_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let log = take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].contains("\"outer-scope/header\"")
            && log[0].contains(&format!("{}:{nested_line}:", file!())),
        "{}",
        log[0]
    );
}

#[test]
fn memo_with_hash_and_region_id_reuse_warn_at_caller_sites() {
    let _clock = FakeStallClock::new();
    take_log();
    let hash_line = line!() + 5;
    let region_line = line!() + 6;
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        col().children([
            col().key("h1").child(crate::memo::memo_with_hash("hash-dup", 1, col)),
            col().key("h2").child(crate::memo::memo_with_hash("hash-dup", 1, col)),
            col().key("r1").child(crate::memo::region("region-dup", col)),
            col().key("r2").child(crate::memo::region("region-dup", col)),
        ])
    }
    let mut rt = Runtime::new(0u32, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let log = take_log();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(
        log[0].contains("\"hash-dup\"")
            && log[0].contains(&format!("{}:{hash_line}:", file!()))
            && !log[0].contains("memo.rs"),
        "{}",
        log[0]
    );
    assert!(
        log[1].contains("\"region-dup\"")
            && log[1].contains(&format!("{}:{region_line}:", file!()))
            && !log[1].contains("region.rs")
            && !log[1].contains("memo.rs"),
        "{}",
        log[1]
    );
}

#[test]
fn live_text_ignored_warns_once_per_site_with_caller_location_and_reason() {
    let _clock = FakeStallClock::new();
    take_log();

    struct State {
        tick: u32,
        live: crate::LiveText,
        edit: crate::TextEdit,
        positioned: crate::PositionedText,
        run: crate::text::Run,
    }

    let base = line!();

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = crate::TextStyle::new(14.0, 400.0);
        let hi = crate::Color { r: 0.9, g: 0.8, b: 0.1, a: 1.0 };
        col()
            .size(300.0, 300.0)
            .child(
                crate::text("spanned").key("spanned")
                    .spans(vec![crate::Span { start: 0, end: 4, weight: Some(700.0), ..Default::default() }])
                    .live_text(&s.live),
            )
            .child(crate::text("link").key("link").link(crate::Link::new(0..4, "https://example.com")).live_text(&s.live))
            .child(crate::text("pill").key("pill").pill(0..4, crate::PillStyle::default()).live_text(&s.live))
            .child(crate::text("hi").key("hi").text_highlight(crate::TextHighlight::new(0..2, hi)).live_text(&s.live))
            .child(crate::text("rev").key("rev").reveal(0.2).live_text(&s.live))
            .child(crate::text("sec1").key("sec1").secure().live_text(&s.live))
            .child(crate::text("sec2").key("sec2").live_text(&s.live).secure())
            .child(crate::positioned_text(&s.positioned).key("pos").size(60.0, 20.0).live_text(&s.live))
            .child(crate::text("fam").key("fam").span_family(0..3, "monospace").live_text(&s.live))
            .child(crate::text("adv").key("adv").advance_in(&s.run, 0).live_text(&s.live))
            .child(crate::text_input(&s.edit, style).key("input").live_text(&s.live))
            .child(crate::el().key("box").size(20.0, 20.0).live_text(&s.live))
    }

    let state = State {
        tick: 0,
        live: crate::LiveText::new("updated"),
        edit: crate::TextEdit::new("hello"),
        positioned: crate::PositionedText::new("ab", vec![[0.0, 0.0, 8.0, 12.0], [8.0, 0.0, 8.0, 12.0]]),
        run: crate::text::Run::new("adv"),
    };
    let mut rt = Runtime::new(state, view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let log = take_log();

    let expected: &[(u32, &str)] = &[
        (base + 10, "rich `.spans(..)`"),
        (base + 12, "inline `.link(..)`"),
        (base + 13, "inline `.pill(..)`"),
        (base + 14, "`.text_highlight(..)`"),
        (base + 15, "streaming `.reveal(..)`"),
        (base + 16, "marked `.secure()`"),
        (base + 17, "marked `.secure()`"),
        (base + 18, "`positioned_text`"),
        (base + 19, "`.span_family(..)`"),
        (base + 20, "`.advance_in(..)`"),
        (base + 21, "editable text field"),
        (base + 22, "not a text element"),
    ];
    assert_eq!(log.len(), expected.len(), "expected {} warnings, got {log:?}", expected.len());
    for &(line, reason) in expected {
        let loc = format!("{}:{line}:", file!());
        assert!(
            log.iter().any(|entry| {
                entry.contains(&loc)
                    && entry.contains(reason)
                    && entry.contains("bind a plain `text(..)`")
                    && !entry.contains("el/text.rs")
                    && !entry.contains("el\\text.rs")
                    && !entry.contains("flatten.rs")
            }),
            "missing warning for {loc} ({reason}) in {log:?}"
        );
    }

    // Rebuilding across subsequent frames must stay silent (deduplicated per call site).
    for step in 1..=5 {
        rt.update(|s, _| s.tick = step);
        rt.frame(step as f64 / 60.0);
    }
    assert_eq!(take_log(), Vec::<String>::new(), "repeat commits must not re-warn");
}

#[test]
fn live_text_supported_modifiers_do_not_warn() {
    let _clock = FakeStallClock::new();
    take_log();

    struct State {
        live: crate::LiveText,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(200.0, 200.0)
            .child(crate::text("00:00").key("plain").live_text(&s.live))
            .child(crate::text("wrap").key("wrap").size(100.0, 40.0).wrap().live_text(&s.live))
            .child(crate::text("clamp").key("clamp").size(100.0, 40.0).max_lines(2).live_text(&s.live))
            .child(crate::text("trunc").key("trunc").size(80.0, 20.0).truncate().live_text(&s.live))
            .child(crate::text("mid").key("mid").size(80.0, 20.0).truncate_middle().live_text(&s.live))
            .child(crate::text("head").key("head").size(80.0, 20.0).truncate_head().live_text(&s.live))
            .child(crate::text("fade").key("fade").size(80.0, 20.0).truncate_fade().live_text(&s.live))
            .child(crate::text("case").key("case").text_case(crate::TextCase::Uppercase).live_text(&s.live))
            .child(crate::text("feat").key("feat").font_features([(*b"tnum", 1)]).live_text(&s.live))
            .child(crate::text("chip ").key("chip").inline(5, crate::text::InlineBox::new(10.0, 10.0), crate::el().size(10.0, 10.0)).live_text(&s.live))
    }

    let mut rt = Runtime::new(State { live: crate::LiveText::new("initial") }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.state.live.set("updated live content that is longer than eighty points");
    rt.frame(1.0 / 60.0);
    assert_eq!(take_log(), Vec::<String>::new(), "supported live_text modifiers must stay silent");
}

#[test]
fn live_text_ignored_respects_rune_perf_warn_zero() {
    use std::ffi::OsStr;

    let _clock = FakeStallClock::new();
    take_log();

    struct State {
        tick: u32,
        live: crate::LiveText,
        edit: crate::TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = crate::TextStyle::new(14.0, 400.0);
        col()
            .size(200.0, 200.0)
            .child(
                crate::text("spanned").key("spanned")
                    .spans(vec![crate::Span { start: 0, end: 4, weight: Some(700.0), ..Default::default() }])
                    .live_text(&s.live),
            )
            .child(crate::text_input(&s.edit, style).key("input").live_text(&s.live))
            .child(crate::el().key("box").size(10.0, 10.0).live_text(&s.live))
    }

    let state = State {
        tick: 0,
        live: crate::LiveText::new("next"),
        edit: crate::TextEdit::new("hello"),
    };
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 1.0));
    {
        let _off = FakeEnabled::new(enabled_for(Some(OsStr::new("0"))));
        rt.frame(0.0);
        assert_eq!(take_log(), Vec::<String>::new(), "RUNE_PERF_WARN=0 silences live_text_ignored");
    }
    {
        let _on = FakeEnabled::new(true);
        rt.update(|s, _| s.tick += 1);
        rt.frame(1.0 / 60.0);
        let log = take_log();
        assert_eq!(log.len(), 3, "re-enabling after suppression still warns once per site: {log:?}");
    }
}

#[test]
fn text_wrap_ignored_warns_once_per_site_for_wrap_set_wrap_and_wrap_anywhere() {
    let _clock = FakeStallClock::new();
    take_log();

    let edit = crate::TextEdit::new("hello");
    let style = crate::TextStyle::new(14.0, 400.0);
    // Valid text elements stay silent, including single_line().wrap_anywhere().
    let _ = crate::text("plain").wrap();
    let mut t = crate::text("inplace");
    t.set_wrap();
    let _ = crate::rich("styled", vec![]).wrap();
    let _ = crate::text("any").wrap_anywhere();
    let _ = crate::text_input(&edit, style).wrap();
    let _ = crate::text_input(&edit, style).single_line().wrap_anywhere();
    assert_eq!(take_log(), Vec::<String>::new(), "text elements must not warn");

    // Non-text elements warn once per call site with exact caller file:line, method, and hint.
    let base = line!();
    for _ in 0..3 {
        let _ = row().wrap();
        let mut b = col();
        b.set_wrap();
        let _ = crate::el().wrap_anywhere();
    }
    let log = take_log();
    let expected: &[(u32, &str)] = &[
        (base + 2, "`.wrap()`"),
        (base + 4, "`.set_wrap()`"),
        (base + 5, "`.wrap_anywhere()`"),
    ];
    assert_eq!(log.len(), expected.len(), "expected 3 deduplicated warnings, got {log:?}");
    for &(line, method) in expected {
        let loc = format!("{}:{line}:", file!());
        assert!(
            log.iter().any(|entry| {
                entry.contains(&loc)
                    && entry.contains(method)
                    && entry.contains(".flex_wrap()")
                    && !entry.contains("wrap.rs")
            }),
            "missing warning for {loc} ({method}) in {log:?}"
        );
    }

    // RUNE_PERF_WARN=0 (FakeEnabled(false)) silences fresh call sites.
    let _off = FakeEnabled::new(false);
    let _ = row().wrap();
    let mut c = crate::el();
    c.set_wrap();
    let _ = col().wrap_anywhere();
    assert_eq!(take_log(), Vec::<String>::new(), "FakeEnabled(false) must silence warnings");
}
