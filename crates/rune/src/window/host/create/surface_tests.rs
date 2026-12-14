use super::*;
use std::sync::{Arc, Mutex};

#[test]
fn surface_recovery_sites_emit_window_scoped_diagnostics() {
    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = crate::tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push(diag.clone());
        }
    });

    report_software_fallback(Some("main"));
    report_surface_replace_retry(Some("inspector"), "DXGI_ERROR_DEVICE_REMOVED");
    report_surface_give_up(Some("main"), "the window's GPU surface was lost 3 times; giving up");

    let list = seen.lock().unwrap();
    assert_eq!(list.len(), 3);

    assert_eq!(list[0].subsystem(), crate::DiagnosticSubsystem::Gpu);
    assert_eq!(list[0].severity(), crate::DiagnosticSeverity::Degraded);
    assert_eq!(list[0].code(), crate::DiagnosticCode::GpuSoftwareFallback);
    assert_eq!(list[0].window(), Some("main"));
    assert!(list[0].message().contains("falling back to the software adapter"));

    assert_eq!(list[1].subsystem(), crate::DiagnosticSubsystem::Gpu);
    assert_eq!(list[1].severity(), crate::DiagnosticSeverity::Error);
    assert_eq!(list[1].code(), crate::DiagnosticCode::GpuSurfaceReplaceRetry);
    assert_eq!(list[1].window(), Some("inspector"));
    assert!(list[1].message().contains("DXGI_ERROR_DEVICE_REMOVED"));

    assert_eq!(list[2].subsystem(), crate::DiagnosticSubsystem::Gpu);
    assert_eq!(list[2].severity(), crate::DiagnosticSeverity::Fatal);
    assert_eq!(list[2].code(), crate::DiagnosticCode::GpuSurfaceGiveUp);
    assert_eq!(list[2].window(), Some("main"));
    assert!(list[2].message().contains("giving up"));
}

#[test]
fn install_gpu_resets_device_loss_diagnostic_budget_for_repeated_losses() {
    let _diag_lock = crate::render::DIAGNOSTIC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let gpu = Arc::new(gpu);
    let renderer = Renderer::new(&gpu.device, crate::render::OFFSCREEN_FORMAT);
    let shared = Arc::new(crate::app::SharedCore::default());
    let tl = TerminalLoss::new(crate::GpuLossPolicy::Recover, None);
    let mut recover_wake = crate::window::host::gpu_loss::RecoverLossWake::new(&shared);
    let mut slot = None;

    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = crate::tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push(diag.clone());
        }
    });

    for _ in 0..=rune_core::diagnostic::MAX_DISTINCT_PER_CODE {
        rune_core::diagnostic::emit(
            crate::DiagnosticSubsystem::Gpu,
            crate::DiagnosticSeverity::Error,
            crate::DiagnosticCode::GpuDeviceLost,
            None,
            "the GPU device was lost (Unknown): DXGI_ERROR_DEVICE_REMOVED",
        );
    }
    assert_eq!(
        seen.lock().unwrap().last().expect("mute notice").code(),
        crate::DiagnosticCode::DiagnosticsMuted,
    );

    install_gpu(&mut slot, &tl, &mut recover_wake, true, Arc::clone(&gpu), renderer);

    rune_core::diagnostic::emit(
        crate::DiagnosticSubsystem::Gpu,
        crate::DiagnosticSeverity::Error,
        crate::DiagnosticCode::GpuDeviceLost,
        None,
        "the GPU device was lost (Unknown): DXGI_ERROR_DEVICE_REMOVED",
    );

    let list = seen.lock().unwrap();
    assert_eq!(list.len(), rune_core::diagnostic::MAX_DISTINCT_PER_CODE + 2);
    assert_eq!(list.last().expect("post-recovery loss").code(), crate::DiagnosticCode::GpuDeviceLost);
}

#[test]
fn failed_reattach_clears_stale_gpu_tier_or_settles_cpu_fallback() {
    use std::cell::Cell;
    use crate::memo::memo;
    use crate::runtime::{Cx, Env, Runtime};
    use crate::{El, RenderTier, el};

    struct State {
        seen: Cell<Option<RenderTier>>,
        memo_runs: Cell<u32>,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let tier = cx.render_tier();
        s.seen.set(tier);
        memo("tier-card", (), || {
            s.memo_runs.set(s.memo_runs.get() + 1);
            el()
        })
    }

    let mut rt = Runtime::new(
        State { seen: Cell::new(None), memo_runs: Cell::new(0) },
        view,
        (160.0, 90.0),
        Env::default(),
    );
    rt.set_render_tier(Some(RenderTier::HardwareGpu));
    rt.frame(0.0);
    assert_eq!(rt.render_tier(), Some(RenderTier::HardwareGpu));
    assert_eq!(rt.state.seen.get(), Some(RenderTier::HardwareGpu));
    assert_eq!(rt.state.memo_runs.get(), 1);

    // Failed GPU reattach after the old surface is gone clears the stale HardwareGpu tier
    // back to `None` and invalidates tier-dependent memos once.
    apply_reattach_failure_render_tier(rt.core_mut(), false);
    rt.frame(0.0);
    assert_eq!(rt.render_tier(), None);
    assert_eq!(rt.state.seen.get(), None);
    assert_eq!(rt.state.memo_runs.get(), 2);

    // Repeated failure while already cleared is a no-op.
    apply_reattach_failure_render_tier(rt.core_mut(), false);
    rt.frame(0.0);
    assert_eq!(rt.state.memo_runs.get(), 2);

    // Permanent fallback to CPU painter settles directly on SoftwareCpu without leaving a
    // prior GPU tier visible.
    rt.set_render_tier(Some(RenderTier::SoftwareGpu));
    rt.frame(0.0);
    assert_eq!(rt.state.memo_runs.get(), 3);
    apply_reattach_failure_render_tier(rt.core_mut(), true);
    rt.frame(0.0);
    assert_eq!(rt.render_tier(), Some(RenderTier::SoftwareCpu));
    assert_eq!(rt.state.seen.get(), Some(RenderTier::SoftwareCpu));
    assert_eq!(rt.state.memo_runs.get(), 4);
}
