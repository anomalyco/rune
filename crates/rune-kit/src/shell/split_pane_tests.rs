use super::*;

#[test]
fn ratio_bounds_and_clamping_respect_per_side_minimums() {
    let (lo, hi) = ratio_bounds(600.0, 120.0, 150.0);
    assert!((lo - 0.2).abs() < 1e-6, "lo={lo}");
    assert!((hi - 0.75).abs() < 1e-6, "hi={hi}");
    assert!((clamp_ratio(0.05, 600.0, 120.0, 150.0) - 0.2).abs() < 1e-6);
    assert!((clamp_ratio(0.95, 600.0, 120.0, 150.0) - 0.75).abs() < 1e-6);
    assert!((clamp_ratio(0.5, 600.0, 120.0, 150.0) - 0.5).abs() < 1e-6);
}

#[test]
fn ratio_bounds_degrade_proportionally_when_minimums_exceed_container() {
    let (lo, hi) = ratio_bounds(200.0, 120.0, 180.0);
    assert!((lo - 0.4).abs() < 1e-6);
    assert!((hi - 0.4).abs() < 1e-6);
    assert!((clamp_ratio(0.1, 200.0, 120.0, 180.0) - 0.4).abs() < 1e-6);
    assert!((clamp_ratio(0.9, 200.0, 120.0, 180.0) - 0.4).abs() < 1e-6);
}

#[test]
fn ratio_bounds_handle_zero_and_non_finite_inputs() {
    assert_eq!(ratio_bounds(0.0, 120.0, 120.0), (0.0, 1.0));
    assert_eq!(ratio_bounds(f32::NAN, 120.0, 120.0), (0.0, 1.0));
    assert_eq!(clamp_ratio(f32::NAN, 600.0, 0.0, 0.0), 0.5);
    assert_eq!(clamp_ratio(0.3, 600.0, f32::NAN, -10.0), 0.3);
}

#[test]
fn split_drag_recovers_from_lost_release_on_unheard_pointer_moves() {
    let rt_id = 99_999_001;
    let outer = kept(rt_id, "/outer", SplitAxis::Horizontal);
    let inner = kept(rt_id, "/outer/split-panes/split-second/inner", SplitAxis::Vertical);
    assert!(!outer.is_dragging() && !inner.is_dragging());
    assert_eq!(active_drag(rt_id), None);

    inner.press(DragStart { ratio: 0.5, available: 400.0 }, [350.0, 200.0]);
    assert!(inner.is_dragging());
    assert_eq!(active_drag(rt_id).map(|(_, a)| a), Some(SplitAxis::Vertical));

    // Normal drag: observer and drag hear the same point.
    assert!(!pointer_all(rt_id, [350.0, 220.0]));
    assert!(inner.moved([350.0, 220.0]).is_some());
    assert!(inner.is_dragging());

    // Lost release: pointer moves to two distinct points that Drag::Move never hears.
    assert!(!pointer_all(rt_id, [100.0, 100.0]), "first unheard move waits for drag");
    assert!(inner.is_dragging());
    assert!(pointer_all(rt_id, [110.0, 105.0]), "second unheard move releases stale grip");
    assert!(!inner.is_dragging());
    assert_eq!(active_drag(rt_id), None);
}

#[test]
fn path_contains_matches_self_and_descendants_only() {
    assert!(path_contains("/a/b", "/a/b"));
    assert!(path_contains("/a/b", "/a/b/c"));
    assert!(!path_contains("/a/b", "/a/b2"));
    assert!(!path_contains("/a/b", "/a"));
}
