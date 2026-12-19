use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::sync::lock_unpoisoned;

/// Serializes tests that touch the process-global diagnostic registry (`on_diagnostic`,
/// `tap_diagnostics`, `emit`, and `reset_code`) so parallel test threads never pollute another
/// test's per-code deduplication counters or cap state.
static GLOBAL_HOOK_LOCK: Mutex<()> = Mutex::new(());

fn collect_current_thread() -> (Arc<Mutex<Vec<Diagnostic>>>, DiagnosticGuard) {
    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let guard = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            lock_unpoisoned(&sink).push(diag.clone());
        }
    });
    (seen, guard)
}

#[test]
fn code_severity_and_subsystem_as_str_are_stable_and_unique() {
    assert_eq!(DiagnosticSeverity::Degraded.as_str(), "degraded");
    assert_eq!(DiagnosticSeverity::Error.as_str(), "error");
    assert_eq!(DiagnosticSeverity::Fatal.as_str(), "fatal");

    assert_eq!(DiagnosticSubsystem::Gpu.as_str(), "gpu");
    assert_eq!(DiagnosticSubsystem::Surface.as_str(), "surface");
    assert_eq!(DiagnosticSubsystem::Shader.as_str(), "shader");
    assert_eq!(DiagnosticSubsystem::Overlay.as_str(), "overlay");
    assert_eq!(DiagnosticSubsystem::Image.as_str(), "image");
    assert_eq!(DiagnosticSubsystem::Runtime.as_str(), "runtime");

    assert_eq!(DiagnosticSeverity::Degraded.to_string(), "degraded");
    assert_eq!(DiagnosticSeverity::Error.to_string(), "error");
    assert_eq!(DiagnosticSeverity::Fatal.to_string(), "fatal");
    assert_eq!(DiagnosticSubsystem::Gpu.to_string(), "gpu");
    assert_eq!(DiagnosticSubsystem::Surface.to_string(), "surface");
    assert_eq!(DiagnosticSubsystem::Shader.to_string(), "shader");
    assert_eq!(DiagnosticSubsystem::Overlay.to_string(), "overlay");
    assert_eq!(DiagnosticSubsystem::Image.to_string(), "image");
    assert_eq!(DiagnosticSubsystem::Runtime.to_string(), "runtime");

    let codes = [
        (DiagnosticCode::GpuBackendFeatureMissing, Some(DiagnosticSubsystem::Gpu)),
        (DiagnosticCode::GpuBackendUnavailable, Some(DiagnosticSubsystem::Gpu)),
        (DiagnosticCode::GpuBackendOsUnsupported, Some(DiagnosticSubsystem::Gpu)),
        (DiagnosticCode::GpuBackendFeatureFallback, Some(DiagnosticSubsystem::Gpu)),
        (DiagnosticCode::GpuNoAdapter, Some(DiagnosticSubsystem::Gpu)),
        (DiagnosticCode::GpuAdapterFallback, Some(DiagnosticSubsystem::Gpu)),
        (DiagnosticCode::GpuDirectVulkanFallback, Some(DiagnosticSubsystem::Gpu)),
        (DiagnosticCode::GpuDeviceLost, Some(DiagnosticSubsystem::Gpu)),
        (DiagnosticCode::GpuUncapturedError, Some(DiagnosticSubsystem::Gpu)),
        (DiagnosticCode::GpuSoftwareFallback, Some(DiagnosticSubsystem::Gpu)),
        (DiagnosticCode::GpuSurfaceReplaceRetry, Some(DiagnosticSubsystem::Gpu)),
        (DiagnosticCode::GpuSurfaceGiveUp, Some(DiagnosticSubsystem::Gpu)),
        (DiagnosticCode::SurfaceConfigureFailed, Some(DiagnosticSubsystem::Surface)),
        (DiagnosticCode::SurfaceTransparencyUnavailable, Some(DiagnosticSubsystem::Surface)),
        (DiagnosticCode::SurfaceFeatureFallback, Some(DiagnosticSubsystem::Surface)),
        (DiagnosticCode::SurfaceCpuFallback, Some(DiagnosticSubsystem::Surface)),
        (DiagnosticCode::SurfaceUnavailable, Some(DiagnosticSubsystem::Surface)),
        (DiagnosticCode::SurfaceSpinDetected, Some(DiagnosticSubsystem::Surface)),
        (DiagnosticCode::SurfaceMaterialFallback, Some(DiagnosticSubsystem::Surface)),
        (DiagnosticCode::DisplayLinkWatchdogTripped, Some(DiagnosticSubsystem::Surface)),
        (DiagnosticCode::ShaderPipelineFallback, Some(DiagnosticSubsystem::Shader)),
        (DiagnosticCode::ShaderElementFailed, Some(DiagnosticSubsystem::Shader)),
        (DiagnosticCode::ShaderTextFallback, Some(DiagnosticSubsystem::Shader)),
        (DiagnosticCode::ShaderLayerInlineFallback, Some(DiagnosticSubsystem::Shader)),
        (DiagnosticCode::ShaderPrecompiledFallback, Some(DiagnosticSubsystem::Shader)),
        (DiagnosticCode::OverlayUnavailable, Some(DiagnosticSubsystem::Overlay)),
        (DiagnosticCode::OverlayFeatureFallback, Some(DiagnosticSubsystem::Overlay)),
        (DiagnosticCode::OverlayPresentFailed, Some(DiagnosticSubsystem::Overlay)),
        (DiagnosticCode::OverlayKeyboardWatchdogReleased, Some(DiagnosticSubsystem::Overlay)),
        (DiagnosticCode::ImageDecodePanic, Some(DiagnosticSubsystem::Image)),
        (DiagnosticCode::ImageWorkerUnavailable, Some(DiagnosticSubsystem::Image)),
        (DiagnosticCode::ImagePixelUpdateDropped, Some(DiagnosticSubsystem::Image)),
        (DiagnosticCode::ImageCursorRejected, Some(DiagnosticSubsystem::Image)),
        (DiagnosticCode::ImageFontLoadFailed, Some(DiagnosticSubsystem::Image)),
        (DiagnosticCode::CommitOverBudget, Some(DiagnosticSubsystem::Runtime)),
        (DiagnosticCode::UiStalled, Some(DiagnosticSubsystem::Runtime)),
        (DiagnosticCode::UiResumed, Some(DiagnosticSubsystem::Runtime)),
        (DiagnosticCode::DiagnosticsMuted, None),
    ];
    let mut names = crate::HashSet::default();
    for (code, expected_subsystem) in codes {
        let s = code.as_str();
        assert!(!s.is_empty());
        assert_eq!(code.to_string(), s, "Display must match as_str for {code:?}");
        assert_eq!(code.subsystem(), expected_subsystem, "subsystem mismatch for {code:?}");
        assert!(
            s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
            "expected snake_case code string, got {s:?}",
        );
        assert!(names.insert(s), "duplicate DiagnosticCode::as_str value {s:?}");
    }
}

#[test]
fn truncate_message_respects_max_bytes_and_utf8_boundaries() {
    assert_eq!(truncate_message("  hello world  ", "fallback"), "hello world");
    assert_eq!(truncate_message("   \n\t  ", "fallback"), "fallback");

    let exact = "a".repeat(MAX_DIAGNOSTIC_MESSAGE_BYTES);
    assert_eq!(truncate_message(&exact, "fallback"), exact);

    let ascii_over = "x".repeat(MAX_DIAGNOSTIC_MESSAGE_BYTES + 100);
    let truncated = truncate_message(&ascii_over, "fallback");
    assert_eq!(truncated.len(), MAX_DIAGNOSTIC_MESSAGE_BYTES);
    assert!(truncated.ends_with("..."));

    // 4-byte emoji right across the 509-byte cut point must not split a char boundary.
    let prefix = "b".repeat(MAX_DIAGNOSTIC_MESSAGE_BYTES - 5);
    let multi = format!("{prefix}\u{1F980}\u{1F980}");
    let truncated_multi = truncate_message(&multi, "fallback");
    assert!(truncated_multi.len() <= MAX_DIAGNOSTIC_MESSAGE_BYTES);
    assert!(truncated_multi.ends_with("..."));
    assert!(std::str::from_utf8(truncated_multi.as_bytes()).is_ok());
}

#[test]
fn on_diagnostic_replaces_previous_hook_and_clears_cleanly() {
    let _lock = lock_unpoisoned(&GLOBAL_HOOK_LOCK);
    let tid = std::thread::current().id();
    let first_count = Arc::new(AtomicUsize::new(0));
    let second_count = Arc::new(AtomicUsize::new(0));

    let f1 = Arc::clone(&first_count);
    on_diagnostic(move |_| {
        if std::thread::current().id() == tid {
            f1.fetch_add(1, Ordering::SeqCst);
        }
    });
    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Error,
        DiagnosticCode::GpuNoAdapter,
        None,
        "replace-hook-probe",
    );
    assert_eq!(first_count.load(Ordering::SeqCst), 1);

    // Replacing the hook resets its dedup table so the same message is observed by the new hook.
    let f2 = Arc::clone(&second_count);
    on_diagnostic(move |_| {
        if std::thread::current().id() == tid {
            f2.fetch_add(1, Ordering::SeqCst);
        }
    });
    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Error,
        DiagnosticCode::GpuNoAdapter,
        None,
        "replace-hook-probe",
    );
    assert_eq!(first_count.load(Ordering::SeqCst), 1);
    assert_eq!(second_count.load(Ordering::SeqCst), 1);

    clear_diagnostic_hook();
    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Error,
        DiagnosticCode::GpuNoAdapter,
        None,
        "after-clear-probe",
    );
    assert_eq!(second_count.load(Ordering::SeqCst), 1);
}

#[test]
fn scoped_taps_isolate_dedup_and_drop_out_of_order_without_colliding() {
    let _lock = lock_unpoisoned(&GLOBAL_HOOK_LOCK);
    let (seen_a, guard_a) = collect_current_thread();
    let (seen_b, guard_b) = collect_current_thread();

    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Degraded,
        DiagnosticCode::GpuAdapterFallback,
        Some("main"),
        "shared-event-1",
    );
    assert_eq!(lock_unpoisoned(&seen_a).len(), 1);
    assert_eq!(lock_unpoisoned(&seen_b).len(), 1);

    // Dropping the older guard first must leave the newer tap active.
    drop(guard_a);

    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Fatal,
        DiagnosticCode::GpuSurfaceGiveUp,
        Some("inspector"),
        "shared-event-2",
    );
    assert_eq!(lock_unpoisoned(&seen_a).len(), 1);
    let b = lock_unpoisoned(&seen_b);
    assert_eq!(b.len(), 2);
    assert_eq!(b[0].window(), Some("main"));
    assert_eq!(b[1].window(), Some("inspector"));
    assert_eq!(b[1].severity(), DiagnosticSeverity::Fatal);
    assert_eq!(b[1].code(), DiagnosticCode::GpuSurfaceGiveUp);
    drop(b);

    // A fresh tap sees the exact same message because each tap owns its own dedup table.
    let (seen_c, guard_c) = collect_current_thread();
    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Degraded,
        DiagnosticCode::GpuAdapterFallback,
        Some("main"),
        "shared-event-1",
    );
    assert_eq!(lock_unpoisoned(&seen_c).len(), 1);
    assert_eq!(lock_unpoisoned(&seen_b).len(), 2, "existing tap still deduplicates duplicates");

    drop(guard_c);
    drop(guard_b);
}

#[test]
fn panicking_hook_is_caught_and_sibling_taps_still_receive_diagnostic() {
    let _lock = lock_unpoisoned(&GLOBAL_HOOK_LOCK);
    let tid = std::thread::current().id();
    let panic_guard = tap_diagnostics(move |_| {
        if std::thread::current().id() == tid {
            panic!("boom inside diagnostic hook");
        }
    });
    let (healthy_seen, healthy_guard) = collect_current_thread();

    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Error,
        DiagnosticCode::GpuDeviceLost,
        None,
        "device lost while hook panics",
    );
    // Subsequent emissions on the same thread must also still dispatch (IN_DISPATCH reset).
    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Error,
        DiagnosticCode::GpuUncapturedError,
        None,
        "after panicking hook",
    );

    let seen = lock_unpoisoned(&healthy_seen);
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].code(), DiagnosticCode::GpuDeviceLost);
    assert_eq!(seen[1].code(), DiagnosticCode::GpuUncapturedError);
    drop(seen);
    drop(healthy_guard);
    drop(panic_guard);
}

#[test]
fn reentrant_emit_is_dropped_and_reentrant_hook_replace_does_not_deadlock() {
    let _lock = lock_unpoisoned(&GLOBAL_HOOK_LOCK);
    let tid = std::thread::current().id();
    let calls = Arc::new(AtomicUsize::new(0));
    let replaced_fired = Arc::new(AtomicBool::new(false));

    let calls_cb = Arc::clone(&calls);
    let replaced_cb = Arc::clone(&replaced_fired);
    on_diagnostic(move |diag| {
        if std::thread::current().id() != tid {
            return;
        }
        calls_cb.fetch_add(1, Ordering::SeqCst);
        // Re-entrant emit on the same thread must be silently dropped without deadlock/recursion.
        emit(
            DiagnosticSubsystem::Gpu,
            DiagnosticSeverity::Error,
            DiagnosticCode::GpuUncapturedError,
            None,
            format!("nested from {}", diag.message()),
        );
        // Replacing the hook from inside the hook must not deadlock because REGISTRY is unlocked.
        let rf = Arc::clone(&replaced_cb);
        on_diagnostic(move |_| {
            if std::thread::current().id() == tid {
                rf.store(true, Ordering::SeqCst);
            }
        });
    });

    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Error,
        DiagnosticCode::GpuDeviceLost,
        None,
        "outer-event",
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(!replaced_fired.load(Ordering::SeqCst));

    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Error,
        DiagnosticCode::GpuDeviceLost,
        None,
        "second-event",
    );
    assert!(replaced_fired.load(Ordering::SeqCst));
    clear_diagnostic_hook();
}

#[test]
fn bounded_dedup_mutes_after_max_distinct_per_code_without_muting_other_codes() {
    let _lock = lock_unpoisoned(&GLOBAL_HOOK_LOCK);
    let (seen, _guard) = collect_current_thread();

    // Emit duplicate before cap: delivered once.
    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Error,
        DiagnosticCode::GpuSurfaceReplaceRetry,
        Some("w1"),
        "dup-msg",
    );
    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Error,
        DiagnosticCode::GpuSurfaceReplaceRetry,
        Some("w1"),
        "dup-msg",
    );
    // Same message on a different window key counts as distinct.
    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Error,
        DiagnosticCode::GpuSurfaceReplaceRetry,
        Some("w2"),
        "dup-msg",
    );

    // Fill the remaining slots up to MAX_DISTINCT_PER_CODE (2 already inserted).
    for i in 2..MAX_DISTINCT_PER_CODE {
        emit(
            DiagnosticSubsystem::Gpu,
            DiagnosticSeverity::Error,
            DiagnosticCode::GpuSurfaceReplaceRetry,
            Some("w1"),
            format!("distinct-{i}"),
        );
    }
    assert_eq!(lock_unpoisoned(&seen).len(), MAX_DISTINCT_PER_CODE);

    // Overflowing emits exactly one DiagnosticsMuted notice, then suppresses all further ones.
    for i in 0..5 {
        emit(
            DiagnosticSubsystem::Gpu,
            DiagnosticSeverity::Error,
            DiagnosticCode::GpuSurfaceReplaceRetry,
            Some("w1"),
            format!("overflow-{i}"),
        );
    }
    {
        let list = lock_unpoisoned(&seen);
        assert_eq!(list.len(), MAX_DISTINCT_PER_CODE + 1);
        let mute = list.last().expect("mute diagnostic");
        assert_eq!(mute.code(), DiagnosticCode::DiagnosticsMuted);
        assert_eq!(mute.severity(), DiagnosticSeverity::Degraded);
        assert_eq!(mute.window(), None, "mute covers the code across every window");
        assert!(mute.message().contains("gpu_surface_replace_retry"));
    }

    // Other diagnostic codes remain unaffected.
    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Degraded,
        DiagnosticCode::GpuSoftwareFallback,
        Some("w1"),
        "switched to software",
    );
    let list = lock_unpoisoned(&seen);
    assert_eq!(list.len(), MAX_DISTINCT_PER_CODE + 2);
    assert_eq!(list.last().expect("other code").code(), DiagnosticCode::GpuSoftwareFallback);
}

#[test]
fn emit_captures_monotonic_timestamp_and_normalizes_blank_window_and_message() {
    let _lock = lock_unpoisoned(&GLOBAL_HOOK_LOCK);
    let (seen, _guard) = collect_current_thread();
    let before = crate::time::now();
    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Degraded,
        DiagnosticCode::GpuDirectVulkanFallback,
        Some("   "),
        "   ",
    );
    let after = crate::time::now();

    let list = lock_unpoisoned(&seen);
    assert_eq!(list.len(), 1);
    let d = &list[0];
    assert_eq!(d.subsystem(), DiagnosticSubsystem::Gpu);
    assert_eq!(d.severity(), DiagnosticSeverity::Degraded);
    assert_eq!(d.code(), DiagnosticCode::GpuDirectVulkanFallback);
    assert_eq!(d.window(), None);
    assert_eq!(d.message(), "gpu_direct_vulkan_fallback");
    assert!(d.at() >= before && d.at() <= after);
}

#[test]
fn cross_thread_tap_receives_worker_thread_emission() {
    let _lock = lock_unpoisoned(&GLOBAL_HOOK_LOCK);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let tag = "cross-thread-unique-4057";
    let _guard = tap_diagnostics(move |diag| {
        if diag.message() == tag {
            lock_unpoisoned(&sink).push(diag.clone());
        }
    });

    std::thread::spawn(move || {
        emit(
            DiagnosticSubsystem::Gpu,
            DiagnosticSeverity::Error,
            DiagnosticCode::GpuDeviceLost,
            None,
            tag,
        );
    })
    .join()
    .expect("worker thread join");

    let list = lock_unpoisoned(&seen);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].code(), DiagnosticCode::GpuDeviceLost);
}

#[test]
fn dropping_hook_that_reenters_registry_does_not_deadlock() {
    let _lock = lock_unpoisoned(&GLOBAL_HOOK_LOCK);
    struct ReentrantDrop;
    impl Drop for ReentrantDrop {
        fn drop(&mut self) {
            emit(
                DiagnosticSubsystem::Gpu,
                DiagnosticSeverity::Degraded,
                DiagnosticCode::GpuBackendUnavailable,
                None,
                "emitted-from-hook-drop",
            );
        }
    }
    let marker = ReentrantDrop;
    on_diagnostic(move |_| {
        let _keep = &marker;
    });
    // Replacing and clearing drop `ReentrantDrop` outside `REGISTRY`.
    clear_diagnostic_hook();
}

#[test]
fn discrete_device_lost_delivers_identical_repeats_and_resets_without_disturbing_other_codes() {
    let _lock = lock_unpoisoned(&GLOBAL_HOOK_LOCK);
    let (seen, _guard) = collect_current_thread();

    // Prime an ordinary deduplicated code so we verify `reset_code` is scoped to the target code.
    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Error,
        DiagnosticCode::GpuUncapturedError,
        None,
        "uncaptured-keep-dedup",
    );

    let msg = "the GPU device was lost (Unknown): DXGI_ERROR_DEVICE_REMOVED";
    emit(DiagnosticSubsystem::Gpu, DiagnosticSeverity::Error, DiagnosticCode::GpuDeviceLost, None, msg);
    emit(DiagnosticSubsystem::Gpu, DiagnosticSeverity::Error, DiagnosticCode::GpuDeviceLost, None, msg);
    {
        let list = lock_unpoisoned(&seen);
        assert_eq!(list.len(), 3, "two identical discrete device losses must both reach the hook");
        assert_eq!(list[1].code(), DiagnosticCode::GpuDeviceLost);
        assert_eq!(list[2].code(), DiagnosticCode::GpuDeviceLost);
        assert_eq!(list[1].message(), msg);
        assert_eq!(list[2].message(), msg);
    }

    // Exhaust the discrete cap without recovery: emits one DiagnosticsMuted, then suppresses.
    for _ in 2..MAX_DISTINCT_PER_CODE {
        emit(DiagnosticSubsystem::Gpu, DiagnosticSeverity::Error, DiagnosticCode::GpuDeviceLost, None, msg);
    }
    emit(DiagnosticSubsystem::Gpu, DiagnosticSeverity::Error, DiagnosticCode::GpuDeviceLost, Some("w1"), msg);
    emit(DiagnosticSubsystem::Gpu, DiagnosticSeverity::Error, DiagnosticCode::GpuDeviceLost, Some("w1"), msg);
    {
        let list = lock_unpoisoned(&seen);
        assert_eq!(list.len(), 1 + MAX_DISTINCT_PER_CODE + 1);
        let mute = list.last().expect("discrete mute diagnostic");
        assert_eq!(mute.code(), DiagnosticCode::DiagnosticsMuted);
        assert_eq!(mute.severity(), DiagnosticSeverity::Degraded);
        assert_eq!(mute.window(), None);
        assert!(mute.message().contains("gpu_device_lost"));
    }

    // Recovery resets GpuDeviceLost so a subsequent identical loss is delivered, while
    // GpuUncapturedError stays deduplicated.
    reset_code(DiagnosticCode::GpuDeviceLost);
    emit(
        DiagnosticSubsystem::Gpu,
        DiagnosticSeverity::Error,
        DiagnosticCode::GpuUncapturedError,
        None,
        "uncaptured-keep-dedup",
    );
    emit(DiagnosticSubsystem::Gpu, DiagnosticSeverity::Error, DiagnosticCode::GpuDeviceLost, None, msg);
    let list = lock_unpoisoned(&seen);
    assert_eq!(list.len(), 1 + MAX_DISTINCT_PER_CODE + 2);
    assert_eq!(list.last().expect("post-recovery device loss").code(), DiagnosticCode::GpuDeviceLost);
    assert_eq!(list.last().expect("post-recovery device loss").message(), msg);
}

#[test]
fn reset_code_for_window_unmutes_recovered_window_without_clearing_sibling_dedup() {
    let _lock = lock_unpoisoned(&GLOBAL_HOOK_LOCK);
    let (seen, _guard) = collect_current_thread();

    emit(
        DiagnosticSubsystem::Surface,
        DiagnosticSeverity::Error,
        DiagnosticCode::SurfaceConfigureFailed,
        Some("sibling"),
        "sibling-err",
    );
    for i in 1..MAX_DISTINCT_PER_CODE {
        emit(
            DiagnosticSubsystem::Surface,
            DiagnosticSeverity::Error,
            DiagnosticCode::SurfaceConfigureFailed,
            Some("main"),
            format!("resize-{i}"),
        );
    }
    // Overflow triggers DiagnosticsMuted.
    emit(
        DiagnosticSubsystem::Surface,
        DiagnosticSeverity::Error,
        DiagnosticCode::SurfaceConfigureFailed,
        Some("main"),
        "resize-overflow",
    );
    assert_eq!(
        lock_unpoisoned(&seen).last().expect("muted").code(),
        DiagnosticCode::DiagnosticsMuted,
    );

    // Recovering "main" clears its entries and un-mutes the code, while "sibling" stays deduped.
    reset_code_for_window(DiagnosticCode::SurfaceConfigureFailed, Some("main"));
    let count_before = lock_unpoisoned(&seen).len();
    emit(
        DiagnosticSubsystem::Surface,
        DiagnosticSeverity::Error,
        DiagnosticCode::SurfaceConfigureFailed,
        Some("sibling"),
        "sibling-err",
    );
    assert_eq!(lock_unpoisoned(&seen).len(), count_before, "sibling duplicate must remain suppressed");

    emit(
        DiagnosticSubsystem::Surface,
        DiagnosticSeverity::Error,
        DiagnosticCode::SurfaceConfigureFailed,
        Some("main"),
        "resize-1",
    );
    let list = lock_unpoisoned(&seen);
    assert_eq!(list.len(), count_before + 1);
    let last = list.last().expect("post-recovery surface configure failure");
    assert_eq!(last.subsystem(), DiagnosticSubsystem::Surface);
    assert_eq!(last.code(), DiagnosticCode::SurfaceConfigureFailed);
    assert_eq!(last.window(), Some("main"));
    assert_eq!(last.message(), "resize-1");
}

#[test]
fn listener_epoch_advances_on_new_taps_hooks_and_resets() {
    let _lock = lock_unpoisoned(&GLOBAL_HOOK_LOCK);
    let (_seen1, guard1) = collect_current_thread();
    let e1 = listener_epoch();
    assert_ne!(e1, 0, "active tap must yield non-zero listener epoch");

    let (_seen2, guard2) = collect_current_thread();
    let e2 = listener_epoch();
    assert!(e2 > e1, "installing a second tap must advance listener epoch ({e2} > {e1})");

    on_diagnostic(|_| {});
    let e3 = listener_epoch();
    assert!(e3 > e2, "installing a process hook must advance listener epoch ({e3} > {e2})");
    clear_diagnostic_hook();

    reset_code(DiagnosticCode::ShaderLayerInlineFallback);
    let e4 = listener_epoch();
    assert!(e4 > e3, "reset_code must advance listener epoch ({e4} > {e3})");

    drop(guard2);
    drop(guard1);
}

#[test]
fn runtime_stall_and_resume_are_discrete_and_reset_per_episode() {
    let _lock = lock_unpoisoned(&GLOBAL_HOOK_LOCK);
    let (seen, _guard) = collect_current_thread();

    for _ in 0..(MAX_DISTINCT_PER_CODE + 4) {
        emit(
            DiagnosticSubsystem::Runtime,
            DiagnosticSeverity::Error,
            DiagnosticCode::UiStalled,
            Some("main"),
            "stalled",
        );
        emit(
            DiagnosticSubsystem::Runtime,
            DiagnosticSeverity::Degraded,
            DiagnosticCode::UiResumed,
            Some("main"),
            "resumed",
        );
        reset_code_for_window(DiagnosticCode::UiStalled, Some("main"));
        reset_code_for_window(DiagnosticCode::UiResumed, Some("main"));
    }
    let list = lock_unpoisoned(&seen);
    assert_eq!(list.len(), 2 * (MAX_DISTINCT_PER_CODE + 4));
    assert!(list.iter().all(|d| d.code() != DiagnosticCode::DiagnosticsMuted));
}
