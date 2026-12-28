//! Retry loop for publishing a staged Windows update bundle across transient sharing violations,
//! with per-operation KTM TxF latching and automatic `Mode::InPlace` fallback.

#![forbid(unsafe_code)]

use std::path::Path;
use std::time::Duration;

use crate::handoff::windows::PublishFailure;
use crate::tx::windows::{PublishError, is_dir_hold_error};

use super::plain;
use super::receipt::ApplyLog;
use super::supervisor::{QUICK_TRIES, RENAME_TRIES};
use super::txf::Mode;

#[cfg(any(test, feature = "test-hooks"))]
use super::supervisor::FAULT_WIN_PUBLISH_SHARING_VIOLATION;

/// Retries `publish` up to [`RENAME_TRIES`] (128) times across transient `ERROR_SHARING_VIOLATION`
/// / scanner holds: 127 inter-attempt sleeps (`50 × 10 ms + 77 × 250 ms`).
pub fn publish_with_retry(
    root: &Path,
    staged: &Path,
    old: &Path,
    log: &ApplyLog,
) -> Result<Mode, (std::io::Error, PublishFailure)> {
    publish_with_retry_for(root, staged, old, None, None, log).map_err(|(e, s)| (e.io, s))
}

/// Retries publish with per-operation KTM TxF latching on `tx_not_supported` and automatic
/// `Mode::InPlace` fallback at `attempt == QUICK_TRIES` when `MoveOldAside` is blocked by a
/// directory-hold Win32 error while `root` remains intact (`PublishFailure::Unchanged`).
pub fn publish_with_retry_for(
    root: &Path,
    staged: &Path,
    old: &Path,
    exe_name: Option<&str>,
    companion_dll: Option<&str>,
    log: &ApplyLog,
) -> Result<Mode, (PublishError, PublishFailure)> {
    publish_with_retry_for_inner(root, staged, old, exe_name, companion_dll, log, &mut || {
        Ok(())
    })
}

pub(crate) fn publish_with_retry_for_inner(
    root: &Path,
    staged: &Path,
    old: &Path,
    exe_name: Option<&str>,
    companion_dll: Option<&str>,
    log: &ApplyLog,
    on_inplace: &mut dyn FnMut() -> std::io::Result<()>,
) -> Result<Mode, (PublishError, PublishFailure)> {
    let mut try_txf = true;
    let mut use_inplace = false;
    let mut last: Option<(PublishError, PublishFailure)> = None;

    for attempt in 0..RENAME_TRIES {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some((err, fast_sleep)) = fault_sharing_violation(attempt) {
            if attempt.is_multiple_of(10) {
                log.line(&format!("swap refused at try {}: {err}", attempt + 1));
            }
            last = Some((PublishError::new("move", root, err), PublishFailure::Unchanged));
            if attempt + 1 < RENAME_TRIES {
                if attempt == 0 {
                    log.flush_and_disable_buffering();
                }
                if fast_sleep {
                    std::thread::yield_now();
                } else {
                    let ms = if attempt < QUICK_TRIES { 10 } else { 250 };
                    std::thread::sleep(Duration::from_millis(ms));
                }
            }
            continue;
        }

        if attempt == QUICK_TRIES
            && let Some((ref prev_err, prev_status)) = last
            && prev_status == PublishFailure::Unchanged
            && root.exists()
            && is_dir_hold_error(&prev_err.io)
        {
            if let Err(err) = on_inplace() {
                return Err((
                    PublishError::new("verify", staged, err),
                    PublishFailure::Unchanged,
                ));
            }
            use_inplace = true;
            log.line("whole-dir rename blocked after quick retries; switching to in-place fallback");
        }

        match plain::publish_ext(
            root,
            staged,
            old,
            exe_name,
            companion_dll,
            &mut try_txf,
            use_inplace,
        ) {
            Ok(mode) => {
                if attempt > 0 {
                    log.line(&format!("folders swapped at try {}", attempt + 1));
                }
                return Ok(mode);
            }
            Err((err, status)) => {
                if attempt.is_multiple_of(10) {
                    log.line(&format!("swap refused at try {}: {}", attempt + 1, err.io));
                }
                let stop_inplace = use_inplace
                    && !is_dir_hold_error(&err.io)
                    && err.io.kind() != std::io::ErrorKind::PermissionDenied;
                last = Some((err, status));
                if !root.exists() || !status.root_intact() || stop_inplace {
                    break;
                }
            }
        }
        if attempt + 1 < RENAME_TRIES {
            if attempt == 0 {
                log.flush_and_disable_buffering();
            }
            let ms = if attempt < QUICK_TRIES { 10 } else { 250 };
            std::thread::sleep(Duration::from_millis(ms));
        }
    }
    Err(last.unwrap_or_else(|| {
        (
            PublishError::new("move", root, std::io::Error::other("rename failed")),
            PublishFailure::Unchanged,
        )
    }))
}

#[cfg(any(test, feature = "test-hooks"))]
fn fault_sharing_violation(attempt: u32) -> Option<(std::io::Error, bool)> {
    let site = crate::fault::FaultSite::Custom(FAULT_WIN_PUBLISH_SHARING_VIOLATION.to_owned());
    let action = crate::fault::check_site(&site)
        .or_else(|| crate::fault::check_site(&crate::fault::FaultSite::SharingViolation))?;
    match action {
        crate::fault::FaultAction::Fail(_) => Some((
            std::io::Error::from_raw_os_error(
                rune_win32::Win32::Foundation::ERROR_SHARING_VIOLATION as i32,
            ),
            true,
        )),
        crate::fault::FaultAction::RetryThenSucceed { attempts } if attempt < attempts => Some((
            std::io::Error::from_raw_os_error(
                rune_win32::Win32::Foundation::ERROR_SHARING_VIOLATION as i32,
            ),
            attempts > 25,
        )),
        _ => None,
    }
}
