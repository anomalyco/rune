use super::{BadgeOp, apply_badge_op};
use crate::taskbar::AppBadgeError;

#[test]
fn badge_op_maps_positive_counts_to_set_and_zero_or_none_to_clear() {
    assert_eq!(BadgeOp::from_count(Some(1)), BadgeOp::Set(1));
    assert_eq!(BadgeOp::from_count(Some(42)), BadgeOp::Set(42));
    assert_eq!(BadgeOp::from_count(Some(u32::MAX)), BadgeOp::Set(u32::MAX));
    assert_eq!(BadgeOp::from_count(Some(0)), BadgeOp::Clear);
    assert_eq!(BadgeOp::from_count(None), BadgeOp::Clear);

    assert_eq!(BadgeOp::Set(3).method_name(), "setAppBadge");
    assert_eq!(BadgeOp::Clear.method_name(), "clearAppBadge");
}

#[test]
fn apply_badge_op_invokes_matching_method_when_supported() {
    let mut seen = Vec::new();
    assert_eq!(
        apply_badge_op(Some(7), true, true, true, |op| {
            seen.push(op);
            true
        }),
        Ok(())
    );
    assert_eq!(
        apply_badge_op(Some(0), true, true, true, |op| {
            seen.push(op);
            true
        }),
        Ok(())
    );
    assert_eq!(
        apply_badge_op(None, true, true, true, |op| {
            seen.push(op);
            true
        }),
        Ok(())
    );
    assert_eq!(seen, vec![BadgeOp::Set(7), BadgeOp::Clear, BadgeOp::Clear]);
}

#[test]
fn apply_badge_op_returns_unsupported_when_navigator_or_api_is_absent() {
    // Missing `navigator`.
    assert_eq!(
        apply_badge_op(Some(3), false, true, true, |_| panic!("must not invoke")),
        Err(AppBadgeError::Unsupported)
    );
    // Missing `navigator.setAppBadge` for positive counts.
    assert_eq!(
        apply_badge_op(Some(3), true, false, true, |_| panic!("must not invoke")),
        Err(AppBadgeError::Unsupported)
    );
    // Missing `navigator.clearAppBadge` for `Some(0)` and `None`.
    assert_eq!(
        apply_badge_op(Some(0), true, true, false, |_| panic!("must not invoke")),
        Err(AppBadgeError::Unsupported)
    );
    assert_eq!(
        apply_badge_op(None, true, true, false, |_| panic!("must not invoke")),
        Err(AppBadgeError::Unsupported)
    );
    // Synchronous JS failure degrades cleanly to `Unsupported`.
    assert_eq!(
        apply_badge_op(Some(2), true, true, true, |_| false),
        Err(AppBadgeError::Unsupported)
    );
}
