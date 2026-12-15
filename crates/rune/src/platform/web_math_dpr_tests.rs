//! Unit tests for web DPR coalescing, visible `Rest` trims, GPU loss/recovery state transitions,
//! and fatal panic teardown state machine ordering.

use std::time::Duration;

use super::draw_mode::{CpuReason, WebDrawEffect, WebDrawEvent, WebDrawMode};
use super::gpu_recovery::{
    WEBGPU_RECOVERY_BACKOFF, WebGpuRecovery, WebGpuRecoveryEffect, WebGpuRecoveryEvent,
};
use super::panic::{
    PanicTeardownEffect, PanicTeardownEvent, PanicTeardownState, step_panic_teardown,
};
use super::{
    LossAction, ResizeRedraw, ResizeRedrawEffect, ResizeRedrawEvent, loss_action_for_policy,
    step_resize_redraw,
};
use crate::GpuLossPolicy;
use crate::machine::{Effects, Seq};
use crate::window::rest::{
    REST_AFTER, Rest, RestEffect, RestEvent, SUSTAINED_TRIM_AFTER, step as step_rest,
};

#[test]
fn dpr_and_scale_factor_events_coalesce_into_one_microtask_redraw() {
    let mut state = ResizeRedraw::default();

    // First arrival (e.g. winit ScaleFactorChanged) schedules a single microtask.
    assert_eq!(
        step_resize_redraw(&mut state, ResizeRedrawEvent::Resized),
        Effects::one(ResizeRedrawEffect::QueueMicrotask),
    );
    // Coincident DOM "dpr" event shares the same ResizeRedraw state and must NOT queue a second
    // microtask or trigger a synchronous duplicate frame.
    assert!(step_resize_redraw(&mut state, ResizeRedrawEvent::Resized).is_empty());

    // Microtask fires once and emits exactly one Draw.
    assert_eq!(
        step_resize_redraw(&mut state, ResizeRedrawEvent::Fired),
        Effects::one(ResizeRedrawEffect::Draw),
    );
    assert_eq!(state, ResizeRedraw::Idle);

    // If a rAF redraw already drew before the microtask fired, the microtask becomes a no-op.
    assert_eq!(
        step_resize_redraw(&mut state, ResizeRedrawEvent::Resized),
        Effects::one(ResizeRedrawEffect::QueueMicrotask),
    );
    assert!(step_resize_redraw(&mut state, ResizeRedrawEvent::Drawing).is_empty());
    assert!(step_resize_redraw(&mut state, ResizeRedrawEvent::Fired).is_empty());
}

#[test]
fn visible_web_rest_trims_at_30s_sustained_and_gives_back_at_rest_after_idle() {
    let t0 = crate::time::now();
    let mut rest = Rest::default();
    assert_eq!(rest.wake_deadline(false, true, t0), None);

    // First presented frame arms REST_AFTER (2 s) idle rest and 30 s sustained active trim.
    assert!(step_rest(&mut rest, RestEvent::Drew { now: t0, low: false }).is_empty());
    // While rAF is actively armed (`paced = true`), rest omits its WaitUntil timer.
    assert_eq!(rest.wake_deadline(true, false, t0), None);
    assert_eq!(rest.wake_deadline(false, true, t0), Some(t0 + REST_AFTER));

    // An off-grid follow-up draw stays exact once settled idle (instead of rounding up to +3 s),
    // while active unpaced drawing still quantizes upward to the whole-second grid.
    let t_off = t0 + Duration::from_millis(8);
    assert!(step_rest(&mut rest, RestEvent::Drew { now: t_off, low: false }).is_empty());
    assert_eq!(rest.wake_deadline(false, true, t_off), Some(t_off + REST_AFTER));
    assert_eq!(rest.wake_deadline(false, false, t_off), Some(t0 + Duration::from_secs(3)));

    // Sustained drawing past 30 s emits TrimUnused once without leaving Drawing.
    for sec in 1..=35 {
        let now = t0 + Duration::from_secs(sec);
        let eff = step_rest(&mut rest, RestEvent::Woke { now });
        if sec == SUSTAINED_TRIM_AFTER.as_secs() {
            assert_eq!(eff, Effects::one(RestEffect::TrimUnused));
        } else {
            assert!(eff.is_empty());
        }
        assert!(step_rest(&mut rest, RestEvent::Drew { now, low: false }).is_empty());
    }

    // REST_AFTER (2 s) after the last draw with no new frames, Woke emits GiveBackUnused and rests Idle.
    let idle_at = t0 + Duration::from_secs(35) + REST_AFTER;
    assert_eq!(
        step_rest(&mut rest, RestEvent::Woke { now: idle_at }),
        Effects::one(RestEffect::GiveBackUnused),
    );
    assert_eq!(rest, Rest::Idle);
    assert_eq!(rest.wake_deadline(false, true, idle_at), None);

    // Hiding the tab drops everything once via GiveBackAll.
    assert_eq!(
        step_rest(&mut rest, RestEvent::Unseen),
        Effects::one(RestEffect::GiveBackAll),
    );
    assert_eq!(rest, Rest::Rested);
    assert!(step_rest(&mut rest, RestEvent::Unseen).is_empty());
}

#[test]
fn webgpu_pause_for_restore_and_cpu_fallback_recovery_transitions_stay_consistent() {
    // GpuFirst / inline / document uses PauseForRestore under GpuLossPolicy::Recover.
    assert_eq!(
        loss_action_for_policy(GpuLossPolicy::Recover, false, true, false, false),
        LossAction::PauseForRestore,
    );
    assert_eq!(
        loss_action_for_policy(GpuLossPolicy::Recover, false, false, true, false),
        LossAction::PauseForRestore,
    );
    assert_eq!(
        loss_action_for_policy(GpuLossPolicy::Recover, false, false, false, true),
        LossAction::PauseForRestore,
    );

    // PauseForRestore: Gpu -> ContextLost -> InstallGpu on recovery.
    let mut mode = WebDrawMode::Gpu;
    assert_eq!(
        mode.step(WebDrawEvent::WebGpuLostPause),
        Effects::one(WebDrawEffect::PauseForRestore),
    );
    assert_eq!(mode, WebDrawMode::ContextLost);
    assert!(mode.can_recover_webgpu());
    assert_eq!(
        mode.step(WebDrawEvent::WebGpuRecovered),
        Effects::one(WebDrawEffect::InstallGpu),
    );
    assert_eq!(mode, WebDrawMode::Gpu);

    // Full-window CpuFirst falls back to CpuCanvas and hands back over on WebGPU recovery.
    let mut seq = Seq::default();
    let mut rec = WebGpuRecovery::default();
    let t0 = crate::time::now();
    let eff = rec
        .step(&mut seq, WebGpuRecoveryEvent::DeviceLost { now: t0, reason: "lost".into() })
        .into_iter()
        .next()
        .expect("first loss schedules retry");
    let WebGpuRecoveryEffect::ScheduleRetry { attempt, delay } = eff else {
        panic!("expected ScheduleRetry, got {eff:?}");
    };
    assert_eq!(delay, WEBGPU_RECOVERY_BACKOFF);

    let mut cpu_mode = WebDrawMode::Gpu;
    assert_eq!(
        cpu_mode.step(WebDrawEvent::WebGpuLostFallback { has_cpu_canvas: true }),
        Effects::one(WebDrawEffect::EnterCpu {
            reason: CpuReason::WebGpuRecovering,
            clear_last_presented: true,
        }),
    );
    assert!(cpu_mode.can_recover_webgpu());

    let probe = match rec
        .step(&mut seq, WebGpuRecoveryEvent::RetryDue { attempt })
        .into_iter()
        .next()
    {
        Some(WebGpuRecoveryEffect::Acquire { attempt }) => attempt,
        other => panic!("expected Acquire, got {other:?}"),
    };
    assert!(rec.is_acquiring(probe));
    assert_eq!(
        cpu_mode.step(WebDrawEvent::WebGpuRecovered),
        Effects::one(WebDrawEffect::StartHandover { restored: true }),
    );
    assert_eq!(cpu_mode, WebDrawMode::HandingOver);
    assert!(rec.step(&mut seq, WebGpuRecoveryEvent::AcquireSucceeded { attempt: probe }).is_empty());
}

#[test]
fn panic_teardown_runs_cleanups_before_chained_hook_and_blocks_reentry() {
    let mut state = PanicTeardownState::default();
    assert_eq!(state, PanicTeardownState::Live);

    // First panic runs RunCleanupHooks -> MarkAndDispatch -> InvokeChainedHook -> InvokeAppOnPanicAndDrop
    // so all observers/listeners are disconnected before host runepanic listeners can call releaseInstance().
    let first: Vec<_> = step_panic_teardown(&mut state, PanicTeardownEvent::Enter)
        .into_iter()
        .collect();
    assert_eq!(
        first,
        vec![
            PanicTeardownEffect::RunCleanupHooks,
            PanicTeardownEffect::MarkAndDispatch,
            PanicTeardownEffect::InvokeChainedHook,
            PanicTeardownEffect::InvokeAppOnPanicAndDrop,
        ],
    );
    assert_eq!(state, PanicTeardownState::TearingDown);

    // Re-entrant panic while tearing down emits nothing.
    assert!(step_panic_teardown(&mut state, PanicTeardownEvent::Enter).is_empty());

    // Completing teardown latches TornDown.
    assert!(step_panic_teardown(&mut state, PanicTeardownEvent::Finished).is_empty());
    assert_eq!(state, PanicTeardownState::TornDown);

    // Subsequent non-reentrant panic runs only the chained hook, never double-disposing or re-dispatching.
    let second: Vec<_> = step_panic_teardown(&mut state, PanicTeardownEvent::Enter)
        .into_iter()
        .collect();
    assert_eq!(second, vec![PanicTeardownEffect::InvokeChainedHook]);
    assert!(step_panic_teardown(&mut state, PanicTeardownEvent::Finished).is_empty());
    assert_eq!(state, PanicTeardownState::TornDown);
}

#[test]
fn pinch_surface_scale_preserves_fractional_dpr_and_quantizes_pinched_quarter_steps() {
    use super::viewport_keyboard::{
        MAX_PINCH_SURFACE_PIXELS, MAX_PINCH_ZOOM, PINCH_SCALE_STEP, pinched_surface_scale,
        sanitize_device_scale, sanitize_pinch_scale,
    };

    assert_eq!(sanitize_device_scale(1.25), 1.25);
    assert_eq!(sanitize_device_scale(f32::NAN), 1.0);
    assert_eq!(sanitize_device_scale(0.0), 1.0);
    assert_eq!(sanitize_pinch_scale(1.0), 1.0);
    assert_eq!(sanitize_pinch_scale(1.01), 1.0);
    assert_eq!(sanitize_pinch_scale(1.02), 1.02);
    assert_eq!(sanitize_pinch_scale(16.0), MAX_PINCH_ZOOM);
    assert_eq!(sanitize_pinch_scale(f32::INFINITY), 1.0);
    assert_eq!(PINCH_SCALE_STEP, 0.25);
    assert_eq!(MAX_PINCH_SURFACE_PIXELS, 16_777_216);

    // Unpinched fractional DPRs are preserved exactly without quarter-step snapping.
    assert_eq!(pinched_surface_scale(1.1, 1.0, (1200.0, 800.0), 8192), 1.1);
    assert_eq!(pinched_surface_scale(1.333, 1.005, (1200.0, 800.0), 8192), 1.333);
    assert_eq!(pinched_surface_scale(1.75, 1.01, (1200.0, 800.0), 8192), 1.75);

    // Pinched scales snap to quarter steps (0.25), never below base DPR.
    assert_eq!(pinched_surface_scale(2.0, 1.5, (1000.0, 800.0), 8192), 3.0);
    assert_eq!(pinched_surface_scale(2.0, 1.06, (1000.0, 800.0), 8192), 2.0);
    assert_eq!(pinched_surface_scale(2.0, 1.13, (1000.0, 800.0), 8192), 2.25);
    assert_eq!(pinched_surface_scale(1.3, 1.02, (1000.0, 800.0), 8192), 1.3);
    assert_eq!(pinched_surface_scale(1.3, 1.2, (1000.0, 800.0), 8192), 1.5);
}

#[test]
fn pinch_surface_scale_clamps_isotropically_within_max_dim_and_pixel_budget_without_downgrading_6k() {
    use super::viewport_keyboard::{
        MAX_PINCH_SURFACE_PIXELS, pinched_surface_scale, resolve_web_surface_geometry,
    };

    // 4096 max_dim cap: 1200x800 CSS at DPR 2 + 2.5x pinch wants 5.0 -> 6000x4000,
    // isotropically floored to 3.25 (3900x2600 <= 4096) preserving 3:2 logical aspect ratio.
    let g_dim = resolve_web_surface_geometry(
        (2400, 1600),
        Some((1200.0, 800.0)),
        2.0,
        2.5,
        true,
        4096,
    )
    .expect("valid geometry");
    assert_eq!(g_dim.scale, 3.25);
    assert_eq!(g_dim.physical, (3900, 2600));
    assert!((g_dim.viewport.0 - 1200.0).abs() < 0.5);
    assert!((g_dim.viewport.1 - 800.0).abs() < 0.5);

    // 16,777,216 px area cap (max_dim = 8192): 1600x1000 CSS at DPR 2 + 3x pinch wants 6.0 ->
    // 9600x6000; area cap is sqrt(16_777_216 / 1_600_000) = 3.238 -> floored to 3.0 (4800x3000).
    let g_area = resolve_web_surface_geometry(
        (3200, 2000),
        Some((1600.0, 1000.0)),
        2.0,
        3.0,
        true,
        8192,
    )
    .expect("valid geometry");
    assert_eq!(g_area.scale, 3.0);
    assert_eq!(g_area.physical, (4800, 3000));
    assert!(u64::from(g_area.physical.0) * u64::from(g_area.physical.1) <= MAX_PINCH_SURFACE_PIXELS);
    assert!((g_area.viewport.0 - 1600.0).abs() < 0.5);
    assert!((g_area.viewport.1 - 1000.0).abs() < 0.5);

    // Native 6K display (3008x1692 CSS at DPR 2 -> 6016x3384 = 20.36M px > 16.77M) is NEVER
    // downgraded when unpinched or even when pinched above native area.
    assert_eq!(pinched_surface_scale(2.0, 1.0, (3008.0, 1692.0), 8192), 2.0);
    assert_eq!(pinched_surface_scale(2.0, 2.0, (3008.0, 1692.0), 8192), 2.0);
    let g_6k = resolve_web_surface_geometry(
        (6016, 3384),
        Some((3008.0, 1692.0)),
        2.0,
        2.0,
        true,
        8192,
    )
    .expect("native 6K geometry");
    assert_eq!(g_6k.scale, 2.0);
    assert_eq!(g_6k.physical, (6016, 3384));
}

#[test]
fn pinch_eligibility_and_chromium_emulated_dpr_geometry() {
    use super::viewport_keyboard::{pinch_scale_eligible, resolve_web_surface_geometry};

    // Only full-window GPU canvases scale backing stores with pinch zoom.
    assert!(pinch_scale_eligible(false, false, false, true));
    assert!(!pinch_scale_eligible(true, false, false, true));
    assert!(!pinch_scale_eligible(false, true, false, true));
    assert!(!pinch_scale_eligible(false, false, true, true));
    assert!(!pinch_scale_eligible(false, false, false, false));

    // Chromium emulated DPR reports CSS pixels (390x844) instead of device pixels (1170x2532) at
    // DPR 3.0; unpinched uses CSS*3.0, and eligible 1.5x pinch upgrades to 4.5 (1755x3798).
    let emulated_unpinched = resolve_web_surface_geometry(
        (390, 844),
        Some((390.0, 844.0)),
        3.0,
        1.0,
        true,
        8192,
    )
    .expect("emulated unpinched");
    assert_eq!(emulated_unpinched.scale, 3.0);
    assert_eq!(emulated_unpinched.physical, (1170, 2532));

    let emulated_pinched = resolve_web_surface_geometry(
        (390, 844),
        Some((390.0, 844.0)),
        3.0,
        1.5,
        true,
        8192,
    )
    .expect("emulated pinched");
    assert_eq!(emulated_pinched.scale, 4.5);
    assert_eq!(emulated_pinched.physical, (1755, 3798));

    // Ineligible modes (e.g. CPU fallback / embedded) ignore pinch_scale cleanly.
    let ineligible = resolve_web_surface_geometry(
        (390, 844),
        Some((390.0, 844.0)),
        3.0,
        2.0,
        false,
        8192,
    )
    .expect("ineligible");
    assert_eq!(ineligible.scale, 3.0);
    assert_eq!(ineligible.physical, (1170, 2532));

    // Zero-sized canvases remain suspended (None).
    assert_eq!(resolve_web_surface_geometry((0, 0), Some((0.0, 0.0)), 2.0, 2.0, true, 8192), None);
}

#[test]
fn pinch_zoom_runtime_and_in_canvas_coordinate_mapping_round_trip() {
    use std::sync::Arc;

    use super::in_canvas::InCanvasManager;
    use super::viewport_keyboard::{resolve_web_surface_geometry, scale_winit_physical_point};
    use crate::{AppSpec, Color, Env, Runtime, WindowSpec, el};

    let geom = resolve_web_surface_geometry(
        (1600, 1200),
        Some((800.0, 600.0)),
        2.0,
        2.0,
        true,
        8192,
    )
    .expect("pinched geometry");
    assert_eq!(geom.scale, 4.0);
    assert_eq!(geom.physical, (3200, 2400));

    // Primary Runtime uses backing scale 4.0 while winit reports physical cursor/touch at DPR 2.0.
    let mut rt = Runtime::new(
        1.0f32,
        |zoom, cx| {
            cx.zoom(*zoom);
            el().w_full().h_full().fill(Color::BLACK)
        },
        geom.viewport,
        Env::new(true, geom.scale),
    );
    rt.set_viewport(geom.viewport, geom.scale);
    rt.frame(0.0);
    assert_eq!(rt.window_scale(), 4.0);

    // Winit reports CSS (250, 150) at DPR 2.0 as physical (500, 300).
    let mapped_phys = scale_winit_physical_point((500.0, 300.0), 2.0, rt.window_scale());
    assert_eq!(mapped_phys, (1000.0, 600.0));
    assert_eq!(rt.map_physical_point(mapped_phys.0, mapped_phys.1), Some((250.0, 150.0)));

    // Same coordinate under UI zoom 1.25 maps to (250 / 1.25, 150 / 1.25) = (200, 120).
    rt.state = 1.25;
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.zoom(), 1.25);
    assert_eq!(rt.map_physical_point(mapped_phys.0, mapped_phys.1), Some((200.0, 120.0)));

    // InCanvasManager receives logical CSS coordinates (position / winit DPR) and renders crisp
    // at backing scale 4.0 without double-scaling its pointer hit test.
    let _ = crate::windows::take_opened();
    let mut mgr = InCanvasManager::new(
        "main",
        geom.viewport,
        geom.scale,
        true,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let handle = crate::open_window(
        WindowSpec::new(
            "child",
            AppSpec::new("Child", (200.0, 120.0), || (), |_, _| el().w_full().h_full().fill(Color::WHITE)),
        )
        .logical_position((200.0, 100.0)),
    );
    let _ = mgr.drain_all(None);
    let _ = mgr.step_all(0.0);
    assert_eq!(handle.scale(), Some(4.0));
    // Winit cursor (500, 300) / DPR 2.0 = CSS (250, 150), which lands inside the child window [200..400, 100..248].
    let hit = mgr.pointer_move((500.0 / 2.0, 300.0 / 2.0));
    assert!(hit.consumed, "in-canvas child window must still hit at CSS (250, 150) under 2x pinch");
    handle.close();
    let _ = mgr.drain_all(None);
}

#[test]
fn pinch_pixel_budget_rounding_overshoot_and_native_max_dim_aspect_ratio_and_quarter_step_crossing() {
    use super::viewport_keyboard::{
        MAX_PINCH_SURFACE_PIXELS, pinched_surface_scale, resolve_web_surface_geometry,
    };

    // Counterexample: 1502x1477 CSS @ DPR 2.0, pinch 1.375 -> raw 2.75.
    // Unrounded 1502*2.75 * 1477*2.75 = 16,777,090.375 <= 16,777,216,
    // but rounded (4131 x 4062) = 16,780,122 > 16,777,216! Must step down to 2.5.
    let g_round = resolve_web_surface_geometry(
        (3004, 2954),
        Some((1502.0, 1477.0)),
        2.0,
        1.375,
        true,
        8192,
    )
    .expect("rounding overshoot geometry");
    assert_eq!(g_round.scale, 2.5);
    assert_eq!(g_round.physical, (3755, 3693));
    assert!(
        u64::from(g_round.physical.0) * u64::from(g_round.physical.1) <= MAX_PINCH_SURFACE_PIXELS,
        "rounded physical area {} must not exceed MAX_PINCH_SURFACE_PIXELS",
        u64::from(g_round.physical.0) * u64::from(g_round.physical.1),
    );

    // Native exceeds max_dim: 5000x2000 CSS @ DPR 2.0, max_dim = 8192 (wants 10000x4000).
    // Must isotropically scale down to ~1.6384 -> physical (8192, 3277), preserving 2.5:1
    // aspect ratio and logical viewport ~ (5000, 2000) without squashing to 4096x2000.
    for (pinch, eligible) in [(1.0_f32, true), (1.5_f32, true), (1.0_f32, false)] {
        let g_wide = resolve_web_surface_geometry(
            (10_000, 4_000),
            Some((5000.0, 2000.0)),
            2.0,
            pinch,
            eligible,
            8192,
        )
        .expect("native max_dim geometry");
        assert!(g_wide.physical.0 <= 8192 && g_wide.physical.1 <= 8192);
        assert_eq!(g_wide.physical.0, 8192);
        assert!((g_wide.scale - (8192.0 / 5000.0)).abs() < 1e-3);
        assert!(
            (g_wide.viewport.0 - 5000.0).abs() < 1.0 && (g_wide.viewport.1 - 2000.0).abs() < 1.0,
            "viewport {:?} must preserve 5000x2000 without aspect-ratio squash",
            g_wide.viewport,
        );
        let aspect = g_wide.viewport.0 / g_wide.viewport.1;
        assert!((aspect - 2.5).abs() < 1e-3, "aspect {aspect} must stay 2.5:1");
    }

    // Small pinch delta across the quarter-step midpoint (1.06249 -> 1.06251 @ DPR 2.0,
    // delta = 2e-5 < 1e-4) must cross cleanly from 2.0 to 2.25 without being swallowed.
    let s_lo = pinched_surface_scale(2.0, 1.06249, (800.0, 600.0), 8192);
    let s_hi = pinched_surface_scale(2.0, 1.06251, (800.0, 600.0), 8192);
    assert_eq!(s_lo, 2.0);
    assert_eq!(s_hi, 2.25);
    let g_lo = resolve_web_surface_geometry((1600, 1200), Some((800.0, 600.0)), 2.0, 1.06249, true, 8192).unwrap();
    let g_hi = resolve_web_surface_geometry((1600, 1200), Some((800.0, 600.0)), 2.0, 1.06251, true, 8192).unwrap();
    assert_eq!((g_lo.scale, g_lo.physical), (2.0, (1600, 1200)));
    assert_eq!((g_hi.scale, g_hi.physical), (2.25, (1800, 1350)));
}
