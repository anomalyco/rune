//! Windows DXGI presentation timestamp correlation, QPC mapping, wraparound, superseded
//! frames, unsupported fallback, and idle-clean settle expiry.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use super::*;
use crate::frame::encoded::{FrameReports, OnFrameEncoded};
use crate::frame::presented::{FramePresentReports, FramePresented, OnFramePresented};
use crate::FrameEncoded;

struct FakeDxgi {
    last_present: Cell<Option<u32>>,
    stats: Cell<StatsRead>,
    qpc: Cell<Option<(i64, i64)>>,
}

impl FakeDxgi {
    fn new(qpc_now: i64, qpc_freq: i64) -> Self {
        Self {
            last_present: Cell::new(Some(0)),
            stats: Cell::new(StatsRead::Pending),
            qpc: Cell::new(Some((qpc_now, qpc_freq))),
        }
    }

    fn present(&self, count: u32) {
        self.last_present.set(Some(count));
    }

    fn land(&self, count: u32, sync_qpc: i64) {
        self.stats.set(StatsRead::Sample(RawDxgiStats {
            present_count: count,
            present_refresh_count: 100,
            sync_refresh_count: 100,
            sync_qpc_time: sync_qpc,
        }));
    }
}

impl DxgiStatsSeam for FakeDxgi {
    fn last_present_count(&self) -> Option<u32> { self.last_present.get() }
    fn frame_statistics(&self) -> StatsRead { self.stats.get() }
    fn qpc_clock(&self) -> Option<(i64, i64)> { self.qpc.get() }
}

fn logging() -> (Rc<RefCell<Vec<FramePresented>>>, OnFramePresented) {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    (seen, Box::new(move |p: &FramePresented| sink.borrow_mut().push(p.clone())))
}

#[test]
fn qpc_to_instant_maps_past_and_future_ticks_and_rejects_garbage() {
    let now = crate::time::now() + Duration::from_secs(10);
    let freq = 10_000_000i64; // 10 MHz standard Windows QPC
    let qpc_now = 1_000_000_000i64;
    // 8 ms before now
    assert_eq!(
        qpc_to_instant(now, qpc_now, freq, qpc_now - 80_000),
        Some(now - Duration::from_millis(8))
    );
    // 4.5 ms after now
    assert_eq!(
        qpc_to_instant(now, qpc_now, freq, qpc_now + 45_000),
        Some(now + Duration::from_micros(4_500))
    );
    // Reject zero/negative QPC or frequency
    assert_eq!(qpc_to_instant(now, qpc_now, 0, qpc_now), None);
    assert_eq!(qpc_to_instant(now, qpc_now, freq, 0), None);
    assert_eq!(qpc_to_instant(now, qpc_now, freq, -1), None);
    // Reject > 60s skew
    assert_eq!(qpc_to_instant(now, qpc_now, freq, qpc_now - 61 * freq), None);
}

#[test]
fn poll_interval_scales_with_refresh_and_clamps() {
    assert_eq!(poll_interval(None), MAX_POLL_INTERVAL);
    assert_eq!(poll_interval(Some(60.0)), MAX_POLL_INTERVAL);
    assert_eq!(poll_interval(Some(120.0)), Duration::from_nanos(4_166_667));
    assert_eq!(poll_interval(Some(240.0)), MIN_POLL_INTERVAL);
    assert_eq!(poll_interval(Some(f64::NAN)), MAX_POLL_INTERVAL);
}

#[test]
fn correlates_dxgi_present_count_to_frame_encoded_and_goes_idle_when_landed() {
    let base = crate::time::now() + Duration::from_secs(10);
    let freq = 10_000_000i64;
    let qpc_base = 5_000_000_000i64;
    let dxgi = FakeDxgi::new(qpc_base, freq);
    let mut tracker = DxgiPresentTracker::default();
    let encoded_log = Rc::new(RefCell::new(Vec::<FrameEncoded>::new()));
    let enc_sink = encoded_log.clone();
    let enc_hook: OnFrameEncoded = Box::new(move |f| enc_sink.borrow_mut().push(f.clone()));
    let mut encoded = FrameReports::with_presented_seq(Some(enc_hook), true, Some("main"));
    let (seen, pres_hook) = logging();
    let mut presented = FramePresentReports::new(Some(pres_hook), Some("main"));

    assert_eq!(tracker.next_deadline(), None, "idle before any present");

    // Frame 0 presented: DXGI reports PresentCount=1.
    dxgi.present(1);
    let d0 = tracker.record_present_with(&dxgi, base, Some(120.0)).unwrap();
    let s0 = encoded.drawn(Some(base), None, base, 0.5).unwrap();
    presented.push_pending(d0, s0);
    assert!(tracker.next_deadline().is_some(), "waiting while frame 0 is in flight");

    // Frame 1 is Unchanged (no present).
    encoded.unchanged(None);

    // Poll before vblank: still Pending.
    let mut pending = Vec::new();
    let mut out = Vec::new();
    presented.waiting_drawables(&mut pending);
    assert_eq!(
        tracker.poll_with(&dxgi, base + Duration::from_millis(4), Some(120.0), &pending, &mut out),
        PollAction::KeepWaiting
    );
    assert!(out.is_empty());

    // At +9 ms, DXGI reports PresentCount=1 scanned out at +8 ms.
    let t_poll = base + Duration::from_millis(9);
    let qpc_poll = qpc_base + 90_000;
    let qpc_scanout = qpc_base + 80_000;
    dxgi.qpc.set(Some((qpc_poll, freq)));
    dxgi.land(1, qpc_scanout);
    assert_eq!(
        tracker.poll_with(&dxgi, t_poll, Some(120.0), &pending, &mut out),
        PollAction::Completed
    );
    presented.apply_completions(out.drain(..));

    assert_eq!(seen.borrow().len(), 1);
    assert_eq!(seen.borrow()[0].seq(), s0);
    assert_eq!(seen.borrow()[0].window(), Some("main"));
    assert_eq!(seen.borrow()[0].presented_at(), Some(base + Duration::from_millis(8)));
    assert!(!presented.has_pending());
    assert_eq!(tracker.next_deadline(), None, "idle window must clear wake deadline");
}

#[test]
fn skipped_or_overwritten_older_frames_report_none_without_faking_timestamps() {
    let base = crate::time::now() + Duration::from_secs(10);
    let freq = 10_000_000i64;
    let qpc_base = 5_000_000_000i64;
    let dxgi = FakeDxgi::new(qpc_base, freq);
    let mut tracker = DxgiPresentTracker::default();
    let (seen, pres_hook) = logging();
    let mut presented = FramePresentReports::new(Some(pres_hook), Some("main"));

    for (count, seq) in [(1u32, 10u64), (2, 11), (3, 12)] {
        dxgi.present(count);
        let d = tracker.record_present_with(&dxgi, base, Some(60.0)).unwrap();
        presented.push_pending(d, seq);
    }

    // DXGI's single-slot stats jumped straight to PresentCount=3 (frames 1 and 2 were dropped
    // before scanout or overwritten before poll).
    let t_poll = base + Duration::from_millis(20);
    dxgi.qpc.set(Some((qpc_base + 200_000, freq)));
    dxgi.land(3, qpc_base + 160_000);
    let mut pending = Vec::new();
    let mut out = Vec::new();
    presented.waiting_drawables(&mut pending);
    assert_eq!(
        tracker.poll_with(&dxgi, t_poll, Some(60.0), &pending, &mut out),
        PollAction::Completed
    );
    presented.apply_completions(out.drain(..));

    let got = seen.borrow();
    assert_eq!(got.len(), 3);
    assert_eq!((got[0].seq(), got[0].presented_at()), (10, None));
    assert_eq!((got[1].seq(), got[1].presented_at()), (11, None));
    assert_eq!((got[2].seq(), got[2].presented_at()), (12, Some(base + Duration::from_millis(16))));
    assert_eq!(tracker.next_deadline(), None);
}

#[test]
fn present_count_u32_wraparound_preserves_monotonic_correlation() {
    let base = crate::time::now() + Duration::from_secs(10);
    let freq = 10_000_000i64;
    let qpc_base = 5_000_000_000i64;
    let dxgi = FakeDxgi::new(qpc_base, freq);
    let mut tracker = DxgiPresentTracker::default();
    let (seen, pres_hook) = logging();
    let mut presented = FramePresentReports::new(Some(pres_hook), Some("main"));

    for (raw, seq) in [(u32::MAX, 1u64), (0u32, 2u64), (1u32, 3u64)] {
        dxgi.present(raw);
        let d = tracker.record_present_with(&dxgi, base, Some(60.0)).unwrap();
        presented.push_pending(d, seq);
    }

    // Stats reports wrapped count 0 (between u32::MAX and 1).
    dxgi.qpc.set(Some((qpc_base + 100_000, freq)));
    dxgi.land(0, qpc_base + 80_000);
    let mut pending = Vec::new();
    let mut out = Vec::new();
    presented.waiting_drawables(&mut pending);
    assert_eq!(
        tracker.poll_with(&dxgi, base + Duration::from_millis(10), Some(60.0), &pending, &mut out),
        PollAction::Completed
    );
    presented.apply_completions(out.drain(..));

    {
        let got = seen.borrow();
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].seq(), got[0].presented_at()), (1, None));
        assert_eq!((got[1].seq(), got[1].presented_at()), (2, Some(base + Duration::from_millis(8))));
    }
    assert!(presented.has_pending(), "frame 3 (count 1) is still waiting");
    assert!(tracker.next_deadline().is_some());

    // Then stats reports wrapped count 1.
    dxgi.qpc.set(Some((qpc_base + 200_000, freq)));
    dxgi.land(1, qpc_base + 160_000);
    presented.waiting_drawables(&mut pending);
    assert_eq!(
        tracker.poll_with(&dxgi, base + Duration::from_millis(20), Some(60.0), &pending, &mut out),
        PollAction::Completed
    );
    presented.apply_completions(out.drain(..));

    let got = seen.borrow();
    assert_eq!(got.len(), 3);
    assert_eq!((got[2].seq(), got[2].presented_at()), (3, Some(base + Duration::from_millis(16))));
    assert_eq!(tracker.next_deadline(), None);
}

#[test]
fn unsupported_swap_chain_stops_polling_without_faking_callbacks_until_reset() {
    let base = crate::time::now() + Duration::from_secs(10);
    let dxgi = FakeDxgi::new(5_000_000_000, 10_000_000);
    let mut tracker = DxgiPresentTracker::default();
    let (seen, pres_hook) = logging();
    let mut presented = FramePresentReports::new(Some(pres_hook), Some("main"));

    dxgi.present(1);
    let d0 = tracker.record_present_with(&dxgi, base, Some(60.0)).unwrap();
    presented.push_pending(d0, 0);

    dxgi.stats.set(StatsRead::Unsupported);
    let mut pending = Vec::new();
    let mut out = Vec::new();
    presented.waiting_drawables(&mut pending);
    assert_eq!(
        tracker.poll_with(&dxgi, base + Duration::from_millis(8), Some(60.0), &pending, &mut out),
        PollAction::StopWaiting
    );
    presented.drop_pending();

    assert!(tracker.is_unsupported());
    assert_eq!(tracker.next_deadline(), None);
    assert!(seen.borrow().is_empty(), "unsupported swap chain must never fabricate a callback");
    dxgi.present(2);
    assert_eq!(
        tracker.record_present_with(&dxgi, base + Duration::from_millis(16), Some(60.0)),
        None,
        "stay disabled until swap chain replacement resets tracker"
    );

    // Replacing the swap chain resets unsupported status.
    tracker.reset();
    assert!(!tracker.is_unsupported());
    dxgi.stats.set(StatsRead::Pending);
    dxgi.present(1);
    assert!(tracker.record_present_with(&dxgi, base + Duration::from_millis(32), Some(60.0)).is_some());
}

#[test]
fn settle_timeout_clears_deadline_without_faking_callbacks() {
    let base = crate::time::now() + Duration::from_secs(10);
    let dxgi = FakeDxgi::new(5_000_000_000, 10_000_000);
    let mut tracker = DxgiPresentTracker::default();
    let (seen, pres_hook) = logging();
    let mut presented = FramePresentReports::new(Some(pres_hook), Some("main"));

    dxgi.present(1);
    let d0 = tracker.record_present_with(&dxgi, base, Some(60.0)).unwrap();
    presented.push_pending(d0, 0);

    let mut pending = Vec::new();
    let mut out = Vec::new();
    presented.waiting_drawables(&mut pending);
    // Still pending before SETTLE_TIMEOUT.
    assert_eq!(
        tracker.poll_with(&dxgi, base + Duration::from_millis(50), Some(60.0), &pending, &mut out),
        PollAction::KeepWaiting
    );
    assert!(tracker.next_deadline().is_some());

    // Once SETTLE_TIMEOUT elapses without DXGI reporting the frame (e.g. occluded/minimized),
    // stop polling cleanly without fabricating a timestamp.
    assert_eq!(
        tracker.poll_with(&dxgi, base + SETTLE_TIMEOUT, Some(60.0), &pending, &mut out),
        PollAction::StopWaiting
    );
    presented.drop_pending();
    assert_eq!(tracker.next_deadline(), None);
    assert!(seen.borrow().is_empty());
    assert!(!presented.has_pending());
}

fn std_sample(
    present_count: u32,
    present_refresh_count: u32,
    sync_refresh_count: u32,
    sync_qpc_time: i64,
) -> RawDxgiStats {
    let raw = DXGI_FRAME_STATISTICS {
        PresentCount: present_count,
        PresentRefreshCount: present_refresh_count,
        SyncRefreshCount: sync_refresh_count,
        SyncQPCTime: sync_qpc_time,
        ..Default::default()
    };
    RawDxgiStats::from_std(&raw)
}

fn media_sample(
    present_count: u32,
    present_refresh_count: u32,
    sync_refresh_count: u32,
    sync_qpc_time: i64,
) -> RawDxgiStats {
    let raw = DXGI_FRAME_STATISTICS_MEDIA {
        PresentCount: present_count,
        PresentRefreshCount: present_refresh_count,
        SyncRefreshCount: sync_refresh_count,
        SyncQPCTime: sync_qpc_time,
        ..Default::default()
    };
    RawDxgiStats::from_media(&raw)
}

fn poll_single_present(
    sample: RawDxgiStats,
    t_sync: Instant,
    poll_after_sync: Duration,
    qpc_freq: i64,
    refresh_hz: Option<f64>,
) -> (PollAction, Option<Instant>, Option<Instant>) {
    let poll_ticks =
        (poll_after_sync.as_nanos() * (qpc_freq as u128) / 1_000_000_000) as i64;
    let dxgi = FakeDxgi::new(sample.sync_qpc_time, qpc_freq);
    let mut tracker = DxgiPresentTracker::default();
    dxgi.present(sample.present_count);
    let drawable = tracker.record_present_with(&dxgi, t_sync, refresh_hz).unwrap();
    dxgi.qpc.set(Some((sample.sync_qpc_time + poll_ticks, qpc_freq)));
    dxgi.stats.set(StatsRead::Sample(sample));
    let mut out = Vec::new();
    let action = tracker.poll_with(
        &dxgi,
        t_sync + poll_after_sync,
        refresh_hz,
        &[drawable],
        &mut out,
    );
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, drawable);
    (action, out[0].1, tracker.next_deadline())
}

#[test]
fn std_and_media_readers_correlate_matching_and_offset_refresh_counts() {
    // Exact anomalyco/rune#4281 fixture: fixed 100 Hz, present 7, SyncRefreshCount=100,
    // SyncQPCTime=1_000_000 (T), poll at 1_030_000 (T + 30 ms) with 1 MHz QPC.
    let t = crate::time::now() + Duration::from_secs(10);
    let freq = 1_000_000i64;
    let sync_qpc = 1_000_000i64;
    let poll_after = Duration::from_millis(30);

    let cases = [
        (100u32, Some(100.0), Some(t), "exact match"),
        (100, None, Some(t), "exact match does not require refresh_hz"),
        (102, Some(100.0), Some(t + Duration::from_millis(20)), "forward +2 refreshes"),
        (98, Some(100.0), Some(t - Duration::from_millis(20)), "backward -2 refreshes"),
        (103, Some(100.0), Some(t + Duration::from_millis(30)), "boundary == poll time"),
        (104, Some(100.0), None, "extrapolated past poll QPC returns None"),
    ];

    for (label, build) in [
        ("std", std_sample as fn(u32, u32, u32, i64) -> RawDxgiStats),
        ("media", media_sample as fn(u32, u32, u32, i64) -> RawDxgiStats),
    ] {
        for (present_refresh, hz, expected, note) in cases {
            let sample = build(7, present_refresh, 100, sync_qpc);
            assert_eq!(sample.present_refresh_count, present_refresh, "{label}: {note}");
            assert_eq!(sample.sync_refresh_count, 100, "{label}: {note}");
            let (action, got, deadline) =
                poll_single_present(sample, t, poll_after, freq, hz);
            assert_eq!(action, PollAction::Completed, "{label}: {note}");
            assert_eq!(got, expected, "{label}: {note}");
            assert_eq!(deadline, None, "{label}: resolved frame clears deadline ({note})");
        }
    }
}

#[test]
fn mismatched_refresh_counts_return_none_without_reliable_period_or_bounds() {
    let t = crate::time::now() + Duration::from_secs(120);
    let freq = 1_000_000i64;
    let sync_qpc = 100_000_000i64;
    let qpc_now = sync_qpc + 800_000; // +800 ms so +/-64 refreshes at 100 Hz (640 ms) fit.
    let now = t + Duration::from_millis(800);

    for build in [
        std_sample as fn(u32, u32, u32, i64) -> RawDxgiStats,
        media_sample as fn(u32, u32, u32, i64) -> RawDxgiStats,
    ] {
        // Missing, non-finite, Win32 sentinel (0/1 Hz), or out-of-range refresh rates.
        let mismatch = build(7, 102, 100, sync_qpc);
        for bad_hz in [
            None,
            Some(0.0),
            Some(1.0),
            Some(-100.0),
            Some(f64::NAN),
            Some(f64::INFINITY),
            Some(f64::NEG_INFINITY),
            Some(5.0),
            Some(1500.0),
        ] {
            assert_eq!(stats_presented_at(now, qpc_now, freq, mismatch, bad_hz), None);
        }

        // Unpopulated zero refresh count paired with a non-wrapping positive count.
        for (p_ref, s_ref) in [(0, 2), (2, 0), (0, 100), (100, 0)] {
            let sample = build(7, p_ref, s_ref, sync_qpc);
            assert_eq!(stats_presented_at(now, qpc_now, freq, sample, Some(100.0)), None);
        }
        // Matching 0 == 0 preserves the exact-match fast path.
        assert_eq!(
            stats_presented_at(now, qpc_now, freq, build(7, 0, 0, sync_qpc), Some(100.0)),
            Some(t)
        );

        // Delta bounds: +/-MAX_REFRESH_DELTA allowed, beyond or i32::MIN rejected without panic.
        let max_d = MAX_REFRESH_DELTA;
        let max_ms = Duration::from_millis(u64::from(max_d) * 10);
        assert_eq!(
            stats_presented_at(now, qpc_now, freq, build(7, 100 + max_d, 100, sync_qpc), Some(100.0)),
            Some(t + max_ms)
        );
        assert_eq!(
            stats_presented_at(now, qpc_now, freq, build(7, 100, 100 + max_d, sync_qpc), Some(100.0)),
            Some(t - max_ms)
        );
        assert_eq!(
            stats_presented_at(now, qpc_now, freq, build(7, 100 + max_d + 1, 100, sync_qpc), Some(100.0)),
            None
        );
        assert_eq!(
            stats_presented_at(now, qpc_now, freq, build(7, 100, 100 + max_d + 1, sync_qpc), Some(100.0)),
            None
        );
        assert_eq!(
            stats_presented_at(now, qpc_now, freq, build(7, 100u32.wrapping_add(0x8000_0000), 100, sync_qpc), Some(100.0)),
            None
        );

        // Extrapolated time before QPC epoch (10 ms - 20 ms <= 0).
        let near_boot = build(7, 98, 100, 10_000);
        assert_eq!(stats_presented_at(now, 50_000, freq, near_boot, Some(100.0)), None);

        // Extrapolated time pushing total skew past MAX_CLOCK_SKEW (59.99 s + 20 ms > 60 s).
        let near_skew_qpc = qpc_now - 59_990_000;
        let near_skew = build(7, 98, 100, near_skew_qpc);
        assert_eq!(stats_presented_at(now, qpc_now, freq, near_skew, Some(100.0)), None);
    }
}

#[test]
fn refresh_count_u32_wraparound_extrapolates_forward_and_backward() {
    let t = crate::time::now() + Duration::from_secs(10);
    let freq = 1_000_000i64;
    let sync_qpc = 1_000_000i64;
    let poll_after = Duration::from_millis(60);

    let wrap_cases = [
        (0u32, u32::MAX, Some(t + Duration::from_millis(10)), "u32::MAX -> 0 (+1)"),
        (1, u32::MAX, Some(t + Duration::from_millis(20)), "u32::MAX -> 1 (+2)"),
        (0, u32::MAX - 1, Some(t + Duration::from_millis(20)), "u32::MAX-1 -> 0 (+2)"),
        (u32::MAX, 0, Some(t - Duration::from_millis(10)), "0 -> u32::MAX (-1)"),
        (u32::MAX - 1, 1, Some(t - Duration::from_millis(30)), "1 -> u32::MAX-1 (-3)"),
        (u32::MAX, u32::MAX, Some(t), "u32::MAX == u32::MAX (0)"),
    ];

    for (label, build) in [
        ("std", std_sample as fn(u32, u32, u32, i64) -> RawDxgiStats),
        ("media", media_sample as fn(u32, u32, u32, i64) -> RawDxgiStats),
    ] {
        for (p_ref, s_ref, expected, note) in wrap_cases {
            let sample = build(7, p_ref, s_ref, sync_qpc);
            let (action, got, _) =
                poll_single_present(sample, t, poll_after, freq, Some(100.0));
            assert_eq!(action, PollAction::Completed, "{label}: {note}");
            assert_eq!(got, expected, "{label}: {note}");
        }

        // Multi-refresh fractional period multiplies before rounding (3 / 60 Hz = 50 ms exact,
        // -3 / 120 Hz = -25 ms exact).
        let (_, at_60, _) =
            poll_single_present(build(7, 1, u32::MAX - 1, sync_qpc), t, poll_after, freq, Some(60.0));
        assert_eq!(at_60, Some(t + Duration::from_millis(50)), "{label}: 3 refreshes at 60 Hz");
        let (_, at_120, _) =
            poll_single_present(build(7, u32::MAX - 1, 1, sync_qpc), t, poll_after, freq, Some(120.0));
        assert_eq!(at_120, Some(t - Duration::from_millis(25)), "{label}: -3 refreshes at 120 Hz");
    }
}

#[test]
fn pending_present_requires_seed_wraps_u32_and_clears_on_reset() {
    let base = crate::time::now() + Duration::from_secs(10);
    let dxgi = FakeDxgi::new(1_000_000, 1_000_000);
    let mut tracker = DxgiPresentTracker::default();
    assert!(!tracker.can_record_pending_present());
    assert_eq!(tracker.record_pending_present(base, Some(165.0)), None);

    dxgi.present(u32::MAX);
    let seeded = tracker.record_present_with(&dxgi, base, Some(165.0)).unwrap();
    assert_eq!(seeded, u64::from(u32::MAX));
    assert!(tracker.can_record_pending_present());

    let next = tracker.record_pending_present(base + Duration::from_millis(6), Some(165.0));
    assert_eq!(next, Some(u64::from(u32::MAX) + 1));
    assert_eq!(tracker.last_present_raw, Some((0, u64::from(u32::MAX) + 1)));

    let mut out = Vec::new();
    dxgi.stats.set(StatsRead::Unsupported);
    assert_eq!(
        tracker.poll_with(&dxgi, base + Duration::from_millis(12), Some(165.0), &[seeded + 1], &mut out),
        PollAction::StopWaiting
    );
    assert!(tracker.can_record_pending_present());
    assert_eq!(tracker.record_pending_present(base + Duration::from_millis(18), Some(165.0)), None);

    tracker.reset();
    assert!(!tracker.can_record_pending_present());
}

#[test]
fn pending_present_invalidates_on_untracked_timeout_and_none_until_reseeded() {
    let base = crate::time::now() + Duration::from_secs(10);
    let dxgi = FakeDxgi::new(1_000_000, 1_000_000);
    let mut tracker = DxgiPresentTracker::default();

    // Seed synchronously at count 5.
    dxgi.present(5);
    assert_eq!(tracker.record_present_with(&dxgi, base, Some(165.0)), Some(5));
    assert!(tracker.can_record_pending_present());

    // 1. Feedbackless / occluded / failed present invalidates prediction while keeping baseline.
    tracker.note_untracked_present();
    assert!(!tracker.can_record_pending_present());
    assert_eq!(tracker.last_present_raw, Some((5, 5)));
    assert_eq!(tracker.record_pending_present(base + Duration::from_millis(6), Some(165.0)), None);

    // Next synchronous present after 3 skipped frames re-seeds at 9 and re-enables prediction.
    dxgi.present(9);
    let t1 = base + Duration::from_millis(12);
    assert_eq!(tracker.record_present_with(&dxgi, t1, Some(165.0)), Some(9));
    assert!(tracker.can_record_pending_present());

    // 2. SETTLE_TIMEOUT clears predictability while keeping baseline until re-seeded.
    let mut out = Vec::new();
    let expired = t1 + SETTLE_TIMEOUT;
    assert_eq!(tracker.poll_with(&dxgi, expired, Some(165.0), &[9], &mut out), PollAction::StopWaiting);
    assert!(!tracker.can_record_pending_present());
    assert_eq!(tracker.record_pending_present(expired, Some(165.0)), None);

    dxgi.present(10);
    let t2 = expired + Duration::from_millis(6);
    assert_eq!(tracker.record_present_with(&dxgi, t2, Some(165.0)), Some(10));
    assert!(tracker.can_record_pending_present());

    // 3. record_present_with returning None (delta == 0, out-of-window, or missing count) clears it.
    dxgi.present(10);
    assert_eq!(tracker.record_present_with(&dxgi, t2 + Duration::from_millis(1), Some(165.0)), None);
    assert!(!tracker.can_record_pending_present());

    dxgi.present(11);
    assert_eq!(tracker.record_present_with(&dxgi, t2 + Duration::from_millis(6), Some(165.0)), Some(11));
    assert!(tracker.can_record_pending_present());

    dxgi.present(11 + 2048);
    assert_eq!(tracker.record_present_with(&dxgi, t2 + Duration::from_millis(12), Some(165.0)), None);
    assert!(!tracker.can_record_pending_present());

    dxgi.present(12);
    assert_eq!(tracker.record_present_with(&dxgi, t2 + Duration::from_millis(18), Some(165.0)), Some(12));
    assert!(tracker.can_record_pending_present());

    dxgi.last_present.set(None);
    assert_eq!(tracker.record_present_with(&dxgi, t2 + Duration::from_millis(24), Some(165.0)), None);
    assert!(!tracker.can_record_pending_present());

    // 4. defer_poll_while_in_flight advances expired deadline without moving a future one.
    dxgi.present(13);
    let t3 = t2 + Duration::from_millis(30);
    assert_eq!(tracker.record_present_with(&dxgi, t3, Some(165.0)), Some(13));
    let initial_deadline = tracker.next_deadline().unwrap();
    tracker.defer_poll_while_in_flight(t3 + Duration::from_millis(1), Some(165.0));
    assert_eq!(tracker.next_deadline(), Some(initial_deadline));
    tracker.defer_poll_while_in_flight(initial_deadline, Some(165.0));
    assert!(tracker.next_deadline().unwrap() > initial_deadline);
    tracker.defer_poll_while_in_flight(t3 + SETTLE_TIMEOUT - Duration::from_millis(1), Some(165.0));
    assert_eq!(tracker.next_deadline(), Some(t3 + SETTLE_TIMEOUT));
}
