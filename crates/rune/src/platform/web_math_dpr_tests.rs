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
fn settled_cpu_canvas_pinch_zoom_respects_cpu_dpr_and_pixel_limits() {
    use super::cpu_canvas::{CPU_PERMANENT_HARD_MAX_PIXELS, CPU_PERMANENT_MAX_DPR};
    use super::draw_mode::{CpuReason, WebDrawMode};
    use super::viewport_keyboard::{pinch_scale_eligible, resolve_web_surface_geometry_for_mode};

    // Temporary startup and transient recovery/hand-over states stay unpinched.
    for mode in [
        WebDrawMode::Cpu(CpuReason::PendingGpu),
        WebDrawMode::Cpu(CpuReason::WebGpuRecovering),
        WebDrawMode::HandingOver,
        WebDrawMode::ContextLost,
        WebDrawMode::TerminalFailed,
        WebDrawMode::Moving,
    ] {
        assert!(!mode.allows_pinch_zoom(), "{mode:?} must not allow pinch zoom");
        assert!(!pinch_scale_eligible(false, false, false, mode.allows_pinch_zoom()));
    }

    // GPU and settled CPU modes allow pinch zoom only on full-window canvases.
    for mode in [
        WebDrawMode::Gpu,
        WebDrawMode::Cpu(CpuReason::CpuOnly),
        WebDrawMode::Cpu(CpuReason::InitFailed),
        WebDrawMode::Cpu(CpuReason::ShaderFailed),
        WebDrawMode::Cpu(CpuReason::HandoverTimedOut),
        WebDrawMode::Cpu(CpuReason::WebGlLost),
        WebDrawMode::Cpu(CpuReason::WebGpuExhausted),
    ] {
        assert!(mode.allows_pinch_zoom(), "{mode:?} must allow pinch zoom");
        assert!(pinch_scale_eligible(false, false, false, mode.allows_pinch_zoom()));
        assert!(!pinch_scale_eligible(true, false, false, mode.allows_pinch_zoom()));
    }

    // 1280x800 at DPR 1 pinched to 2x scales to 2560x1600 and preserves the CSS viewport.
    let cpu_only = WebDrawMode::Cpu(CpuReason::CpuOnly);
    let pinched = resolve_web_surface_geometry_for_mode(
        (1280, 800), Some((1280.0, 800.0)), 1.0, 2.0, true, 8192, cpu_only,
    )
    .expect("cpu 2x pinch");
    assert_eq!(pinched.scale, 2.0);
    assert_eq!(pinched.physical, (2560, 1600));
    assert_eq!(pinched.viewport, (1280.0, 800.0));

    // Higher pinch steps down to stay within the permanent CPU pixel ceiling (8.3M px).
    let area_capped = resolve_web_surface_geometry_for_mode(
        (1280, 800), Some((1280.0, 800.0)), 1.0, 3.0, true, 8192, cpu_only,
    )
    .expect("cpu area-capped pinch");
    assert_eq!(area_capped.scale, 2.75);
    assert!(
        u64::from(area_capped.physical.0) * u64::from(area_capped.physical.1)
            <= CPU_PERMANENT_HARD_MAX_PIXELS
    );

    // High-DPR mobile viewports cap at CPU_PERMANENT_MAX_DPR (4.0) instead of 4.5+.
    let dpr_capped = resolve_web_surface_geometry_for_mode(
        (390, 844), Some((390.0, 844.0)), 3.0, 1.5, true, 8192, cpu_only,
    )
    .expect("cpu dpr-capped pinch");
    assert_eq!(dpr_capped.scale, CPU_PERMANENT_MAX_DPR);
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

#[test]
fn web_document_band_css_prefers_live_viewports_and_never_compounds_fallback_skirt() {
    use super::viewport_keyboard::resolve_document_band_css;

    const S: f32 = 256.0;
    // 100lvh wins over window.innerHeight, cached view, and the canvas's own overscan height.
    assert_eq!(resolve_document_band_css(900.0, Some(844.0), Some(700.0), 2824, 2.0, true, 1.0, S, 8192), (900.0, 1412.0));
    // Without 100lvh (0, negative, or non-finite), live window.innerHeight wins.
    for bad in [0.0_f32, -10.0, f32::NAN, f32::INFINITY] {
        assert_eq!(resolve_document_band_css(bad, Some(844.0), Some(700.0), 2824, 2.0, true, 1.0, S, 8192), (844.0, 1356.0));
    }
    // Initial un-skirted fallback adds one skirt; invalid fallback scales default safely to 1.0.
    let (mut view, mut band) = resolve_document_band_css(0.0, None, None, 900, 1.0, false, 1.0, S, 8192);
    assert_eq!((view, band), (900.0, 1412.0));
    assert_eq!(resolve_document_band_css(0.0, Some(0.0), None, 1800, 2.0, false, 1.0, S, 8192), (900.0, 1412.0));
    assert_eq!(resolve_document_band_css(0.0, Some(f32::INFINITY), None, 900, 1.0, false, 1.0, S, 8192), (900.0, 1412.0));
    for bad in [0.0_f32, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(resolve_document_band_css(0.0, None, None, 900, bad, false, bad, S, 8192), (900.0, 1412.0));
    }
    // Repeated fallback calls with a cached un-skirted view stay idempotent without compounding.
    for _ in 0..5 {
        let next = resolve_document_band_css(0.0, None, Some(view), band as u32, 1.0, true, 1.0, S, 8192);
        assert_eq!(next, (900.0, 1412.0));
        (view, band) = next;
    }
    // Repeated fallback calls on an already-skirted canvas without a cached view (including after
    // a 0-height startup band) never add another skirt and preserve the pre-DPR fallback scale.
    for start in [(0.0_f32, 1412.0_f32), (0.0, 512.0)] {
        let (mut v, mut b) = start;
        for _ in 0..5 {
            let last = (v > 0.0).then_some(v);
            let next = resolve_document_band_css(0.0, None, last, b as u32, 1.0, true, 1.0, S, 8192);
            assert_eq!(next, start);
            (v, b) = next;
        }
    }
    assert_eq!(resolve_document_band_css(0.0, None, Some(0.0), 1412, 1.0, true, 2.0, S, 8192), (0.0, 1412.0));
    assert_eq!(resolve_document_band_css(0.0, None, None, 0, 2.0, true, 2.0, S, 8192), (0.0, 0.0));
    // Once a live viewport returns, normal skirted sizing resumes.
    assert_eq!(resolve_document_band_css(0.0, Some(800.0), None, 1412, 1.0, true, 1.0, S, 8192), (800.0, 1312.0));
}

#[test]
fn web_document_band_grow_shrink_grow_keeps_css_and_physical_heights_synced() {
    use super::startup::band_css_for_view;
    use super::viewport_keyboard::{
        DocumentSurfaceSync, reconcile_document_surface_viewport, resolve_web_surface_geometry,
        should_preserve_document_surface_height,
    };
    use super::{SurfaceHealth, WebResizeSurfaceAction, plan_web_surface_resize};

    const SKIRT: f32 = 256.0;
    let ready = SurfaceHealth::default();

    let step = |current: (u32, u32),
                css_w: f32,
                view: f32,
                prev_scale: f32,
                scale: f32,
                hover_none: bool,
                covered: bool,
                max_dim: u32|
     -> (WebResizeSurfaceAction, (u32, u32), DocumentSurfaceSync, f32) {
        let (_, target_band) = band_css_for_view(view, scale, SKIRT, max_dim);
        let band_px = (target_band as f64 * scale as f64)
            .round()
            .clamp(1.0, u32::MAX as f64) as u32;
        let geom = resolve_web_surface_geometry(
            (current.0, band_px),
            Some((css_w, target_band)),
            scale,
            1.0,
            false,
            max_dim,
        )
        .expect("document geometry");
        let preserve = should_preserve_document_surface_height(
            current,
            geom.physical,
            prev_scale,
            geom.scale,
            hover_none,
            covered,
            max_dim,
        );
        let action = plan_web_surface_resize(
            rune_gpu::Backend::BrowserWebGpu,
            current,
            geom.physical,
            preserve,
            covered,
            false,
            ready,
        );
        let actual = match action {
            WebResizeSurfaceAction::Configure { size }
            | WebResizeSurfaceAction::DeferConfigureWhileCovered { size } => size,
            WebResizeSurfaceAction::Keep => current,
        };
        let sync = reconcile_document_surface_viewport(geom, actual, target_band);
        (action, actual, sync, geom.scale)
    };

    // Desktop grow -> shrink -> 1-px shrink -> grow at DPR 2.0: CSS & physical track together.
    let (a0, s0, d0, k0) = step((2400, 2224), 1200.0, 1200.0, 2.0, 2.0, false, false, 8192);
    assert_eq!(a0, WebResizeSurfaceAction::Configure { size: (2400, 3424) });
    assert_eq!((s0, d0.band_css, d0.viewport), ((2400, 3424), 1712.0, (1200.0, 1712.0)));

    let (a1, s1, d1, k1) = step(s0, 1200.0, 400.0, k0, 2.0, false, false, 8192);
    assert_eq!(a1, WebResizeSurfaceAction::Configure { size: (2400, 1824) });
    assert_eq!((s1, d1.band_css, d1.viewport), ((2400, 1824), 912.0, (1200.0, 912.0)));

    // 1-CSS-px shrink is not swallowed by stale backing-store tolerance.
    let (a2, s2, d2, k2) = step(s1, 1200.0, 399.0, k1, 2.0, false, false, 8192);
    assert_eq!(a2, WebResizeSurfaceAction::Configure { size: (2400, 1822) });
    assert_eq!((s2, d2.band_css, d2.viewport), ((2400, 1822), 911.0, (1200.0, 911.0)));

    let (a3, s3, d3, _) = step(s2, 1200.0, 900.0, k2, 2.0, false, false, 8192);
    assert_eq!(a3, WebResizeSurfaceAction::Configure { size: (2400, 2824) });
    assert_eq!((s3, d3.band_css, d3.viewport), ((2400, 2824), 1412.0, (1200.0, 1412.0)));

    // Browser zoom-in (1x -> 2x): stale 100lvh=900 spikes to (1200, 2824), then updated 100lvh=450
    // shrinks cleanly back to (1200, 1924) instead of squashing or staying stuck at 2824.
    let (_, zs0, zd0, zk0) = step((1200, 1412), 600.0, 900.0, 1.0, 2.0, false, false, 8192);
    assert_eq!((zs0, zd0.band_css), ((1200, 2824), 1412.0));
    let (za1, zs1, zd1, zk1) = step(zs0, 600.0, 450.0, zk0, 2.0, false, false, 8192);
    assert_eq!(za1, WebResizeSurfaceAction::Configure { size: (1200, 1924) });
    assert_eq!((zs1, zd1.band_css), ((1200, 1924), 962.0));
    // Zoom-out (2x -> 1x) at unchanged physical width 1200 also shrinks cleanly.
    let (za2, zs2, zd2, _) = step(zs1, 1200.0, 900.0, zk1, 1.0, false, false, 8192);
    assert_eq!(za2, WebResizeSurfaceAction::Configure { size: (1200, 1412) });
    assert_eq!((zs2, zd2.band_css), ((1200, 1412), 1412.0));

    // max_dim clamp when view exceeds max_dim / scale keeps CSS & physical isotropically aligned.
    let (_, cs0, cd0, ck0) = step((1000, 2000), 1000.0, 2000.0, 2.0, 2.0, false, false, 2048);
    assert_eq!(cs0, (1024, 2048));
    assert_eq!(cd0.band_css, 2000.0);
    assert!((cd0.viewport.0 - 1000.0).abs() < 0.01 && (cd0.viewport.1 - 2000.0).abs() < 0.01);
    let (_, cs1, cd1, _) = step(cs0, 1000.0, 500.0, ck0, 2.0, false, false, 2048);
    assert_eq!((cs1, cd1.band_css), ((2000, 2024), 1012.0));

    // Mobile (hover_none): minor toolbar shrink (< 100 CSS pt) keeps the swapchain AND keeps CSS
    // band height + viewport aligned to kept.1 / scale (zero vertical squash).
    let (ma0, ms0, md0, mk0) = step((1179, 4068), 393.0, 756.0, 3.0, 3.0, true, false, 8192);
    assert_eq!(ma0, WebResizeSurfaceAction::Keep);
    assert_eq!((ms0, md0.band_css, md0.viewport), ((1179, 4068), 1356.0, (393.0, 1356.0)));
    // Exact 100 CSS pt shrink and split-screen shrink (>= 100 CSS pt) reconfigure and shrink both.
    let (ma1, ms1, md1, _) = step(ms0, 393.0, 744.0, mk0, 3.0, true, false, 8192);
    assert_eq!(ma1, WebResizeSurfaceAction::Configure { size: (1179, 3768) });
    assert_eq!((ms1, md1.band_css), ((1179, 3768), 1256.0));
    let (ma2, ms2, md2, _) = step(ms0, 393.0, 422.0, mk0, 3.0, true, false, 8192);
    assert_eq!(ma2, WebResizeSurfaceAction::Configure { size: (1179, 2802) });
    assert_eq!((ms2, md2.band_css), ((1179, 2802), 934.0));

    // Covered WebGPU surface records the shrunk height without allocating swap buffers.
    let (ca, cs, cd, _) = step(ms0, 393.0, 756.0, mk0, 3.0, true, true, 8192);
    assert_eq!(ca, WebResizeSurfaceAction::DeferConfigureWhileCovered { size: (1179, 3804) });
    assert_eq!((cs, cd.band_css), ((1179, 3804), 1268.0));

    // Never preserve a backing store whose height exceeds max_dim or across a scale change, and
    // reconcile clamps zero actual physical dimensions to >= 1 and rejects invalid target_band.
    assert!(!should_preserve_document_surface_height((1000, 2200), (1000, 2048), 2.0, 2.0, true, false, 2048));
    assert!(!should_preserve_document_surface_height((1200, 1924), (1200, 1900), 2.0, 1.0, true, false, 8192));
    let tiny = resolve_web_surface_geometry((1, 1), Some((0.01, 0.01)), 1.0, 1.0, false, 1).unwrap();
    assert_eq!(tiny.physical, (1, 1));
    let rec_bad_band = reconcile_document_surface_viewport(tiny, (0, 0), f32::NAN);
    assert_eq!(rec_bad_band.band_css, 1.0);
    assert_eq!(rec_bad_band.viewport, (1.0, 1.0));
}

#[test]
fn dpr_change_recomputes_physical_size_without_stale_pre_dpr_inner_size() {
    use super::viewport_keyboard::{
        normalize_reported_physical_for_dpr, rescale_physical_size, resolve_web_surface_geometry,
        sanitize_device_scale,
    };

    let resolve_dpr = |reported: (u32, u32),
                       css: Option<(f32, f32)>,
                       prev_phys: (u32, u32),
                       prev_dpr: f32,
                       next_dpr: f32| {
        let norm = normalize_reported_physical_for_dpr(reported, css, prev_phys, prev_dpr, next_dpr);
        resolve_web_surface_geometry(norm, css, next_dpr, 1.0, false, 8192)
    };

    // Unchanged CSS box with stale pre-DPR inner_size: 1.0 -> 2.0 -> 1.25 -> 1.0.
    let g_up = resolve_dpr((800, 600), Some((800.0, 600.0)), (800, 600), 1.0, 2.0).unwrap();
    assert_eq!((g_up.physical, g_up.viewport, g_up.scale), ((1600, 1200), (800.0, 600.0), 2.0));

    let g_mid = resolve_dpr((1600, 1200), Some((800.0, 600.0)), (1600, 1200), 2.0, 1.25).unwrap();
    assert_eq!((g_mid.physical, g_mid.viewport, g_mid.scale), ((1000, 750), (800.0, 600.0), 1.25));

    let g_dn = resolve_dpr((1600, 1200), Some((800.0, 600.0)), (1600, 1200), 2.0, 1.0).unwrap();
    assert_eq!((g_dn.physical, g_dn.viewport, g_dn.scale), ((800, 600), (800.0, 600.0), 1.0));

    // Small DPR delta and tiny canvas within `base.ceil() + 1` no longer stick on stale pre-DPR.
    let g_small = resolve_dpr((100, 100), Some((100.0, 100.0)), (100, 100), 1.0, 1.02).unwrap();
    assert_eq!(g_small.physical, (102, 102));
    let g_tiny = resolve_dpr((2, 2), Some((2.0, 2.0)), (2, 2), 1.0, 2.0).unwrap();
    assert_eq!(g_tiny.physical, (4, 4));

    // Browser zoom (1.0 -> 1.5) where physical stays (1200, 900) and CSS shrinks to (800, 600)
    // updates scale and viewport without double-scaling physical pixels.
    let g_zoom = resolve_dpr((1200, 900), Some((800.0, 600.0)), (1200, 900), 1.0, 1.5).unwrap();
    assert_eq!((g_zoom.physical, g_zoom.viewport, g_zoom.scale), ((1200, 900), (800.0, 600.0), 1.5));

    // Concurrent resize + DPR change (1.0 -> 2.0) with either fresh or stale reported inner_size,
    // including a small CSS resize (401x301) whose exact target (802x602) falls within the
    // `base.ceil() + 1` tolerance of stale 800x600.
    let g_fresh = resolve_dpr((1000, 800), Some((500.0, 400.0)), (800, 600), 1.0, 2.0).unwrap();
    assert_eq!((g_fresh.physical, g_fresh.viewport), ((1000, 800), (500.0, 400.0)));
    let g_stale = resolve_dpr((800, 600), Some((500.0, 400.0)), (800, 600), 1.0, 2.0).unwrap();
    assert_eq!((g_stale.physical, g_stale.viewport), ((1000, 800), (500.0, 400.0)));
    let g_near = resolve_dpr((800, 600), Some((401.0, 301.0)), (800, 600), 1.0, 2.0).unwrap();
    assert_eq!((g_near.physical, g_near.viewport, g_near.scale), ((802, 602), (401.0, 301.0), 2.0));
    // When DPR is unchanged, `reported` is left untouched for browser sub-pixel grid rounding.
    assert_eq!(normalize_reported_physical_for_dpr((800, 600), Some((401.0, 301.0)), (800, 600), 2.0, 2.0), (800, 600));

    // Absent CSS rect: stale reported matching prev_physical rescales; already-updated size does not.
    let g_none_stale = resolve_dpr((800, 600), None, (800, 600), 1.0, 2.0).unwrap();
    assert_eq!((g_none_stale.physical, g_none_stale.viewport), ((1600, 1200), (800.0, 600.0)));
    let g_none_fresh = resolve_dpr((1600, 1200), None, (800, 600), 1.0, 2.0).unwrap();
    assert_eq!((g_none_fresh.physical, g_none_fresh.viewport), ((1600, 1200), (800.0, 600.0)));
    // Zero CSS rect on a present canvas never inflates a stale reported size; (0, 0) suspends.
    assert_eq!(normalize_reported_physical_for_dpr((800, 600), Some((0.0, 0.0)), (800, 600), 1.0, 2.0), (800, 600));
    assert_eq!(resolve_dpr((0, 0), Some((0.0, 0.0)), (800, 600), 1.0, 2.0), None);
    assert_eq!(resolve_dpr((0, 0), None, (0, 0), 1.0, 2.0), None);

    // rescale_physical_size (used by ProbeTarget fallback) scales accurately and preserves zeros.
    assert_eq!(rescale_physical_size((800, 600), 1.0, 2.0), (1600, 1200));
    assert_eq!(rescale_physical_size((1600, 1200), 2.0, 1.25), (1000, 750));
    assert_eq!(rescale_physical_size((1600, 1200), 2.0, 1.0), (800, 600));
    assert_eq!(rescale_physical_size((800, 600), 1.0, 3.0), (2400, 1800));
    assert_eq!(rescale_physical_size((0, 0), 1.0, 2.0), (0, 0));
    assert_eq!(rescale_physical_size((800, 0), 1.0, 2.0), (1600, 0));
    assert_eq!(rescale_physical_size((1, 1), 100.0, 1.0), (1, 1));
    assert_eq!(rescale_physical_size((u32::MAX, 100), 1.0, 4.0), (u32::MAX, 400));

    // Invalid DPR values fall back safely to 1.0 across all helpers.
    for bad in [0.0_f32, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(sanitize_device_scale(bad), 1.0);
        assert_eq!(rescale_physical_size((800, 600), bad, 2.0), (1600, 1200));
        assert_eq!(rescale_physical_size((1600, 1200), 2.0, bad), (800, 600));
        let g = resolve_dpr((1600, 1200), Some((800.0, 600.0)), (1600, 1200), 2.0, bad).unwrap();
        assert_eq!((g.physical, g.viewport, g.scale), ((800, 600), (800.0, 600.0), 1.0));
    }
}
