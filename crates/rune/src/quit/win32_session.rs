use super::QuitReason;

/// `WM_QUERYENDSESSION` (`0x0011`).
pub(crate) const WM_QUERYENDSESSION: u32 = 0x0011;
/// `WM_ENDSESSION` (`0x0016`).
pub(crate) const WM_ENDSESSION: u32 = 0x0016;
/// `ENDSESSION_CLOSEAPP` (`0x0000_0001`, Restart Manager).
#[cfg(test)]
pub(crate) const ENDSESSION_CLOSEAPP: isize = 0x0000_0001;
/// `ENDSESSION_CRITICAL` (`0x4000_0000`, forced shutdown).
#[cfg(test)]
pub(crate) const ENDSESSION_CRITICAL: isize = 0x4000_0000;
/// `ENDSESSION_LOGOFF` (`0x8000_0000`, user logoff).
#[cfg(test)]
pub(crate) const ENDSESSION_LOGOFF: isize = 0x8000_0000_u32 as isize;

/// Action the hidden `RuneSession` window takes for one Win32 message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionMessage {
    /// `WM_QUERYENDSESSION`: the session may end; run `App::on_quit` hooks and stay alive in
    /// case another app or the user cancels.
    Query(QuitReason),
    /// `WM_ENDSESSION` with `wParam != 0`: the session is ending now; run hooks and close.
    End(QuitReason),
    /// `WM_ENDSESSION` with `wParam == 0`: shutdown/logoff was cancelled; clear quit state.
    Cancel,
    /// Any other window message; forward to `DefWindowProcW`.
    Other,
}

/// Classifies a Win32 message received by the hidden `RuneSession` window.
pub(crate) const fn classify_message(message: u32, wparam: usize, _lparam: isize) -> SessionMessage {
    match message {
        WM_QUERYENDSESSION => SessionMessage::Query(QuitReason::SessionEnd),
        WM_ENDSESSION if wparam != 0 => SessionMessage::End(QuitReason::SessionEnd),
        WM_ENDSESSION => SessionMessage::Cancel,
        _ => SessionMessage::Other,
    }
}
