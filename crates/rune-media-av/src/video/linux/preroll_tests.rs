use super::super::MediaStream;
use super::super::phases::LOAD_PATIENCE;
use super::gpu::{PCI_VENDOR_NVIDIA, RenderGpuInfo, prefers_playbin};
use super::lifecycle::{
    BUS_DRAIN_BATCH_LIMIT, LOCAL_PREROLL_RETRY_AFTER, PREROLL_TIMEOUT_ERROR, PlaybinChoice,
    PrerollAction, PrerollWatch, STILL_TIMEOUT, StillPrerollEvent, can_retry_stalled_preroll,
    device_switch_preroll, drain_bus_bounded, drive_still_preroll, is_local_seekable_source,
    should_use_playbin,
};
use super::state::ResolvedSource;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn local_seekable_source_classification() {
    let stream = MediaStream::from_bytes(Arc::from(&b"ID3"[..]), "audio/mpeg", "mp3");
    assert!(is_local_seekable_source(&ResolvedSource::AppSrc(stream)));
    assert!(is_local_seekable_source(&ResolvedSource::Uri("file:///tmp/clip.mp3".into())));
    assert!(is_local_seekable_source(&ResolvedSource::Uri("FILE:///tmp/clip.mp3".into())));

    for non_local in [
        "http://example.com/clip.mp3",
        "https://example.com/clip.mp3",
        "rtsp://example.com/live",
        "rtsps://example.com/live",
        "udp://example.com:5000",
        "file:relative.mp3",
        "",
    ] {
        assert!(
            !is_local_seekable_source(&ResolvedSource::Uri(non_local.into())),
            "expected non-local source: {non_local}",
        );
    }
}

#[test]
fn should_use_playbin_preserves_defaults_and_overrides_on_retry() {
    let sw = RenderGpuInfo { vendor_id: 0x10005, render_node: None };
    let nvidia = RenderGpuInfo {
        vendor_id: PCI_VENDOR_NVIDIA,
        render_node: Some("/dev/dri/renderD128".into()),
    };
    for gpu in [None, Some(&sw), Some(&nvidia)] {
        for skip_audio in [false, true] {
            assert_eq!(
                should_use_playbin(PlaybinChoice::Default, gpu, skip_audio),
                prefers_playbin(gpu, skip_audio),
            );
            assert!(should_use_playbin(PlaybinChoice::PreferPlaybin, gpu, skip_audio));
        }
    }

    assert!(can_retry_stalled_preroll(true, true));
    assert!(!can_retry_stalled_preroll(true, false));
    assert!(!can_retry_stalled_preroll(false, true));
    assert!(!can_retry_stalled_preroll(false, false));
}

#[test]
fn preroll_watch_local_retries_once_then_times_out_at_deadline() {
    let t0 = rune_core::time::now();
    for timeout in [STILL_TIMEOUT, LOAD_PATIENCE] {
        let mut watch = PrerollWatch::start(t0, timeout, true);
        assert_eq!(watch.playbin_choice(), PlaybinChoice::Default);
        assert_eq!(watch.poll(t0), PrerollAction::Wait);
        assert_eq!(
            watch.poll(t0 + LOCAL_PREROLL_RETRY_AFTER - Duration::from_millis(1)),
            PrerollAction::Wait,
        );
        assert_eq!(watch.playbin_choice(), PlaybinChoice::Default);

        assert_eq!(watch.poll(t0 + LOCAL_PREROLL_RETRY_AFTER), PrerollAction::RetryWithPlaybin);
        assert_eq!(watch.playbin_choice(), PlaybinChoice::PreferPlaybin);

        // Must never retry a second time before the overall deadline.
        assert_eq!(watch.poll(t0 + LOCAL_PREROLL_RETRY_AFTER * 2), PrerollAction::Wait);
        assert_eq!(watch.poll(t0 + timeout), PrerollAction::Wait);
        assert_eq!(watch.poll(t0 + timeout + Duration::from_nanos(1)), PrerollAction::TimedOut);
        assert_eq!(watch.poll(t0 + timeout + Duration::from_secs(1)), PrerollAction::TimedOut);
    }
}

#[test]
fn preroll_watch_remote_never_retries_and_times_out_at_deadline() {
    let t0 = rune_core::time::now();
    for timeout in [STILL_TIMEOUT, LOAD_PATIENCE] {
        let mut watch = PrerollWatch::start(t0, timeout, false);
        assert_eq!(watch.playbin_choice(), PlaybinChoice::Default);
        assert_eq!(watch.poll(t0 + LOCAL_PREROLL_RETRY_AFTER), PrerollAction::Wait);
        assert_eq!(watch.poll(t0 + LOCAL_PREROLL_RETRY_AFTER * 2), PrerollAction::Wait);
        assert_eq!(watch.poll(t0 + timeout), PrerollAction::Wait);
        assert_eq!(watch.playbin_choice(), PlaybinChoice::Default);
        assert_eq!(watch.poll(t0 + timeout + Duration::from_nanos(1)), PrerollAction::TimedOut);
    }
}

#[test]
fn preroll_watch_disarm_retry_keeps_deadline_and_handles_short_or_overshot_timers() {
    let t0 = rune_core::time::now();

    // Disarming retry after `AsyncDone` (e.g. awaiting CPU replacement) suppresses rebuild while
    // keeping the overall `LOAD_PATIENCE` deadline active.
    let mut watch = PrerollWatch::start(t0, LOAD_PATIENCE, true);
    watch.disarm_retry();
    assert_eq!(watch.poll(t0 + LOCAL_PREROLL_RETRY_AFTER), PrerollAction::Wait);
    assert_eq!(watch.poll(t0 + LOAD_PATIENCE), PrerollAction::Wait);
    assert_eq!(
        watch.poll(t0 + LOAD_PATIENCE + Duration::from_millis(1)),
        PrerollAction::TimedOut,
    );

    // Jumping straight past the overall deadline times out immediately instead of retrying.
    let mut overshot = PrerollWatch::start(t0, STILL_TIMEOUT, true);
    assert_eq!(
        overshot.poll(t0 + STILL_TIMEOUT + Duration::from_millis(1)),
        PrerollAction::TimedOut,
    );

    // A timeout <= LOCAL_PREROLL_RETRY_AFTER does not schedule a retry past the deadline.
    let mut short = PrerollWatch::start(t0, LOCAL_PREROLL_RETRY_AFTER, true);
    assert_eq!(short.poll(t0 + LOCAL_PREROLL_RETRY_AFTER), PrerollAction::Wait);
    assert_eq!(
        short.poll(t0 + LOCAL_PREROLL_RETRY_AFTER + Duration::from_nanos(1)),
        PrerollAction::TimedOut,
    );
}

#[test]
fn preroll_watch_bus_activity_delays_retry_while_progressing_without_extending_deadline() {
    let t0 = rune_core::time::now();

    // Active bus messages every 2 s keep a slow but healthy local open on attempt 1 past 12 s,
    // then 4 s of bus silence after the last message triggers the single retry.
    let mut watch = PrerollWatch::start(t0, STILL_TIMEOUT, true);
    for step in 1..=3 {
        let t = t0 + Duration::from_secs(step * 2);
        watch.note_bus_activity(t);
        assert_eq!(watch.poll(t), PrerollAction::Wait);
        assert_eq!(watch.playbin_choice(), PlaybinChoice::Default);
    }
    // Last bus activity was at t0 + 6 s: still waiting at t0 + 9.999 s, retries at t0 + 10 s.
    assert_eq!(
        watch.poll(t0 + Duration::from_secs(6) + LOCAL_PREROLL_RETRY_AFTER - Duration::from_millis(1)),
        PrerollAction::Wait,
    );
    assert_eq!(
        watch.poll(t0 + Duration::from_secs(6) + LOCAL_PREROLL_RETRY_AFTER),
        PrerollAction::RetryWithPlaybin,
    );
    assert_eq!(watch.playbin_choice(), PlaybinChoice::PreferPlaybin);
    // Overall STILL_TIMEOUT deadline stayed fixed at t0 + 15 s.
    assert_eq!(watch.poll(t0 + STILL_TIMEOUT), PrerollAction::Wait);
    assert_eq!(watch.poll(t0 + STILL_TIMEOUT + Duration::from_nanos(1)), PrerollAction::TimedOut);

    // Continuous bus spam never extends the overall deadline.
    for timeout in [STILL_TIMEOUT, LOAD_PATIENCE] {
        let mut noisy = PrerollWatch::start(t0, timeout, true);
        let mut sec = 2u64;
        while Duration::from_secs(sec) <= timeout {
            let t = t0 + Duration::from_secs(sec);
            noisy.note_bus_activity(t);
            assert_eq!(noisy.poll(t), PrerollAction::Wait);
            sec += 2;
        }
        let past = t0 + timeout + Duration::from_nanos(1);
        noisy.note_bus_activity(past);
        assert_eq!(noisy.poll(past), PrerollAction::TimedOut);
    }
}

#[test]
fn drive_still_preroll_rebuilds_stalled_local_pipeline_once_with_playbin_after_dropping_first() {
    struct FakePipe {
        id: usize,
        events: Rc<RefCell<Vec<String>>>,
    }
    impl Drop for FakePipe {
        fn drop(&mut self) {
            self.events.borrow_mut().push(format!("drop:{}", self.id));
        }
    }

    let t0 = rune_core::time::now();
    let clock = Cell::new(t0);
    let events = Rc::new(RefCell::new(Vec::<String>::new()));
    let builds = Rc::new(RefCell::new(Vec::<PlaybinChoice>::new()));
    let next_id = Cell::new(0usize);
    let first_stream_sent = Cell::new(false);

    let (pipe, stream_has_audio) = drive_still_preroll(
        STILL_TIMEOUT,
        true,
        || clock.get(),
        |choice| {
            let id = next_id.get() + 1;
            next_id.set(id);
            builds.borrow_mut().push(choice);
            events.borrow_mut().push(format!("build:{id}:{choice:?}"));
            Ok((FakePipe { id, events: Rc::clone(&events) }, choice == PlaybinChoice::Default))
        },
        |pipe| {
            if pipe.id == 1 {
                clock.set(clock.get() + Duration::from_secs(2));
                if !first_stream_sent.replace(true) {
                    Some(StillPrerollEvent::StreamCollection { has_audio: false })
                } else {
                    None
                }
            } else {
                Some(StillPrerollEvent::AsyncDone)
            }
        },
    )
    .expect("retry pipeline should complete preroll");

    assert_eq!(pipe.id, 2);
    assert_eq!(stream_has_audio, None, "stale stream_has_audio from attempt 1 must reset");
    // StreamCollection arrived at t=2 s, so retry waited 4 s of bus silence until t=6 s.
    assert_eq!(clock.get().saturating_duration_since(t0), Duration::from_secs(6));
    assert_eq!(*builds.borrow(), vec![PlaybinChoice::Default, PlaybinChoice::PreferPlaybin]);
    assert_eq!(
        *events.borrow(),
        vec![
            "build:1:Default",
            "drop:1",
            "build:2:PreferPlaybin",
        ],
    );

    // A slow but actively progressing local open (bus messages every 2 s, AsyncDone at 12 s)
    // completes on pipeline 1 without being torn down early.
    let clock = Cell::new(t0);
    let mut slow_builds = Vec::new();
    let (slow_pipe, _) = drive_still_preroll(
        STILL_TIMEOUT,
        true,
        || clock.get(),
        |choice| {
            slow_builds.push(choice);
            Ok((slow_builds.len(), true))
        },
        |_pipe| {
            clock.set(clock.get() + Duration::from_secs(2));
            if clock.get().saturating_duration_since(t0) >= Duration::from_secs(12) {
                Some(StillPrerollEvent::AsyncDone)
            } else {
                Some(StillPrerollEvent::Other)
            }
        },
    )
    .expect("slow progressing local open must finish on first pipeline");
    assert_eq!(slow_pipe, 1);
    assert_eq!(slow_builds, vec![PlaybinChoice::Default]);
}

#[test]
fn drive_still_preroll_bounds_double_stall_remote_stall_and_immediate_errors() {
    let t0 = rune_core::time::now();

    // 1. Local double stall on `playbin3` rebuilds once (2 total builds) and times out at STILL_TIMEOUT.
    let clock = Cell::new(t0);
    let mut local_builds = Vec::new();
    let err = drive_still_preroll(
        STILL_TIMEOUT,
        true,
        || clock.get(),
        |choice| {
            local_builds.push(choice);
            Ok((local_builds.len(), choice == PlaybinChoice::Default))
        },
        |_pipe| {
            clock.set(clock.get() + Duration::from_secs(1));
            None
        },
    )
    .unwrap_err();
    assert_eq!(err, PREROLL_TIMEOUT_ERROR);
    assert_eq!(local_builds, vec![PlaybinChoice::Default, PlaybinChoice::PreferPlaybin]);
    assert_eq!(clock.get().saturating_duration_since(t0), STILL_TIMEOUT + Duration::from_secs(1));

    // 2. Local pipeline that already instantiated `playbin` (`used_playbin3 == false`) never
    // retries at 4 s (rebuilding with `playbin` cannot sidestep GStreamer #5450).
    let clock = Cell::new(t0);
    let mut playbin_builds = Vec::new();
    let err = drive_still_preroll(
        STILL_TIMEOUT,
        true,
        || clock.get(),
        |choice| {
            playbin_builds.push(choice);
            Ok((playbin_builds.len(), false))
        },
        |_pipe| {
            clock.set(clock.get() + Duration::from_secs(1));
            None
        },
    )
    .unwrap_err();
    assert_eq!(err, PREROLL_TIMEOUT_ERROR);
    assert_eq!(playbin_builds, vec![PlaybinChoice::Default]);

    // 3. Remote stall never retries (1 total build) and times out at STILL_TIMEOUT.
    let clock = Cell::new(t0);
    let mut remote_builds = Vec::new();
    let err = drive_still_preroll(
        STILL_TIMEOUT,
        false,
        || clock.get(),
        |choice| {
            remote_builds.push(choice);
            Ok((remote_builds.len(), true))
        },
        |_pipe| {
            clock.set(clock.get() + Duration::from_secs(1));
            None
        },
    )
    .unwrap_err();
    assert_eq!(err, PREROLL_TIMEOUT_ERROR);
    assert_eq!(remote_builds, vec![PlaybinChoice::Default]);

    // 4. Bus error fails immediately with zero retries.
    let clock = Cell::new(t0);
    let mut err_builds = 0usize;
    let err = drive_still_preroll(
        STILL_TIMEOUT,
        true,
        || clock.get(),
        |_choice| {
            err_builds += 1;
            Ok((err_builds, true))
        },
        |_pipe| Some(StillPrerollEvent::Error("corrupt stream".into())),
    )
    .unwrap_err();
    assert_eq!(err, "corrupt stream");
    assert_eq!(err_builds, 1);

    // 5. AsyncDone already queued even if startup crossed LOCAL_PREROLL_RETRY_AFTER succeeds
    // without discarding the ready pipeline.
    let clock = Cell::new(t0);
    let mut ready_builds = 0usize;
    let (pipe, has_audio) = drive_still_preroll(
        STILL_TIMEOUT,
        true,
        || clock.get(),
        |_choice| {
            ready_builds += 1;
            clock.set(t0 + LOCAL_PREROLL_RETRY_AFTER + Duration::from_secs(1));
            Ok((ready_builds, true))
        },
        |_pipe| Some(StillPrerollEvent::AsyncDone),
    )
    .expect("already-prerolled pipeline must not be discarded");
    assert_eq!(pipe, 1);
    assert_eq!(has_audio, None);
    assert_eq!(ready_builds, 1);
}

#[test]
fn device_switch_during_preroll_preserves_deadline_and_retry_state() {
    let t0 = rune_core::time::now();
    let t29 = t0 + Duration::from_secs(29);

    // Local playbin3 that already spent its single retry at 4 s keeps PreferPlaybin and the
    // original 30 s deadline when the output device changes at 29 s.
    let mut watch = PrerollWatch::start(t0, LOAD_PATIENCE, true);
    assert_eq!(watch.poll(t0 + LOCAL_PREROLL_RETRY_AFTER), PrerollAction::RetryWithPlaybin);
    let (choice, fresh_at) = device_switch_preroll(true, Some(&watch), t29);
    assert_eq!((choice, fresh_at), (PlaybinChoice::PreferPlaybin, None));
    assert_eq!(watch.poll(t29), PrerollAction::Wait);
    assert!(!watch.is_past_deadline(t0 + LOAD_PATIENCE));
    assert!(watch.is_past_deadline(t0 + LOAD_PATIENCE + Duration::from_nanos(1)));
    assert_eq!(watch.poll(t0 + LOAD_PATIENCE + Duration::from_nanos(1)), PrerollAction::TimedOut);

    // Unretried open (e.g. remote) also keeps its original deadline across a switch at 29 s.
    let mut remote = PrerollWatch::start(t0, LOAD_PATIENCE, false);
    assert_eq!(device_switch_preroll(true, Some(&remote), t29), (PlaybinChoice::Default, None));
    assert_eq!(remote.poll(t0 + LOAD_PATIENCE + Duration::from_nanos(1)), PrerollAction::TimedOut);

    // Switching output device after readiness starts a fresh preroll watch.
    assert_eq!(device_switch_preroll(false, None, t29), (PlaybinChoice::Default, Some(t29)));
    assert_eq!(
        device_switch_preroll(false, Some(&remote), t29),
        (PlaybinChoice::Default, Some(t29)),
    );
}

#[test]
fn drain_bus_bounded_caps_batch_and_yields_on_deadline_or_stop() {
    let t0 = rune_core::time::now();

    // 1. Continuously nonempty bus with advancing clock yields as soon as the 30 s deadline passes.
    let mut ctx = (t0, PrerollWatch::start(t0, LOAD_PATIENCE, true), 0usize);
    let out: Option<()> = drain_bus_bounded(
        &mut ctx,
        BUS_DRAIN_BATCH_LIMIT,
        |_| Some(()),
        |c| c.1.is_past_deadline(c.0),
        |c, ()| {
            c.2 += 1;
            c.0 += Duration::from_secs(1);
            c.1.note_bus_activity(c.0);
            None
        },
    );
    assert_eq!(out, None);
    assert_eq!(ctx.2, 31);
    assert_eq!(ctx.1.poll(ctx.0), PrerollAction::TimedOut);

    // 2. Continuously nonempty bus with a frozen clock stops at BUS_DRAIN_BATCH_LIMIT.
    let mut popped = 0usize;
    let out: Option<()> = drain_bus_bounded(
        &mut popped,
        BUS_DRAIN_BATCH_LIMIT,
        |_| Some(()),
        |_| false,
        |n, ()| {
            *n += 1;
            None
        },
    );
    assert_eq!(out, None);
    assert_eq!(popped, BUS_DRAIN_BATCH_LIMIT);

    // 3. Shutdown flag and terminal event both exit early.
    let mut stop_ctx = (0usize, false);
    let _: Option<()> = drain_bus_bounded(
        &mut stop_ctx,
        BUS_DRAIN_BATCH_LIMIT,
        |_| Some(()),
        |c| c.1,
        |c, ()| {
            c.0 += 1;
            if c.0 == 3 {
                c.1 = true;
            }
            None
        },
    );
    assert_eq!(stop_ctx.0, 3);

    let mut term_count = 0usize;
    let term = drain_bus_bounded(
        &mut term_count,
        BUS_DRAIN_BATCH_LIMIT,
        |_| Some("err"),
        |_| false,
        |n, msg| {
            *n += 1;
            Some(Err::<(), _>(msg))
        },
    );
    assert_eq!((term_count, term), (1, Some(Err("err"))));
}

#[test]
fn seek_retry_arms_once_and_respects_playing_empty_preroll_and_clear() {
    use super::lifecycle::SeekRetry;

    let mut retry = SeekRetry::<u32>::default();
    assert_eq!(retry.take_on_eos(), None);
    assert_eq!(retry.take_on_empty_preroll(false), None);

    // Non-video or already-retried seeks stay idle.
    retry.arm(10, false);
    assert_eq!(retry.take_on_eos(), None);

    // Empty preroll while playing keeps the retry armed for a later EOS; paused consumes it once.
    retry.arm(42, true);
    assert_eq!(retry.take_on_empty_preroll(true), None);
    assert_eq!(retry.take_on_empty_preroll(false), Some(42));
    assert_eq!(retry.take_on_empty_preroll(false), None);
    assert_eq!(retry.take_on_eos(), None);

    // EOS before any frame consumes the armed seek once.
    retry.arm(99, true);
    assert_eq!(retry.take_on_eos(), Some(99));
    assert_eq!(retry.take_on_eos(), None);

    // Frame arrival or fatal error clears the armed seek.
    retry.arm(7, true);
    retry.clear();
    assert_eq!(retry.take_on_eos(), None);
}

#[test]
fn seek_preroll_with_retry_repeats_seek_once_only_when_first_preroll_is_empty() {
    use super::lifecycle::seek_preroll_with_retry;

    // Immediate hit performs a single seek.
    let mut seeks = 0usize;
    let res = seek_preroll_with_retry(
        || {
            seeks += 1;
            Ok(())
        },
        || Some("frame-1"),
    );
    assert_eq!(res, Ok(Some("frame-1")));
    assert_eq!(seeks, 1);

    // Empty first preroll retries once and returns the second sample.
    let mut seeks = 0usize;
    let mut pulls = 0usize;
    let res = seek_preroll_with_retry(
        || {
            seeks += 1;
            Ok(())
        },
        || {
            pulls += 1;
            (pulls == 2).then_some("frame-2")
        },
    );
    assert_eq!(res, Ok(Some("frame-2")));
    assert_eq!((seeks, pulls), (2, 2));

    // Two empty prerolls stop after the single retry.
    let mut seeks = 0usize;
    let res = seek_preroll_with_retry::<&str>(
        || {
            seeks += 1;
            Ok(())
        },
        || None,
    );
    assert_eq!(res, Ok(None));
    assert_eq!(seeks, 2);

    // Seek error stops immediately without pulling or retrying.
    let mut pulls = 0usize;
    let res = seek_preroll_with_retry::<&str>(
        || Err("seek failed".into()),
        || {
            pulls += 1;
            None
        },
    );
    assert_eq!(res, Err("seek failed".into()));
    assert_eq!(pulls, 0);
}

#[test]
fn drive_still_scan_drains_queued_samples_after_eos_and_stops_on_error_or_future_frame() {
    use super::lifecycle::{StillScanEvent, drive_still_scan};
    use std::collections::VecDeque;

    // EOS queued on the bus must not drop already-queued appsink samples; pulls switch to 0 ns.
    let mut bus = VecDeque::from([StillScanEvent::Other, StillScanEvent::Eos]);
    let mut frames = VecDeque::from([(0.2, "f1"), (0.4, "f2")]);
    let mut timeouts = Vec::new();
    let mut current = Some((0.0, "f0"));
    let mut next = None;
    let res = drive_still_scan(
        16,
        0.5,
        250_000_000,
        &mut current,
        &mut next,
        || bus.pop_front(),
        |timeout_ns| {
            timeouts.push(timeout_ns);
            Ok(frames.pop_front())
        },
    );
    assert_eq!(res, Ok(()));
    assert_eq!(current, Some((0.4, "f2")));
    assert_eq!(next, None);
    assert_eq!(timeouts, vec![0, 0, 0]);

    // A queued frame past max_time is stashed in `next` even after EOS.
    let mut bus = VecDeque::from([StillScanEvent::Eos]);
    let mut frames = VecDeque::from([(0.2, "f1"), (0.6, "f2"), (0.8, "f3")]);
    let mut current = Some((0.0, "f0"));
    let mut next = None;
    let res = drive_still_scan(
        16,
        0.5,
        250_000_000,
        &mut current,
        &mut next,
        || bus.pop_front(),
        |_| Ok(frames.pop_front()),
    );
    assert_eq!(res, Ok(()));
    assert_eq!(current, Some((0.2, "f1")));
    assert_eq!(next, Some((0.6, "f2")));
    assert_eq!(frames.len(), 1);

    // Without EOS, pulls use the configured timeout and respect max_scan.
    let mut timeouts = Vec::new();
    let mut current = Some((0.0, 0usize));
    let mut next = None;
    let mut idx = 0usize;
    let res = drive_still_scan(
        3,
        10.0,
        250_000_000,
        &mut current,
        &mut next,
        || None,
        |timeout_ns| {
            timeouts.push(timeout_ns);
            idx += 1;
            Ok(Some((idx as f64 * 0.25, idx)))
        },
    );
    assert_eq!(res, Ok(()));
    assert_eq!(current, Some((0.75, 3)));
    assert_eq!(timeouts, vec![250_000_000; 3]);

    // Bus error aborts immediately without pulling.
    let mut bus = VecDeque::from([StillScanEvent::Error("decode failed".into())]);
    let mut pulled = false;
    let mut current: Option<(f64, &str)> = None;
    let mut next = None;
    let res = drive_still_scan(
        16,
        1.0,
        250_000_000,
        &mut current,
        &mut next,
        || bus.pop_front(),
        |_| {
            pulled = true;
            Ok(None)
        },
    );
    assert_eq!(res, Err("decode failed".into()));
    assert!(!pulled);
}
