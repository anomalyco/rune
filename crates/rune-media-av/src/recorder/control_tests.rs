use super::*;

fn control() -> Control {
    Control::new(Some(PathBuf::from("note.m4a")))
}

fn start(c: &mut Control) -> Attempt {
    let effects: Vec<_> = c.step(Event::Start { path: Some(PathBuf::from("note.m4a")), virtual_clock: false }, Some(0.0)).into_iter().collect();
    match effects.as_slice() {
        [Effect::Silence, Effect::Ask { attempt }] => *attempt,
        _ => panic!("a start asks for permission"),
    }
}

fn is_empty(effects: Effects<Effect>) -> bool {
    effects.into_iter().next().is_none()
}

#[test]
fn a_permission_answer_after_cancel_opens_nothing() {
    let mut c = control();
    let attempt = start(&mut c);
    assert_eq!(c.status(), RecorderState::Starting);
    c.step(Event::Cancel, None);
    assert!(is_empty(c.step(Event::Permission { attempt, granted: Ok(()) }, None)));
    assert_eq!(c.status(), RecorderState::Idle);

    // A later start's answer is the only one that opens.
    let again = start(&mut c);
    assert!(is_empty(c.step(Event::Permission { attempt, granted: Ok(()) }, None)));
    let opened: Vec<_> = c.step(Event::Permission { attempt: again, granted: Ok(()) }, None).into_iter().collect();
    assert!(matches!(opened.as_slice(), [Effect::Open { attempt }] if *attempt == again));
}

#[test]
fn stale_reports_change_nothing() {
    let mut c = control();
    let stale = start(&mut c);
    c.step(Event::Stop, None);
    let attempt = start(&mut c);
    let generation = c.generation;
    for event in [
        Event::Failed { attempt: stale, error: Box::new(RecorderError::Backend("late".into())) },
        Event::Permission { attempt: stale, granted: Err(Box::new(RecorderError::PermissionDenied("late".into()))) },
        Event::Interrupted {
            attempt: stale,
            info: Box::new(InterruptedDevice {
                error: RecorderError::DeviceLost("late".into()),
                duration: 1.0,
                path: None,
                bytes: None,
            }),
        },
        Event::Stopped { attempt: stale, result: Ok(Box::new(StoppedDevice::from_duration(1.0))) },
        // Nothing has opened for this attempt yet, so it can't have begun.
        Event::Began { attempt },
    ] {
        assert!(is_empty(c.step(event, Some(1.0))));
    }
    assert!(matches!(c.phase, Phase::Asking { attempt: a } if a == attempt));
    assert_eq!(c.generation, generation, "the app's waker hears nothing");
}

#[test]
fn a_start_while_starting_changes_nothing() {
    let mut c = control();
    let attempt = start(&mut c);
    assert!(is_empty(c.step(Event::Start { path: Some(PathBuf::from("other.m4a")), virtual_clock: true }, None)));
    assert!(matches!(c.phase, Phase::Asking { attempt: a } if a == attempt));
    assert_eq!((c.path.as_deref(), c.virtual_clock), (Some(std::path::Path::new("note.m4a")), false));
}

#[test]
fn an_interruption_while_the_device_finishes_returns_what_it_saved() {
    let mut c = control();
    let attempt = c.seq.next();
    c.phase = Phase::Stopping { attempt, paused: false };
    assert_eq!(c.status(), RecorderState::Recording);
    c.step(
        Event::Interrupted {
            attempt,
            info: Box::new(InterruptedDevice {
                error: RecorderError::DeviceLost("the input device changed".into()),
                duration: 2.0,
                path: None,
                bytes: None,
            }),
        },
        None,
    );
    assert_eq!(c.status(), RecorderState::Interrupted("the input device changed".into()));
    let reply: Vec<_> = c
        .step(
            Event::Stopped { attempt, result: Err(Box::new(RecorderError::Backend("the recording already ended".into()))) },
            None,
        )
        .into_iter()
        .collect();
    assert!(matches!(reply.as_slice(), [Effect::Silence, Effect::Reply(Ok(r))] if r.duration == 2.0));
    assert_eq!(c.status(), RecorderState::Stopped);
}

#[test]
fn stopping_reads_as_the_phase_it_left() {
    let mut c = control();
    let attempt = c.seq.next();
    c.phase = Phase::Stopping { attempt, paused: true };
    assert_eq!(c.status(), RecorderState::Paused);
    assert!(matches!(c.step(Event::Stop, None).into_iter().next(), Some(Effect::Reply(Err(_)))));
    assert!(is_empty(c.step(Event::Cancel, None)));
    assert!(is_empty(c.step(Event::Start { path: Some(PathBuf::from("note.m4a")), virtual_clock: false }, None)));
    assert_eq!(c.status(), RecorderState::Paused);
}

/// An input that opens for an attempt that's gone is cancelled rather than left recording.
#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux"))]
#[test]
fn an_input_opened_for_a_gone_attempt_is_cancelled() {
    let mut c = control();
    let attempt = start(&mut c);
    c.step(Event::Cancel, None);
    let (session, _commands) = backend::idle_session();
    let effects: Vec<_> = c.step(Event::DeviceOpened { attempt, opened: Ok(session) }, None).into_iter().collect();
    assert!(matches!(effects.as_slice(), [Effect::CancelDevice(_)]));
    assert_eq!(c.status(), RecorderState::Idle);
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux"))]
#[test]
fn a_device_recording_pauses_resumes_and_hands_its_session_to_stop() {
    let mut c = control();
    let attempt = start(&mut c);
    c.step(Event::Permission { attempt, granted: Ok(()) }, Some(0.0));
    let (session, _commands) = backend::idle_session();
    c.step(Event::DeviceOpened { attempt, opened: Ok(session) }, Some(0.0));
    assert_eq!(c.status(), RecorderState::Starting);
    c.step(Event::Began { attempt }, Some(1.0));
    c.step(Event::Tick, Some(3.0));
    assert_eq!((c.status(), c.elapsed), (RecorderState::Recording, 2.0));
    let paused: Vec<_> = c.step(Event::Pause, Some(4.0)).into_iter().collect();
    assert!(matches!(paused.as_slice(), [Effect::Silence, Effect::PauseDevice]));
    c.step(Event::Tick, Some(10.0));
    assert_eq!(c.elapsed, 3.0, "held while paused");
    let resumed: Vec<_> = c.step(Event::Resume, Some(10.0)).into_iter().collect();
    assert!(matches!(resumed.as_slice(), [Effect::ResumeDevice]));
    let stop: Vec<_> = c.step(Event::Stop, Some(11.0)).into_iter().collect();
    assert!(matches!(stop.as_slice(), [Effect::StopDevice { attempt: a, .. }] if *a == attempt));
    assert_eq!((c.status(), c.elapsed), (RecorderState::Recording, 4.0));
    c.step(Event::Stopped { attempt, result: Ok(Box::new(StoppedDevice::from_duration(4.0))) }, Some(11.5));
    assert_eq!(c.status(), RecorderState::Stopped);
}

#[test]
fn stopped_device_path_override_replaces_initial_path() {
    let mut c = control();
    let attempt = c.seq.next();
    c.phase = Phase::Stopping { attempt, paused: false };
    let blob_path = PathBuf::from("blob:https://example.test/1234");
    let effects: Vec<_> = c
        .step(
            Event::Stopped {
                attempt,
                result: Ok(Box::new(StoppedDevice { duration: 1.25, path: Some(blob_path.clone()), bytes: None })),
            },
            None,
        )
        .into_iter()
        .collect();
    assert!(matches!(
        effects.as_slice(),
        [Effect::Silence, Effect::Reply(Ok(rec))] if rec.path == blob_path && rec.duration == 1.25
    ));
    assert_eq!(c.status(), RecorderState::Stopped);
    assert_eq!(c.last_recording, Some(Recording { path: blob_path, duration: 1.25, bytes: None }));
    c.step(Event::Start { path: Some(PathBuf::from("next.webm")), virtual_clock: false }, None);
    assert_eq!(c.last_recording, None);
}

#[test]
fn frames_at_meter_to_advance_and_transition_guard_non_finite_and_extreme_values() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -0.0, -1.0] {
        assert_eq!(frames_at(bad, 48_000), 0, "seconds={bad:?}");
    }
    assert_eq!(frames_at(1.0, 0), 0);
    assert_eq!(frames_at(0.5, 48_000), 24_000);
    assert_eq!(frames_at(4e14, 48_000), u64::MAX);

    let input = fake::FakeMicrophone::samples(48_000, vec![0.5]).open().unwrap();
    let mut session = FakeSession::new(input, FakeOutput::Direct(PathBuf::from("unused.wav")), None, None);
    let level = session.meter_to(4e14);
    assert!(level.peak_db().is_finite() && level.rms_db().is_finite());
    assert!(u64::MAX - session.0.metered < 480);
    let metered_at_max = session.0.metered;
    let again = session.meter_to(f64::MAX);
    assert!(again.peak_db().is_finite() && again.rms_db().is_finite());
    assert_eq!(session.0.metered, metered_at_max);
    let nan_level = session.meter_to(f64::NAN);
    assert!(nan_level.peak_db().is_finite() && nan_level.rms_db().is_finite());

    let mut elapsed = 1.5;
    let mut anchor = Some((10.0, 1.5));
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        advance(&mut elapsed, &mut anchor, Some(bad));
        assert_eq!(elapsed, 1.5);
        assert_eq!(anchor, Some((10.0, 1.5)));
    }
    let mut nan_elapsed = f64::NAN;
    let mut no_anchor = None;
    advance(&mut nan_elapsed, &mut no_anchor, Some(5.0));
    assert!(nan_elapsed.is_nan());
    assert_eq!(no_anchor, None);

    let mut huge_elapsed = 0.0;
    let mut huge_anchor = Some((-f64::MAX, 0.0));
    advance(&mut huge_elapsed, &mut huge_anchor, Some(f64::MAX));
    assert_eq!(huge_elapsed, 0.0);

    let mut c = control();
    let attempt = start(&mut c);
    c.step(Event::Permission { attempt, granted: Ok(()) }, Some(f64::NAN));
    let fake = FakeSession::new(
        fake::FakeMicrophone::silence().open().unwrap(),
        FakeOutput::Direct(PathBuf::from("unused.wav")),
        None,
        None,
    );
    c.step(Event::FakeOpened { attempt, opened: Ok(fake) }, Some(f64::NAN));
    assert!(matches!(c.phase, Phase::Recording { anchor: None, .. }));
    c.step(Event::Tick, Some(10.0));
    match &c.phase {
        Phase::Recording { anchor, .. } => assert_eq!(*anchor, Some((10.0, 0.0))),
        _ => panic!("expected recording phase"),
    }
    c.step(Event::Tick, Some(11.5));
    assert_eq!(c.elapsed, 1.5);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        c.step(Event::Tick, Some(bad));
        assert_eq!(c.elapsed, 1.5);
    }
    c.step(Event::Pause, Some(f64::NEG_INFINITY));
    assert_eq!(c.elapsed, 1.5);
    c.step(Event::Resume, Some(f64::NAN));
    assert!(matches!(c.phase, Phase::Recording { anchor: None, .. }));
    c.step(Event::Pause, Some(12.0));
    c.elapsed = f64::NAN;
    c.step(Event::Resume, Some(20.0));
    assert!(matches!(c.phase, Phase::Recording { anchor: None, .. }));
    c.elapsed = 1.5;
    c.step(Event::Tick, Some(20.0));
    c.elapsed = f64::INFINITY;
    c.restart_clock();
    assert!(matches!(c.phase, Phase::Recording { anchor: None, .. }));
}
