//! Unit tests for macOS scroll-wheel resting-finger, following-momentum, and timestamp helpers.

use std::time::Duration;

use rune_objc::app_kit::NSEventPhase;

use super::{
    event_time_from_secs, is_following_momentum, scroll_wheel_may_begin, scroll_wheel_step,
    should_peek_momentum_follows,
};
use crate::event::TouchPhase;

#[test]
fn scroll_wheel_may_begin_distinguishes_resting_fingers_from_began() {
    assert_eq!(
        scroll_wheel_step(Some(NSEventPhase::None), Some(NSEventPhase::MayBegin)),
        (TouchPhase::Started, Some(false)),
    );
    assert_eq!(
        scroll_wheel_may_begin(Some(NSEventPhase::None), Some(NSEventPhase::MayBegin)),
        Some(true),
    );
    assert_eq!(scroll_wheel_may_begin(None, Some(NSEventPhase::MayBegin)), Some(true));
    assert_eq!(
        scroll_wheel_may_begin(Some(NSEventPhase::None), Some(NSEventPhase::Began)),
        Some(false),
    );
    assert_eq!(
        scroll_wheel_may_begin(Some(NSEventPhase::None), Some(NSEventPhase::Changed)),
        Some(false),
    );
    assert_eq!(
        scroll_wheel_may_begin(Some(NSEventPhase::None), Some(NSEventPhase::Ended)),
        Some(false),
    );
    assert_eq!(
        scroll_wheel_may_begin(Some(NSEventPhase::None), Some(NSEventPhase::None)),
        Some(false),
    );
    assert_eq!(
        scroll_wheel_may_begin(Some(NSEventPhase::Began), Some(NSEventPhase::None)),
        Some(false),
    );
    assert_eq!(
        scroll_wheel_may_begin(Some(NSEventPhase::MayBegin), Some(NSEventPhase::MayBegin)),
        Some(false),
    );
    assert_eq!(scroll_wheel_may_begin(Some(NSEventPhase::None), None), None);
}

#[test]
fn momentum_follows_peek_gates_and_matches_same_window_momentum() {
    assert!(should_peek_momentum_follows(Some(NSEventPhase::None), Some(NSEventPhase::Ended)));
    assert!(should_peek_momentum_follows(None, Some(NSEventPhase::Ended)));
    assert!(!should_peek_momentum_follows(Some(NSEventPhase::Ended), Some(NSEventPhase::None)));
    assert!(!should_peek_momentum_follows(Some(NSEventPhase::Began), Some(NSEventPhase::Ended)));
    assert!(!should_peek_momentum_follows(Some(NSEventPhase::None), Some(NSEventPhase::Cancelled)));
    assert!(!should_peek_momentum_follows(Some(NSEventPhase::None), Some(NSEventPhase::Changed)));
    assert!(!should_peek_momentum_follows(Some(NSEventPhase::None), Some(NSEventPhase::Began)));
    assert!(!should_peek_momentum_follows(Some(NSEventPhase::None), Some(NSEventPhase::MayBegin)));

    assert!(is_following_momentum(7, 7, Some(NSEventPhase::Began)));
    assert!(is_following_momentum(7, 7, Some(NSEventPhase::MayBegin)));
    assert!(is_following_momentum(7, 7, Some(NSEventPhase::Changed)));
    assert!(!is_following_momentum(7, 7, Some(NSEventPhase::None)));
    assert!(!is_following_momentum(7, 7, Some(NSEventPhase::Ended)));
    assert!(!is_following_momentum(7, 7, Some(NSEventPhase::Cancelled)));
    assert!(!is_following_momentum(7, 7, None));
    assert!(!is_following_momentum(7, 8, Some(NSEventPhase::Began)));
}

#[test]
fn event_time_from_secs_rejects_invalid_timestamps() {
    assert_eq!(event_time_from_secs(0.0), Some(Duration::ZERO));
    assert_eq!(event_time_from_secs(12.5), Some(Duration::from_millis(12_500)));
    assert_eq!(event_time_from_secs(-0.001), None);
    assert_eq!(event_time_from_secs(f64::NAN), None);
    assert_eq!(event_time_from_secs(f64::INFINITY), None);
    assert_eq!(event_time_from_secs(f64::MAX), None);
}
