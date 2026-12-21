use rune_window::dpi::PhysicalSize;
use rune_window::event::WindowEvent;

use super::el;
use super::gpu_pass::RenderOutcome;
use super::native::{AppPayload, Core, Effect, FrameSync};

fn test_core(phys: [u32; 2]) -> Core {
    Core::new(
        AppPayload {
            state: Box::new(()),
            view: Box::new(|_| el()),
        },
        phys,
        2.0,
    )
}

fn has_request_redraw(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|eff| matches!(eff, Effect::RequestRedraw))
}

#[test]
fn uncover_after_skipped_first_frame_requests_redraw() {
    let mut core = test_core([640, 480]);
    assert_eq!(core.sync, FrameSync::Rebuild);

    // First frame skipped because the surface reported occluded before becoming visible.
    assert!(!core.finish_render(RenderOutcome::Skipped, true, false));
    assert_eq!(core.sync, FrameSync::Rebuild);

    // Becoming occluded must not schedule a redraw.
    let occluded: Vec<_> = core
        .handle_event(WindowEvent::Occluded(true), None)
        .into_iter()
        .collect();
    assert!(!has_request_redraw(&occluded));

    // Becoming visible must schedule a redraw so the window does not stay blank.
    let uncovered: Vec<_> = core
        .handle_event(WindowEvent::Occluded(false), None)
        .into_iter()
        .collect();
    assert!(has_request_redraw(&uncovered));

    // Once presented, the frame is clean; uncovering later still repaints.
    assert!(!core.finish_render(RenderOutcome::Presented, true, false));
    assert_eq!(core.sync, FrameSync::Clean);
    let repainted: Vec<_> = core
        .handle_event(WindowEvent::Occluded(false), None)
        .into_iter()
        .collect();
    assert!(has_request_redraw(&repainted));
}

#[test]
fn uncover_while_zero_sized_skips_redraw_until_resized() {
    let mut core = test_core([640, 480]);

    let minimized: Vec<_> = core
        .handle_event(WindowEvent::Resized(PhysicalSize::new(0, 0)), None)
        .into_iter()
        .collect();
    assert!(!has_request_redraw(&minimized));

    let uncovered: Vec<_> = core
        .handle_event(WindowEvent::Occluded(false), None)
        .into_iter()
        .collect();
    assert!(!has_request_redraw(&uncovered));

    let restored: Vec<_> = core
        .handle_event(WindowEvent::Resized(PhysicalSize::new(640, 480)), None)
        .into_iter()
        .collect();
    assert!(
        restored
            .iter()
            .any(|eff| matches!(eff, Effect::ResizeGpu(640, 480)))
    );
    assert!(has_request_redraw(&restored));
}

#[test]
fn finish_render_pauses_motion_retry_when_skipped_and_preserves_other_outcomes() {
    let mut core = test_core([640, 480]);

    // Skipped (occluded) frames must not busy-spin `request_redraw` even while springs are active.
    assert!(!core.finish_render(RenderOutcome::Skipped, false, true));
    assert_eq!(core.sync, FrameSync::Rebuild);

    // Presented frames continue requesting redraws while springs are moving, and stop when settled.
    assert!(core.finish_render(RenderOutcome::Presented, true, true));
    assert_eq!(core.sync, FrameSync::Clean);
    assert!(!core.finish_render(RenderOutcome::Presented, false, false));
    assert_eq!(core.sync, FrameSync::Clean);

    // Suboptimal and Retry outcomes always request a follow-up redraw.
    assert!(core.finish_render(RenderOutcome::Suboptimal, false, false));
    assert_eq!(core.sync, FrameSync::Clean);
    assert!(core.finish_render(RenderOutcome::Retry, false, false));
    assert_eq!(core.sync, FrameSync::PaintOnly);
}
