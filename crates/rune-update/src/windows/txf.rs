//! KTM / TxF transacted Windows bundle publish and retirement wrappers.

#![forbid(unsafe_code)]

use std::io;
use std::path::Path;

use crate::tx::windows::unlink_node;
pub use crate::tx::windows::{
    FAULT_WIN_TXF_PHASE_FAIL, FAULT_WIN_TXF_UNSUPPORTED, SwapMode as Mode, Transaction,
    tx_not_supported,
};

/// KTM phase at which a transacted publish or retirement failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransactedPhase {
    Begin,
    MoveOldAside,
    PlaceNew,
    Commit,
}

/// Outcome of a KTM-transacted publish or retirement attempt.
pub enum TransactedError {
    /// Volume or policy does not support TxF (`tx_not_supported`); caller should fall back to
    /// [`super::plain`].
    Unsupported(io::Error),
    /// Real I/O / sharing / permission failure tagged with the exact KTM phase so callers only
    /// fall back to `Mode::InPlace` when `MoveOldAside` failed with `root` unchanged.
    Failed {
        phase: TransactedPhase,
        err: io::Error,
    },
}

#[cfg(any(test, feature = "test-hooks"))]
fn fault_txf_phase(want_phase: &str) -> Option<io::Error> {
    let site = crate::fault::FaultSite::Custom(FAULT_WIN_TXF_PHASE_FAIL.to_owned());
    let plan = crate::fault::current_plan()?;
    match plan.action_for(&site)? {
        crate::fault::FaultAction::Fail(phase) if phase.eq_ignore_ascii_case(want_phase) => {
            let _ = crate::fault::check_site(&site);
            Some(io::Error::from_raw_os_error(
                windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32,
            ))
        }
        _ => None,
    }
}

#[cfg(not(any(test, feature = "test-hooks")))]
fn fault_txf_phase(_want_phase: &str) -> Option<io::Error> {
    None
}

/// Attempts an atomic KTM-transacted two-directory swap (`root -> previous`, `stage -> root`).
pub fn publish_transacted(
    root: &Path,
    stage: &Path,
    previous: &Path,
) -> Result<Mode, TransactedError> {
    let tx = match Transaction::begin() {
        Ok(tx) => tx,
        Err(e) if tx_not_supported(&e) => return Err(TransactedError::Unsupported(e)),
        Err(err) => {
            return Err(TransactedError::Failed {
                phase: TransactedPhase::Begin,
                err,
            });
        }
    };
    if let Err(e) = tx.rename(root, previous) {
        drop(tx);
        if tx_not_supported(&e) && root.exists() && stage.exists() {
            return Err(TransactedError::Unsupported(e));
        }
        return Err(TransactedError::Failed {
            phase: TransactedPhase::MoveOldAside,
            err: e,
        });
    }
    if let Some(err) = fault_txf_phase("place") {
        drop(tx);
        return Err(TransactedError::Failed {
            phase: TransactedPhase::PlaceNew,
            err,
        });
    }
    if let Err(err) = tx.rename(stage, root) {
        drop(tx);
        return Err(TransactedError::Failed {
            phase: TransactedPhase::PlaceNew,
            err,
        });
    }
    if let Some(err) = fault_txf_phase("commit") {
        drop(tx);
        return Err(TransactedError::Failed {
            phase: TransactedPhase::Commit,
            err,
        });
    }
    tx.commit()
        .map(|()| Mode::Transacted)
        .map_err(|err| TransactedError::Failed {
            phase: TransactedPhase::Commit,
            err,
        })
}

/// Attempts a KTM-transacted handle-bound retirement of `old`.
pub fn retire_transacted(old: &Path, guard_exe: Option<&str>) -> Result<Mode, TransactedError> {
    let tx = match Transaction::begin() {
        Ok(tx) => tx,
        Err(e) if tx_not_supported(&e) => return Err(TransactedError::Unsupported(e)),
        Err(err) => {
            return Err(TransactedError::Failed {
                phase: TransactedPhase::Begin,
                err,
            });
        }
    };
    if let Err(e) = unlink_node(Some(&tx), old, guard_exe) {
        drop(tx);
        if tx_not_supported(&e) && old.exists() {
            return Err(TransactedError::Unsupported(e));
        }
        return Err(TransactedError::Failed {
            phase: TransactedPhase::MoveOldAside,
            err: e,
        });
    }
    tx.commit()
        .map(|()| Mode::Transacted)
        .map_err(|err| TransactedError::Failed {
            phase: TransactedPhase::Commit,
            err,
        })
}