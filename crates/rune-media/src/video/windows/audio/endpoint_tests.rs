use super::*;
use crate::audio::wasapi::{
    AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_ENDPOINT_CREATE_FAILED,
    AUDCLNT_E_RESOURCES_INVALIDATED, AUDCLNT_E_SERVICE_NOT_RUNNING, E_NOTFOUND,
};
use crate::video::playout::{Playout, ramp_frames};

const E_FAIL_CODE: i32 = 0x8000_4005_u32 as i32;

fn sample_ramp(len: usize, start: usize) -> Vec<f32> {
    (start..start + len).map(|i| i as f32).collect()
}

#[test]
fn hresult_classification_maps_invalidation_service_loss_and_missing_endpoint() {
    let base = rune_core::time::now();
    for (code, expected) in [
        (AUDCLNT_E_DEVICE_INVALIDATED, WasapiErrorKind::DeviceInvalidated),
        (AUDCLNT_E_RESOURCES_INVALIDATED, WasapiErrorKind::DeviceInvalidated),
        (AUDCLNT_E_SERVICE_NOT_RUNNING, WasapiErrorKind::ServiceNotRunning),
        (AUDCLNT_E_ENDPOINT_CREATE_FAILED, WasapiErrorKind::EndpointCreateFailed),
        (E_NOTFOUND, WasapiErrorKind::EndpointNotFound),
    ] {
        let mut recovery = EndpointRecovery::new(true);
        assert_eq!(
            recovery.on_stream_fault(StreamFault::Hresult(code), base),
            FaultAction::InvalidateAndBackoff
        );
        assert_eq!(recovery.last_failure_kind(), Some(expected));
        assert_eq!(recovery.backoff_attempts(), 1);
        assert!(recovery.is_degraded());
    }
}

#[test]
fn dead_endpoint_invalidation_never_retries_immediately_and_backs_off_boundedly() {
    let base = rune_core::time::now();
    let mut recovery = EndpointRecovery::new(true);

    assert_eq!(
        recovery.on_stream_fault(StreamFault::Hresult(AUDCLNT_E_DEVICE_INVALIDATED), base),
        FaultAction::InvalidateAndBackoff
    );
    // Immediately after invalidation (even with repeated control wakes), zero reopen attempts.
    assert_eq!(
        recovery.poll_reopen(base, false),
        ReopenDecision::Wait { wait_ms: 100 }
    );
    assert_eq!(
        recovery.poll_reopen(base + Duration::from_millis(50), false),
        ReopenDecision::Wait { wait_ms: 50 }
    );

    // Once the initial 100 ms backoff expires, allow one reopen attempt.
    let mut now = base + Duration::from_millis(100);
    assert_eq!(recovery.poll_reopen(now, false), ReopenDecision::Attempt);

    // Repeated open failures (e.g. headless VM / detached RDP) double up to MAX_REBIND_BACKOFF.
    let expected_delays_ms = [200u64, 400, 800, 1_600, 2_000, 2_000];
    for expected_ms in expected_delays_ms {
        let wait_ms = recovery.on_open_failed(now, WasapiErrorKind::EndpointNotFound);
        assert!(wait_ms >= 1 && wait_ms <= DISCONNECTED_PRUNE_SLICE_MS);
        assert_eq!(
            recovery.next_attempt_at(),
            Some(now + Duration::from_millis(expected_ms))
        );
        // Mid-backoff wakes never trigger an early reopen.
        let mid = now + Duration::from_millis(expected_ms / 2);
        assert!(matches!(recovery.poll_reopen(mid, false), ReopenDecision::Wait { .. }));
        now += Duration::from_millis(expected_ms);
        assert_eq!(recovery.poll_reopen(now, false), ReopenDecision::Attempt);
    }
}

#[test]
fn zombie_endpoint_that_opens_and_faults_before_start_still_advances_backoff() {
    let base = rune_core::time::now();
    let mut recovery = EndpointRecovery::new(true);

    // First invalidation schedules 100 ms backoff.
    assert_eq!(
        recovery.on_stream_fault(StreamFault::Hresult(AUDCLNT_E_DEVICE_INVALIDATED), base),
        FaultAction::InvalidateAndBackoff
    );
    let t1 = base + Duration::from_millis(100);
    assert_eq!(recovery.poll_reopen(t1, false), ReopenDecision::Attempt);

    // Zombie endpoint opens COM objects, then immediately fails GetBuffer before Start().
    recovery.on_stream_opened();
    assert_eq!(recovery.backoff_attempts(), 1);
    assert_eq!(
        recovery.on_stream_fault(StreamFault::Hresult(AUDCLNT_E_DEVICE_INVALIDATED), t1),
        FaultAction::InvalidateAndBackoff
    );
    // Backoff advances to 200 ms instead of resetting and spinning at 0 ms.
    assert_eq!(recovery.backoff_attempts(), 2);
    assert_eq!(recovery.next_attempt_at(), Some(t1 + Duration::from_millis(200)));
    assert_eq!(
        recovery.poll_reopen(t1, false),
        ReopenDecision::Wait { wait_ms: DISCONNECTED_PRUNE_SLICE_MS }
    );
}

#[test]
fn zero_free_before_start_waits_cancelably_and_escalates_instead_of_spinning() {
    let base = rune_core::time::now();
    let mut recovery = EndpointRecovery::new(true);

    for attempt in 1..MAX_CONSECUTIVE_ZERO_FREE {
        assert_eq!(
            recovery.on_stream_fault(
                StreamFault::ZeroFree,
                base + Duration::from_millis(u64::from(attempt) * 10),
            ),
            FaultAction::WaitCancelable { wait_ms: TRANSIENT_WAIT_MS }
        );
        assert!(recovery.is_degraded());
    }

    // Hitting the threshold escalates to invalidation + bounded backoff.
    let t_escalate = base + Duration::from_millis(40);
    assert_eq!(
        recovery.on_stream_fault(StreamFault::ZeroFree, t_escalate),
        FaultAction::InvalidateAndBackoff
    );
    assert_eq!(recovery.next_attempt_at(), Some(t_escalate + INITIAL_REBIND_BACKOFF));
}

#[test]
fn transient_render_and_null_buffer_errors_wait_cancelably_and_escalate() {
    let base = rune_core::time::now();
    let mut recovery = EndpointRecovery::new(true);

    assert_eq!(
        recovery.on_stream_fault(StreamFault::Hresult(E_FAIL_CODE), base),
        FaultAction::WaitCancelable { wait_ms: ACTIVE_WAIT_MS }
    );
    assert_eq!(
        recovery.on_stream_fault(StreamFault::NullRenderBuffer, base + Duration::from_millis(20)),
        FaultAction::WaitCancelable { wait_ms: ACTIVE_WAIT_MS }
    );
    assert_eq!(
        recovery.on_stream_fault(
            StreamFault::BufferWriteRejected,
            base + Duration::from_millis(40),
        ),
        FaultAction::InvalidateAndBackoff
    );

    // Zero buffer capacity invalidates immediately without retrying.
    let mut fresh = EndpointRecovery::new(true);
    assert_eq!(
        fresh.on_stream_fault(StreamFault::ZeroBufferCapacity, base),
        FaultAction::InvalidateAndBackoff
    );
    assert_eq!(fresh.last_failure_kind(), Some(WasapiErrorKind::EndpointCreateFailed));
}

#[test]
fn device_notification_wakes_backoff_promptly_while_rate_limiting_flaps() {
    let base = rune_core::time::now();
    let mut recovery = EndpointRecovery::new(true);

    // Drive backoff into a long 1600 ms window.
    let mut now = base;
    for _ in 0..5 {
        now += Duration::from_millis(10);
        let _wait = recovery.on_open_failed(now, WasapiErrorKind::EndpointNotFound);
    }
    assert!(recovery.next_attempt_at().unwrap() > now + Duration::from_millis(1_000));

    // Immediate flapping notification right after failure is rate-limited to 50 ms.
    assert_eq!(
        recovery.poll_reopen(now, true),
        ReopenDecision::Wait { wait_ms: 50 }
    );

    // Notification arriving after MIN_NOTIFY_REBIND_INTERVAL wakes rebind immediately.
    let later = now + MIN_NOTIFY_REBIND_INTERVAL;
    assert_eq!(recovery.poll_reopen(later, true), ReopenDecision::Attempt);
}

#[test]
fn healthy_device_switch_reopens_once_immediately_and_resets_after_healthy_start() {
    let base = rune_core::time::now();
    let mut recovery = EndpointRecovery::new(true);

    recovery.on_device_switch_requested(base);
    assert_eq!(recovery.poll_reopen(base, true), ReopenDecision::Attempt);

    // Healthy open + Start() clears all recovery state.
    recovery.on_stream_opened();
    recovery.on_write_committed();
    recovery.on_stream_healthy();
    assert!(!recovery.is_degraded());
    assert_eq!(recovery.backoff_attempts(), 0);
    assert_eq!(recovery.last_failure_kind(), None);
}

#[test]
fn disconnected_discard_updates_epoch_and_watermark_and_recovers_without_burst() {
    let rate = 1_000.0;
    let channels = 1;
    let mut feed = Feed::new();
    let mut playout = Playout::new(channels, rate);
    let mut epoch = StreamEpoch::new(true);
    let initial_epoch = epoch.id();
    assert!(epoch.allows_clock_nudge(initial_epoch));

    // Buffer 3.0 seconds of audio (0.0..3.0 s) and begin healthy playback at 0.0 s.
    for i in 0..60 {
        feed.push_pcm(i as f64 * 0.05, sample_ramp(50, i * 50), channels, rate, 0.0);
    }
    let mut out = [0.0_f32; 50];
    let _off = feed.fill(&mut playout, &mut out, channels, rate, 0.0, 0.0);
    assert!(feed.cursor.is_some());

    // Endpoint drops at 0.20 s; video keeps advancing on its own monotonic clock.
    epoch.on_endpoint_drop(Some(0.20));
    let drop_epoch = epoch.id();
    assert!(drop_epoch > initial_epoch);
    assert!(!epoch.is_endpoint_active());
    assert!(!epoch.allows_clock_nudge(initial_epoch));
    assert!(!epoch.allows_clock_nudge(drop_epoch));

    // While disconnected, video reaches 1.80 s. Expired samples behind 1.80 - RETAIN_TAIL
    // (1.50 s) are pruned, cursor is cleared, watermark updates to 1.80 s, and epoch advances.
    let discarded = epoch.discard_disconnected_samples(&mut feed, 1.80, channels, rate);
    assert!(discarded > 0);
    assert_eq!(feed.cursor, None);
    assert_eq!(epoch.clock_watermark(), Some(1.80));
    assert!(epoch.id() > drop_epoch);

    // Endpoint returns at 1.80 s: resumes once cleanly at 1.80 s with fade-in, zero burst of
    // pre-disconnect samples, and no stale clock nudge on the first write.
    playout.reset_for_start();
    epoch.on_endpoint_attached(1.80);
    let attach_epoch = epoch.id();
    assert!(epoch.allows_clock_nudge(attach_epoch));
    assert!(!epoch.allows_clock_nudge(drop_epoch));

    let mut resumed = [0.0_f32; 40];
    let off = feed.fill(&mut playout, &mut resumed, channels, rate, 1.80, 1.80);
    assert_eq!(off, None);
    let ramp = ramp_frames(rate);
    assert!(resumed[0] > 0.0 && resumed[0] < 1_800.0);
    assert!((resumed[ramp] - (1_800 + ramp) as f32).abs() < 1e-3);
    assert!((resumed[39] - 1_839.0).abs() < 1e-3);
}

#[test]
fn disconnected_discard_rejects_non_finite_clock_without_dropping_samples() {
    let mut feed = Feed::new();
    feed.push_pcm(0.0, sample_ramp(500, 0), 1, 1_000.0, 0.0);
    let mut epoch = StreamEpoch::new(false);
    let before_epoch = epoch.id();

    assert_eq!(epoch.discard_disconnected_samples(&mut feed, f64::NAN, 1, 1_000.0), 0);
    assert_eq!(epoch.discard_disconnected_samples(&mut feed, f64::INFINITY, 1, 1_000.0), 0);
    assert_eq!(feed.samples, 500);
    assert_eq!(epoch.id(), before_epoch);
    assert_eq!(epoch.clock_watermark(), None);

    // Active endpoint never discards via disconnected path.
    let mut active = StreamEpoch::new(true);
    assert_eq!(active.discard_disconnected_samples(&mut feed, 10.0, 1, 1_000.0), 0);
    assert_eq!(feed.samples, 500);
}

#[test]
fn flush_resets_watermark_and_bumps_epoch_across_seek() {
    let mut feed = Feed::new();
    feed.push_pcm(0.0, sample_ramp(1_000, 0), 1, 1_000.0, 0.0);
    feed.push_pcm(1.0, sample_ramp(1_000, 1_000), 1, 1_000.0, 0.0);
    let mut epoch = StreamEpoch::new(false);

    let discarded = epoch.discard_disconnected_samples(&mut feed, 1.50, 1, 1_000.0);
    assert_eq!(discarded, 1_000);
    assert_eq!(epoch.clock_watermark(), Some(1.50));
    let before_flush = epoch.id();

    epoch.on_flush();
    assert!(epoch.id() > before_flush);
    assert_eq!(epoch.clock_watermark(), None);

    // Seeking backward to 0.20 s establishes a fresh watermark after flush.
    feed.flush();
    feed.push_pcm(0.0, sample_ramp(500, 0), 1, 1_000.0, 0.0);
    assert_eq!(epoch.discard_disconnected_samples(&mut feed, 0.20, 1, 1_000.0), 0);
    assert_eq!(epoch.clock_watermark(), Some(0.20));
}

#[test]
fn initial_missing_endpoint_starts_detached_in_backoff_and_attaches_cleanly_on_arrival() {
    assert!(should_start_detached(WasapiErrorKind::EndpointNotFound));
    assert!(should_start_detached(WasapiErrorKind::ServiceNotRunning));
    assert!(should_start_detached(WasapiErrorKind::DeviceInvalidated));
    assert!(should_start_detached(WasapiErrorKind::EndpointCreateFailed));
    assert!(!should_start_detached(WasapiErrorKind::Other));

    let base = rune_core::time::now();
    let mut recovery =
        EndpointRecovery::from_initial_open_failure(base, WasapiErrorKind::EndpointNotFound);
    let mut epoch = StreamEpoch::new(false);
    let mut feed = Feed::new();
    for i in 0..40 {
        feed.push_pcm(i as f64 * 0.05, sample_ramp(50, i * 50), 1, 1_000.0, 0.0);
    }

    // Detached startup enters bounded backoff immediately without a redundant reopen spin,
    // and leaves video running on its own monotonic clock.
    assert!(recovery.is_degraded());
    assert_eq!(recovery.backoff_attempts(), 1);
    assert_eq!(recovery.last_failure_kind(), Some(WasapiErrorKind::EndpointNotFound));
    assert_eq!(recovery.next_attempt_at(), Some(base + INITIAL_REBIND_BACKOFF));
    assert_eq!(recovery.poll_reopen(base, false), ReopenDecision::Wait { wait_ms: 100 });
    assert!(!epoch.is_endpoint_active());
    assert!(!epoch.allows_clock_nudge(epoch.id()));

    // Expired samples prune smoothly as video advances while no endpoint exists.
    let discarded = epoch.discard_disconnected_samples(&mut feed, 1.50, 1, 1_000.0);
    assert!(discarded > 0);
    assert_eq!(epoch.clock_watermark(), Some(1.50));

    // When an audio endpoint later appears, notification wakes rebind and healthy start resets
    // backoff and restores clock ownership.
    let arrival = base + MIN_NOTIFY_REBIND_INTERVAL;
    assert_eq!(recovery.poll_reopen(arrival, true), ReopenDecision::Attempt);
    recovery.on_stream_opened();
    epoch.on_endpoint_attached(1.50);
    recovery.on_stream_healthy();
    assert!(!recovery.is_degraded());
    assert_eq!(recovery.backoff_attempts(), 0);
    assert_eq!(recovery.last_failure_kind(), None);
    assert!(epoch.is_endpoint_active());
    assert!(epoch.allows_clock_nudge(epoch.id()));
}

#[test]
fn stalled_full_buffer_wait_timeouts_escalate_to_invalidation_and_reset_on_write() {
    let base = rune_core::time::now();
    let mut recovery = EndpointRecovery::new(true);

    // Brief wait timeouts on a full buffer clear completely once a write commits.
    for attempt in 1..MAX_CONSECUTIVE_STALLED_TIMEOUTS {
        let t = base + Duration::from_millis(u64::from(attempt) * u64::from(ACTIVE_WAIT_MS));
        assert_eq!(
            recovery.on_stream_fault(StreamFault::StalledWaitTimeout, t),
            FaultAction::WaitCancelable { wait_ms: 0 }
        );
        assert!(recovery.is_degraded());
    }
    recovery.on_write_committed();
    assert!(!recovery.is_degraded());

    // Persistent wait timeouts on an unprogressing full buffer escalate to invalidation and
    // bounded backoff instead of looping indefinitely.
    let stall_start = base + Duration::from_secs(1);
    for attempt in 1..MAX_CONSECUTIVE_STALLED_TIMEOUTS {
        let t =
            stall_start + Duration::from_millis(u64::from(attempt) * u64::from(ACTIVE_WAIT_MS));
        assert_eq!(
            recovery.on_stream_fault(StreamFault::StalledWaitTimeout, t),
            FaultAction::WaitCancelable { wait_ms: 0 }
        );
    }
    let t_escalate = stall_start
        + Duration::from_millis(
            u64::from(MAX_CONSECUTIVE_STALLED_TIMEOUTS) * u64::from(ACTIVE_WAIT_MS),
        );
    assert_eq!(
        recovery.on_stream_fault(StreamFault::StalledWaitTimeout, t_escalate),
        FaultAction::InvalidateAndBackoff
    );
    assert_eq!(recovery.backoff_attempts(), 1);
    assert_eq!(recovery.last_failure_kind(), Some(WasapiErrorKind::DeviceInvalidated));
    assert_eq!(recovery.next_attempt_at(), Some(t_escalate + INITIAL_REBIND_BACKOFF));
}

#[test]
fn shutdown_skips_fade_sleep_on_broken_changed_or_degraded_endpoint() {
    assert!(should_fade_out_on_stop(false, false, false));
    assert!(!should_fade_out_on_stop(true, false, false));
    assert!(!should_fade_out_on_stop(false, true, false));
    assert!(!should_fade_out_on_stop(false, false, true));
    assert!(!should_fade_out_on_stop(true, true, true));
}
