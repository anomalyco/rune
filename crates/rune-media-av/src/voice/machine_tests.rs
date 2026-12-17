use super::machine::{Effect, Event, Phase, RebuildReason, step};
use super::{VoiceEvent, VoiceState};
use rune_core::machine::{Effects, Seq};
use std::time::Duration;

const SETTLE: Duration = Duration::from_millis(200);

fn collect(effects: Effects<Effect>) -> Vec<Effect> {
    effects.into_iter().collect()
}

#[test]
fn start_and_stop_lifecycle() {
    let mut seq = Seq::default();
    let mut phase = Phase::default();
    assert_eq!(phase.public_state(), VoiceState::Stopped);

    // Stopping while already stopped is a no-op.
    assert!(step(&mut seq, &mut phase, Event::Stop, SETTLE).is_empty());

    // Start requests StartDevice and moves to Starting.
    assert_eq!(
        collect(step(&mut seq, &mut phase, Event::Start, SETTLE)),
        vec![Effect::StartDevice]
    );
    assert_eq!(phase.public_state(), VoiceState::Starting);

    // Duplicate Start while Starting is ignored.
    assert!(step(&mut seq, &mut phase, Event::Start, SETTLE).is_empty());

    // StartSucceeded enters Running and emits Started.
    assert_eq!(
        collect(step(&mut seq, &mut phase, Event::StartSucceeded, SETTLE)),
        vec![Effect::Emit(VoiceEvent::Started)]
    );
    assert_eq!(phase.public_state(), VoiceState::Running);

    // Mute and echo-cancellation sync effects fire while Running.
    assert_eq!(
        collect(step(&mut seq, &mut phase, Event::SyncMute, SETTLE)),
        vec![Effect::ApplyMute]
    );
    assert_eq!(
        collect(step(&mut seq, &mut phase, Event::SyncEchoCancellation, SETTLE)),
        vec![Effect::ApplyEchoCancellation]
    );

    // Stop tears down device and emits Stopped.
    assert_eq!(
        collect(step(&mut seq, &mut phase, Event::Stop, SETTLE)),
        vec![Effect::StopDevice, Effect::Emit(VoiceEvent::Stopped)]
    );
    assert_eq!(phase.public_state(), VoiceState::Stopped);

    // Sync effects while Stopped are no-ops (atomics hold the values for next start).
    assert!(step(&mut seq, &mut phase, Event::SyncMute, SETTLE).is_empty());
    assert!(step(&mut seq, &mut phase, Event::SyncEchoCancellation, SETTLE).is_empty());
}

#[test]
fn device_change_mid_stream_debounces_and_rebuilds_after_settle() {
    let mut seq = Seq::default();
    let mut phase = Phase::Running;
    let t0 = rune_core::time::now();

    // First device change schedules settle at t0 + 200ms.
    let e1 = collect(step(&mut seq, &mut phase, Event::DeviceChanged { now: t0 }, SETTLE));
    assert_eq!(e1, vec![Effect::WaitUntil(t0 + SETTLE)]);
    assert_eq!(phase.public_state(), VoiceState::Rebuilding);
    let (a1, due1) = phase.settle_deadline().expect("first deadline set");
    assert_eq!(due1, t0 + SETTLE);

    // Premature timer tick does nothing.
    assert!(
        step(
            &mut seq,
            &mut phase,
            Event::SettleDue {
                attempt: a1,
                now: t0 + Duration::from_millis(100),
            },
            SETTLE,
        )
        .is_empty()
    );

    // Second device change at t0 + 100ms pushes deadline out and rotates Attempt.
    let t1 = t0 + Duration::from_millis(100);
    let e2 = collect(step(&mut seq, &mut phase, Event::DeviceChanged { now: t1 }, SETTLE));
    assert_eq!(e2, vec![Effect::WaitUntil(t1 + SETTLE)]);
    let (a2, due2) = phase.settle_deadline().expect("second deadline set");
    assert_ne!(a1, a2);
    assert_eq!(due2, t1 + SETTLE);

    // Stale attempt `a1` firing at `due2` is ignored.
    assert!(
        step(
            &mut seq,
            &mut phase,
            Event::SettleDue {
                attempt: a1,
                now: due2,
            },
            SETTLE,
        )
        .is_empty()
    );

    // Current attempt `a2` firing at `due2` triggers RebuildDevice.
    assert_eq!(
        collect(step(
            &mut seq,
            &mut phase,
            Event::SettleDue {
                attempt: a2,
                now: due2,
            },
            SETTLE,
        )),
        vec![Effect::RebuildDevice]
    );
    assert_eq!(phase.settle_deadline(), None);

    // Rebuild success returns to Running and emits DeviceChanged.
    assert_eq!(
        collect(step(&mut seq, &mut phase, Event::StartSucceeded, SETTLE)),
        vec![Effect::Emit(VoiceEvent::DeviceChanged)]
    );
    assert_eq!(phase.public_state(), VoiceState::Running);
}

#[test]
fn device_change_while_stopped_is_ignored() {
    let mut seq = Seq::default();
    let mut phase = Phase::Stopped;
    let now = rune_core::time::now();
    assert!(step(&mut seq, &mut phase, Event::DeviceChanged { now }, SETTLE).is_empty());
    assert_eq!(phase, Phase::Stopped);
}

#[test]
fn interruption_pauses_and_resumes_when_should_resume_is_true() {
    let mut seq = Seq::default();
    let mut phase = Phase::Running;

    assert_eq!(
        collect(step(&mut seq, &mut phase, Event::InterruptionBegan, SETTLE)),
        vec![Effect::StopDevice, Effect::Emit(VoiceEvent::Interrupted)]
    );
    assert_eq!(phase.public_state(), VoiceState::Interrupted);

    // Duplicate InterruptionBegan is ignored.
    assert!(step(&mut seq, &mut phase, Event::InterruptionBegan, SETTLE).is_empty());

    // InterruptionEnded(should_resume: true) restarts the unit.
    assert_eq!(
        collect(step(
            &mut seq,
            &mut phase,
            Event::InterruptionEnded { should_resume: true },
            SETTLE,
        )),
        vec![
            Effect::Emit(VoiceEvent::InterruptionEnded { resumed: true }),
            Effect::StartDevice,
        ]
    );
    assert_eq!(phase.public_state(), VoiceState::Starting);

    assert_eq!(
        collect(step(&mut seq, &mut phase, Event::StartSucceeded, SETTLE)),
        vec![Effect::Emit(VoiceEvent::Started)]
    );
    assert_eq!(phase.public_state(), VoiceState::Running);
}

#[test]
fn interruption_stays_stopped_when_should_resume_is_false() {
    let mut seq = Seq::default();
    let mut phase = Phase::Running;

    let _ = collect(step(&mut seq, &mut phase, Event::InterruptionBegan, SETTLE));
    assert_eq!(
        collect(step(
            &mut seq,
            &mut phase,
            Event::InterruptionEnded {
                should_resume: false,
            },
            SETTLE,
        )),
        vec![Effect::Emit(VoiceEvent::InterruptionEnded {
            resumed: false,
        })]
    );
    assert_eq!(phase.public_state(), VoiceState::Stopped);
}

#[test]
fn interruption_while_stopped_is_ignored() {
    let mut seq = Seq::default();
    let mut phase = Phase::Stopped;
    assert!(step(&mut seq, &mut phase, Event::InterruptionBegan, SETTLE).is_empty());
    assert!(
        step(
            &mut seq,
            &mut phase,
            Event::InterruptionEnded { should_resume: true },
            SETTLE,
        )
        .is_empty()
    );
    assert_eq!(phase, Phase::Stopped);
}

#[test]
fn media_server_reset_rebuilds_immediately_and_emits_event() {
    let mut seq = Seq::default();
    let mut phase = Phase::Running;

    assert_eq!(
        collect(step(&mut seq, &mut phase, Event::MediaServerReset, SETTLE)),
        vec![Effect::RebuildDevice]
    );
    assert!(matches!(
        phase,
        Phase::Rebuilding {
            settle_due: None,
            reason: RebuildReason::MediaServerReset,
            ..
        }
    ));

    assert_eq!(
        collect(step(&mut seq, &mut phase, Event::StartSucceeded, SETTLE)),
        vec![Effect::Emit(VoiceEvent::MediaServerReset)]
    );
    assert_eq!(phase, Phase::Running);
}

#[test]
fn media_server_reset_while_stopped_or_interrupted_disposes_unit() {
    let mut seq = Seq::default();
    let mut stopped = Phase::Stopped;
    assert_eq!(
        collect(step(&mut seq, &mut stopped, Event::MediaServerReset, SETTLE)),
        vec![Effect::DisposeDevice]
    );
    assert_eq!(stopped, Phase::Stopped);

    let mut interrupted = Phase::Interrupted {
        resume_on_end: true,
    };
    assert_eq!(
        collect(step(&mut seq, &mut interrupted, Event::MediaServerReset, SETTLE)),
        vec![
            Effect::DisposeDevice,
            Effect::Emit(VoiceEvent::MediaServerReset),
        ]
    );
    assert_eq!(interrupted, Phase::Stopped);
}

#[test]
fn going_to_the_background_keeps_a_call_running() {
    let mut seq = Seq::default();
    let mut phase = Phase::Running;

    assert!(step(&mut seq, &mut phase, Event::EnterBackground, SETTLE).is_empty());
    assert_eq!(phase, Phase::Running);

    assert!(step(&mut seq, &mut phase, Event::EnterForeground, SETTLE).is_empty());
    assert_eq!(phase, Phase::Running);
}

#[test]
fn start_failure_enters_failed_and_explicit_start_retries() {
    let mut seq = Seq::default();
    let mut phase = Phase::Starting;

    assert_eq!(
        collect(step(
            &mut seq,
            &mut phase,
            Event::StartFailed {
                reason: "no mic".to_owned(),
            },
            SETTLE,
        )),
        vec![Effect::Emit(VoiceEvent::Failed("no mic".to_owned()))]
    );
    assert_eq!(phase.public_state(), VoiceState::Failed("no mic".to_owned()));

    // Explicit start retries cleanly.
    assert_eq!(
        collect(step(&mut seq, &mut phase, Event::Start, SETTLE)),
        vec![Effect::StartDevice]
    );
    assert_eq!(phase, Phase::Starting);
}

#[test]
fn stale_start_succeeded_after_stop_is_ignored() {
    let mut seq = Seq::default();
    let mut phase = Phase::Starting;
    let _ = collect(step(&mut seq, &mut phase, Event::Stop, SETTLE));
    assert!(step(&mut seq, &mut phase, Event::StartSucceeded, SETTLE).is_empty());
    assert_eq!(phase, Phase::Stopped);
}
