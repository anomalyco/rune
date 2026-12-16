//! Uncaptured GPU error tap and repeated device-loss diagnostic tests.

use std::sync::Arc;

#[test]
fn print_once_delivers_to_taps_installed_after_prior_errors_and_stderr_mute() {
    let _diag_lock = super::DIAGNOSTIC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tid = std::thread::current().id();
    let printed = std::sync::Mutex::new(super::Printed::default());

    // Emit error 0 before any tap is installed so stderr's per-device filter records it.
    super::print_once(&printed, "early-err-0".into());

    // A tap installed afterward must still receive "early-err-0" when it recurs.
    let seen_a = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink_a = Arc::clone(&seen_a);
    let _tap_a = crate::tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink_a.lock().unwrap().push(diag.clone());
        }
    });
    super::print_once(&printed, "early-err-0".into());
    {
        let list = seen_a.lock().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].code(), crate::DiagnosticCode::GpuUncapturedError);
        assert!(list[0].message().contains("early-err-0"));
    }

    // Exhaust the per-device stderr filter so `printed.silenced` becomes true.
    for i in 1..=super::PRINTED {
        super::print_once(&printed, format!("fill-stderr-{i}"));
    }
    assert!(printed.lock().unwrap().silenced, "stderr filter should be silenced after PRINTED distinct errors");

    // A fresh tap installed after stderr muting must still receive subsequent errors.
    let seen_b = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink_b = Arc::clone(&seen_b);
    let _tap_b = crate::tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink_b.lock().unwrap().push(diag.clone());
        }
    });
    super::print_once(&printed, "post-stderr-mute-err".into());
    let list_b = seen_b.lock().unwrap();
    assert_eq!(list_b.len(), 1);
    assert_eq!(list_b[0].code(), crate::DiagnosticCode::GpuUncapturedError);
    assert!(list_b[0].message().contains("post-stderr-mute-err"));
}

#[test]
fn report_device_lost_delivers_identical_repeats_and_resets_after_recovery() {
    let _diag_lock = super::DIAGNOSTIC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tid = std::thread::current().id();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _tap = crate::tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push(diag.clone());
        }
    });

    super::report_device_lost(false, rune_gpu::DeviceLostReason::Unknown, "DXGI_ERROR_DEVICE_REMOVED");
    super::report_device_lost(false, rune_gpu::DeviceLostReason::Unknown, "DXGI_ERROR_DEVICE_REMOVED");
    {
        let list = seen.lock().unwrap();
        assert_eq!(list.len(), 2, "two device losses with identical driver text must reach the hook twice");
        assert_eq!(list[0].code(), crate::DiagnosticCode::GpuDeviceLost);
        assert_eq!(list[1].code(), crate::DiagnosticCode::GpuDeviceLost);
        assert_eq!(list[0].message(), list[1].message());
    }

    for _ in 2..=rune_core::diagnostic::MAX_DISTINCT_PER_CODE {
        super::report_device_lost(false, rune_gpu::DeviceLostReason::Unknown, "DXGI_ERROR_DEVICE_REMOVED");
    }
    assert_eq!(
        seen.lock().unwrap().last().expect("mute notice").code(),
        crate::DiagnosticCode::DiagnosticsMuted,
    );

    rune_core::diagnostic::reset_code(crate::DiagnosticCode::GpuDeviceLost);
    super::report_device_lost(false, rune_gpu::DeviceLostReason::Unknown, "DXGI_ERROR_DEVICE_REMOVED");
    let list = seen.lock().unwrap();
    assert_eq!(list.len(), rune_core::diagnostic::MAX_DISTINCT_PER_CODE + 2);
    assert_eq!(list.last().expect("post-recovery loss").code(), crate::DiagnosticCode::GpuDeviceLost);
}
