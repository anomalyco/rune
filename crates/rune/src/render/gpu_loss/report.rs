//! What a lost or erroring device prints and reports: each distinct uncaptured error once and the
//! device-lost diagnostic.

use super::*;

/// The distinct messages `Gpu::made` has printed, bounded: an error inside the frame would
/// otherwise print on every frame.
pub(super) const PRINTED: usize = 16;

/// What `log_uncaptured` has printed: each distinct message once, up to `PRINTED`, then one
/// line saying the rest are silent.
#[derive(Default)]
pub(super) struct Printed {
    pub(super) seen: Vec<String>,
    pub(super) silenced: bool,
}

pub(super) fn format_device_lost_message(reason: rune_gpu::DeviceLostReason, message: &str) -> String {
    if message.trim().is_empty() {
        format!("the GPU device was lost ({reason:?})")
    } else {
        format!("the GPU device was lost ({reason:?}): {message}")
    }
}

pub(super) fn report_device_lost(intentional_drop: bool, reason: rune_gpu::DeviceLostReason, message: &str) {
    if intentional_drop {
        return;
    }
    let text = format_device_lost_message(reason, message);
    // `rune_core::diagnostic::emit` runs hooks inside `catch_unwind` so a panicking hook never
    // unwinds through wgpu's `set_device_lost_callback`.
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Error,
        rune_core::diagnostic::DiagnosticCode::GpuDeviceLost,
        None,
        &text,
    );
}

pub(super) fn print_once(printed: &Mutex<Printed>, message: String) {
    let stderr_line = {
        let mut printed = printed.lock().unwrap_or_else(|e| e.into_inner());
        if printed.silenced || printed.seen.contains(&message) {
            None
        } else if printed.seen.len() < PRINTED {
            let line = format!("a GPU error went uncaptured: {message}");
            printed.seen.push(message.clone());
            Some((line, true))
        } else {
            printed.silenced = true;
            let line = format!("{PRINTED} distinct GPU errors went uncaptured; further uncaptured GPU errors are not shown");
            Some((line, false))
        }
    };
    let mut diag = None;
    if let Some((line, is_error)) = stderr_line {
        eprintln!("rune: {line}");
        if is_error {
            diag = Some(line);
        }
    }
    if rune_core::diagnostic::has_listeners() {
        let diag = diag.unwrap_or_else(|| format!("a GPU error went uncaptured: {message}"));
        // `rune_core::diagnostic::emit` handles per-sink deduplication/muting independently of
        // stderr and runs hooks inside `catch_unwind` so a panicking hook never unwinds through
        // wgpu's `on_uncaptured_error` callback.
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Gpu,
            rune_core::diagnostic::DiagnosticSeverity::Error,
            rune_core::diagnostic::DiagnosticCode::GpuUncapturedError,
            None,
            &diag,
        );
    }
}

/// Prints each uncaptured error once, up to `PRINTED` distinct messages, then one line saying
/// further ones are not shown. A scoped error (a `push_error_scope`, as `window::configure`
/// uses) still goes to its scope first; this is the fallback for errors nothing else caught.
pub(super) fn install_uncaptured_terminal(
    device: &rune_gpu::Device,
    printed: Arc<Mutex<Printed>>,
    terminal: TerminalLatches,
    error_gen: Arc<AtomicU64>,
) {
    device.on_uncaptured_error(Arc::new(move |error: rune_gpu::Error| {
        error_gen.fetch_add(1, Ordering::Release);
        let message = error.to_string();
        // Only real DeviceLost/DeviceRemoved sets `callbacks.lost = true`. On an uncaptured
        // error, trip and detach only the attached `Terminal` latches so a sibling `Recover`
        // window sharing a healthy `Gpu` keeps drawing uninterrupted.
        let latches = {
            let mut list = terminal.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *list)
        };
        for latch in latches {
            let _ = latch.record_failure(
                crate::render::loss_latch::GpuFailureKind::UncapturedError,
                format!("uncaptured GPU error: {message}"),
            );
        }
        print_once(&printed, message);
    }));
}

pub(super) fn log_uncaptured(device: &rune_gpu::Device, printed: Arc<Mutex<Printed>>, error_gen: Arc<AtomicU64>) {
    device.on_uncaptured_error(Arc::new(move |error: rune_gpu::Error| {
        error_gen.fetch_add(1, Ordering::Release);
        print_once(&printed, error.to_string());
    }));
}

/// Serializes in-process tests that emit or reset diagnostics while asserting exact per-tap
/// deduplication/muting counts, preventing parallel threads from consuming sibling tap slots.
#[cfg(test)]
pub(crate) static DIAGNOSTIC_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
static INSTALL_UNCAPTURED_IN_TEST: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
pub(super) fn enable_uncaptured_logging_for_test() {
    INSTALL_UNCAPTURED_IN_TEST.store(true, Ordering::Release);
}

pub(super) fn should_log_uncaptured() -> bool {
    #[cfg(not(test))]
    { true }
    #[cfg(test)]
    { INSTALL_UNCAPTURED_IN_TEST.load(Ordering::Acquire) }
}
