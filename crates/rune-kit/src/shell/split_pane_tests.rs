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

    inner.press(DragStart { ratio: 0.5, available: 400.0, min_first: 0.0 }, [350.0, 200.0]);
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

#[test]
fn overlay_span_requires_positive_finite_span_strictly_below_breakpoint() {
    assert!(!is_overlay_span(800.0, None));
    assert!(!is_overlay_span(800.0, Some(0.0)));
    assert!(!is_overlay_span(800.0, Some(-100.0)));
    assert!(!is_overlay_span(800.0, Some(f32::NAN)));
    assert!(!is_overlay_span(800.0, Some(f32::INFINITY)));
    assert!(!is_overlay_span(0.0, Some(1024.0)));
    assert!(!is_overlay_span(-10.0, Some(1024.0)));
    assert!(!is_overlay_span(f32::NAN, Some(1024.0)));
    assert!(!is_overlay_span(1024.0, Some(1024.0)), "exact breakpoint stays inline");
    assert!(!is_overlay_span(1200.0, Some(1024.0)));
    assert!(is_overlay_span(1023.5, Some(1024.0)));
    assert!(is_overlay_span(320.0, Some(1024.0)));
}

#[test]
fn effective_min_first_drops_only_in_overlay_mode_preserving_min_second() {
    // Inline: min_first applies.
    assert_eq!(effective_min_first(1024.0, 480.0, Some(1024.0)), 480.0);
    assert_eq!(effective_min_first(700.0, 480.0, None), 480.0);

    // Overlay: min_first relaxes to 0 so second still gets min_second = 320 out of 700
    // even though min_first + min_second = 800 > 700.
    let min_f = effective_min_first(701.0, 480.0, Some(1024.0));
    assert_eq!(min_f, 0.0);
    let (lo, hi) = ratio_bounds(700.0, min_f, 320.0);
    assert_eq!(lo, 0.0);
    assert!((hi - (1.0 - 320.0 / 700.0)).abs() < 1e-6);
    let clamped = clamp_ratio(0.80, 700.0, min_f, 320.0);
    assert!(((1.0 - clamped) * 700.0 - 320.0).abs() < 1e-3);

    // Narrower than min_second: drawer clamps to full available span (ratio = 0.0).
    let (lo_narrow, hi_narrow) = ratio_bounds(240.0, 0.0, 320.0);
    assert_eq!((lo_narrow, hi_narrow), (0.0, 0.0));
    assert_eq!(clamp_ratio(0.7, 240.0, 0.0, 320.0), 0.0);
}

#[test]
fn overlay_below_builder_ignores_non_positive_and_non_finite_values() {
    let k = Kit::neutral(true);
    let make = || SplitPane::horizontal(0.5, el().key("a"), el().key("b"));
    assert_eq!(make().overlay_below(0.0).overlay_below, None);
    assert_eq!(make().overlay_below(-50.0).overlay_below, None);
    assert_eq!(make().overlay_below(f32::NAN).overlay_below, None);
    assert_eq!(make().overlay_below(f32::INFINITY).overlay_below, None);
    assert_eq!(make().overlay_below(1024.0).overlay_below, Some(1024.0));
    let _built = make().overlay_below(1024.0).overlay_scrim(k.c.scrim).build(&k);
}

#[test]
fn cached_span_requires_unique_live_entry_with_matching_axis() {
    let rt_id = 99_999_002;
    let first = kept(rt_id, "/a/shared", SplitAxis::Horizontal);
    first.key.get_or_init(|| "shared".to_owned());
    first.span.set(480.0);
    assert_eq!(cached_span(rt_id, "shared", SplitAxis::Horizontal), Some(480.0));
    assert_eq!(cached_span(rt_id, "shared", SplitAxis::Vertical), None);

    // A second live mounted split with the same short key forces fallback to layout read.
    let second = kept(rt_id, "/b/shared", SplitAxis::Horizontal);
    second.key.get_or_init(|| "shared".to_owned());
    second.span.set(320.0);
    assert_eq!(cached_span(rt_id, "shared", SplitAxis::Horizontal), None);

    // Dropping the first entry leaves a single live entry (strong_count > 1); stale unmounted
    // entries (strong_count == 1) are ignored.
    drop(first);
    assert_eq!(cached_span(rt_id, "shared", SplitAxis::Horizontal), Some(320.0));
    drop(second);
    assert_eq!(cached_span(rt_id, "shared", SplitAxis::Horizontal), None);
}

