/// Formats an error returned by `event_loop.run_app`, preferring a captured Wayland display
/// failure over winit's opaque `ExitFailure(code)`.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn format_run_error(error: winit::error::EventLoopError, display_error: Option<&str>) -> String {
    match (error, display_error) {
        (winit::error::EventLoopError::ExitFailure(_), Some(cause)) => {
            format!("run: the display connection failed: {cause}")
        }
        (error, _) => format!("run: {error}"),
    }
}

/// Resolves `try_run`'s result once `event_loop.run_app` returns: re-raises a panic caught at
/// the macOS callback boundary first, then surfaces a loop error or a startup window creation
/// error when no initial window could be created.
#[doc(hidden)] pub fn finish_run(
    result: Result<(), winit::error::EventLoopError>,
    display_error: Option<&str>,
    startup_error: Option<String>,
    panic: Option<crate::window::panic_trap::PanicPayload>,
) -> Result<(), String> {
    if let Some(panic) = panic {
        std::panic::resume_unwind(panic);
    }
    match (result, startup_error) {
        (Err(error), _) => Err(format_run_error(error, display_error)),
        (Ok(()), Some(error)) => Err(error),
        (Ok(()), None) => Ok(()),
    }
}

/// How `run_configured` finishes after `shutdown_prewarm()`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ExitAction {
    /// All warm-up workers exited cleanly (or a caught callback panic must unwind): drop
    /// windows and return from `run_configured` normally.
    Return,
    /// A warm-up worker stayed blocked inside a driver call past the shutdown bound: end the
    /// process without running window or libc exit destructors underneath it.
    EndProcess { code: i32, message: String },
}

/// Pure exit decision combining warm-up shutdown outcome, run result, and pixel-check status.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn exit_action(
    warm: crate::render::ShutdownOutcome,
    has_panic: bool,
    run_error: Option<&str>,
    pixel_check_failed: bool,
) -> ExitAction {
    if has_panic {
        return ExitAction::Return;
    }
    match warm {
        crate::render::ShutdownOutcome::Drained => ExitAction::Return,
        crate::render::ShutdownOutcome::TimedOut { remaining } => {
            let secs = crate::render::warm_machine::SHUTDOWN_TIMEOUT.as_secs();
            let note = format!(
                "rune: {remaining} GPU warm-up thread(s) did not finish within {secs} s before exit; ending process without destructors"
            );
            match run_error {
                Some(error) => ExitAction::EndProcess {
                    code: 1,
                    message: format!("rune: {error}\n{note}"),
                },
                None => ExitAction::EndProcess {
                    code: if pixel_check_failed { 3 } else { 0 },
                    message: note,
                },
            }
        }
    }
}
