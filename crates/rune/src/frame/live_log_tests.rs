use super::*;

#[cfg(all(windows, target_arch = "x86_64"))]
fn burn_cpu_ms(ms: u64) {
    let start = crate::time::now();
    let mut acc = 0u64;
    while start.elapsed() < std::time::Duration::from_millis(ms) {
        acc = acc.wrapping_add(std::hint::black_box(1));
    }
    std::hint::black_box(acc);
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn stamp_delta_does_not_include_prior_thread_cpu_when_rate_arrives_mid_frame() {
    burn_cpu_ms(15);
    let start = Stamp::now();
    std::thread::sleep(std::time::Duration::from_millis(25));
    let end = Stamp::now();
    let delta_ns = cpu_delta(start, end).expect("cycle rate known after 25 ms");
    assert!(
        delta_ns < 5_000_000,
        "a sleeping span must not absorb prior thread CPU: delta_ns={delta_ns}"
    );
}

#[test]
fn stamp_delta_is_none_when_either_stamp_has_no_cpu_mark() {
    let present = Stamp::now();
    let missing = Stamp { wall: present.wall, cpu: None };
    assert_eq!(cpu_delta(missing, present), None);
    assert_eq!(cpu_delta(present, missing), None);
    assert_eq!(cpu_delta(missing, missing), None);
}

#[test]
fn pacing_skips_and_acquire_pressure_log_distinct_buckets_and_reset_per_frame() {
    use rune_present::pacing::display_link::PacingSkip;

    let stamp = Stamp { wall: 100, cpu: None };
    let empty_frame = || Frame {
        entry: stamp,
        start: stamp,
        acquired: stamp,
        built: stamp,
        uploaded: stamp,
        encoded: stamp,
        submitted: stamp,
        presented: stamp,
        phases: [0.0; 2 * PHASES],
        nodes: 0,
        shaped: 0,
        instances: 0,
        animating: false,
        why: 0,
        next: 0,
        poll_due: None,
        loop_due: None,
        loops: Vec::new(),
        damage: None,
        whole: None,
        change: None,
        looped: None,
        loop_why: None,
        loop_check: None,
    };

    let ((), lines) = capture_frames(|| {
        pacing_skip(PacingSkip::Stale);
        pacing_skip(PacingSkip::SubmitGap);
        pacing_skip(PacingSkip::SubmitGap);
        pacing_skip(PacingSkip::TargetGap);
        pacing_skip(PacingSkip::Drain);
        slot_busy();
        slot_busy();
        next_drawable_nil();
        frame(empty_frame());
        // Second frame with no skips/pressure omits both diagnostic objects.
        frame(empty_frame());
    });

    assert_eq!(lines.len(), 2);
    assert_eq!(
        lines[0]["pacing_skip"],
        serde_json::json!({ "stale": 1, "submit_gap": 2, "target_gap": 1, "drain": 1 })
    );
    assert_eq!(
        lines[0]["missed"],
        serde_json::json!({
            "occluded": 0,
            "timeout": 0,
            "outdated": 0,
            "unconfigured": 0,
            "reconfigured": 0,
            "slot_busy": 2,
            "next_drawable_nil": 1,
        })
    );
    assert!(lines[1].get("pacing_skip").is_none());
    assert!(lines[1].get("missed").is_none());
}
