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
