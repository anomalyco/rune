use super::super::MediaStream;
use super::super::phases::LOAD_PATIENCE;
use super::gpu::{PCI_VENDOR_NVIDIA, RenderGpuInfo, prefers_playbin};
use super::lifecycle::{
    LOCAL_PREROLL_RETRY_AFTER, PREROLL_TIMEOUT_ERROR, PlaybinChoice, PrerollAction, PrerollWatch,
    STILL_TIMEOUT, StillPrerollEvent, can_retry_stalled_preroll, drive_still_preroll,
    is_local_seekable_source, should_use_playbin,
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
