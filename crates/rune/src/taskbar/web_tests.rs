use super::{BadgeOp, apply_badge_op};
use crate::taskbar::{AppBadge, AppBadgeError};

#[test]
fn badge_op_maps_counts_dot_and_clear_to_badging_api() {
    assert_eq!(BadgeOp::from_badge(Some(AppBadge::Count(1))), BadgeOp::SetCount(1));
    assert_eq!(BadgeOp::from_badge(Some(AppBadge::Count(42))), BadgeOp::SetCount(42));
    assert_eq!(
        BadgeOp::from_badge(Some(AppBadge::Count(u32::MAX))),
        BadgeOp::SetCount(u32::MAX)
    );
    assert_eq!(BadgeOp::from_badge(Some(AppBadge::Dot)), BadgeOp::SetDot);
    assert_eq!(BadgeOp::from_badge(Some(AppBadge::Count(0))), BadgeOp::Clear);
    assert_eq!(BadgeOp::from_badge(None), BadgeOp::Clear);

    assert_eq!(BadgeOp::SetCount(3).method_name(), "setAppBadge");
    assert_eq!(BadgeOp::SetDot.method_name(), "setAppBadge");
    assert_eq!(BadgeOp::Clear.method_name(), "clearAppBadge");
}

#[test]
fn apply_badge_op_invokes_matching_method_when_supported() {
    let mut seen = Vec::new();
    for badge in [
        Some(AppBadge::Count(7)),
        Some(AppBadge::Dot),
        Some(AppBadge::Count(0)),
        None,
    ] {
        assert_eq!(
            apply_badge_op(badge, true, true, true, |op| {
                seen.push(op);
                true
            }),
            Ok(())
        );
    }
    assert_eq!(
        seen,
        vec![
            BadgeOp::SetCount(7),
            BadgeOp::SetDot,
            BadgeOp::Clear,
            BadgeOp::Clear,
        ]
    );
}

#[test]
fn apply_badge_op_returns_unsupported_when_navigator_or_api_is_absent() {
    // Missing `navigator`.
    assert_eq!(
        apply_badge_op(Some(AppBadge::Count(3)), false, true, true, |_| panic!("must not invoke")),
        Err(AppBadgeError::Unsupported)
    );
    assert_eq!(
        apply_badge_op(Some(AppBadge::Dot), false, true, true, |_| panic!("must not invoke")),
        Err(AppBadgeError::Unsupported)
    );
    // Missing `navigator.setAppBadge` for positive counts and dot.
    assert_eq!(
        apply_badge_op(Some(AppBadge::Count(3)), true, false, true, |_| panic!("must not invoke")),
        Err(AppBadgeError::Unsupported)
    );
    assert_eq!(
        apply_badge_op(Some(AppBadge::Dot), true, false, true, |_| panic!("must not invoke")),
        Err(AppBadgeError::Unsupported)
    );
    // Missing `navigator.clearAppBadge` for `Some(Count(0))` and `None`.
    assert_eq!(
        apply_badge_op(Some(AppBadge::Count(0)), true, true, false, |_| panic!("must not invoke")),
        Err(AppBadgeError::Unsupported)
    );
    assert_eq!(
        apply_badge_op(None, true, true, false, |_| panic!("must not invoke")),
        Err(AppBadgeError::Unsupported)
    );
    // Synchronous JS failure degrades cleanly to `Unsupported`.
    assert_eq!(
        apply_badge_op(Some(AppBadge::Count(2)), true, true, true, |_| false),
        Err(AppBadgeError::Unsupported)
    );
    assert_eq!(
        apply_badge_op(Some(AppBadge::Dot), true, true, true, |_| false),
        Err(AppBadgeError::Unsupported)
    );
}
