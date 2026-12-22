//! Unit tests for `WebFrameDecision::LoopOnly` and `WebLoopGate` admission/disqualification.

use super::*;

fn base_loop_gate() -> WebLoopGate {
    WebLoopGate {
        draw: WebDrawKind::Gpu,
        touch: WebFrameTouch::Untouched,
        checking_gpu: false,
        compositor_draws_own: false,
        compositor_animating: false,
        srgb_matches: true,
        in_canvas_dirty: false,
        has_pending_native_view_focus: false,
    }
}

#[test]
fn untouched_gpu_frame_takes_loop_only_when_no_host_blocker_is_active() {
    assert_eq!(decide_web_frame_path(base_loop_gate()), WebFrameDecision::LoopOnly);
}

#[test]
fn loop_only_declines_on_every_non_gpu_touch_or_host_blocker() {
    let base = base_loop_gate();

    for draw in [
        WebDrawKind::Cpu,
        WebDrawKind::HandingOver,
        WebDrawKind::ContextLost,
        WebDrawKind::TerminalFailed,
        WebDrawKind::Moving,
    ] {
        assert_eq!(
            decide_web_frame_path(WebLoopGate { draw, ..base }),
            WebFrameDecision::Full,
            "draw={draw:?} must not take LoopOnly",
        );
    }

    // Both ScrollOnly and Full touches disqualify LoopOnly.
    assert_eq!(decide_web_frame_path(WebLoopGate { touch: WebFrameTouch::ScrollOnly, ..base }), WebFrameDecision::Full);
    assert_eq!(decide_web_frame_path(WebLoopGate { touch: WebFrameTouch::Full, ..base }), WebFrameDecision::Full);

    // Pending native-view focus, async GPU checks, compositors, sRGB mismatch, and in-canvas work fall back to Full.
    assert_eq!(decide_web_frame_path(WebLoopGate { has_pending_native_view_focus: true, ..base }), WebFrameDecision::Full);
    assert_eq!(decide_web_frame_path(WebLoopGate { checking_gpu: true, ..base }), WebFrameDecision::Full);
    assert_eq!(decide_web_frame_path(WebLoopGate { compositor_draws_own: true, ..base }), WebFrameDecision::Full);
    assert_eq!(decide_web_frame_path(WebLoopGate { compositor_animating: true, ..base }), WebFrameDecision::Full);
    assert_eq!(decide_web_frame_path(WebLoopGate { srgb_matches: false, ..base }), WebFrameDecision::Full);
    assert_eq!(decide_web_frame_path(WebLoopGate { in_canvas_dirty: true, ..base }), WebFrameDecision::Full);
}
