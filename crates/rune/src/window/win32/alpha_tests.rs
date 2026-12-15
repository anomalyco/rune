//! Deterministic unit tests for Windows [`WinUnderAlpha`] dynamic premultiplied alpha transitions,
//! cooldown deadlines, `VideoLayers` arbitration, `Rebinding` deferral, and refusal fallback.

use std::time::Duration;

use crate::time::Instant;
use crate::{NativeView, NativeViewDraw, NativeViewPlacement};

use super::{
    OPAQUE_AFTER, UnderAlphaAction, UnderAlphaInputs, WinUnderAlpha, draws_need_under_alpha,
    should_suppress_under_punch,
};

fn draw_with(placement: NativeViewPlacement) -> NativeViewDraw {
    let nv = NativeView::new();
    NativeViewDraw {
        id: rune_motion::NodeId(1),
        view_id: nv.id(),
        rect: [0.0, 0.0, 120.0, 80.0],
        clip: None,
        radius: 0.0,
        continuous: false,
        opacity: 1.0,
        placement,
        inert: false,
        ignores_invert_colors: true,
        occluders: Vec::new(),
        weak: nv.downgrade(),
        punch_at: None,
    }
}

fn inputs_at(now: Instant) -> UnderAlphaInputs {
    UnderAlphaInputs {
        has_under: false,
        has_handover: true,
        rebinding: false,
        is_premultiplied: false,
        fixed_premultiplied: false,
        external_premultiplied: false,
        now,
    }
}

#[test]
fn draws_need_under_alpha_and_suppress_punch_truth_table() {
    let above = [draw_with(NativeViewPlacement::Above)];
    let under = [draw_with(NativeViewPlacement::Under)];
    let mixed = [draw_with(NativeViewPlacement::Above), draw_with(NativeViewPlacement::Under)];
    assert!(!draws_need_under_alpha(&[]));
    assert!(!draws_need_under_alpha(&above));
    assert!(draws_need_under_alpha(&under));
    assert!(draws_need_under_alpha(&mixed));

    assert!(!should_suppress_under_punch(true, true, false));
    assert!(should_suppress_under_punch(false, true, false));
    assert!(should_suppress_under_punch(true, false, false));
    assert!(should_suppress_under_punch(true, true, true));
}

#[test]
fn opaque_handover_upgrades_cools_down_and_restores_opaque() {
    let t0 = crate::time::now();
    let mut state = WinUnderAlpha::default();
    assert_eq!(state, WinUnderAlpha::Opaque);
    assert!(!state.is_holding_premultiplied());
    assert_eq!(state.opaque_deadline(), None);

    // First under-host draw on opaque DirectComposition window upgrades immediately.
    let mut inp = inputs_at(t0);
    inp.has_under = true;
    assert_eq!(state.observe(inp), UnderAlphaAction::UpgradeToPremultiplied);
    assert_eq!(state, WinUnderAlpha::Active);
    assert!(state.is_holding_premultiplied());
    assert_eq!(state.opaque_deadline(), None);

    // Subsequent frames on premultiplied swap chain stay Active with zero actions.
    inp.is_premultiplied = true;
    assert_eq!(state.observe(inp), UnderAlphaAction::None);
    assert_eq!(state, WinUnderAlpha::Active);

    // Unmounting starts the 2 s cooldown.
    let t1 = t0 + Duration::from_millis(250);
    inp.has_under = false;
    inp.now = t1;
    assert_eq!(state.observe(inp), UnderAlphaAction::None);
    assert_eq!(state, WinUnderAlpha::Cooldown { since: t1 });
    assert!(state.is_holding_premultiplied());
    assert_eq!(state.opaque_deadline(), Some(t1 + OPAQUE_AFTER));
    assert!(!state.opaque_due(t1 + OPAQUE_AFTER - Duration::from_millis(1)));
    assert!(state.opaque_due(t1 + OPAQUE_AFTER));

    // Before cooldown elapses, poll_opaque_restore stays false.
    inp.now = t1 + OPAQUE_AFTER - Duration::from_millis(1);
    assert!(!state.poll_opaque_restore(inp));
    assert_eq!(state, WinUnderAlpha::Cooldown { since: t1 });

    // Once OPAQUE_AFTER elapses, poll_opaque_restore triggers opaque restore and settles to Opaque.
    inp.now = t1 + OPAQUE_AFTER;
    assert!(state.poll_opaque_restore(inp));
    assert_eq!(state, WinUnderAlpha::Opaque);
    assert!(!state.is_holding_premultiplied());
    assert_eq!(state.opaque_deadline(), None);
}

#[test]
fn remount_during_cooldown_cancels_downgrade_without_rebind() {
    let t0 = crate::time::now();
    let mut state = WinUnderAlpha::Active;
    let mut inp = inputs_at(t0);
    inp.is_premultiplied = true;
    assert_eq!(state.observe(inp), UnderAlphaAction::None);
    assert_eq!(state, WinUnderAlpha::Cooldown { since: t0 });

    inp.has_under = true;
    inp.now = t0 + Duration::from_millis(500);
    assert_eq!(state.observe(inp), UnderAlphaAction::None);
    assert_eq!(state, WinUnderAlpha::Active);
    assert_eq!(state.opaque_deadline(), None);
}

#[test]
fn rebinding_defers_upgrade_until_handed_and_fixed_alpha_skips_cooldown() {
    let t0 = crate::time::now();
    let mut state = WinUnderAlpha::Opaque;
    let mut inp = inputs_at(t0);
    inp.has_under = true;
    inp.rebinding = true;
    assert_eq!(state.observe(inp), UnderAlphaAction::DeferUntilHanded);
    assert_eq!(state, WinUnderAlpha::Opaque);

    inp.rebinding = false;
    assert_eq!(state.observe(inp), UnderAlphaAction::UpgradeToPremultiplied);
    assert_eq!(state, WinUnderAlpha::Active);

    // Transparent windows / NVIDIA VRR guard (`fixed_premultiplied`) skip cooldown and RestoreOpaque.
    inp.has_under = false;
    inp.is_premultiplied = true;
    inp.fixed_premultiplied = true;
    assert_eq!(state.observe(inp), UnderAlphaAction::None);
    assert_eq!(state, WinUnderAlpha::Opaque);
    assert_eq!(state.opaque_deadline(), None);
}

#[test]
fn external_video_layer_arbitration_and_refusal_recovery() {
    let t0 = crate::time::now();
    let mut state = WinUnderAlpha::Cooldown { since: t0 };

    // When VideoLayers still needs premultiplied alpha, WinUnderAlpha releases its own hold
    // without asking Host::rebind_alpha(false) to downgrade under the active video layer.
    let mut ext_inp = inputs_at(t0 + OPAQUE_AFTER);
    ext_inp.is_premultiplied = true;
    ext_inp.external_premultiplied = true;
    assert!(!state.poll_opaque_restore(ext_inp));
    assert_eq!(state, WinUnderAlpha::Opaque);

    // Failed upgrade latches Refused until reset.
    let mut inp = inputs_at(t0);
    inp.has_under = true;
    assert_eq!(state.observe(inp), UnderAlphaAction::UpgradeToPremultiplied);
    state.on_rebind_failed(true);
    assert!(state.is_refused());
    assert_eq!(state.observe(inp), UnderAlphaAction::None);

    // After surface reset / device recovery, upgrades work again.
    state.reset();
    assert!(!state.is_refused());
    assert_eq!(state.observe(inp), UnderAlphaAction::UpgradeToPremultiplied);

    // Plain HWND / CPU-only window (`has_handover == false`) clears Active back to Opaque.
    inp.has_handover = false;
    assert_eq!(state.observe(inp), UnderAlphaAction::None);
    assert_eq!(state, WinUnderAlpha::Opaque);
}

#[test]
fn observe_after_cooldown_preserves_pending_restore_for_gate() {
    let t0 = crate::time::now();
    let mut state = WinUnderAlpha::Cooldown { since: t0 };
    let mut inp = inputs_at(t0 + OPAQUE_AFTER);
    inp.is_premultiplied = true;

    // Post-step observe detects the expired cooldown and requests a redraw WITHOUT discarding
    // the latched Cooldown state before WindowFrame::gate runs rebind_alpha(false).
    assert_eq!(state.observe(inp), UnderAlphaAction::RestoreOpaque);
    assert_eq!(state, WinUnderAlpha::Cooldown { since: t0 });
    assert!(state.opaque_due(t0 + OPAQUE_AFTER));
    assert_eq!(state.opaque_deadline(), Some(t0 + OPAQUE_AFTER));

    // Next frame's gate consumes the latched Cooldown and triggers rebind_alpha(false).
    assert!(state.poll_opaque_restore(inp));
    assert_eq!(state, WinUnderAlpha::Opaque);
}
