use super::QuitReason;

/// `'aevt'` (`kCoreEventClass`).
#[doc(hidden)] pub const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
/// `'quit'` (`kAEQuitApplication`).
#[doc(hidden)] pub const QUIT_APPLICATION: u32 = u32::from_be_bytes(*b"quit");
/// `'why?'` (`kAEQuitReason` / `kEventParamReason`).
#[doc(hidden)] pub const QUIT_REASON_KEYWORD: u32 = u32::from_be_bytes(*b"why?");

/// `'logo'` (`kAELogOut`).
#[doc(hidden)] pub const LOG_OUT: u32 = u32::from_be_bytes(*b"logo");
/// `'rlgo'` (`kAEReallyLogOut`).
#[doc(hidden)] pub const REALLY_LOG_OUT: u32 = u32::from_be_bytes(*b"rlgo");
/// `'rrst'` (`kAEShowRestartDialog`).
#[doc(hidden)] pub const SHOW_RESTART_DIALOG: u32 = u32::from_be_bytes(*b"rrst");
/// `'rest'` (`kAERestart`).
#[doc(hidden)] pub const RESTART: u32 = u32::from_be_bytes(*b"rest");
/// `'rsdn'` (`kAEShowShutdownDialog`).
#[doc(hidden)] pub const SHOW_SHUTDOWN_DIALOG: u32 = u32::from_be_bytes(*b"rsdn");
/// `'shut'` (`kAEShutDown`).
#[doc(hidden)] pub const SHUT_DOWN: u32 = u32::from_be_bytes(*b"shut");

/// Classifies an optional `kAEQuitReason` (`'why?'`) four-character code captured from a
/// macOS `kCoreEventClass`/`kAEQuitApplication` Apple Event inside
/// `applicationShouldTerminate:`.
#[doc(hidden)] pub const fn classify_quit_reason(reason_code: Option<u32>) -> QuitReason {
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
