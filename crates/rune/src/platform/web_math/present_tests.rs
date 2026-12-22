#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use super::*;
use crate::platform::web_math::{WebDrawKind, should_record_presented};

#[test]
fn web_frame_touch_preserves_full_priority_over_scroll() {
    let mut touch = WebFrameTouch::default();
    assert!(touch.is_untouched());
    assert!(!touch.is_scroll_only());

    touch.mark_scroll();
    assert_eq!(touch, WebFrameTouch::ScrollOnly);
    assert!(touch.is_scroll_only());
    assert!(!touch.is_untouched());

    // Full always wins over ScrollOnly and cannot be downgraded back via mark_scroll or mark_wheel.
    touch.mark_full();
    assert_eq!(touch, WebFrameTouch::Full);
    touch.mark_scroll();
    assert_eq!(touch, WebFrameTouch::Full);
    touch.mark_wheel();
    assert_eq!(touch, WebFrameTouch::Full);

    assert_eq!(touch.take(), WebFrameTouch::Full);
    assert!(touch.is_untouched());

    // mark_wheel aliases mark_scroll cleanly.
    touch.mark_wheel();
    assert_eq!(touch, WebFrameTouch::ScrollOnly);
}

#[test]
fn decide_web_frame_path_admits_pose_only_only_on_clean_gpu_frames() {
    let base = WebPoseGate {
        draw: WebDrawKind::Gpu,
        touch: WebFrameTouch::ScrollOnly,
        has_active_retained: true,
        runtime_allows_pose: true,
        checking_gpu: false,
        compositor_draws_own: false,
        compositor_animating: false,
        srgb_matches: true,
        in_canvas_dirty: false,
    };
    assert_eq!(decide_web_frame_path(base), WebFrameDecision::PoseOnly);
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            touch: WebFrameTouch::Untouched,
            ..base
        }),
        WebFrameDecision::PoseOnly,
    );

    // Any non-GPU draw mode (CPU, HandingOver, ContextLost, TerminalFailed, Moving) forces Full.
    for draw in [
        WebDrawKind::Cpu,
        WebDrawKind::HandingOver,
        WebDrawKind::ContextLost,
        WebDrawKind::TerminalFailed,
        WebDrawKind::Moving,
    ] {
        assert_eq!(
            decide_web_frame_path(WebPoseGate { draw, ..base }),
            WebFrameDecision::Full,
            "draw mode {draw:?} must force Full"
        );
    }

    // Any unrelated touch, runtime rejection, shader check, compositor, reblend, or in-canvas work forces Full.
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            touch: WebFrameTouch::Full,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            has_active_retained: false,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            runtime_allows_pose: false,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            checking_gpu: true,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            compositor_draws_own: true,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            compositor_animating: true,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            srgb_matches: false,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            in_canvas_dirty: true,
            ..base
        }),
        WebFrameDecision::Full
    );
}

#[test]
fn can_attempt_web_pose_arm_rejects_unsafe_host_states() {
    let clean = WebPoseArmGate {
        is_loop_frame: false,
        has_active_retained: true,
        has_dirty_images: false,
        compositor_draws_own: false,
        checking_gpu: false,
        surface_size: (800, 600),
        has_surfaces: false,
        has_element_shaders: false,
        has_layer_masks: false,
        has_materials: false,
        has_continuous_pose_blocker: false,
        has_pending_captures: false,
        has_pending_input_or_stale: false,
    };
    assert!(can_attempt_web_pose_arm(clean));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_pending_input_or_stale: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        is_loop_frame: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_active_retained: false,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_dirty_images: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        compositor_draws_own: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        checking_gpu: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        surface_size: (0, 600),
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        surface_size: (800, 0),
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_surfaces: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_element_shaders: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_layer_masks: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_materials: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_pending_captures: true,
        ..clean
    }));
}

#[test]
fn should_record_presented_with_pose_clears_cache_on_pose_or_busy_retained() {
    assert!(should_record_presented(true, false, false, false));
    assert!(should_record_presented_with_pose(
        true, false, false, false, false, false
    ));
    assert!(!should_record_presented_with_pose(
        true, false, false, false, true, false
    ));
    assert!(!should_record_presented_with_pose(
        true, false, false, false, false, true
    ));
}
