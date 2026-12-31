//! Cross-platform unit tests for `platform::stylus` normalization, axis state, and scoping.

use super::{
    PendingStylusAxes, StylusTelemetry, StylusToolKind, TabletToolAxes, current_stylus_telemetry,
    normalize_tablet_pressure, normalize_tablet_rotation, normalize_tablet_slider,
    normalize_tablet_tilt, with_stylus_telemetry,
};

#[test]
fn normalization_clamps_wraps_and_rejects_non_finite() {
    assert_eq!(normalize_tablet_pressure(0), 0.0);
    assert_eq!(normalize_tablet_pressure(65_535), 1.0);
    assert_eq!(normalize_tablet_pressure(u32::MAX), 1.0);
    assert!((normalize_tablet_pressure(32_768) - 0.5).abs() < 1e-4);

    assert_eq!(normalize_tablet_slider(-65_535), -1.0);
    assert_eq!(normalize_tablet_slider(i32::MIN), -1.0);
    assert_eq!(normalize_tablet_slider(0), 0.0);
    assert_eq!(normalize_tablet_slider(65_535), 1.0);
    assert_eq!(normalize_tablet_slider(i32::MAX), 1.0);

    assert_eq!(normalize_tablet_tilt(-120.0), -90.0);
    assert_eq!(normalize_tablet_tilt(120.0), 90.0);
    assert_eq!(normalize_tablet_tilt(-0.0).to_bits(), 0.0f32.to_bits());
    assert_eq!(normalize_tablet_tilt(f64::NAN), 0.0);
    assert_eq!(normalize_tablet_tilt(f64::INFINITY), 0.0);

    assert_eq!(normalize_tablet_rotation(0.0), 0.0);
    assert_eq!(normalize_tablet_rotation(360.0), 0.0);
    assert_eq!(normalize_tablet_rotation(-45.0), 315.0);
    assert_eq!(normalize_tablet_rotation(405.0), 45.0);
    assert_eq!(normalize_tablet_rotation(-1e-12), 0.0);
    assert_eq!(normalize_tablet_rotation(f64::NAN), 0.0);
}

#[test]
fn tool_axes_track_changes_tip_up_and_preserve_kind_across_proximity() {
    let mut axes = TabletToolAxes::default();
    axes.set_tool_kind(StylusToolKind::Eraser);

    let mut p = PendingStylusAxes::default();
    p.set_pressure(65_535);
    p.set_tilt(15.5, -22.25);
    p.set_rotation(-90.0);
    p.set_slider(-65_535);
    assert!(axes.apply(p));
    assert!(!axes.apply(p), "identical frame should not report changed");

    // Non-finite tilt/rotation updates are ignored without overwriting valid values.
    let mut bad = PendingStylusAxes::default();
    bad.set_tilt(f64::NAN, 10.0);
    bad.set_rotation(f64::INFINITY);
    assert!(!axes.apply(bad));

    axes.set_barrel(true);
    let snap = axes.snapshot(42);
    assert_eq!(
        snap,
        StylusTelemetry {
            pointer_id: 42,
            tool: StylusToolKind::Eraser,
            pressure: Some(1.0),
            tilt_x: 15.5,
            tilt_y: -22.25,
            twist: 270.0,
            tangential_pressure: Some(-1.0),
            barrel: true,
        }
    );

    axes.on_tip_up();
    assert_eq!(axes.snapshot(42).pressure, Some(0.0));

    axes.reset_proximity();
    assert_eq!(
        axes.snapshot(42),
        StylusTelemetry { pointer_id: 42, tool: StylusToolKind::Eraser, ..Default::default() }
    );
    // Tip up without prior pressure keeps pressure unreported (`None`).
    axes.on_tip_up();
    assert_eq!(axes.snapshot(42).pressure, None);
}

#[test]
fn scoped_telemetry_nests_and_restores_on_unwind() {
    assert_eq!(current_stylus_telemetry(), None);
    let outer = StylusTelemetry { pointer_id: 1, pressure: Some(0.25), ..Default::default() };
    let inner = StylusTelemetry { pointer_id: 2, tool: StylusToolKind::Eraser, ..Default::default() };

    with_stylus_telemetry(Some(outer), || {
        assert_eq!(current_stylus_telemetry(), Some(outer));
        let res = std::panic::catch_unwind(|| {
            with_stylus_telemetry(Some(inner), || {
                assert_eq!(current_stylus_telemetry(), Some(inner));
                panic!("boom");
            });
        });
        assert!(res.is_err());
        assert_eq!(current_stylus_telemetry(), Some(outer));
    });
    assert_eq!(current_stylus_telemetry(), None);
}
