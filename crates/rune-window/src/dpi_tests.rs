use crate::dpi::{
    LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, Position, Size,
    validate_scale_factor,
};

#[test]
fn validate_scale_factor_accepts_positive_normal_and_rejects_invalid() {
    assert!(validate_scale_factor(1.0));
    assert!(validate_scale_factor(1.25));
    assert!(validate_scale_factor(2.0));
    assert!(!validate_scale_factor(0.0));
    assert!(!validate_scale_factor(-1.0));
    assert!(!validate_scale_factor(f64::NAN));
    assert!(!validate_scale_factor(f64::INFINITY));
    assert!(!validate_scale_factor(f64::NEG_INFINITY));
    assert!(!validate_scale_factor(f64::MIN_POSITIVE / 2.0));
}

#[test]
fn logical_and_physical_position_scaling_and_arithmetic() {
    let logical = LogicalPosition::new(100.0_f64, 50.5_f64);
    let phys: PhysicalPosition<i32> = logical.to_physical(2.0);
    assert_eq!(phys, PhysicalPosition::new(200, 101));

    let back: LogicalPosition<f64> = LogicalPosition::from_physical(phys, 2.0);
    assert_eq!(back, LogicalPosition::new(100.0, 50.5));

    let sum = PhysicalPosition::new(10_i32, 20) + PhysicalPosition::new(-3, 5);
    assert_eq!(sum, PhysicalPosition::new(7, 25));
    assert_eq!(sum - PhysicalPosition::new(7, 5), PhysicalPosition::new(0, 20));

    let from_tuple: LogicalPosition<f32> = (12_u32, 34_u32).into();
    assert_eq!(from_tuple, LogicalPosition::new(12.0_f32, 34.0_f32));
    let as_array: [i32; 2] = from_tuple.into();
    assert_eq!(as_array, [12, 34]);
}

#[test]
fn logical_and_physical_size_scaling_and_clamping() {
    let logical = LogicalSize::new(800.0_f64, 600.0_f64);
    let phys: PhysicalSize<u32> = logical.to_physical(1.5);
    assert_eq!(phys, PhysicalSize::new(1200, 900));

    let back: LogicalSize<f32> = phys.to_logical(1.5);
    assert_eq!(back, LogicalSize::new(800.0_f32, 600.0_f32));

    let clamped = PhysicalSize::new(300_u32, 2000).clamp(
        PhysicalSize::new(400, 300),
        PhysicalSize::new(1000, 1200),
    );
    assert_eq!(clamped, PhysicalSize::new(400, 1200));

    let dyn_clamped = Size::clamp(
        LogicalSize::new(100.0_f64, 900.0_f64),
        LogicalSize::new(200.0_f64, 150.0_f64),
        PhysicalSize::new(1000_u32, 1000_u32),
        2.0,
    );
    assert_eq!(dyn_clamped, Size::Physical(PhysicalSize::new(400, 1000)));
}

#[test]
fn size_clamp_preserves_fractional_f64_bounds_and_handles_nan() {
    // Fractional bounds: 1.4 clamped to [1.6, 2.4] at 1.0x rounds from 1.6 -> 2,
    // and 1.49 clamped to [0.4, 1.4] rounds from 1.4 -> 1 (not rounded early to 1 before clamp).
    let frac = Size::clamp(
        LogicalSize::new(1.4_f64, 1.49_f64),
        LogicalSize::new(1.6_f64, 0.4_f64),
        LogicalSize::new(2.4_f64, 1.4_f64),
        1.0,
    );
    assert_eq!(frac, Size::Physical(PhysicalSize::new(2, 1)));

    // NaN input clamps cleanly to `min` without panicking.
    let nan_clamped = Size::clamp(
        LogicalSize::new(f64::NAN, f64::NAN),
        LogicalSize::new(100.0_f64, 50.0_f64),
        LogicalSize::new(800.0_f64, 600.0_f64),
        2.0,
    );
    assert_eq!(nan_clamped, Size::Physical(PhysicalSize::new(200, 100)));
}

#[test]
fn dynamic_position_and_size_conversions() {
    let p_log = Position::new(LogicalPosition::new(10.0_f64, -20.0_f64));
    assert_eq!(p_log.to_physical::<i32>(2.0), PhysicalPosition::new(20, -40));
    assert_eq!(p_log.to_logical::<f32>(2.0), LogicalPosition::new(10.0_f32, -20.0_f32));

    let p_phys = Position::from(PhysicalPosition::new(30_i32, 45_i32));
    assert_eq!(p_phys.to_logical::<f64>(1.5), LogicalPosition::new(20.0, 30.0));

    let s_log = Size::from(LogicalSize::new(320.0_f64, 240.0_f64));
    assert_eq!(s_log.to_physical::<u32>(2.0), PhysicalSize::new(640, 480));
}

#[test]
#[should_panic(expected = "invalid scale factor")]
fn zero_scale_factor_panics() {
    let _ = LogicalSize::new(10.0_f64, 10.0).to_physical::<u32>(0.0);
}