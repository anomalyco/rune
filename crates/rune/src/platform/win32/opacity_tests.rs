use windows_sys::Win32::UI::WindowsAndMessaging::{WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT};

use super::{LayeredOpacityPlan, plan_layered_opacity};

#[test]
fn untouched_opaque_window_performs_no_style_or_alpha_calls() {
    assert_eq!(
        plan_layered_opacity(WS_EX_NOACTIVATE, 255, false, false),
        LayeredOpacityPlan { next_ex_style: None, set_alpha: None, layered_by_opacity: false },
    );
}

#[test]
fn partial_opacity_sets_ws_ex_layered_once_and_updates_only_alpha_mid_fade() {
    let start = plan_layered_opacity(WS_EX_NOACTIVATE, 102, false, false);
    assert_eq!(
        start,
        LayeredOpacityPlan {
            next_ex_style: Some(WS_EX_NOACTIVATE | WS_EX_LAYERED),
            set_alpha: Some(102),
            layered_by_opacity: true,
        },
    );
    let mid = plan_layered_opacity(WS_EX_NOACTIVATE | WS_EX_LAYERED, 180, true, false);
    assert_eq!(
        mid,
        LayeredOpacityPlan { next_ex_style: None, set_alpha: Some(180), layered_by_opacity: true },
    );
}

#[test]
fn returning_to_opaque_clears_ws_ex_layered_unless_needed_for_hittest() {
    assert_eq!(
        plan_layered_opacity(WS_EX_NOACTIVATE | WS_EX_LAYERED, 255, true, false),
        LayeredOpacityPlan {
            next_ex_style: Some(WS_EX_NOACTIVATE),
            set_alpha: Some(255),
            layered_by_opacity: false,
        },
    );
    assert_eq!(
        plan_layered_opacity(WS_EX_LAYERED | WS_EX_TRANSPARENT, 255, true, false),
        LayeredOpacityPlan { next_ex_style: None, set_alpha: Some(255), layered_by_opacity: false },
    );
    assert_eq!(
        plan_layered_opacity(WS_EX_LAYERED, 255, true, true),
        LayeredOpacityPlan { next_ex_style: None, set_alpha: Some(255), layered_by_opacity: false },
    );
}

#[test]
fn pre_layered_click_through_window_restores_full_alpha_without_stripping_layered_bit() {
    let faded = plan_layered_opacity(WS_EX_LAYERED | WS_EX_TRANSPARENT, 90, false, true);
    assert_eq!(
        faded,
        LayeredOpacityPlan { next_ex_style: None, set_alpha: Some(90), layered_by_opacity: false },
    );
    let restored = plan_layered_opacity(WS_EX_LAYERED | WS_EX_TRANSPARENT, 255, false, true);
    assert_eq!(
        restored,
        LayeredOpacityPlan { next_ex_style: None, set_alpha: Some(255), layered_by_opacity: false },
    );
}