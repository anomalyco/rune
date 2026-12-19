use super::*;

#[track_caller]
fn near(got: f32, want: f64, tolerance: f64) {
    assert!((f64::from(got) - want).abs() <= tolerance, "got {got}, want {want}");
}

#[test]
fn raw_level_starts_silent_and_drops_immediately_without_release_tail() {
    let mut m = Meter::default();
    assert_eq!(m.raw_level(), Level::SILENT);
    assert_eq!(m.level(), Level::SILENT);

    // 0 dBFS: unsmoothed reads full scale on the first 10 ms block while smoothed is still rising.
    m.push_samples([1.0; 480].into_iter(), 48_000);
    assert_eq!(m.raw_level(), Level::new(0.0, 0.0));
    assert_eq!(m.raw_level().meter(), 1.0);
    assert!(m.level().rms_db() < -4.0, "smoothed RMS should still be attacking: {:?}", m.level());

    // Settle near 0 dBFS, then push one 10 ms silent chunk: raw drops straight to the floor.
    for _ in 0..20 {
        m.push_samples([1.0; 480].into_iter(), 48_000);
    }
    m.push_samples([0.0; 480].into_iter(), 48_000);
    assert_eq!(m.raw_level(), Level::SILENT);
    assert_eq!(m.raw_level().meter(), 0.0);
    assert!(m.level().rms_db() > -5.0, "smoothed RMS keeps release tail: {:?}", m.level());

    // -6 dBFS DC block followed by a single silent block behaves identically.
    let mut mid = Meter::default();
    for _ in 0..20 {
        mid.push_samples([0.5; 480].into_iter(), 48_000);
    }
    let expected_mid = 10.0 * 0.25f64.log10();
    near(mid.raw_level().peak_db(), expected_mid, 0.01);
    near(mid.raw_level().rms_db(), expected_mid, 0.01);
    let before_drop = mid.level().rms_db();
    mid.push_samples([0.0; 480].into_iter(), 48_000);
    assert_eq!(mid.raw_level(), Level::SILENT);
    assert!(mid.level().rms_db() < before_drop && mid.level().rms_db() > -10.0);

    // Reset via default returns both raw and smoothed readings to silence.
    mid = Meter::default();
    assert_eq!(mid.raw_level(), Level::SILENT);
    assert_eq!(mid.level(), Level::SILENT);
}

#[test]
fn raw_level_clamps_bounds_and_ignores_empty_or_invalid_blocks() {
    let mut m = Meter::default();
    m.push_samples(std::iter::empty(), 48_000);
    assert_eq!(m.raw_level(), Level::SILENT);

    // Above full scale clamps to 0 dBFS.
    m.push_samples([2.0, -2.0].into_iter(), 48_000);
    assert_eq!(m.raw_level(), Level::new(0.0, 0.0));
    assert_eq!(m.raw_level().meter(), 1.0);

    // Empty chunks, zero sample rate, and non-positive or non-finite dt change nothing.
    let before_raw = m.raw_level();
    let before_smoothed = m.level();
    m.push_samples(std::iter::empty(), 48_000);
    m.push_samples([0.0; 16].into_iter(), 0);
    for bad_dt in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -0.01] {
        m.push(0.0, 0.0, bad_dt);
    }
    assert_eq!(m.raw_level(), before_raw);
    assert_eq!(m.level(), before_smoothed);

    // Signals below FLOOR_DB clamp to FLOOR_DB.
    m.push_samples([1e-12; 16].into_iter(), 48_000);
    assert_eq!(m.raw_level(), Level::SILENT);
    assert_eq!(m.raw_level().rms_db(), FLOOR_DB);

    // Non-finite samples never poison the meter, and valid blocks recover immediately.
    m.push_samples([f32::NAN, f32::INFINITY, f32::NEG_INFINITY].into_iter(), 48_000);
    assert_eq!(m.raw_level(), Level::SILENT);
    assert!(m.level().rms_db().is_finite() && m.level().peak_db().is_finite());

    m.push(f64::NAN, f64::INFINITY, 0.01);
    assert_eq!(m.raw_level(), Level::SILENT);
    m.push(-0.5, -0.25, 0.01);
    near(m.raw_level().peak_db(), 20.0 * 0.5f64.log10(), 0.01);
    assert_eq!(m.raw_level().rms_db(), FLOOR_DB);

    m.push_samples([0.5, f32::NAN].into_iter(), 48_000);
    near(m.raw_level().peak_db(), 20.0 * 0.5f64.log10(), 0.01);
    near(m.raw_level().rms_db(), 10.0 * 0.125f64.log10(), 0.01);
}

#[test]
fn raw_level_tracks_push_db_without_smoothing() {
    let mut m = Meter::default();
    m.push_db(-6.0, -9.0, 0.033);
    near(m.raw_level().peak_db(), -6.0, 0.01);
    near(m.raw_level().rms_db(), -9.0, 0.01);
    assert!(m.raw_level().rms_db() > m.level().rms_db());

    m.push_db(FLOOR_DB, FLOOR_DB, 0.033);
    assert_eq!(m.raw_level(), Level::SILENT);
    assert!(m.level().rms_db() > -20.0, "smoothed RMS decays gradually: {:?}", m.level());

    m.push_db(f32::NAN, f32::INFINITY, 0.033);
    assert_eq!(m.raw_level(), Level::SILENT);
}
