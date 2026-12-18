//! Integration check that `PresentBridge::ENABLED` tracks `feature = "retained-layers"` without
//! `rune-present`'s own `cfg(test)` hiding the stub bridge.

use rune_present::PresentRect;
use rune_present::bridge::PresentBridge;

#[test]
fn bridge_enabled_matches_retained_layers_feature() {
    assert_eq!(PresentBridge::ENABLED, cfg!(feature = "retained-layers"));
}

#[test]
fn new_bridge_starts_empty_and_stub_does_not_latch() {
    let vp = PresentRect::new(0.0, 0.0, 200.0, 200.0);
    let mut bridge = PresentBridge::new(vp, 1.0, true, false, rune_core::time::now());
    assert!(!bridge.has_active_layers());
    assert!(bridge.frame_captures.is_empty());
    assert!(bridge.drained_z_slots.is_empty());
    assert!(bridge.contents.is_empty());
    if !PresentBridge::ENABLED {
        assert!(!rune_core::render_used::retained_layer_used());
        assert!(bridge.commit_captures(vp, 1.0, 0.0).is_none());
    }
}
