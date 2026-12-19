use std::time::Duration;

use super::{GPU_START_QUIET, GpuStartup, GpuStartupEffect, GpuStartupEvent};
use crate::machine::Seq;

fn step_one(
    state: &mut GpuStartup,
    seq: &mut Seq,
    event: GpuStartupEvent,
) -> Option<GpuStartupEffect> {
    let mut effects = state.step(seq, event).into_iter();
    let first = effects.next();
    assert!(effects.next().is_none(), "expected at most one effect");
    first
}

#[test]
fn canvas_ready_starts_early_async_webgpu_probe_and_completes_before_first_frame() {
    let t0 = crate::time::now();
    let mut seq = Seq::default();
    let mut state = GpuStartup::default();

    assert_eq!(
        step_one(
            &mut state,
            &mut seq,
            GpuStartupEvent::CanvasReady {
                has_navigator_gpu: true,
                compiles_async: true,
                webgl_enabled: true,
                is_mobile: false,
            },
        ),
        Some(GpuStartupEffect::AskWebGpu),
    );
    assert_eq!(
        state,
        GpuStartup::ProbingEarly {
            webgl_enabled: true
        }
    );

    // Early WebGPU lands before start_app / Frame 0 -> Done; later frame events are no-ops.
    assert_eq!(
        step_one(&mut state, &mut seq, GpuStartupEvent::WebGpuSucceeded),
        None,
    );
    assert_eq!(state, GpuStartup::Done);
    assert_eq!(
        step_one(
            &mut state,
            &mut seq,
            GpuStartupEvent::FirstPresented {
                at: t0,
                has_navigator_gpu: true,
                compiles_async: true,
                webgl_enabled: true,
            },
        ),
        None,
    );
    assert_eq!(
        step_one(&mut state, &mut seq, GpuStartupEvent::FrameDrawn { at: t0 }),
        None,
    );
}

#[test]
fn canvas_ready_does_not_probe_early_without_async_webgpu_compilation() {
    let mut seq = Seq::default();

    for (has_navigator_gpu, compiles_async, webgl_enabled) in [
        (false, false, true),
        (false, true, true),
        (true, false, true),
        (false, false, false),
    ] {
        let mut state = GpuStartup::default();
        assert_eq!(
            step_one(
                &mut state,
                &mut seq,
                GpuStartupEvent::CanvasReady {
                    has_navigator_gpu,
                    compiles_async,
                    webgl_enabled,
                    is_mobile: false,
                },
            ),
            None,
        );
        assert_eq!(state, GpuStartup::Idle);
    }
}

#[test]
fn early_probe_in_flight_at_first_frame_does_not_reprobe_and_defers_webgl2_until_quiet() {
    let t0 = crate::time::now();
    let mut seq = Seq::default();
    let mut state = GpuStartup::default();

    assert_eq!(
        step_one(
            &mut state,
            &mut seq,
            GpuStartupEvent::CanvasReady {
                has_navigator_gpu: true,
                compiles_async: true,
                webgl_enabled: true,
                is_mobile: false,
            },
        ),
        Some(GpuStartupEffect::AskWebGpu),
    );

    // Fonts won the race: CPU Frame 0 presents while early WebGPU probe is still in flight.
    // Must not start a second WebGPU probe; anchors quiet tracking at t0.
    assert_eq!(
        step_one(
            &mut state,
            &mut seq,
            GpuStartupEvent::FirstPresented {
                at: t0,
                has_navigator_gpu: true,
                compiles_async: true,
                webgl_enabled: true,
            },
        ),
        None,
    );

    // If the in-flight probe then fails 10 ms after Frame 0, WebGL2 waits for remaining QUIET.
    let Some(GpuStartupEffect::ScheduleCheck { attempt, delay }) = step_one(
        &mut state,
        &mut seq,
        GpuStartupEvent::WebGpuFailed {
            now: t0 + Duration::from_millis(10),
        },
    ) else {
        panic!("expected deferred WebGL2 check after early probe failure");
    };
    assert_eq!(delay, Duration::from_millis(240));

    assert_eq!(
        step_one(
            &mut state,
            &mut seq,
            GpuStartupEvent::CheckDue {
                attempt,
                now: t0 + GPU_START_QUIET
            },
        ),
        Some(GpuStartupEffect::AskWebGl2),
    );
    assert_eq!(state, GpuStartup::Done);
}

#[test]
fn early_webgpu_failure_before_first_frame_waits_for_first_presented_before_webgl2_or_no_backend() {
    let t0 = crate::time::now();
    let mut seq = Seq::default();

    // 1. With WebGL2 enabled: failure before Frame 0 must NOT start sync WebGL2 ahead of Frame 0.
    let mut with_gl = GpuStartup::default();
    assert_eq!(
        step_one(
            &mut with_gl,
            &mut seq,
            GpuStartupEvent::CanvasReady {
                has_navigator_gpu: true,
                compiles_async: true,
                webgl_enabled: true,
                is_mobile: false,
            },
        ),
        Some(GpuStartupEffect::AskWebGpu),
    );
    assert_eq!(
        step_one(
            &mut with_gl,
            &mut seq,
            GpuStartupEvent::WebGpuFailed { now: t0 }
        ),
        None,
    );
    assert_eq!(
        with_gl,
        GpuStartup::EarlyWebGpuFailed {
            webgl_enabled: true
        }
    );

    let t1 = t0 + Duration::from_millis(40);
    let Some(GpuStartupEffect::ScheduleCheck { attempt, delay }) = step_one(
        &mut with_gl,
        &mut seq,
        GpuStartupEvent::FirstPresented {
            at: t1,
            has_navigator_gpu: true,
            compiles_async: true,
            webgl_enabled: true,
        },
    ) else {
        panic!("expected WaitQuietForWebGl2 check after FirstPresented");
    };
    assert_eq!(delay, GPU_START_QUIET);
    assert_eq!(
        step_one(
            &mut with_gl,
            &mut seq,
            GpuStartupEvent::CheckDue {
                attempt,
                now: t1 + GPU_START_QUIET
            },
        ),
        Some(GpuStartupEffect::AskWebGl2),
    );
    assert_eq!(with_gl, GpuStartup::Done);

    // 2. Without WebGL2: failure before Frame 0 waits until Frame 0 presents, then reports NoBackend.
    let mut no_gl = GpuStartup::default();
    assert_eq!(
        step_one(
            &mut no_gl,
            &mut seq,
            GpuStartupEvent::CanvasReady {
                has_navigator_gpu: true,
                compiles_async: true,
                webgl_enabled: false,
                is_mobile: false,
            },
        ),
        Some(GpuStartupEffect::AskWebGpu),
    );
    assert_eq!(
        step_one(
            &mut no_gl,
            &mut seq,
            GpuStartupEvent::WebGpuFailed { now: t0 }
        ),
        None,
    );
    let Some(GpuStartupEffect::ScheduleCheck {
        attempt: a2,
        delay: d2,
    }) = step_one(
        &mut no_gl,
        &mut seq,
        GpuStartupEvent::FirstPresented {
            at: t1,
            has_navigator_gpu: true,
            compiles_async: true,
            webgl_enabled: false,
        },
    )
    else {
        panic!("expected NoBackend check after FirstPresented");
    };
    assert_eq!(d2, Duration::ZERO);
    assert_eq!(
        step_one(
            &mut no_gl,
            &mut seq,
            GpuStartupEvent::CheckDue {
                attempt: a2,
                now: t1
            }
        ),
        Some(GpuStartupEffect::FailNoBackend),
    );
    assert_eq!(no_gl, GpuStartup::Done);
}

#[test]
fn early_probe_and_early_failure_escalate_urgently_on_needs_gpu() {
    let t0 = crate::time::now();
    let mut seq = Seq::default();

    // 1. ProbingEarly -> NeedsGpu -> WebGpuFailed schedules WebGL2 immediately (Duration::ZERO).
    let mut probing = GpuStartup::default();
    assert_eq!(
        step_one(
            &mut probing,
            &mut seq,
            GpuStartupEvent::CanvasReady {
                has_navigator_gpu: true,
                compiles_async: true,
                webgl_enabled: true,
                is_mobile: false,
            },
        ),
        Some(GpuStartupEffect::AskWebGpu),
    );
    assert_eq!(
        step_one(
            &mut probing,
            &mut seq,
            GpuStartupEvent::NeedsGpu {
                at: t0,
                has_navigator_gpu: true,
                webgl_enabled: true,
            },
        ),
        None,
    );
    let Some(GpuStartupEffect::ScheduleCheck { attempt, delay }) = step_one(
        &mut probing,
        &mut seq,
        GpuStartupEvent::WebGpuFailed {
            now: t0 + Duration::from_millis(5),
        },
    ) else {
        panic!("expected urgent WebGL2 macrotask");
    };
    assert_eq!(delay, Duration::ZERO);
    assert_eq!(
        step_one(
            &mut probing,
            &mut seq,
            GpuStartupEvent::CheckDue {
                attempt,
                now: t0 + Duration::from_millis(6)
            }
        ),
        Some(GpuStartupEffect::AskWebGl2),
    );

    // 2. EarlyWebGpuFailed -> NeedsGpu schedules WebGL2 immediately without waiting for QUIET.
    let mut failed = GpuStartup::default();
    let _ = step_one(
        &mut failed,
        &mut seq,
        GpuStartupEvent::CanvasReady {
            has_navigator_gpu: true,
            compiles_async: true,
            webgl_enabled: true,
            is_mobile: false,
        },
    );
    let _ = step_one(
        &mut failed,
        &mut seq,
        GpuStartupEvent::WebGpuFailed { now: t0 },
    );
    let Some(GpuStartupEffect::ScheduleCheck {
        attempt: a2,
        delay: d2,
    }) = step_one(
        &mut failed,
        &mut seq,
        GpuStartupEvent::NeedsGpu {
            at: t0 + Duration::from_millis(2),
            has_navigator_gpu: true,
            webgl_enabled: true,
        },
    )
    else {
        panic!("expected urgent StartWebGl2Now");
    };
    assert_eq!(d2, Duration::ZERO);
    assert_eq!(
        step_one(
            &mut failed,
            &mut seq,
            GpuStartupEvent::CheckDue {
                attempt: a2,
                now: t0 + Duration::from_millis(3)
            }
        ),
        Some(GpuStartupEffect::AskWebGl2),
    );
}

#[test]
fn webgpu_surface_unconfigures_on_hide_skips_draw_and_reconfigures_on_reveal() {
    use super::{
        SurfaceHealth, SurfaceHealthEffect, SurfaceHealthEvent, gpu_reveal_needs_redraw,
        should_unconfigure_web_surface, web_surface_covered,
    };

    assert!(should_unconfigure_web_surface(rune_gpu::Backend::BrowserWebGpu));
    assert!(!should_unconfigure_web_surface(rune_gpu::Backend::Gl));
    assert!(!web_surface_covered(false, false, false));
    assert!(web_surface_covered(true, false, false));
    assert!(web_surface_covered(false, true, false));
    assert!(web_surface_covered(false, false, true));

    let mut seq = Seq::default();
    let mut health = SurfaceHealth::default();
    let a1 = seq.next();
    assert!(health.step(&mut seq, SurfaceHealthEvent::Begin(a1)).is_empty());
    assert!(health.can_draw());
    assert!(!health.is_unconfigured());

    // Hide while configure is still in flight -> transitions to Unconfigured and emits Unconfigure.
    let effects: Vec<_> = health
        .step(&mut seq, SurfaceHealthEvent::Unconfigure)
        .into_iter()
        .collect();
    assert_eq!(effects, vec![SurfaceHealthEffect::Unconfigure]);
    assert_eq!(health, SurfaceHealth::Unconfigured);
    assert!(!health.can_draw());
    assert!(health.is_unconfigured());

    // Duplicate Unconfigure is idempotent (does not call GPUCanvasContext.unconfigure() again).
    assert!(health.step(&mut seq, SurfaceHealthEvent::Unconfigure).is_empty());

    // Stale async Outcome (success or failure) and stale RetryDue while hidden are ignored.
    assert!(
        health
            .step(&mut seq, SurfaceHealthEvent::Outcome { attempt: a1, error: None })
            .is_empty()
    );
    assert!(
        health
            .step(
                &mut seq,
                SurfaceHealthEvent::Outcome {
                    attempt: a1,
                    error: Some("stale".into()),
                },
            )
            .is_empty()
    );
    let mut retry_due = Some(a1);
    assert!(!health.drain_retry(&mut seq, &mut retry_due, false));
    assert_eq!(health, SurfaceHealth::Unconfigured);
    assert!(!health.can_draw());

    // Reveal while still hidden or suspended does not request redraw yet.
    assert!(!gpu_reveal_needs_redraw(false, health.is_unconfigured(), true, false));
    assert!(!gpu_reveal_needs_redraw(false, health.is_unconfigured(), false, true));
    // Reveal while visible and non-zero forces a full repaint even if Rest did not mark dirty.
    assert!(gpu_reveal_needs_redraw(false, health.is_unconfigured(), false, false));

    // Reconfiguring transitions Unconfigured -> Configuring -> Ready.
    let a2 = seq.next();
    assert!(health.step(&mut seq, SurfaceHealthEvent::Begin(a2)).is_empty());
    assert!(health.can_draw());
    assert!(!health.is_unconfigured());
    assert!(
        health
            .step(&mut seq, SurfaceHealthEvent::Outcome { attempt: a2, error: None })
            .is_empty()
    );
    assert_eq!(health, SurfaceHealth::Ready { failures: 0 });
    assert!(!gpu_reveal_needs_redraw(false, health.is_unconfigured(), false, false));
}

#[test]
fn webgpu_surface_unconfigure_preserves_gave_up_and_webgl2_behavior() {
    use super::{
        CONFIGURE_MAX_FAILURES, SurfaceHealth, SurfaceHealthEvent, WebResizeSurfaceAction,
        plan_web_surface_resize,
    };

    let mut seq = Seq::default();
    let mut health = SurfaceHealth::default();
    for _ in 0..CONFIGURE_MAX_FAILURES {
        let a = seq.next();
        let _ = health.step(&mut seq, SurfaceHealthEvent::Begin(a));
        let _ = health.step(
            &mut seq,
            SurfaceHealthEvent::Outcome {
                attempt: a,
                error: Some("refused".into()),
            },
        );
    }
    assert_eq!(health, SurfaceHealth::GaveUp);
    assert!(!health.can_draw());
    assert!(!health.is_unconfigured());

    // Hiding a GaveUp surface leaves it GaveUp so reveal without resize does not retry-loop.
    assert!(health.step(&mut seq, SurfaceHealthEvent::Unconfigure).is_empty());
    assert_eq!(health, SurfaceHealth::GaveUp);

    // WebGL2 never defers configures for covered states and keeps existing resize semantics.
    let ready = SurfaceHealth::default();
    assert_eq!(
        plan_web_surface_resize(
            rune_gpu::Backend::Gl,
            (1800, 2072),
            (1800, 2072),
            false,
            true,
            true,
            ready,
        ),
        WebResizeSurfaceAction::Keep,
    );
    assert_eq!(
        plan_web_surface_resize(
            rune_gpu::Backend::Gl,
            (1800, 2072),
            (1200, 900),
            false,
            true,
            true,
            ready,
        ),
        WebResizeSurfaceAction::Configure { size: (1200, 900) },
    );
}

#[test]
fn webgpu_resize_while_covered_defers_configure_and_reconfigures_same_size_on_reveal() {
    use super::{SurfaceHealth, WebResizeSurfaceAction, plan_web_surface_resize};

    // Covered WebGPU resize updates target size without allocating swap buffers.
    assert_eq!(
        plan_web_surface_resize(
            rune_gpu::Backend::BrowserWebGpu,
            (1800, 2072),
            (1200, 800),
            false,
            false,
            true,
            SurfaceHealth::Unconfigured,
        ),
        WebResizeSurfaceAction::DeferConfigureWhileCovered { size: (1200, 800) },
    );
    assert_eq!(
        plan_web_surface_resize(
            rune_gpu::Backend::BrowserWebGpu,
            (1800, 2072),
            (1200, 800),
            false,
            true,
            false,
            SurfaceHealth::default(),
        ),
        WebResizeSurfaceAction::DeferConfigureWhileCovered { size: (1200, 800) },
    );

    // Document canvas shrinking vertically while covered still keeps its band height.
    assert_eq!(
        plan_web_surface_resize(
            rune_gpu::Backend::BrowserWebGpu,
            (1179, 2556),
            (1179, 2400),
            true,
            true,
            false,
            SurfaceHealth::Unconfigured,
        ),
        WebResizeSurfaceAction::DeferConfigureWhileCovered { size: (1179, 2556) },
    );

    // Returning from 0x0 / display:none at the exact same size while visible MUST reconfigure
    // because SurfaceHealth is Unconfigured.
    assert_eq!(
        plan_web_surface_resize(
            rune_gpu::Backend::BrowserWebGpu,
            (1800, 2072),
            (1800, 2072),
            false,
            false,
            false,
            SurfaceHealth::Unconfigured,
        ),
        WebResizeSurfaceAction::Configure { size: (1800, 2072) },
    );

    // Once configured and Ready at the same size, duplicate resizes are no-ops.
    assert_eq!(
        plan_web_surface_resize(
            rune_gpu::Backend::BrowserWebGpu,
            (1800, 2072),
            (1800, 2072),
            false,
            false,
            false,
            SurfaceHealth::default(),
        ),
        WebResizeSurfaceAction::Keep,
    );
}

#[test]
fn hidden_island_display_none_and_reveal_both_observer_orders_reconfigure_once_and_repaint() {
    use super::super::raf_wake::{WebRafEvent, WebRafPhase, WebRafState, step_web_occluded, step_web_raf};
    use super::{
        SurfaceHealth, SurfaceHealthEffect, SurfaceHealthEvent, WebResizeSurfaceAction,
        gpu_reveal_needs_redraw, plan_web_surface_resize,
    };
    use crate::window::Rest;
    use rune_present::pacing::frame_cap::FrameCap;

    // Order A (Chromium default): Resized(0,0) -> Occluded(true) -> Resized(1800,2072) -> Occluded(false).
    let mut seq = Seq::default();
    let mut health = SurfaceHealth::default();
    let mut raf = WebRafState::default();
    let mut cap = FrameCap::new(None, None, true);
    let mut rest_state = Rest::Rested;
    let mut config_size = (1800u32, 2072u32);
    let mut unconfigure_calls = 0u32;
    let mut configure_calls = 0u32;

    // 1. display: none -> Resized(0, 0) suspends and unconfigures once.
    let mut suspended = true;
    if health
        .step(&mut seq, SurfaceHealthEvent::Unconfigure)
        .into_iter()
        .any(|e| matches!(e, SurfaceHealthEffect::Unconfigure))
    {
        unconfigure_calls += 1;
    }
    assert_eq!(unconfigure_calls, 1);
    assert!(!health.can_draw());

    // 2. IntersectionObserver fires Occluded(true): unconfigure is idempotent and marks covered dirty.
    let _ = step_web_occluded(&mut raf, &mut cap, &mut rest_state, true, false, suspended);
    if health
        .step(&mut seq, SurfaceHealthEvent::Unconfigure)
        .into_iter()
        .any(|e| matches!(e, SurfaceHealthEffect::Unconfigure))
    {
        unconfigure_calls += 1;
    }
    assert_eq!(unconfigure_calls, 1);
    if health.is_unconfigured() {
        let _ = step_web_raf(&mut raf, WebRafEvent::CoveredDirty);
    }
    assert_eq!(raf.phase, WebRafPhase::Occluded { dirty: true });

    // 3. display: "" -> ResizeObserver fires Resized(1800, 2072) while still Occluded.
    suspended = false;
    assert_eq!(
        plan_web_surface_resize(
            rune_gpu::Backend::BrowserWebGpu,
            config_size,
            (1800, 2072),
            false,
            false,
            raf.is_occluded(),
            health,
        ),
        WebResizeSurfaceAction::DeferConfigureWhileCovered { size: (1800, 2072) },
    );
    assert_eq!(configure_calls, 0);
    assert!(health.is_unconfigured());

    // 4. IntersectionObserver fires Occluded(false) -> reconfigures ONCE and forces full repaint.
    let reveal = step_web_occluded(&mut raf, &mut cap, &mut rest_state, false, false, suspended);
    let needs_repaint = gpu_reveal_needs_redraw(reveal.reveal_redraw, health.is_unconfigured(), false, suspended);
    assert!(needs_repaint);
    if health.is_unconfigured() {
        let a = seq.next();
        let _ = health.step(&mut seq, SurfaceHealthEvent::Begin(a));
        configure_calls += 1;
    }
    assert_eq!(configure_calls, 1);
    assert!(health.can_draw());
    assert!(!health.is_unconfigured());

    // Order B (reverse): Occluded(true) + Resized(0,0) -> Occluded(false) -> Resized(1280,720).
    suspended = true;
    let _ = step_web_occluded(&mut raf, &mut cap, &mut rest_state, true, false, suspended);
    assert_eq!(
        health.step(&mut seq, SurfaceHealthEvent::Unconfigure).into_iter().count(),
        1
    );
    let _ = step_web_raf(&mut raf, WebRafEvent::CoveredDirty);

    // Occluded(false) arrives before ResizeObserver while still 0x0 -> PendingReveal, no configure yet.
    let early = step_web_occluded(&mut raf, &mut cap, &mut rest_state, false, false, suspended);
    assert!(!gpu_reveal_needs_redraw(early.reveal_redraw, health.is_unconfigured(), false, suspended));
    assert_eq!(raf.phase, WebRafPhase::PendingReveal);
    assert!(health.is_unconfigured());

    // ResizeObserver delivers (1280, 720) -> !suspended && !occluded -> configures ONCE at new size.
    suspended = false;
    assert!(!super::web_surface_covered(false, suspended, raf.is_occluded()));
    match plan_web_surface_resize(
        rune_gpu::Backend::BrowserWebGpu,
        config_size,
        (1280, 720),
        false,
        false,
        raf.is_occluded(),
        health,
    ) {
        WebResizeSurfaceAction::Configure { size } => {
            config_size = size;
            let _ = health.step(&mut seq, SurfaceHealthEvent::Resized);
            let a = seq.next();
            let _ = health.step(&mut seq, SurfaceHealthEvent::Begin(a));
            configure_calls += 1;
        }
        other => panic!("expected Configure on reveal resize, got {other:?}"),
    }
    assert_eq!(config_size, (1280, 720));
    assert_eq!(configure_calls, 2);
    assert!(health.can_draw());

    // Order C (scrolled offscreen without 0x0 resize, Rest already Rested): Occluded(true) -> Occluded(false).
    let _ = step_web_occluded(&mut raf, &mut cap, &mut rest_state, true, false, false);
    assert_eq!(
        health.step(&mut seq, SurfaceHealthEvent::Unconfigure).into_iter().count(),
        1
    );
    // Even if Rest was already Rested and did not mark CoveredDirty, gpu_reveal_needs_redraw forces repaint.
    let reveal_offscreen = step_web_occluded(&mut raf, &mut cap, &mut rest_state, false, false, false);
    assert!(gpu_reveal_needs_redraw(
        reveal_offscreen.reveal_redraw,
        health.is_unconfigured(),
        false,
        false,
    ));
}

#[test]
fn gave_up_surface_recovers_on_reveal_after_covered_nonzero_resize() {
    use super::{
        CONFIGURE_MAX_FAILURES, SurfaceHealth, SurfaceHealthEvent, WebResizeSurfaceAction,
        gpu_reveal_needs_redraw, plan_web_surface_resize,
    };

    let mut seq = Seq::default();
    let mut health = SurfaceHealth::default();
    for _ in 0..CONFIGURE_MAX_FAILURES {
        let a = seq.next();
        let _ = health.step(&mut seq, SurfaceHealthEvent::Begin(a));
        let _ = health.step(
            &mut seq,
            SurfaceHealthEvent::Outcome {
                attempt: a,
                error: Some("refused".into()),
            },
        );
    }
    assert_eq!(health, SurfaceHealth::GaveUp);

    // Non-zero resize arrives while occluded -> defers configure, clears GaveUp -> Unconfigured.
    assert_eq!(
        plan_web_surface_resize(
            rune_gpu::Backend::BrowserWebGpu,
            (1800, 2072),
            (1280, 720),
            false,
            false,
            true,
            health,
        ),
        WebResizeSurfaceAction::DeferConfigureWhileCovered { size: (1280, 720) },
    );
    assert!(health.step(&mut seq, SurfaceHealthEvent::Unconfigure).is_empty());
    assert!(health.step(&mut seq, SurfaceHealthEvent::CoveredResized).is_empty());
    assert_eq!(health, SurfaceHealth::Unconfigured);
    assert!(!health.can_draw());

    // On reveal (without a second resize), Unconfigured triggers reconfigure + full repaint.
    assert!(gpu_reveal_needs_redraw(false, health.is_unconfigured(), false, false));
    let retry = seq.next();
    assert!(health.step(&mut seq, SurfaceHealthEvent::Begin(retry)).is_empty());
    assert!(health.can_draw());
    assert!(
        health
            .step(&mut seq, SurfaceHealthEvent::Outcome { attempt: retry, error: None })
            .is_empty()
    );
    assert_eq!(health, SurfaceHealth::Ready { failures: 0 });
}

#[test]
fn initial_web_suspended_detects_zero_sized_and_hidden_startup_canvases() {
    use super::initial_web_suspended;

    // display: none / detached always start suspended, even when fit_height is set.
    assert!(initial_web_suspended(true, (900.0, 600.0), false));
    assert!(initial_web_suspended(true, (900.0, 0.0), true));
    // Zero CSS width or height starts suspended on non-fit-height canvases.
    assert!(initial_web_suspended(false, (0.0, 0.0), false));
    assert!(initial_web_suspended(false, (0.0, 400.0), false));
    assert!(initial_web_suspended(false, (900.0, 0.0), false));
    // fit_height with positive width and initial 0 height is not suspended; 0 width is suspended.
    assert!(!initial_web_suspended(false, (900.0, 0.0), true));
    assert!(initial_web_suspended(false, (0.0, 0.0), true));
    // Normal visible non-zero canvas is not suspended.
    assert!(!initial_web_suspended(false, (900.0, 1036.0), false));
}

#[test]
fn intersection_observer_batch_reads_latest_entry_for_rapid_hide_reveal() {
    use super::latest_intersection_is_intersecting;

    assert_eq!(latest_intersection_is_intersecting(&[]), None);
    assert_eq!(latest_intersection_is_intersecting(&[false]), Some(false));
    assert_eq!(latest_intersection_is_intersecting(&[true]), Some(true));
    // Rapid [hide, reveal] queued in one callback batch must observe visible (true).
    assert_eq!(latest_intersection_is_intersecting(&[false, true]), Some(true));
    // Rapid [reveal, hide] queued in one callback batch must observe occluded (false).
    assert_eq!(latest_intersection_is_intersecting(&[true, false]), Some(false));
    assert_eq!(latest_intersection_is_intersecting(&[true, false, true]), Some(true));


}

#[test]
fn resolve_webgpu_probe_size_tracks_target_css_known_physical_suspended_and_document_band() {
    use super::{
        WEBGPU_PROBE_FALLBACK_DIM, WebGpuProbeSizeInput, band_css_for_view,
        resolve_webgpu_probe_size,
    };

    let base = WebGpuProbeSizeInput {
        known_physical: None,
        hidden_or_detached: false,
        css: (1600.0, 1000.0),
        inner: (1600, 1000),
        spec: (1024.0, 768.0),
        scale: 1.0,
        fit_height: false,
        document_view_css: None,
        document_skirt: 256.0,
        max_dim: 8192,
    };

    // Full-window CSS at 1.0x and 1.5x (including emulated DPR where inner reports CSS pixels).
    assert_eq!(resolve_webgpu_probe_size(base), (1600, 1000));
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput {
            css: (1200.0, 900.0),
            inner: (1200, 900),
            ..base
        }),
        (1200, 900),
    );
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput {
            css: (1200.0, 900.0),
            inner: (1200, 900),
            scale: 1.5,
            ..base
        }),
        (1800, 1350),
    );
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput {
            css: (1200.0, 900.0),
            inner: (1800, 1350),
            scale: 1.5,
            ..base
        }),
        (1800, 1350),
    );

    // Live CSS wins over stale known_physical (e.g. live resize during async request_device).
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput {
            known_physical: Some((1600, 1000)),
            css: (1200.0, 900.0),
            inner: (1200, 900),
            ..base
        }),
        (1200, 900),
    );
    // Connected 0x0 or hidden/detached canvases fall back to 128x128 even with stale known_physical.
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput {
            known_physical: Some((1200, 900)),
            css: (0.0, 0.0),
            inner: (0, 0),
            ..base
        }),
        (128, 128),
    );
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput {
            known_physical: Some((1200, 900)),
            css: (0.0, 0.0),
            inner: (0, 0),
            document_view_css: Some(900.0),
            ..base
        }),
        (128, 128),
    );
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput {
            known_physical: Some((1200, 900)),
            hidden_or_detached: true,
            ..base
        }),
        (128, 128),
    );

    // Hidden / detached / 0x0 startup canvases fall back to GOB-aligned 128x128 (clamped to limit).
    assert_eq!(WEBGPU_PROBE_FALLBACK_DIM, 128);
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput { hidden_or_detached: true, ..base }),
        (128, 128),
    );
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput { css: (0.0, 0.0), inner: (0, 0), ..base }),
        (128, 128),
    );
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput {
            hidden_or_detached: true,
            max_dim: 64,
            ..base
        }),
        (64, 64),
    );
    // fit_height with positive width and initial 0 height probes (width, spec.1) rather than 128x128.
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput {
            css: (800.0, 0.0),
            inner: (800, 0),
            spec: (800.0, 480.0),
            fit_height: true,
            ..base
        }),
        (800, 480),
    );

    // Document band mode computes the same band height as setup::start_app before DOM mutation.
    assert_eq!(band_css_for_view(900.0, 1.0, 256.0, 8192), (900.0, 1412.0));
    assert_eq!(band_css_for_view(900.0, 2.0, 256.0, 2048), (900.0, 1024.0));
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput {
            css: (1200.0, 0.0),
            inner: (1200, 900),
            document_view_css: Some(900.0),
            ..base
        }),
        (1200, 1412),
    );
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput {
            css: (1200.0, 0.0),
            inner: (2400, 1800),
            scale: 2.0,
            document_view_css: Some(900.0),
            max_dim: 2048,
            ..base
        }),
        (2048, 2048),
    );
    // 0x0 or hidden document canvases fall back to 128x128 before document band sizing.
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput {
            css: (0.0, 0.0),
            inner: (0, 0),
            document_view_css: Some(900.0),
            ..base
        }),
        (128, 128),
    );
    assert_eq!(
        resolve_webgpu_probe_size(WebGpuProbeSizeInput {
            hidden_or_detached: true,
            document_view_css: Some(900.0),
            ..base
        }),
        (128, 128),
    );
}

#[test]
fn mobile_defers_early_webgpu_until_first_frame_or_needs_gpu() {
    let t0 = crate::time::now();
    let mut seq = Seq::default();
    let ready = |is_mobile| GpuStartupEvent::CanvasReady { has_navigator_gpu: true, compiles_async: true, webgl_enabled: true, is_mobile };
    let mut desktop = GpuStartup::default();
    assert_eq!(step_one(&mut desktop, &mut seq, ready(false)), Some(GpuStartupEffect::AskWebGpu));
    assert_eq!(desktop, GpuStartup::ProbingEarly { webgl_enabled: true });

    let mut mobile = GpuStartup::default();
    assert_eq!(step_one(&mut mobile, &mut seq, ready(true)), None);
    assert_eq!(mobile, GpuStartup::Idle);
    let Some(GpuStartupEffect::ScheduleCheck { attempt, delay }) = step_one(
        &mut mobile, &mut seq,
        GpuStartupEvent::FirstPresented { at: t0, has_navigator_gpu: true, compiles_async: true, webgl_enabled: true },
    ) else { panic!("expected post-frame-0 WebGPU probe") };
    assert_eq!(delay, Duration::ZERO);
    assert_eq!(step_one(&mut mobile, &mut seq, GpuStartupEvent::CheckDue { attempt, now: t0 }), Some(GpuStartupEffect::AskWebGpu));

    let mut urgent = GpuStartup::default();
    assert_eq!(step_one(&mut urgent, &mut seq, ready(true)), None);
    let Some(GpuStartupEffect::ScheduleCheck { attempt, delay }) = step_one(
        &mut urgent, &mut seq,
        GpuStartupEvent::NeedsGpu { at: t0, has_navigator_gpu: true, webgl_enabled: true },
    ) else { panic!("expected immediate WebGPU probe on NeedsGpu") };
    assert_eq!(delay, Duration::ZERO);
    assert_eq!(step_one(&mut urgent, &mut seq, GpuStartupEvent::CheckDue { attempt, now: t0 }), Some(GpuStartupEffect::AskWebGpu));
    let Some(GpuStartupEffect::ScheduleCheck { attempt: gl, delay }) = step_one(&mut urgent, &mut seq, GpuStartupEvent::WebGpuFailed { now: t0 }) else {
        panic!("expected urgent WebGL2 fallback after NeedsGpu probe failure");
    };
    assert_eq!(delay, Duration::ZERO);
    assert_eq!(step_one(&mut urgent, &mut seq, GpuStartupEvent::CheckDue { attempt: gl, now: t0 }), Some(GpuStartupEffect::AskWebGl2));
}
