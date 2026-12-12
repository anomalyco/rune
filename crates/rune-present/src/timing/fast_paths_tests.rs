use super::*;

#[test]
fn remount_interval_differences_include_cross_boundary_reasons_once() {
    let before = RemountBlockerCounts {
        cross_boundary: 9,
        cross_boundary_reasons: CrossBoundaryCounts {
            layout_read: 9,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut after = before;
    after.cross_boundary += 3;
    after.cross_boundary_reasons.layout_read += 1;
    after.cross_boundary_reasons.shadow_check += 2;

    let delta = after.checked_delta_since(&before).unwrap();
    assert_eq!(delta.cross_boundary_reasons.layout_read, 1);
    assert_eq!(delta.cross_boundary_reasons.shadow_check, 2);
    assert_eq!(delta.cross_boundary, 3);
    assert_eq!(delta.total(), 3);

    // A subcounter reset can be hidden by growth in another category.
    after.cross_boundary_reasons.layout_read = 8;
    after.cross_boundary_reasons.shadow_check = 4;
    assert!(!after.is_monotonic_from(&before));
    assert!(after.checked_delta_since(&before).is_none());
}
