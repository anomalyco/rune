//! Host-runnable tests for Android first-paint reliability (`needs_first_frame`, bounded retry
//! scheduling on missed initial frames, resume/resize recovery, and `RuneView` `Callback2`
//! wiring).

use super::first_paint::FIRST_FRAME_RETRY_DELAYS_SECS;
use super::{Effect, Event, State, step};

fn run(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

fn frame_done(drew: bool, animating: bool, wake_after_secs: Option<f64>) -> Event {
    Event::FrameDone {
        drew,
        animating,
        wake_after_secs,
        editor: None,
        ime_restart: false,
        field_tap: false,
    }
}

#[test]
fn missed_first_frames_schedule_bounded_retries_and_clear_once_presented() {
    let mut s = State::default();
    run(&mut s, Event::Started);
    run(&mut s, Event::Resumed);
    let created = run(
        &mut s,
        Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true },
    );
    assert!(created.contains(&Effect::ScheduleFrame));
    assert!(s.needs_first_frame(), "newly attached surface owes its first presented frame");

    // Simulate slow software Vulkan where EmbedSurfaceHealth gives up (`drew == false`, `animating == false`):
    // machine must keep scheduling bounded backoff wakes instead of going silently black.
    for (idx, &expected_delay) in FIRST_FRAME_RETRY_DELAYS_SECS.iter().enumerate() {
        assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame], "attempt {idx}");
        let after_miss = run(&mut s, frame_done(false, false, None));
        assert_eq!(
            after_miss,
            [Effect::ScheduleWakeAfter(expected_delay)],
            "missed first frame {idx} must schedule bounded retry delay {expected_delay}s",
        );
        assert!(s.needs_first_frame());
        assert_eq!(run(&mut s, Event::Wake), [Effect::ScheduleFrame]);
    }

    // Once all bounded retries are exhausted, a permanently broken surface stops spinning.
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert!(
        run(&mut s, frame_done(false, false, None)).is_empty(),
        "exhausted first-frame retries must stop spinning",
    );
    assert!(s.needs_first_frame());

    // A follow-up Resumed while still unpresented resets the retry budget and immediately schedules
    // a Choreographer frame without emitting a duplicate SetActive(true).
    assert_eq!(run(&mut s, Event::Resumed), [Effect::ScheduleFrame]);
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);

    // First presented frame clears needs_first_frame and settles idle.
    assert!(run(&mut s, frame_done(true, false, None)).is_empty());
    assert!(!s.needs_first_frame());

    // Subsequent missed frame after first paint has succeeded does not trigger first-frame retries.
    assert_eq!(run(&mut s, Event::Wake), [Effect::ScheduleFrame]);
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert!(run(&mut s, frame_done(false, false, None)).is_empty());
}

#[test]
fn surface_created_before_resumed_and_zero_size_resize_reliably_schedule_first_frame() {
    // 1. SurfaceCreated -> Resumed ordering.
    let mut s = State::default();
    run(&mut s, Event::Started);
    let created = run(
        &mut s,
        Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true },
    );
    assert!(!created.contains(&Effect::ScheduleFrame), "cannot draw before Resumed");
    assert!(s.needs_first_frame());
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true), Effect::ScheduleFrame]);

    // If Frame races with Pause before DrawFrame can run, pending_wake preserves the first paint.
    let paused = run(&mut s, Event::Paused);
    assert!(paused.contains(&Effect::CancelFrame));
    s.pending_wake = false;
    assert!(run(&mut s, Event::Frame).is_empty());
    assert!(s.pending_wake, "dropped Frame while unpresented must keep pending_wake set");
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true), Effect::ScheduleFrame]);

    // 2. Zero-size SurfaceCreated -> non-zero SurfaceChanged -> missed draw -> recovery.
    let mut z = State::default();
    run(&mut z, Event::Started);
    run(&mut z, Event::Resumed);
    let zero_created = run(
        &mut z,
        Event::SurfaceCreated { width_px: 0, height_px: 0, scale: 2.0, dark: true },
    );
    assert!(!zero_created.contains(&Effect::ScheduleFrame));
    assert!(z.needs_first_frame());

    let resized = run(&mut z, Event::SurfaceChanged { width_px: 720, height_px: 1280, scale: 2.0 });
    assert_eq!(
        resized,
        [Effect::ResizeSurface { viewport: (360.0, 640.0), scale: 2.0 }, Effect::ScheduleFrame],
    );
    assert_eq!(run(&mut z, Event::Frame), [Effect::DrawFrame]);
    // Earlier app timer (0.01s) beats the 0.05s retry delay; zero/negative app timer schedules immediately.
    assert_eq!(
        run(&mut z, frame_done(false, false, Some(0.01))),
        [Effect::ScheduleWakeAfter(0.01)],
    );
    assert_eq!(run(&mut z, Event::Wake), [Effect::ScheduleFrame]);
    assert_eq!(run(&mut z, Event::Frame), [Effect::DrawFrame]);
    assert!(run(&mut z, frame_done(true, false, None)).is_empty());
    assert!(!z.needs_first_frame());

    // Resizing to new dimensions requires a fresh presented frame; same-size SurfaceChanged keeps presented.
    let same = run(&mut z, Event::SurfaceChanged { width_px: 720, height_px: 1280, scale: 2.0 });
    assert!(same.contains(&Effect::ScheduleFrame));
    assert!(!z.needs_first_frame());
    assert_eq!(run(&mut z, Event::Frame), [Effect::DrawFrame]);
    assert!(run(&mut z, frame_done(true, false, None)).is_empty());

    let rotated = run(&mut z, Event::SurfaceChanged { width_px: 1280, height_px: 720, scale: 2.0 });
    assert!(rotated.contains(&Effect::ScheduleFrame));
    assert!(z.needs_first_frame(), "real resize must require a freshly presented frame");
}

#[test]
fn kotlin_surface_view_wires_callback2_redraw_needed_and_valid_surface_guards() {
    let view_src = include_str!("../../../../android/src/main/java/dev/rune/RuneView.kt");
    assert!(
        view_src.contains("SurfaceHolder.Callback2"),
        "RuneView must implement SurfaceHolder.Callback2 so Android surfaceRedrawNeeded wakes rendering",
    );
    assert!(
        view_src.contains("override fun surfaceRedrawNeeded(holder: SurfaceHolder)"),
        "RuneView must override surfaceRedrawNeeded(SurfaceHolder)",
    );
    let resume_start = view_src.find("fun onResume()").expect("RuneView.onResume");
    let resume_end = view_src[resume_start..].find("fun onPause()").expect("RuneView.onPause");
    let resume_slice = &view_src[resume_start..resume_start + resume_end];
    assert!(
        resume_slice.contains("if (!surfaceAttached && holder.surface.isValid)"),
        "RuneView.onResume must attach an already-valid surface if surfaceCreated was missed",
    );
}