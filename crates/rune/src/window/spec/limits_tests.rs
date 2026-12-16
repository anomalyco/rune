use super::*;

#[test]
fn normalizes_valid_cleared_and_invalid_size_limits() {
    // Valid min + max pass through unchanged.
    let both = WindowSizeLimits::new(Some((200.0, 240.0)), Some((900.0, 1200.0)));
    assert_eq!(both.min, (200.0, 240.0));
    assert_eq!(both.max, Some((900.0, 1200.0)));

    // None removes the floor and ceiling.
    let cleared = WindowSizeLimits::new(None, None);
    assert_eq!(cleared.min, (0.0, 0.0));
    assert_eq!(cleared.max, None);

    // Non-finite and non-positive min axes clamp to 0.0 without discarding the valid axis.
    assert_eq!(WindowSizeLimits::new(Some((-10.0, 240.0)), None).min, (0.0, 240.0));
    assert_eq!(WindowSizeLimits::new(Some((f32::NAN, 240.0)), None).min, (0.0, 240.0));
    assert_eq!(WindowSizeLimits::new(Some((200.0, f32::INFINITY)), None).min, (200.0, 0.0));
    assert_eq!(WindowSizeLimits::new(Some((f32::NEG_INFINITY, -0.0)), None).min, (0.0, 0.0));

    // Non-finite or <= 0.0 max axes clear max to None.
    assert_eq!(WindowSizeLimits::new(Some((200.0, 240.0)), Some((0.0, 500.0))).max, None);
    assert_eq!(WindowSizeLimits::new(Some((200.0, 240.0)), Some((500.0, -1.0))).max, None);
    assert_eq!(WindowSizeLimits::new(Some((200.0, 240.0)), Some((f32::NAN, 500.0))).max, None);
    assert_eq!(WindowSizeLimits::new(Some((200.0, 240.0)), Some((500.0, f32::INFINITY))).max, None);

    // When min > max on one or both axes, min clamps to max so min <= max always holds.
    let clamped_x = WindowSizeLimits::new(Some((600.0, 240.0)), Some((400.0, 800.0)));
    assert_eq!(clamped_x.min, (400.0, 240.0));
    assert_eq!(clamped_x.max, Some((400.0, 800.0)));

    let clamped_both = WindowSizeLimits::new(Some((600.0, 700.0)), Some((300.0, 350.0)));
    assert_eq!(clamped_both.min, (300.0, 350.0));
    assert_eq!(clamped_both.max, Some((300.0, 350.0)));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn apply_to_options_persists_through_size_limits_and_recreate_attributes() {
    use winit::dpi::{LogicalSize, Size};

    let app_min = Some((420.0, 560.0));
    let mut options = WindowOptions::default();
    assert_eq!(options.size_limits(app_min), ((420.0, 560.0), None));

    // Lowering the floor overrides AppSpec::min_size and survives window recreation.
    super::apply_to_options(WindowSizeLimits::new(Some((200.0, 240.0)), None), &mut options);
    assert_eq!(options.size_limits(app_min), ((200.0, 240.0), None));
    let attrs = options.attributes("watch", (200.0, 240.0), app_min, true);
    assert_eq!(attrs.min_inner_size, Some(Size::Logical(LogicalSize::new(200.0, 240.0))));
    assert_eq!(attrs.max_inner_size, None);

    // Raising min and adding max persists both bounds into recreated attributes.
    super::apply_to_options(WindowSizeLimits::new(Some((300.0, 360.0)), Some((640.0, 800.0))), &mut options);
    assert_eq!(options.size_limits(app_min), ((300.0, 360.0), Some((640.0, 800.0))));
    let attrs = options.attributes("phone", (420.0, 560.0), app_min, true);
    assert_eq!(attrs.min_inner_size, Some(Size::Logical(LogicalSize::new(300.0, 360.0))));
    assert_eq!(attrs.max_inner_size, Some(Size::Logical(LogicalSize::new(640.0, 800.0))));

    // Clearing both limits (None, None) removes the floor instead of falling back to AppSpec::min_size.
    super::apply_to_options(WindowSizeLimits::new(None, None), &mut options);
    assert_eq!(options.size_limits(app_min), ((0.0, 0.0), None));
    let attrs = options.attributes("free", (160.0, 180.0), app_min, true);
    assert_eq!(attrs.min_inner_size, Some(Size::Logical(LogicalSize::new(0.0, 0.0))));
    assert_eq!(attrs.max_inner_size, None);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn plan_size_limit_ops_keeps_min_le_max_at_every_step() {
    let check = |prev: ((f32, f32), Option<(f32, f32)>), next: ((f32, f32), Option<(f32, f32)>)| {
        let (count, ops) = plan_size_limit_ops(prev, next);
        let (mut cur_min, mut cur_max) = prev;
        for &op in &ops[..count] {
            match op {
                SizeLimitOp::Min(m) => cur_min = m,
                SizeLimitOp::Max(m) => cur_max = m,
            }
            if let Some(mx) = cur_max {
                assert!(cur_min.0 <= mx.0 && cur_min.1 <= mx.1, "transient min {cur_min:?} > max {mx:?} in {prev:?} -> {next:?}");
            }
        }
        assert_eq!((cur_min, cur_max), next, "final state mismatch for {prev:?} -> {next:?}");
        ops[..count].to_vec()
    };

    // Unchanged emits zero OS calls.
    assert_eq!(check(((420.0, 560.0), None), ((420.0, 560.0), None)), vec![]);
    // Single-bound changes emit one OS call.
    assert_eq!(check(((420.0, 560.0), None), ((200.0, 240.0), None)), vec![SizeLimitOp::Min((200.0, 240.0))]);
    assert_eq!(check(((200.0, 240.0), None), ((200.0, 240.0), Some((600.0, 800.0)))), vec![SizeLimitOp::Max(Some((600.0, 800.0)))]);
    // Raising both ranges updates max before min.
    assert_eq!(
        check(((200.0, 200.0), Some((300.0, 300.0))), ((420.0, 560.0), Some((800.0, 1000.0)))),
        vec![SizeLimitOp::Max(Some((800.0, 1000.0))), SizeLimitOp::Min((420.0, 560.0))],
    );
    // Lowering both ranges updates min before max.
    assert_eq!(
        check(((420.0, 560.0), Some((800.0, 1000.0))), ((200.0, 200.0), Some((300.0, 300.0)))),
        vec![SizeLimitOp::Min((200.0, 200.0)), SizeLimitOp::Max(Some((300.0, 300.0)))],
    );
    // Cross-axis inversion clears max first, sets min, then sets max.
    assert_eq!(
        check(((400.0, 100.0), Some((600.0, 200.0))), ((100.0, 300.0), Some((200.0, 400.0)))),
        vec![SizeLimitOp::Max(None), SizeLimitOp::Min((100.0, 300.0)), SizeLimitOp::Max(Some((200.0, 400.0)))],
    );
}
