use super::Clip;
use crate::rewind::tape::{Tape, quantize};

fn record_x(window: f64, dt: f64, xs: &[f32]) -> Tape {
    let mut tape = Tape::new(window, 1 << 16);
    for (i, &x) in xs.iter().enumerate() {
        tape.begin(i as f64 * dt, (1280.0, 800.0));
        tape.sample_tagged(
            1,
            quantize([x, 100.0, 140.0, 40.0], 1.0),
            false,
            Some("pill"),
            String::new,
        );
        tape.end();
    }
    tape
}

#[test]
fn final_frame_turnaround_is_not_flagged_until_a_still_frame_follows() {
    // Additive reversal frozen right after the turnaround apex (d[2] = 0.41, d[3] = 8.24).
    let truncated = Clip::from_tape(&record_x(
        30.0,
        1.0 / 64.0,
        &[517.0, 571.30, 571.71, 563.47],
    ));
    assert_eq!(truncated.len(), 4);
    assert!(!truncated.has_jump(3));
    assert!((truncated.activity(3) - 8.24).abs() < 0.01);
    let changes = truncated.changes(3);
    assert_eq!(changes.len(), 1);
    assert!(!changes[0].jump);
    assert!((changes[0].distance() - 8.24).abs() < 0.01);

    // Continuing smoothly along the return curve keeps frame 3 unflagged (d[4] = 9.51).
    let continuing = Clip::from_tape(&record_x(
        30.0,
        1.0 / 64.0,
        &[517.0, 571.30, 571.71, 563.47, 553.96],
    ));
    assert!(!continuing.has_jump(3));
    assert!(!continuing.has_jump(4));

    // Stopping dead on frame 4 confirms frame 3 was a single-frame spike.
    let stopped = Clip::from_tape(&record_x(
        30.0,
        1.0 / 64.0,
        &[517.0, 571.30, 571.71, 563.47, 563.47],
    ));
    assert!(stopped.has_jump(3));
    assert!(!stopped.has_jump(4));
}

#[test]
fn final_frame_ease_out_start_is_not_flagged_but_settled_snap_is() {
    let started = Clip::from_tape(&record_x(30.0, 1.0 / 64.0, &[0.0, 0.0, 18.0]));
    assert_eq!(started.len(), 3);
    assert!(!started.has_jump(2));
    assert!((started.activity(2) - 18.0).abs() < 0.01);

    let two_frame = Clip::from_tape(&record_x(30.0, 1.0 / 64.0, &[0.0, 100.0]));
    assert!(!two_frame.has_jump(0));
    assert!(!two_frame.has_jump(1));

    let ease_out = Clip::from_tape(&record_x(30.0, 1.0 / 64.0, &[0.0, 0.0, 18.0, 32.0]));
    assert!(!ease_out.has_jump(2));
    assert!(!ease_out.has_jump(3));

    let snapped = Clip::from_tape(&record_x(30.0, 1.0 / 64.0, &[0.0, 0.0, 18.0, 18.0]));
    assert!(snapped.has_jump(2));
    assert!(snapped.changes(2)[0].jump);
    assert!(!snapped.has_jump(3));
}

#[test]
fn interior_jump_threshold_and_one_frame_blip_still_flag() {
    let empty = Clip::from_tape(&record_x(30.0, 1.0 / 64.0, &[]));
    assert!(empty.is_empty());

    let single = Clip::from_tape(&record_x(30.0, 1.0 / 64.0, &[10.0]));
    assert!(!single.has_jump(0));

    let at_threshold = Clip::from_tape(&record_x(30.0, 1.0 / 64.0, &[0.0, 0.0, 4.0, 4.0]));
    assert!(at_threshold.has_jump(2));

    let below_threshold = Clip::from_tape(&record_x(30.0, 1.0 / 64.0, &[0.0, 0.0, 3.99, 3.99]));
    assert!(!below_threshold.has_jump(2));

    let blip = Clip::from_tape(&record_x(30.0, 1.0 / 64.0, &[0.0, 0.0, 9.0, 0.0]));
    assert!(blip.has_jump(2));
    assert!(!blip.has_jump(3));
}

#[test]
fn first_frame_after_eviction_skips_spike_but_keeps_blip() {
    // Window 1.5 s at dt = 1.0 s evicts frames 0 and 1 (base = 10.0), leaving [20.0, 20.0].
    // The prior displacement (0 -> 10) is no longer retained, so frame 0 is not a confirmed spike.
    let smooth_stop = Clip::from_tape(&record_x(1.5, 1.0, &[0.0, 10.0, 20.0, 20.0]));
    assert_eq!(smooth_stop.evicted_frames, 2);
    assert_eq!(smooth_stop.len(), 2);
    assert!(!smooth_stop.has_jump(0));
    assert!(!smooth_stop.has_jump(1));

    // A one-frame blip away from `base` and straight back is still observable at frame 0.
    let leading_blip = Clip::from_tape(&record_x(1.5, 1.0, &[10.0, 10.0, 20.0, 10.0]));
    assert_eq!(leading_blip.evicted_frames, 2);
    assert_eq!(leading_blip.len(), 2);
    assert!(leading_blip.has_jump(0));
    assert!(!leading_blip.has_jump(1));

    // A single retained frame after eviction lacks a following frame for either check.
    let single_evicted = Clip::from_tape(&record_x(0.5, 1.0, &[0.0, 10.0]));
    assert_eq!(single_evicted.evicted_frames, 1);
    assert_eq!(single_evicted.len(), 1);
    assert!(!single_evicted.has_jump(0));
}
