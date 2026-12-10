use super::QuitReason;

/// `'aevt'` (`kCoreEventClass`).
pub(crate) const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
/// `'quit'` (`kAEQuitApplication`).
pub(crate) const QUIT_APPLICATION: u32 = u32::from_be_bytes(*b"quit");
/// `'why?'` (`kAEQuitReason` / `kEventParamReason`).
pub(crate) const QUIT_REASON_KEYWORD: u32 = u32::from_be_bytes(*b"why?");

/// `'logo'` (`kAELogOut`).
pub(crate) const LOG_OUT: u32 = u32::from_be_bytes(*b"logo");
/// `'rlgo'` (`kAEReallyLogOut`).
pub(crate) const REALLY_LOG_OUT: u32 = u32::from_be_bytes(*b"rlgo");
/// `'rrst'` (`kAEShowRestartDialog`).
pub(crate) const SHOW_RESTART_DIALOG: u32 = u32::from_be_bytes(*b"rrst");
/// `'rest'` (`kAERestart`).
pub(crate) const RESTART: u32 = u32::from_be_bytes(*b"rest");
/// `'rsdn'` (`kAEShowShutdownDialog`).
pub(crate) const SHOW_SHUTDOWN_DIALOG: u32 = u32::from_be_bytes(*b"rsdn");
/// `'shut'` (`kAEShutDown`).
pub(crate) const SHUT_DOWN: u32 = u32::from_be_bytes(*b"shut");

/// Classifies an optional `kAEQuitReason` (`'why?'`) four-character code captured from a
/// macOS `kCoreEventClass`/`kAEQuitApplication` Apple Event inside
/// `applicationShouldTerminate:`.
pub(crate) const fn classify_quit_reason(reason_code: Option<u32>) -> QuitReason {
    match reason_code {
        None => QuitReason::User,
        Some(
            LOG_OUT
            | REALLY_LOG_OUT
            | SHOW_RESTART_DIALOG
            | RESTART
            | SHOW_SHUTDOWN_DIALOG
            | SHUT_DOWN,
        ) => QuitReason::SessionEnd,
        Some(_) => QuitReason::Unknown,
    }
}
