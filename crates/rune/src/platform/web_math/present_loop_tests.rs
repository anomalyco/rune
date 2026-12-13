//! Unit tests for `WebFrameDecision::LoopOnly` and `WebLoopGate` admission/disqualification.

use super::*;

fn base_pose_gate() -> WebPoseGate {
    WebPoseGate {
        draw: WebDrawKind::Gpu,
        touch: WebFrameTouch::Untouched,
        has_active_retained: false,
        runtime_allows_pose: false,
        checking_gpu: false,
        compositor_draws_own: false,
        compositor_animating: false,
        srgb_matches: true,
        in_canvas_dirty: false,
    }
}

#[test]
fn untouched_gpu_frame_takes_loop_only_when_no_pose_or_host_blocker_is_active() {
    let base = base_pose_gate();
    assert_eq!(
        decide_web_frame_path_with_loop(base, false, false),
        WebFrameDecision::LoopOnly,
    );

    // Settled retained layers (`has_active_retained = true`, `has_busy_retained = false`,
    // `runtime_allows_pose = false`) still admit `LoopOnly` for spinners and shimmers.
    assert_eq!(
        decide_web_frame_path_with_loop(
            WebPoseGate { has_active_retained: true, ..base },
            false,
            false,
        ),
        WebFrameDecision::LoopOnly,
    );

    // Active pose-only scroll takes priority over `LoopOnly` on untouched frames.
    assert_eq!(
        decide_web_frame_path_with_loop(
            WebPoseGate { has_active_retained: true, runtime_allows_pose: true, ..base },
            true,
            false,
        ),
        WebFrameDecision::PoseOnly,
    );
}

#[test]
fn loop_only_declines_on_every_non_gpu_touch_or_host_blocker() {
    let base = base_pose_gate();

    for draw in [
        WebDrawKind::Cpu,
        WebDrawKind::HandingOver,
        WebDrawKind::ContextLost,
        WebDrawKind::TerminalFailed,
        WebDrawKind::Moving,
    ] {
        assert_eq!(
            decide_web_frame_path_with_loop(WebPoseGate { draw, ..base }, false, false),
            WebFrameDecision::Full,
            "draw={draw:?} must not take LoopOnly",
        );
    }

    // Both ScrollOnly and Full touches disqualify LoopOnly.
    assert_eq!(
        decide_web_frame_path_with_loop(
            WebPoseGate { touch: WebFrameTouch::ScrollOnly, ..base },
            false,
            false,
        ),
        WebFrameDecision::Full,
    );
    assert_eq!(
        decide_web_frame_path_with_loop(
            WebPoseGate { touch: WebFrameTouch::Full, ..base },
            false,
            false,
        ),
        WebFrameDecision::Full,
    );

    // Busy retained layers, async GPU checks, compositors, sRGB mismatch, in-canvas work, and
    // pending native-view focus events all fall back to Full.
    assert_eq!(
        decide_web_frame_path_with_loop(base, true, false),
        WebFrameDecision::Full,
    );
    assert_eq!(
        decide_web_frame_path_with_loop(base, false, true),
        WebFrameDecision::Full,
    );
    assert_eq!(
        decide_web_frame_path_with_loop(WebPoseGate { checking_gpu: true, ..base }, false, false),
        WebFrameDecision::Full,
    );
    assert_eq!(
        decide_web_frame_path_with_loop(
            WebPoseGate { compositor_draws_own: true, ..base },
            false,
            false,
        ),
        WebFrameDecision::Full,
    );
    assert_eq!(
        decide_web_frame_path_with_loop(
            WebPoseGate { compositor_animating: true, ..base },
            false,
            false,
        ),
        WebFrameDecision::Full,
    );
    assert_eq!(
        decide_web_frame_path_with_loop(WebPoseGate { srgb_matches: false, ..base }, false, false),
        WebFrameDecision::Full,
    );
    assert_eq!(
        decide_web_frame_path_with_loop(
            WebPoseGate { in_canvas_dirty: true, ..base },
            false,
            false,
        ),
        WebFrameDecision::Full,
    );
}

#[test]
fn loop_only_frame_blocks_lazy_pose_arming() {
    let gate = WebPoseArmGate {
        is_loop_frame: true,
        has_active_retained: true,
        surface_size: (800, 600),
        ..WebPoseArmGate::default()
    };
    assert!(!can_attempt_web_pose_arm(gate));
    assert!(can_attempt_web_pose_arm(WebPoseArmGate { is_loop_frame: false, ..gate }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        is_loop_frame: false,
        has_continuous_pose_blocker: true,
        ..gate
    }));
}
