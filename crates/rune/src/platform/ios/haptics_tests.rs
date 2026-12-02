//! Host-side unit tests for iOS UIKit haptic mapping, impact slot indexing, and frame-gated flush.

use super::haptics::{
    IMPACT_STYLE_COUNT, IosHapticKind, UI_IMPACT_HEAVY, UI_IMPACT_LIGHT, UI_IMPACT_MEDIUM,
    UI_IMPACT_RIGID, UI_IMPACT_SOFT, UI_NOTIFICATION_ERROR, UI_NOTIFICATION_SUCCESS,
    UI_NOTIFICATION_WARNING, flush_with, impact_slot, map_haptic,
};
use crate::{Cx, El, Env, Haptic, HapticOutcome, ImpactStrength, Runtime, el};

#[test]
fn maps_every_haptic_variant_to_matching_uikit_generator_and_raw_enum() {
    assert_eq!(map_haptic(Haptic::Selection), IosHapticKind::Selection);

    assert_eq!(
        map_haptic(Haptic::Impact(ImpactStrength::Light)),
        IosHapticKind::Impact(UI_IMPACT_LIGHT)
    );
    assert_eq!(
        map_haptic(Haptic::Impact(ImpactStrength::Medium)),
        IosHapticKind::Impact(UI_IMPACT_MEDIUM)
    );
    assert_eq!(
        map_haptic(Haptic::Impact(ImpactStrength::Heavy)),
        IosHapticKind::Impact(UI_IMPACT_HEAVY)
    );
    assert_eq!(
        map_haptic(Haptic::Impact(ImpactStrength::Soft)),
        IosHapticKind::Impact(UI_IMPACT_SOFT)
    );
    assert_eq!(
        map_haptic(Haptic::Impact(ImpactStrength::Rigid)),
        IosHapticKind::Impact(UI_IMPACT_RIGID)
    );

    assert_eq!(
        map_haptic(Haptic::Notify(HapticOutcome::Success)),
        IosHapticKind::Notification(UI_NOTIFICATION_SUCCESS)
    );
    assert_eq!(
        map_haptic(Haptic::Notify(HapticOutcome::Warning)),
        IosHapticKind::Notification(UI_NOTIFICATION_WARNING)
    );
    assert_eq!(
        map_haptic(Haptic::Notify(HapticOutcome::Error)),
        IosHapticKind::Notification(UI_NOTIFICATION_ERROR)
    );

    // Pin UIKit's NSInteger enum ABI values so drift cannot silently swap haptic styles.
    assert_eq!(
        [UI_IMPACT_LIGHT, UI_IMPACT_MEDIUM, UI_IMPACT_HEAVY, UI_IMPACT_SOFT, UI_IMPACT_RIGID],
        [0, 1, 2, 3, 4]
    );
    assert_eq!(
        [UI_NOTIFICATION_SUCCESS, UI_NOTIFICATION_WARNING, UI_NOTIFICATION_ERROR],
        [0, 1, 2]
    );
}

#[test]
fn impact_slot_maps_every_valid_style_uniquely_and_rejects_out_of_range() {
    let styles = [
        UI_IMPACT_LIGHT,
        UI_IMPACT_MEDIUM,
        UI_IMPACT_HEAVY,
        UI_IMPACT_SOFT,
        UI_IMPACT_RIGID,
    ];
    let mut seen = [false; IMPACT_STYLE_COUNT];
    for style in styles {
        let slot = impact_slot(style).expect("valid UIImpactFeedbackStyle must map to a slot");
        assert!(slot < IMPACT_STYLE_COUNT);
        assert!(!seen[slot], "impact style {style} collided on cache slot {slot}");
        seen[slot] = true;
    }
    assert!(seen.into_iter().all(|used| used));
    assert_eq!(impact_slot(-1), None);
    assert_eq!(impact_slot(5), None);
    assert_eq!(impact_slot(isize::MAX), None);
}

#[test]
fn flush_preserves_fifo_order_when_playing_and_discards_when_not_drawn() {
    let queued = [
        Haptic::Selection,
        Haptic::Impact(ImpactStrength::Light),
        Haptic::Impact(ImpactStrength::Rigid),
        Haptic::Notify(HapticOutcome::Success),
        Haptic::Notify(HapticOutcome::Error),
    ];

    let mut played = Vec::new();
    flush_with(queued, true, |kind| played.push(kind));
    assert_eq!(
        played,
        vec![
            IosHapticKind::Selection,
            IosHapticKind::Impact(UI_IMPACT_LIGHT),
            IosHapticKind::Impact(UI_IMPACT_RIGID),
            IosHapticKind::Notification(UI_NOTIFICATION_SUCCESS),
            IosHapticKind::Notification(UI_NOTIFICATION_ERROR),
        ]
    );

    let mut suppressed = Vec::new();
    flush_with(queued, false, |kind| suppressed.push(kind));
    assert!(
        suppressed.is_empty(),
        "missed/detached frames must discard haptics without invoking UIKit"
    );
}

#[test]
fn runtime_take_haptics_drains_once_and_flushes_in_order() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(120.0, 60.0)
    }
    let mut rt = Runtime::new((), view, (120.0, 60.0), Env::default());
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.haptic(Haptic::Selection);
        tx.haptic(Haptic::Impact(ImpactStrength::Soft));
        tx.haptic(Haptic::Notify(HapticOutcome::Warning));
    });

    let mut played = Vec::new();
    flush_with(rt.take_haptics(), true, |kind| played.push(kind));
    assert_eq!(
        played,
        vec![
            IosHapticKind::Selection,
            IosHapticKind::Impact(UI_IMPACT_SOFT),
            IosHapticKind::Notification(UI_NOTIFICATION_WARNING),
        ]
    );
    assert!(rt.take_haptics().is_empty(), "taking haptics drains the queue");

    // Missed frame still drains the queue so stale haptics never fire on resume.
    rt.update(|_, tx| tx.haptic(Haptic::Impact(ImpactStrength::Heavy)));
    played.clear();
    flush_with(rt.take_haptics(), false, |kind| played.push(kind));
    assert!(played.is_empty());
    assert!(rt.take_haptics().is_empty());
}