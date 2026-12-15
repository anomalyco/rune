use std::time::Duration;

use super::{TIMER_FRAME_STALL, TimerFrame, TimerFrameEvent};
use crate::time::Instant;

/// `TimerFrame` as dev had it, field for field and branch for branch: the reference the
/// enum is walked against. It calls nothing of the enum's.
#[derive(Clone, Copy, Default)]
struct DevTimerFrame {
    owed: Option<Instant>,
    quiet: bool,
}

impl DevTimerFrame {
    fn asked_quiet(&mut self, now: Instant) {
        self.owed.get_or_insert(now);
        self.quiet = true;
    }
    fn stalled_again(&mut self, now: Instant) { self.owed = Some(now); }
    fn drawn(&mut self) { self.owed = None; }
    fn no_longer_quiet(&mut self) { self.quiet = false; }
    fn quiet(&self) -> bool { self.quiet }
    fn take_quiet(&mut self) -> bool { std::mem::take(&mut self.quiet) }
    fn stalled(&self, now: Instant) -> bool {
        self.owed.is_some_and(|asked| now >= asked + TIMER_FRAME_STALL)
    }
    fn wait(&self, due: Option<Instant>, now: Instant) -> Option<Instant> {
        match (due, self.owed) {
            (Some(due), Some(asked)) if due <= now => Some(asked + TIMER_FRAME_STALL),
            (due, _) => due,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Ev {
    AskedQuiet,
    StalledAgain,
    Drawn,
    NoLongerQuiet,
    TakeQuiet,
}

const ALPHABET: [Ev; 5] = [Ev::AskedQuiet, Ev::StalledAgain, Ev::Drawn, Ev::NoLongerQuiet, Ev::TakeQuiet];

/// Every sequence of up to `len` events over `ALPHABET`.
fn walk(len: usize, mut each: impl FnMut(&[Ev])) {
    fn go(seq: &mut Vec<Ev>, len: usize, each: &mut dyn FnMut(&[Ev])) {
        each(seq);
        if seq.len() == len { return; }
        for ev in ALPHABET {
            seq.push(ev);
            go(seq, len, each);
            seq.pop();
        }
    }
    go(&mut Vec::new(), len, &mut each);
}

/// Everything a host reads of the frame, at times on either side of each ask's stall bound.
fn observe(state: &TimerFrame, dev: &DevTimerFrame, base: Instant, seq: &[Ev]) {
    assert_eq!(state.quiet(), dev.quiet(), "quiet after {seq:?}");
    for later in 0..8u32 {
        let now = base + Duration::from_millis(100) * later + TIMER_FRAME_STALL * (later % 2);
        assert_eq!(state.stalled(now), dev.stalled(now), "stalled at +{later} after {seq:?}");
        for due in [None, Some(base), Some(now), Some(now + Duration::from_secs(9))] {
            assert_eq!(state.wait(due, now), dev.wait(due, now), "wait({due:?}) at +{later} after {seq:?}");
        }
    }
}

/// Each event lands at its own time, so a state that kept the wrong ask time shows in
/// `stalled` or `wait`; the two are compared after every event.
#[test]
fn a_timer_frame_steps_as_dev_s_owed_and_quiet_fields_did_on_every_sequence() {
    let base = crate::time::now();
    let mut cases = 0;
    walk(6, |seq| {
        cases += 1;
        let (mut state, mut dev) = (TimerFrame::default(), DevTimerFrame::default());
        observe(&state, &dev, base, seq);
        for (i, ev) in seq.iter().enumerate() {
            let now = base + Duration::from_millis(100) * (i as u32 + 1);
            match ev {
                Ev::AskedQuiet => { state.asked_quiet(now); dev.asked_quiet(now); }
                Ev::StalledAgain => { state.stalled_again(now); dev.stalled_again(now); }
                Ev::Drawn => { state.drawn(); dev.drawn(); }
                Ev::NoLongerQuiet => { state.no_longer_quiet(); dev.no_longer_quiet(); }
                Ev::TakeQuiet => assert_eq!(state.take_quiet(), dev.take_quiet(), "take_quiet at {i} of {seq:?}"),
            }
            observe(&state, &dev, base, &seq[..=i]);
        }
    });
    assert_eq!(cases, (0..=6u32).map(|n| 5usize.pow(n)).sum::<usize>(), "every sequence walked");
}

#[test]
fn a_quiet_ask_outlives_a_draw_that_returns_before_its_decision() {
    let now = crate::time::now();
    let mut frame = TimerFrame::default();
    frame.asked_quiet(now);
    assert_eq!(frame, TimerFrame::QuietPending { asked: now });
    frame.drawn();
    assert_eq!(frame, TimerFrame::QuietLatched, "nothing is owed, yet the next decision is still quiet");
    assert!(!frame.stalled(now + TIMER_FRAME_STALL));
    assert!(frame.take_quiet(), "the later frame decides quiet");
    assert_eq!(frame, TimerFrame::Idle);
    assert!(!frame.take_quiet(), "and only once");
}

#[test]
fn a_window_event_keeps_the_owed_frame_but_draws_it_in_full() {
    let now = crate::time::now();
    let mut frame = TimerFrame::default();
    frame.asked_quiet(now);
    super::step_timer_frame(&mut frame, TimerFrameEvent::NoLongerQuiet);
    assert_eq!(frame, TimerFrame::Owed { asked: now });
    assert!(frame.stalled(now + TIMER_FRAME_STALL), "the stall bound still runs from the first ask");
    frame.asked_quiet(now + Duration::from_millis(5));
    assert_eq!(frame, TimerFrame::QuietPending { asked: now }, "a later ask keeps the first ask's time");
}

fn surface_config_sized(width: u32, height: u32) -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width,
        height,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 1,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

#[test]
fn configure_size_validation_rejects_zero_dimensions_as_refused() {
    use crate::window::surface::configure::{ConfigureErrorKind, validate_config_size};

    for (w, h) in [(0, 0), (0, 600), (800, 0)] {
        let err = validate_config_size(&surface_config_sized(w, h)).unwrap_err();
        assert_eq!(err.kind, ConfigureErrorKind::Refused, "{w}x{h} must fail as Refused");
        assert!(err.message.contains(&format!("{w}x{h}")), "message names dims: {}", err.message);
    }
    assert!(validate_config_size(&surface_config_sized(800, 600)).is_ok());
}

#[test]
fn acquire_checked_skips_zero_sized_surface_as_occluded_and_recovers_on_nonzero() {
    use std::sync::Arc;
    use super::{Missed, acquire_checked_with};
    use crate::frame::surface_stats::SurfaceMeter;

    let mut meter = SurfaceMeter::new("zero-size", Arc::default());
    let mut get_calls = 0u32;
    let mut configure_calls = 0u32;

    for (w, h) in [(0, 0), (0, 480), (640, 0)] {
        let cfg = surface_config_sized(w, h);
        let res: Result<(), Missed> = acquire_checked_with(
            false,
            &cfg,
            true,
            1,
            &mut meter,
            false,
            false,
            || {
                get_calls += 1;
                Ok(())
            },
            || {
                configure_calls += 1;
                Ok(())
            },
        );
        assert_eq!(res, Err(Missed::Occluded), "{w}x{h} must skip as Occluded");
    }
    assert_eq!(get_calls, 0, "zero-sized acquire must never call get_current_texture");
    assert_eq!(configure_calls, 0, "zero-sized acquire must never trigger reconfigure");
    assert_eq!(meter.totals().occluded, 3);
    assert_eq!(meter.totals().outdated, 0, "zero-sized acquire must not count as Unconfigured/Outdated");

    // Once dimensions return to non-zero, acquisition succeeds cleanly on the first attempt.
    let valid = surface_config_sized(640, 480);
    let res: Result<&'static str, Missed> = acquire_checked_with(
        false,
        &valid,
        true,
        1,
        &mut meter,
        false,
        false,
        || {
            get_calls += 1;
            Ok("frame")
        },
        || {
            configure_calls += 1;
            Ok(())
        },
    );
    assert_eq!(res, Ok("frame"));
    assert_eq!(get_calls, 1);
    assert_eq!(configure_calls, 0);
    assert_eq!(meter.totals().configures, 0);
}

#[test]
fn acquire_checked_counts_only_successful_outdated_reconfigures() {
    use std::sync::Arc;
    use super::{Missed, acquire_checked_with};
    use crate::frame::surface_stats::SurfaceMeter;

    let valid = surface_config_sized(640, 480);
    let mut meter = SurfaceMeter::new("outdated-count", Arc::default());

    // 1. Outdated once, reconfigure succeeds, retry succeeds -> configures == 1.
    let mut attempts = 0u32;
    let res = acquire_checked_with(
        false,
        &valid,
        true,
        1,
        &mut meter,
        false,
        false,
        || {
            attempts += 1;
            if attempts == 1 { Err(Missed::Outdated) } else { Ok("frame") }
        },
        || Ok(()),
    );
    assert_eq!(res, Ok("frame"));
    assert_eq!(meter.totals().configures, 1);

    // 2. Outdated with reconfigures == 0, final reconfigure succeeds -> configures == 2.
    let res: Result<&str, Missed> = acquire_checked_with(
        false,
        &valid,
        true,
        0,
        &mut meter,
        false,
        false,
        || Err(Missed::Outdated),
        || Ok(()),
    );
    assert_eq!(res, Err(Missed::Outdated));
    assert_eq!(meter.totals().configures, 2);

    // 3. Outdated where reconfigure fails -> configures stays 2.
    let res: Result<&str, Missed> = acquire_checked_with(
        false,
        &valid,
        true,
        1,
        &mut meter,
        false,
        false,
        || Err(Missed::Outdated),
        || Err("refused".to_owned()),
    );
    assert_eq!(res, Err(Missed::Unconfigured));
    assert_eq!(meter.totals().configures, 2);
}

#[test]
fn timer_wants_frame_keeps_f32_display_rate_loops_locked_to_display_link() {
    use crate::{Env, Runtime, el};

    let mut rt = Runtime::new((), |_: &(), _| el(), (100.0, 100.0), Env::new(true, 1.0));
    rt.core_mut().wall_start = Some(crate::time::now());
    rt.frame(0.0);
    // A 60 fps loop computes its period in f32 (1.0_f32 / 60.0_f32 = 16.666668 ms), slightly
    // exceeding CoreVideo's integer-rounded 16.666666 ms display period by ~2 us.
    let f32_60hz = Duration::from_secs_f64(f64::from(1.0_f32 / 60.0_f32));
    rt.update_if(|_, tx| { tx.wake_after(f32_60hz); false });
    rt.core_mut().schedule_pending_wakes();
    let due = super::wall_wake_deadline_core(rt.core()).expect("wake scheduled");
    // Display link next tick is 100 us earlier than due: within TIMER_TICK_SLACK (500 us).
    assert!(super::timer_wants_frame_core(rt.core(), Some(due - Duration::from_micros(100))));
    // A genuinely slower timer (e.g. 50 ms ahead of next tick) must not keep the display link active.
    assert!(!super::timer_wants_frame_core(rt.core(), Some(due - Duration::from_millis(50))));
}

#[test]
fn acquire_checked_counts_native_metal_occluded_as_skipped_not_failed() {
    use std::sync::Arc;
    use super::{Missed, acquire_checked_with};
    use crate::frame::surface_stats::SurfaceMeter;

    let valid = surface_config_sized(640, 480);
    let mut meter = SurfaceMeter::new("native-metal-occ", Arc::default());
    let res: Result<(), Missed> = acquire_checked_with(
        false,
        &valid,
        true,
        1,
        &mut meter,
        false,
        true,
        || Err(Missed::Occluded),
        || Ok(()),
    );
    assert_eq!(res, Err(Missed::Occluded));
    assert_eq!(meter.totals().skipped, 1);
    assert_eq!(meter.totals().failed(), 0);

    let res: Result<(), Missed> = acquire_checked_with(
        false,
        &valid,
        true,
        1,
        &mut meter,
        false,
        true,
        || Err(Missed::Timeout),
        || Ok(()),
    );
    assert_eq!(res, Err(Missed::Timeout));
    assert_eq!(meter.totals().skipped, 1);
    assert_eq!(meter.totals().timeouts, 1);
}

#[test]
fn acquire_slot_busy_counts_as_skipped_while_next_drawable_nil_counts_as_timeout() {
    use std::sync::Arc;
    use super::{Missed, TimeoutCause, acquire_checked_with_timeout_cause};
    use crate::frame::surface_stats::SurfaceMeter;

    let valid = surface_config_sized(640, 480);
    let mut meter = SurfaceMeter::new("slot-busy", Arc::default());
    let mut cause = None;

    let res: Result<(), Missed> = acquire_checked_with_timeout_cause(
        false,
        &valid,
        true,
        1,
        &mut meter,
        false,
        true,
        Some(&mut cause),
        || Err(Missed::Timeout),
        || TimeoutCause::SlotBusy,
        || Ok(()),
    );
    assert_eq!(res, Err(Missed::Timeout));
    assert_eq!(cause, Some(TimeoutCause::SlotBusy));
    assert_eq!(meter.totals().skipped, 1, "expected GPU-slot pressure counts as skipped");
    assert_eq!(meter.totals().timeouts, 0, "expected GPU-slot pressure must not count as timeout");

    let res: Result<(), Missed> = acquire_checked_with_timeout_cause(
        false,
        &valid,
        true,
        1,
        &mut meter,
        false,
        true,
        Some(&mut cause),
        || Err(Missed::Timeout),
        || TimeoutCause::NextDrawableNil,
        || Ok(()),
    );
    assert_eq!(res, Err(Missed::Timeout));
    assert_eq!(cause, Some(TimeoutCause::NextDrawableNil));
    assert_eq!(meter.totals().timeouts, 1, "nextDrawable nil counts as a real timeout");
}

#[test]
fn acquire_reconfigure_failure_emits_surface_configure_failed_and_recovery_resets_window() {
    use std::sync::{Arc, Mutex};
    use super::{Missed, acquire_checked_with};
    use crate::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};
    use crate::frame::surface_stats::SurfaceMeter;

    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            crate::sync::lock_unpoisoned(&sink).push(diag.clone());
        }
    });

    let valid = surface_config_sized(640, 480);
    let mut meter = SurfaceMeter::new("pacing-win", Arc::default());

    let res: Result<(), Missed> = acquire_checked_with(
        false,
        &valid,
        true,
        1,
        &mut meter,
        false,
        false,
        || Err(Missed::Outdated),
        || Err("swapchain refused".into()),
    );
    assert_eq!(res, Err(Missed::Unconfigured));
    {
        let list = crate::sync::lock_unpoisoned(&seen);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].subsystem(), DiagnosticSubsystem::Surface);
        assert_eq!(list[0].severity(), DiagnosticSeverity::Error);
        assert_eq!(list[0].code(), DiagnosticCode::SurfaceConfigureFailed);
        assert_eq!(list[0].window(), Some("pacing-win"));
        assert!(list[0].message().contains("swapchain refused"));
    }

    // A successful reconfigure resets this window's dedup bucket so a later identical failure surfaces.
    let mut attempts = 0u8;
    let recovered: Result<(), Missed> = acquire_checked_with(
        false,
        &valid,
        true,
        1,
        &mut meter,
        false,
        false,
        || {
            attempts += 1;
            if attempts == 1 { Err(Missed::Outdated) } else { Ok(()) }
        },
        || Ok(()),
    );
    assert_eq!(recovered, Ok(()));

    let again: Result<(), Missed> = acquire_checked_with(
        false,
        &valid,
        true,
        0,
        &mut meter,
        false,
        false,
        || Err(Missed::Outdated),
        || Err("swapchain refused".into()),
    );
    assert_eq!(again, Err(Missed::Unconfigured));
    assert_eq!(crate::sync::lock_unpoisoned(&seen).len(), 2);
}

#[test]
fn windows_qpc_validation_rejects_bogus_samples_and_falls_back_to_60hz_without_panicking() {
    use super::super::poll_pace::{
        dwm_grid_from_raw, next_vblank_from_raw, validated_refresh_interval,
    };

    let now = crate::time::now();
    let freq = 10_000_000i64; // 10 MHz
    let p60 = 166_667u64;

    // Zero qpcVBlank, non-positive qpc_now, wrapped > i64::MAX, future > period, stale > 1 s,
    // absurd periods (1 Hz RDP sentinel, 0, i64::MAX), and absurd frequencies all fall back
    // cleanly to 60 Hz TIMER_FRAME without panicking.
    let invalid_cases = [
        (i64::MAX / 2, freq, 0u64, p60, 60u32, 1u32),
        (0, freq, 1_000_000, p60, 60, 1),
        (-10, freq, 1_000_000, p60, 60, 1),
        (1_000_000, freq, i64::MAX as u64 + 1, p60, 60, 1),
        (1_000_000, freq, 1_000_000, i64::MAX as u64 + 1, 60, 1),
        (1_000_000, freq, 1_500_000, p60, 60, 1),         // +50 ms future (> 16.67 ms period)
        (50_000_000, freq, 30_000_000, p60, 60, 1),       // -2 s stale (> 1 s)
        (1_000_000, freq, 1_000_000, 10_000_000, 1, 1),   // 1 Hz RDP sentinel
        (1_000_000, freq, 1_000_000, 290, 0, 0),          // 29 us period, no rateRefresh
        (1_000_000, freq, 1_000_000, i64::MAX as u64, 0, 0),
        (1_000_000, 0, 1_000_000, p60, 60, 1),            // zero freq
        (1_000_000, -10_000_000, 1_000_000, p60, 60, 1),  // negative freq
        (1_000_000, 1, 1_000_000, p60, 60, 1),            // absurd 1 Hz freq
        (1_000_000, i64::MAX, 1_000_000, p60, 60, 1),     // absurd huge freq
    ];
    for (qpc_now, qpc_freq, qpc_vblank, qpc_period, r_num, r_den) in invalid_cases {
        assert_eq!(
            dwm_grid_from_raw(now, qpc_now, qpc_freq, qpc_vblank, qpc_period, r_num, r_den),
            None,
            "invalid QPC sample ({qpc_now}, {qpc_freq}, {qpc_vblank}, {qpc_period}, {r_num}/{r_den}) must be rejected"
        );
        assert_eq!(
            next_vblank_from_raw(now, qpc_now, qpc_freq, qpc_vblank, qpc_period, r_num, r_den),
            now + super::TIMER_FRAME
        );
    }

    // Valid past and immediate upcoming (<= 1 period) vblanks snap cleanly into the future
    // without skipping a full refresh or returning a 0 ns spin.
    let next_past = next_vblank_from_raw(now, 1_000_000, freq, 950_000, p60, 60, 1);
    assert!(next_past > now + Duration::from_millis(10) && next_past < now + Duration::from_millis(13));
    let next_upcoming = next_vblank_from_raw(now, 1_000_000, freq, 1_050_000, p60, 60, 1);
    assert_eq!(next_upcoming, now + Duration::from_millis(5));

    // Refresh-rate validator rejects unknown, 0, 1 Hz RDP sentinel, sub-10 Hz, and >1000 Hz.
    assert_eq!(validated_refresh_interval(None), super::TIMER_FRAME);
    assert_eq!(validated_refresh_interval(Some(0)), super::TIMER_FRAME);
    assert_eq!(validated_refresh_interval(Some(1_000)), super::TIMER_FRAME);
    assert_eq!(validated_refresh_interval(Some(5_000)), super::TIMER_FRAME);
    assert_eq!(validated_refresh_interval(Some(2_000_000)), super::TIMER_FRAME);
    assert_eq!(
        validated_refresh_interval(Some(120_000)),
        Duration::from_nanos(1_000_000_000_000 / 120_000)
    );
}
