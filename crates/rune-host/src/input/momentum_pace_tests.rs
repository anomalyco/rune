use std::time::Duration;

use super::*;

const P120: Duration = Duration::from_nanos(8_333_333);
const P60: Duration = Duration::from_nanos(16_666_667);

fn ms(v: f64) -> Duration {
    Duration::from_secs_f64(v / 1000.0)
}

fn report(
    t0: Instant,
    stamped_ms: f64,
    heard_ms: f64,
    dx: f64,
    dy: f64,
    phase: GesturePhase,
) -> MomentumReport<u8> {
    MomentumReport {
        dx,
        dy,
        phase,
        cancelled: false,
        stamped: t0 + ms(stamped_ms),
        heard: t0 + ms(heard_ms),
        meta: 1,
    }
}

fn count_uneven(deltas: &[f64]) -> (usize, usize) {
    let Some(first) = deltas.iter().position(|&v| v != 0.0) else {
        return (0, 0);
    };
    let Some(last) = deltas.iter().rposition(|&v| v != 0.0) else {
        return (0, 0);
    };
    let mut uneven = 0;
    let mut zeros = 0;
    for i in (first + 2)..last.saturating_sub(1) {
        let mut nb = [
            deltas[i - 2].abs(),
            deltas[i - 1].abs(),
            deltas[i + 1].abs(),
            deltas[i + 2].abs(),
        ];
        nb.sort_by(f64::total_cmp);
        let med = 0.5 * (nb[1] + nb[2]);
        let v = deltas[i].abs();
        if v == 0.0 {
            zeros += 1;
        }
        if med > 0.0 && (v < 0.25 * med || v > 1.6 * med) {
            uneven += 1;
        }
    }
    (uneven, zeros)
}

#[test]
fn supports_only_60_and_120_hz_bands() {
    assert!(supports_refresh_period(P120));
    assert!(supports_refresh_period(P60));
    assert!(supports_refresh_period(Duration::from_micros(8_342))); // 119.88 Hz
    assert!(supports_refresh_period(Duration::from_micros(16_683))); // 59.94 Hz
    assert!(!supports_refresh_period(Duration::from_micros(4_167))); // 240 Hz
    assert!(!supports_refresh_period(Duration::from_micros(6_944))); // 144 Hz
    assert!(!supports_refresh_period(Duration::from_micros(11_111))); // 90 Hz
    assert!(!supports_refresh_period(Duration::from_micros(33_333))); // 30 Hz
    assert!(!supports_refresh_period(Duration::ZERO));
}

#[test]
fn smooths_jittered_120hz_stream_and_preserves_exact_sum_and_phases() {
    let t0 = crate::time::now() + Duration::from_secs(1);
    let step_ms = 1000.0 / 120.0;
    // Deterministic 120 Hz decaying flick with alternating delivery latency (0.5 ms vs 5.5 ms)
    // and ±2.0 ms timestamp jitter that repeatedly straddles the 8.33 ms frame boundary.
    let n = 60usize;
    let mut reports = Vec::with_capacity(n + 1);
    let mut total_in_x = 0.0;
    let mut total_in_y = 0.0;
    for i in 0..n {
        let ideal = i as f64 * step_ms;
        let stamp_jitter = match i % 4 {
            0 => 0.0,
            1 => 1.8,
            2 => -1.6,
            _ => 0.7,
        };
        let stamped = (ideal + stamp_jitter).max(0.0);
        // Straddle the frame boundary so raw arrival alternates 2-reports and 0-reports.
        let delay = if i % 5 == 2 { 5.4 } else { 0.8 };
        let heard = ideal + delay;
        let dy = -(240.0 * 0.96_f64.powi(i as i32));
        let dx = dy * 0.25;
        total_in_x += dx;
        total_in_y += dy;
        let phase = if i == 0 {
            GesturePhase::Began
        } else {
            GesturePhase::Moved
        };
        reports.push((heard.max(stamped), report(t0, stamped, heard.max(stamped), dx, dy, phase)));
    }
    let end_ms = n as f64 * step_ms;
    reports.push((
        end_ms + 1.0,
        report(t0, end_ms, end_ms + 1.0, 0.0, 0.0, GesturePhase::Ended),
    ));

    let mut pacer = MomentumPacer::default();
    let mut ri = 0;
    let mut raw_ri = 0;
    let mut raw_out = Vec::new();
    let mut paced_out = Vec::new();
    let mut phases = Vec::new();
    let mut total_out_x = 0.0;
    let mut total_out_y = 0.0;

    // Frame begins at `k * 8.333 + 3.0 ms`, right between the 0.8 ms and 5.4 ms deliveries.
    for k in 0..(n + 8) {
        let began_ms = k as f64 * step_ms + 3.0;
        let mut raw_sum = 0.0;
        while raw_ri < reports.len() && reports[raw_ri].0 <= began_ms {
            raw_sum += reports[raw_ri].1.dy;
            raw_ri += 1;
        }
        raw_out.push(raw_sum);

        while ri < reports.len() && reports[ri].0 <= began_ms {
            let r = reports[ri].1;
            ri += 1;
            match pacer.push(r, P120) {
                PushOutcome::Queued(steps) => {
                    for s in steps {
                        total_out_x += s.dx;
                        total_out_y += s.dy;
                        phases.push(s.phase);
                    }
                }
                PushOutcome::Passthrough(_) => panic!("active glide must queue report"),
            }
        }
        let mut frame_dy = 0.0;
        for s in pacer.take_frame(t0 + ms(began_ms), P120) {
            total_out_x += s.dx;
            total_out_y += s.dy;
            frame_dy += s.dy;
            phases.push(s.phase);
        }
        paced_out.push(frame_dy);
    }

    assert!(!pacer.is_active(), "glide must finish and return to idle");
    assert!(!pacer.has_pending());
    assert!((total_out_x - total_in_x).abs() < 1e-6, "x sum: {total_out_x} vs {total_in_x}");
    assert!((total_out_y - total_in_y).abs() < 1e-6, "y sum: {total_out_y} vs {total_in_y}");
    assert_eq!(phases.first(), Some(&GesturePhase::Began));
    assert_eq!(phases.last(), Some(&GesturePhase::Ended));
    assert_eq!(phases.iter().filter(|&&p| p == GesturePhase::Began).count(), 1);
    assert_eq!(phases.iter().filter(|&&p| p == GesturePhase::Ended).count(), 1);
    // First frame after finger lift moves immediately instead of stalling at 0.
    assert!(paced_out[0] < -150.0, "first frame stalled: {}", paced_out[0]);

    let (raw_uneven, raw_zeros) = count_uneven(&raw_out);
    let (paced_uneven, paced_zeros) = count_uneven(&paced_out);
    assert!(raw_zeros >= 8, "fixture should produce raw zero frames, got {raw_zeros}");
    assert!(raw_uneven >= 16, "fixture should produce raw uneven frames, got {raw_uneven}");
    assert_eq!(paced_zeros, 0, "paced stream must have 0 zero-movement frames: {paced_out:?}");
    assert_eq!(paced_uneven, 0, "paced stream must have 0 uneven frames: {paced_out:?}");
}

#[test]
fn handles_60hz_display_with_both_60hz_and_120hz_reports() {
    for report_hz in [60.0_f64, 120.0_f64] {
        let t0 = crate::time::now() + Duration::from_secs(1);
        let r_step = 1000.0 / report_hz;
        let f_step = 1000.0 / 60.0;
        let n = (report_hz * 0.5) as usize;
        let mut reports = Vec::with_capacity(n + 1);
        let mut total_in = 0.0;
        for i in 0..n {
            let stamped = i as f64 * r_step;
            let delay = if i % 4 == 1 { 5.0 } else { 1.0 };
            let dy = -100.0;
            total_in += dy;
            let phase = if i == 0 {
                GesturePhase::Began
            } else {
                GesturePhase::Moved
            };
            reports.push((stamped + delay, report(t0, stamped, stamped + delay, 0.0, dy, phase)));
        }
        let end_ms = n as f64 * r_step;
        reports.push((
            end_ms + 1.0,
            report(t0, end_ms, end_ms + 1.0, 0.0, 0.0, GesturePhase::Ended),
        ));

        let mut pacer = MomentumPacer::default();
        let mut ri = 0;
        let mut out = Vec::new();
        for k in 0..40 {
            let began_ms = k as f64 * f_step + 3.0;
            while ri < reports.len() && reports[ri].0 <= began_ms {
                let _ = pacer.push(reports[ri].1, P60);
                ri += 1;
            }
            let sum: f64 = pacer.take_frame(t0 + ms(began_ms), P60).into_iter().map(|s| s.dy).sum();
            out.push(sum);
        }
        assert!(!pacer.is_active(), "report_hz={report_hz}");
        let total_out: f64 = out.iter().sum();
        assert!((total_out - total_in).abs() < 1e-6, "report_hz={report_hz}: {total_out} vs {total_in}");
        let (uneven, zeros) = count_uneven(&out);
        assert_eq!(zeros, 0, "report_hz={report_hz}: {out:?}");
        assert_eq!(uneven, 0, "report_hz={report_hz}: {out:?}");
    }
}

#[test]
fn idle_moved_and_ended_pass_through_and_flush_preserves_open_and_draining() {
    let t0 = crate::time::now() + Duration::from_secs(1);
    let mut pacer = MomentumPacer::default();
    assert_eq!(
        pacer.push(report(t0, 0.0, 1.0, 0.0, -10.0, GesturePhase::Moved), P120),
        PushOutcome::Passthrough(PacedSteps::empty())
    );
    assert_eq!(
        pacer.push(report(t0, 8.0, 9.0, 0.0, 0.0, GesturePhase::Ended), P120),
        PushOutcome::Passthrough(PacedSteps::empty())
    );

    // Flush while Open emits remaining delta without synthesizing Ended.
    let _ = pacer.push(report(t0, 0.0, 1.0, 4.0, -100.0, GesturePhase::Began), P120);
    let first: Vec<_> = pacer.take_frame(t0 + ms(2.0), P120).into_iter().collect();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].phase, GesturePhase::Began);
    let flushed: Vec<_> = pacer.flush().into_iter().collect();
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].phase, GesturePhase::Moved);
    assert!((first[0].dx + flushed[0].dx - 4.0).abs() < 1e-9);
    assert!((first[0].dy + flushed[0].dy + 100.0).abs() < 1e-9);
    assert!(!pacer.is_active());

    // Flush while Draining emits remaining delta followed by Ended.
    let _ = pacer.push(report(t0, 0.0, 1.0, 0.0, -80.0, GesturePhase::Began), P120);
    let _ = pacer.push(report(t0, 8.0, 9.0, 0.0, -20.0, GesturePhase::Ended), P120);
    let flushed: Vec<_> = pacer.flush().into_iter().collect();
    assert_eq!(flushed.len(), 2);
    assert_eq!(flushed[0].phase, GesturePhase::Began);
    assert!((flushed[0].dy + 100.0).abs() < 1e-9);
    assert_eq!(flushed[1].phase, GesturePhase::Ended);
    assert!(!flushed[1].cancelled);
    assert!(!pacer.is_active());
}

#[test]
fn cancel_and_stop_if_draining_drop_unshown_tail_without_jumping() {
    let t0 = crate::time::now() + Duration::from_secs(1);
    let mut pacer = MomentumPacer::default();

    // Cancel before Began is sent emits nothing.
    let _ = pacer.push(report(t0, 0.0, 1.0, 0.0, -200.0, GesturePhase::Began), P120);
    assert!(pacer.cancel().is_empty());
    assert!(!pacer.is_active());

    // Cancel while Open after Began was sent emits cancelled Ended with zero delta.
    let _ = pacer.push(report(t0, 0.0, 1.0, 0.0, -200.0, GesturePhase::Began), P120);
    let _ = pacer.take_frame(t0 + ms(2.0), P120);
    assert!(pacer.stop_if_draining().is_empty(), "open glide stays active on stop_if_draining");
    let mut c = report(t0, 8.0, 9.0, 0.0, -180.0, GesturePhase::Ended);
    c.cancelled = true;
    let PushOutcome::Queued(steps) = pacer.push(c, P120) else {
        panic!("expected queued cancel");
    };
    let steps: Vec<_> = steps.into_iter().collect();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].phase, GesturePhase::Ended);
    assert!(steps[0].cancelled);
    assert_eq!(steps[0].dy, 0.0);
    assert!(!pacer.is_active());

    // stop_if_draining closes a draining glide with a non-cancelled Ended and zero delta.
    let _ = pacer.push(report(t0, 0.0, 1.0, 0.0, -200.0, GesturePhase::Began), P120);
    let _ = pacer.take_frame(t0 + ms(2.0), P120);
    let _ = pacer.push(report(t0, 8.0, 9.0, 0.0, 0.0, GesturePhase::Ended), P120);
    let stopped: Vec<_> = pacer.stop_if_draining().into_iter().collect();
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0].phase, GesturePhase::Ended);
    assert!(!stopped[0].cancelled);
    assert_eq!(stopped[0].dy, 0.0);
    assert!(!pacer.is_active());
}

#[test]
fn bounds_segment_queue_and_preserves_sum_on_overflow_and_duplicate_timestamps() {
    let t0 = crate::time::now() + Duration::from_secs(1);
    let mut pacer = MomentumPacer::default();
    let count = MAX_SEGMENTS + 32;
    for i in 0..count {
        let phase = if i == 0 {
            GesturePhase::Began
        } else {
            GesturePhase::Moved
        };
        // All stamped identically to exercise duplicate-timestamp straightening as well.
        let _ = pacer.push(report(t0, 10.0, 10.0, 0.0, -5.0, phase), P120);
    }
    let State::Active(g) = &pacer.state else {
        panic!("expected active");
    };
    assert!(g.segments.len() <= MAX_SEGMENTS);
    let flushed: Vec<_> = pacer.flush().into_iter().collect();
    assert_eq!(flushed.len(), 1);
    assert!((flushed[0].dy + (count as f64) * 5.0).abs() < 1e-9);
}

#[test]
fn degenerate_zero_began_then_ended_closes_immediately() {
    let t0 = crate::time::now() + Duration::from_secs(1);
    let mut pacer = MomentumPacer::default();
    let _ = pacer.push(report(t0, 0.0, 0.0, 0.0, 0.0, GesturePhase::Began), P120);
    assert!(pacer.has_pending());
    let PushOutcome::Queued(steps) =
        pacer.push(report(t0, 8.0, 8.0, 0.0, 0.0, GesturePhase::Ended), P120)
    else {
        panic!("expected queued close");
    };
    let phases: Vec<_> = steps.into_iter().map(|s| s.phase).collect();
    assert_eq!(phases, vec![GesturePhase::Began, GesturePhase::Ended]);
    assert!(!pacer.is_active());
}
