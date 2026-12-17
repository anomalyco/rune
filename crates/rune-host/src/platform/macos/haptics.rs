//! macOS Force Touch trackpad haptic feedback via `NSHapticFeedbackManager`.

use rune_objc::app_kit::{
    NSHapticFeedbackManager, NSHapticFeedbackPattern, NSHapticFeedbackPerformanceTime,
};

use crate::{Haptic, HapticOutcome, ImpactStrength};


/// Small seam over `NSHapticFeedbackPerformer` so unit tests verify pattern mapping,
/// `PerformanceTime::Now`, silent notification no-ops and visible-vs-covered dispatch without
/// opening a window or touching trackpad hardware.
#[doc(hidden)] pub trait HapticPerformer {
    fn perform_pattern(
        &self,
        pattern: NSHapticFeedbackPattern,
        time: NSHapticFeedbackPerformanceTime,
    );
}

struct DefaultPerformer;

impl HapticPerformer for DefaultPerformer {
    fn perform_pattern(
        &self,
        pattern: NSHapticFeedbackPattern,
        time: NSHapticFeedbackPerformanceTime,
    ) {
        NSHapticFeedbackManager::perform(pattern, time);
    }
}

/// Maps Rune's semantic [`Haptic`] to AppKit's `NSHapticFeedbackPattern`, or `None` for
/// notifications (AppKit has no notification patterns, matching SwiftUI on macOS).
#[doc(hidden)] pub fn pattern_for(haptic: Haptic) -> Option<NSHapticFeedbackPattern> {
    match haptic {
        Haptic::Selection => Some(NSHapticFeedbackPattern::LevelChange),
        Haptic::Impact(ImpactStrength::Light | ImpactStrength::Soft) => {
            Some(NSHapticFeedbackPattern::Alignment)
        }
        Haptic::Impact(
            ImpactStrength::Medium | ImpactStrength::Heavy | ImpactStrength::Rigid,
        ) => Some(NSHapticFeedbackPattern::Generic),
        Haptic::Notify(
            HapticOutcome::Success | HapticOutcome::Warning | HapticOutcome::Error,
        ) => None,
    }
}

#[doc(hidden)] pub fn perform_with(performer: &impl HapticPerformer, haptic: Haptic) {
    if let Some(pattern) = pattern_for(haptic) {
        performer.perform_pattern(pattern, NSHapticFeedbackPerformanceTime::Now);
    }
}

/// Plays `haptic` immediately on macOS's default `NSHapticFeedbackPerformer` (Force Touch
/// trackpad when active; silent no-op otherwise).
#[doc(hidden)] pub fn perform(haptic: Haptic) {
    perform_with(&DefaultPerformer, haptic);
}
