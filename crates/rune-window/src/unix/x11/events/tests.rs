use rune_core::linux_x11::{CURRENT_TIME, xinput::Fp3232};

use crate::dpi::{LogicalSize, PhysicalSize, Size};
use crate::unix::x11::hints::{adjust_size_for_dpi, cast_size_to_hint, dpi_normal_hints};
use crate::unix::x11::input::{DeviceValuators, ScrollAxis, ValuatorInfo};
use crate::unix::x11::monitor::{
    MAX_X11_SCALE_FACTOR, calc_dpi_factor, is_valid_x11_scale_factor,
};

use super::input::{decode_xi_raw_valuators, decode_xi_scroll_valuators, xi_valuator_index};
use super::{PendingDndRequest, matches_pending_dnd_request};

fn fp(integral: i32) -> Fp3232 {
    Fp3232 { integral, frac: 0 }
}

#[test]
fn xi2_valuator_decoders_handle_word_indices_past_2048_without_overflow_or_aliasing() {
    assert_eq!(xi_valuator_index::<u16>(0, 0), Some(0));
    assert_eq!(xi_valuator_index::<u16>(2047, 31), Some(u16::MAX));
    assert_eq!(xi_valuator_index::<u16>(2048, 0), None);
    assert_eq!(xi_valuator_index::<u16>(4096, 3), None);
    assert_eq!(xi_valuator_index::<u32>(2048, 0), Some(65_536));
    assert_eq!(xi_valuator_index::<u32>((1usize << 27) - 1, 31), Some(u32::MAX));
    assert_eq!(xi_valuator_index::<u32>(1usize << 27, 0), None);
    assert_eq!(xi_valuator_index::<u32>(usize::MAX, 0), None);

    let mut valuators = DeviceValuators::default();
    valuators.scroll.insert(
        (7, 0),
        ValuatorInfo { axis: ScrollAxis::Vertical, increment: 10.0, last_value: Some(100.0) },
    );
    valuators.scroll.insert(
        (7, u16::MAX),
        ValuatorInfo { axis: ScrollAxis::Horizontal, increment: 5.0, last_value: Some(20.0) },
    );
    valuators.scroll.insert(
        (7, 2),
        ValuatorInfo { axis: ScrollAxis::Vertical, increment: 0.0, last_value: Some(10.0) },
    );
    valuators.scroll.insert(
        (7, 3),
        ValuatorInfo { axis: ScrollAxis::Horizontal, increment: f64::NAN, last_value: Some(10.0) },
    );
    valuators.scroll.insert(
        (7, 4),
        ValuatorInfo {
            axis: ScrollAxis::Horizontal,
            increment: f64::INFINITY,
            last_value: Some(10.0),
        },
    );

    let mut mask = vec![0u32; 2050];
    mask[0] = 1 | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4);
    mask[2047] = 1 << 31;
    mask[2048] = 1;
    mask[2049] = 1 << 31;

    // Bit 1 is unregistered (consumes 777 without shifting subsequent entries); words 2048/2049
    // exceed u16::MAX and must neither overflow nor alias valuator 0 (which stays at 120.0).
    let values = [fp(120), fp(777), fp(50), fp(60), fp(70), fp(35), fp(999), fp(888)];
    let (sx, sy) = decode_xi_scroll_valuators(7, &mask, &values, &mut valuators);
    assert_eq!((sx, sy), (-3.0, -2.0));
    assert_eq!(valuators.scroll[&(7, 0)].last_value, Some(120.0));
    assert_eq!(valuators.scroll[&(7, u16::MAX)].last_value, Some(35.0));

    // Truncated axisvalues stops cleanly after consuming available entries.
    let (sx_short, sy_short) = decode_xi_scroll_valuators(7, &mask, &[fp(130)], &mut valuators);
    assert_eq!((sx_short, sy_short), (0.0, -1.0));
    assert_eq!(valuators.scroll[&(7, 0)].last_value, Some(130.0));
    assert_eq!(valuators.scroll[&(7, u16::MAX)].last_value, Some(35.0));

    // Raw valuators decode word 2048+ as u32 axes without aliasing mouse axes 0/1.
    let mut raw_mask = vec![0u32; 2049];
    raw_mask[0] = 1 << 1;
    raw_mask[2048] = 1 | (1 << 1);
    let mut emitted = Vec::new();
    let delta =
        decode_xi_raw_valuators(&raw_mask, &[fp(4), fp(11), fp(22)], |axis, value| {
            emitted.push((axis, value));
        });
    assert_eq!(delta, (0.0, 4.0));
    assert_eq!(emitted, [(1, 4.0), (65_536, 11.0), (65_537, 22.0)]);

    let mut truncated = Vec::new();
    let delta_short = decode_xi_raw_valuators(&raw_mask, &[fp(-5)], |axis, value| {
        truncated.push((axis, value));
    });
    assert_eq!(delta_short, (0.0, -5.0));
    assert_eq!(truncated, [(1, -5.0)]);
}

#[test]
fn hints_and_x11_scale_guards_reject_non_normal_huge_and_negative_inputs() {
    let subnormal = f64::MIN_POSITIVE / 2.0;

    assert_eq!(
        cast_size_to_hint(Size::Physical(PhysicalSize::new(u32::MAX, 0)), 2.0),
        (i32::MAX, 0),
    );
    assert_eq!(
        cast_size_to_hint(Size::Physical(PhysicalSize::new(i32::MAX as u32 + 1, 800)), 1.0),
        (i32::MAX, 800),
    );

    for bad_scale in
        [0.0, -0.0, -1.5, f64::NAN, -f64::NAN, f64::INFINITY, f64::NEG_INFINITY, subnormal]
    {
        assert_eq!(
            cast_size_to_hint(Size::Logical(LogicalSize::new(400.0, 300.0)), bad_scale),
            (400, 300),
        );
    }

    // NaN must map to 0 even though `f64::NAN.is_sign_positive()` is `true`.
    assert_eq!(cast_size_to_hint(Size::Logical(LogicalSize::new(f64::NAN, -f64::NAN)), 2.0), (0, 0));
    assert_eq!(
        cast_size_to_hint(Size::Logical(LogicalSize::new(-10.0, f64::NEG_INFINITY)), 2.0),
        (0, 0),
    );
    assert_eq!(
        cast_size_to_hint(Size::Logical(LogicalSize::new(f64::INFINITY, 1e308)), 2.0),
        (i32::MAX, i32::MAX),
    );
    assert_eq!(
        cast_size_to_hint(Size::Logical(LogicalSize::new(f64::from(i32::MAX), 10.0)), 2.0),
        (i32::MAX, 20),
    );
    assert_eq!(cast_size_to_hint(Size::Logical(LogicalSize::new(100.0, 50.0)), 1.25), (125, 63));
    assert_eq!(
        dpi_normal_hints(
            Some(Size::Logical(LogicalSize::new(100.0, f64::NAN))),
            None,
            None,
            None,
            f64::NAN,
        )
        .max_size,
        Some((100, 0)),
    );

    let max_dim = u32::from(u16::MAX);
    for bad in [0.0, -0.0, -2.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, subnormal] {
        assert_eq!(adjust_size_for_dpi(bad, 2.0, 800, 600), (800, 600));
        assert_eq!(adjust_size_for_dpi(2.0, bad, 800, 600), (800, 600));
    }
    assert_eq!(adjust_size_for_dpi(f64::MIN_POSITIVE, f64::MAX, 800, 600), (800, 600));
    assert_eq!(adjust_size_for_dpi(f64::MAX, f64::MIN_POSITIVE, 800, 600), (800, 600));
    assert_eq!(adjust_size_for_dpi(f64::NAN, 1.0, 0, u32::MAX), (1, max_dim));
    assert_eq!(adjust_size_for_dpi(1.0, 2.0, 50_000, 0), (max_dim, 1));
    assert_eq!(adjust_size_for_dpi(1.0, 1e308, 1000, 1000), (max_dim, max_dim));
    assert_eq!(adjust_size_for_dpi(10_000.0, 1.0, 10, 10), (1, 1));
    assert_eq!(adjust_size_for_dpi(1.0, 1.0, u32::MAX, 400), (max_dim, 400));

    assert_eq!(MAX_X11_SCALE_FACTOR, 20.0);
    assert!(is_valid_x11_scale_factor(1.0));
    assert!(is_valid_x11_scale_factor(MAX_X11_SCALE_FACTOR));
    assert!(is_valid_x11_scale_factor(f64::MIN_POSITIVE));
    for bad in
        [0.0, -0.0, -1.0, subnormal, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 20.0001, f64::MAX]
    {
        assert!(!is_valid_x11_scale_factor(bad), "expected scale {bad} to be rejected");
    }
    assert_eq!(calc_dpi_factor((1920, 1080), (0, 300)), 1.0);
    assert_eq!(calc_dpi_factor((1920, 1080), (500, 0)), 1.0);
    assert_eq!(calc_dpi_factor((u32::MAX, u32::MAX), (1, 1)), 1.0);
    assert_eq!(calc_dpi_factor((1920, 1080), (u64::MAX, u64::MAX)), 1.0);
}

#[test]
fn pending_dnd_request_ignores_stale_window_source_target_and_time_replies() {
    let req = PendingDndRequest { requestor: 2, source: 10, target: 42, time: 200 };
    assert!(matches_pending_dnd_request(Some(req), Some(10), 2, 42, 200));
    assert!(!matches_pending_dnd_request(Some(req), Some(10), 1, 42, 200));
    assert!(!matches_pending_dnd_request(Some(req), Some(20), 2, 42, 200));
    assert!(!matches_pending_dnd_request(Some(req), None, 2, 42, 200));
    assert!(!matches_pending_dnd_request(Some(req), Some(10), 2, 99, 200));
    assert!(!matches_pending_dnd_request(Some(req), Some(10), 2, 42, 100));
    assert!(!matches_pending_dnd_request(Some(req), Some(10), 2, 42, CURRENT_TIME));
    assert!(!matches_pending_dnd_request(None, Some(10), 2, 42, 200));

    let current = PendingDndRequest { time: CURRENT_TIME, ..req };
    assert!(matches_pending_dnd_request(Some(current), Some(10), 2, 42, CURRENT_TIME));
    assert!(matches_pending_dnd_request(Some(current), Some(10), 2, 42, 250));
    assert!(!matches_pending_dnd_request(Some(current), Some(10), 2, 99, CURRENT_TIME));
    assert!(!matches_pending_dnd_request(Some(current), Some(10), 1, 42, CURRENT_TIME));
}
