use std::time::Duration;

use crate::frame::host_step::Gate;
use crate::time::Instant;

use super::super::{
    SurfaceHealth, WebDrawKind,
    cpu_canvas::cpu_reveal_needs_redraw,
    gpu_reveal_needs_redraw, gpu_reveal_needs_redraw_for, initial_web_suspended, web_frame_gate,
    web_surface_covered,
};
use super::*;

fn t0() -> Instant {
    rune_core::time::now()
}

fn fired(effects: Effects<WebFirstReadyEffect>) -> bool {
    let mut count = 0usize;
    for effect in effects {
        assert_eq!(effect, WebFirstReadyEffect::RunOnReady);
        count += 1;
    }
    assert!(count <= 1, "RunOnReady must fire at most once per step");
    count == 1
}

#[test]
fn visible_mount_waits_for_frame_zero_then_fires_once() {
    let now = t0();
    let mut ready = WebFirstReady::default();
    assert!(ready.is_waiting());
    assert_eq!(ready.deadline(), None);

    assert!(!fired(ready.step(WebFirstReadyEvent::Opened { now, covered: false })));
    assert!(ready.is_waiting());
    assert_eq!(ready.deadline(), Some(now + READY_FALLBACK));
    assert!(!ready.is_due(now + Duration::from_millis(16)));

    // Before the fallback expires, a tick does not fire on_ready.
    assert!(!fired(ready.step(WebFirstReadyEvent::Tick {
        now: now + Duration::from_millis(16),
    })));
    assert_eq!(ready.deadline(), Some(now + READY_FALLBACK));

    // Frame 0 draws and presents: fires on_ready once and clears the fallback deadline.
    assert!(fired(ready.step(WebFirstReadyEvent::Drawn)));
    assert!(!ready.is_waiting());
    assert_eq!(ready.deadline(), None);
    assert!(!ready.is_due(now + READY_FALLBACK));

    // Subsequent draws, skips, ticks, or disarms never fire on_ready again.
    assert!(!fired(ready.step(WebFirstReadyEvent::Drawn)));
    assert!(!fired(ready.step(WebFirstReadyEvent::SkippedCovered)));
    assert!(!fired(ready.step(WebFirstReadyEvent::Tick {
        now: now + READY_FALLBACK + Duration::from_secs(5),
    })));
    assert!(!fired(ready.step(WebFirstReadyEvent::Disarm)));
}

#[test]
fn offscreen_occluded_mount_fires_immediately_without_drawing_or_double_firing_on_reveal() {
    let now = t0();
    let covered = web_surface_covered(false, false, true);
    assert!(covered);

    // WebGPU surface stays intentionally unconfigured while occluded (0 swapchain draws).
    let surface_health = SurfaceHealth::Unconfigured;
    assert!(!surface_health.can_draw());

    let mut ready = WebFirstReady::default();
    assert!(fired(ready.step(WebFirstReadyEvent::Opened { now, covered })));
    assert!(!ready.is_waiting());
    assert_eq!(ready.deadline(), None);

    // Repeated covered skips do not re-fire on_ready.
    assert!(!fired(ready.step(WebFirstReadyEvent::SkippedCovered)));

    // Later reveal: WebGPU reconfigures and requests Frame 0, then draws Frame 0 once.
    assert!(gpu_reveal_needs_redraw(
        false,
        surface_health.is_unconfigured(),
        false,
        false,
    ));
    assert!(!fired(ready.step(WebFirstReadyEvent::Drawn)));
}

#[test]
fn display_none_or_zero_size_suspended_mount_fires_ready_with_zero_draws_for_gpu_and_cpu() {
    let now = t0();
    let suspended_zero = initial_web_suspended(false, (0.0, 0.0), false);
    let suspended_hidden = initial_web_suspended(true, (320.0, 240.0), false);
    assert!(suspended_zero);
    assert!(suspended_hidden);

    for suspended in [suspended_zero, suspended_hidden] {
        let covered = web_surface_covered(false, suspended, false);
        assert!(covered);

        // Both GPU and CPU-only canvases skip drawing while suspended (no backing allocation).
        assert!(matches!(web_frame_gate(suspended, WebDrawKind::Gpu, false), Gate::Skip));
        assert!(matches!(web_frame_gate(suspended, WebDrawKind::Cpu, false), Gate::Skip));

        let mut ready = WebFirstReady::default();
        assert!(fired(ready.step(WebFirstReadyEvent::Opened { now, covered })));
        assert_eq!(ready.deadline(), None);

        // When the canvas later gets a non-zero box, CPU canvas with (0, 0) backing triggers a
        // reveal redraw, draws Frame 0, and never double-fires on_ready.
        assert!(cpu_reveal_needs_redraw(false, (0, 0), false, false));
        assert!(!fired(ready.step(WebFirstReadyEvent::Drawn)));
    }
}

#[test]
fn covered_skip_after_open_fires_once_and_never_re_fires_on_reveal() {
    let now = t0();
    let mut ready = WebFirstReady::default();
    assert!(!fired(ready.step(WebFirstReadyEvent::Opened { now, covered: false })));
    assert_eq!(ready.deadline(), Some(now + READY_FALLBACK));

    // Canvas became suspended or occluded before Frame 0 ran; the skipped redraw fires on_ready.
    assert!(fired(ready.step(WebFirstReadyEvent::SkippedCovered)));
    assert!(!ready.is_waiting());
    assert_eq!(ready.deadline(), None);

    // Additional skips, fallback ticks, and eventual reveal draw are all no-ops.
    assert!(!fired(ready.step(WebFirstReadyEvent::SkippedCovered)));
    assert!(!fired(ready.step(WebFirstReadyEvent::Tick {
        now: now + READY_FALLBACK,
    })));
    assert!(!fired(ready.step(WebFirstReadyEvent::Drawn)));
}

#[test]
fn hidden_tab_suppressed_raf_fires_at_one_second_fallback_deadline() {
    let now = t0();
    let mut ready = WebFirstReady::default();
    assert!(!fired(ready.step(WebFirstReadyEvent::Opened { now, covered: false })));
    let deadline = now + READY_FALLBACK;
    assert_eq!(ready.deadline(), Some(deadline));
    assert_eq!(READY_FALLBACK, Duration::from_secs(1));

    // One millisecond before the deadline: still waiting.
    let just_before = deadline - Duration::from_millis(1);
    assert!(!ready.is_due(just_before));
    assert!(!fired(ready.step(WebFirstReadyEvent::Tick { now: just_before })));
    assert!(ready.is_waiting());
    assert_eq!(ready.deadline(), Some(deadline));

    // At the 1 s deadline: fires on_ready once and clears deadline.
    assert!(ready.is_due(deadline));
    assert!(fired(ready.step(WebFirstReadyEvent::Tick { now: deadline })));
    assert!(!ready.is_waiting());
    assert_eq!(ready.deadline(), None);

    // Later ticks and eventual presentation on tab reveal never double-fire.
    assert!(!fired(ready.step(WebFirstReadyEvent::Tick {
        now: deadline + Duration::from_secs(2),
    })));
    assert!(!fired(ready.step(WebFirstReadyEvent::Drawn)));
}

#[test]
fn quit_or_unmount_disarm_prevents_on_ready_from_ever_firing() {
    let now = t0();
    let mut ready = WebFirstReady::default();
    assert!(!fired(ready.step(WebFirstReadyEvent::Opened { now, covered: false })));
    assert_eq!(ready.deadline(), Some(now + READY_FALLBACK));

    // Unmount/quit before Frame 0 or fallback fires.
    assert!(!fired(ready.step(WebFirstReadyEvent::Disarm)));
    assert!(!ready.is_waiting());
    assert_eq!(ready.deadline(), None);

    // Nothing after Disarm can ever fire on_ready.
    assert!(!fired(ready.step(WebFirstReadyEvent::Tick {
        now: now + READY_FALLBACK + Duration::from_secs(1),
    })));
    assert!(!fired(ready.step(WebFirstReadyEvent::SkippedCovered)));
    assert!(!fired(ready.step(WebFirstReadyEvent::Drawn)));
    assert!(!fired(ready.step(WebFirstReadyEvent::Opened {
        now: now + Duration::from_secs(2),
        covered: true,
    })));
}

#[test]
fn disarm_before_open_and_unopened_tick_are_clean_no_ops() {
    let now = t0();
    let mut unopened = WebFirstReady::default();
    assert!(!unopened.is_due(now));
    assert!(!fired(unopened.step(WebFirstReadyEvent::Tick { now })));
    assert!(unopened.is_waiting());

    assert!(!fired(unopened.step(WebFirstReadyEvent::Disarm)));
    assert!(!unopened.is_waiting());
    assert_eq!(unopened.deadline(), None);
    assert!(!fired(unopened.step(WebFirstReadyEvent::Opened { now, covered: true })));
}

#[test]
fn hidden_tab_fallback_clears_suppressed_armed_raf_so_new_wait_until_timer_wakes() {
    use super::super::raf_wake::{
        CanvasWakeAction, WebRafEffect, WebRafEvent, WebRafPhase, WebRafState,
        plan_canvas_wake_with_cap, step_web_raf, web_timer_wake_covered,
    };
    use super::super::web_hidden_timer_target;

    let now = t0();
    let mut ready = WebFirstReady::default();
    assert!(!fired(ready.step(WebFirstReadyEvent::Opened { now, covered: false })));

    // Startup armed rAF, then browser suppressed rAF while hidden/occluded flags had not landed.
    let mut raf = WebRafState::default();
    let _ = step_web_raf(&mut raf, WebRafEvent::RequestRedraw { now });
    assert_eq!(raf.phase, WebRafPhase::Armed { since: now });
    assert_eq!(
        plan_canvas_wake_with_cap(raf, false, false, Some(1.25), None, None, None, None, 1.0, 1.0),
        CanvasWakeAction::WaitOnly,
        "armed rAF suppresses own-canvas WaitUntil before fallback clears it"
    );

    // At READY_FALLBACK (1 s), fallback fires on_ready and clears the suppressed armed rAF.
    let deadline = now + READY_FALLBACK;
    assert!(fired(ready.step(WebFirstReadyEvent::Tick { now: deadline })));
    on_first_ready_fallback_raf(&mut raf);
    assert_eq!(raf.phase, WebRafPhase::Occluded { dirty: true });
    assert!(web_timer_wake_covered(raf, false, false));

    // Newly scheduled timer from the initial covered poll arms WaitUntil instead of WaitOnly.
    assert_eq!(
        plan_canvas_wake_with_cap(raf, false, false, Some(1.25), None, None, None, None, 1.0, 1.0),
        CanvasWakeAction::WaitUntil(1.25),
    );
    assert_eq!(
        plan_canvas_wake_with_cap(raf, false, false, Some(1.0), None, None, None, None, 1.0, 1.0),
        CanvasWakeAction::WaitUntil(web_hidden_timer_target(1.0, 1.0)),
    );

    // Reveal restores Idle + requests Frame 0, and drawing never double-fires on_ready.
    let reveal_effects = step_web_raf(&mut raf, WebRafEvent::Occluded(false));
    assert!(reveal_effects.into_iter().any(|e| e == WebRafEffect::NeedsRedraw));
    assert_eq!(raf.phase, WebRafPhase::Idle);
    assert!(!fired(ready.step(WebFirstReadyEvent::Drawn)));
}

#[test]
fn reveal_requests_first_frame_even_when_gpu_surface_stays_configured() {
    // Unpresented surface whose dirty flag was cleared while occluded still redraws once visible.
    assert!(gpu_reveal_needs_redraw_for(false, false, false, false, false));
    // Still hidden or suspended: stay quiet until actually visible and non-zero.
    assert!(!gpu_reveal_needs_redraw_for(false, false, false, true, false));
    assert!(!gpu_reveal_needs_redraw_for(false, false, false, false, true));
    // Once Frame 0 has presented and the surface stayed configured, avoid redundant redraws.
    assert!(!gpu_reveal_needs_redraw_for(false, false, true, false, false));
    // Already-presented unconfigured surfaces and dirty reveals still trigger a redraw.
    assert!(gpu_reveal_needs_redraw_for(false, true, true, false, false));
    assert!(gpu_reveal_needs_redraw_for(true, false, true, false, false));
}
