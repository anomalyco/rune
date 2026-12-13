//! KTM / TxF transacted Windows bundle publish and retirement wrappers.

#![forbid(unsafe_code)]

use std::io;
use std::path::Path;

use crate::tx::windows::unlink_node;
pub use crate::tx::windows::{
    FAULT_WIN_TXF_UNSUPPORTED, SwapMode as Mode, Transaction, tx_not_supported,
};

/// Outcome of a KTM-transacted publish or retirement attempt.
pub enum TransactedError {
    /// Volume or policy does not support TxF (`tx_not_supported`); caller should fall back to
    /// [`super::plain`].
    Unsupported(io::Error),
    /// Real I/O / sharing / permission failure; KTM rolled back cleanly so `root` is intact.
    Failed(io::Error),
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
        Err(e) => return Err(TransactedError::Failed(e)),
    };
    if let Err(e) = tx.rename(root, previous) {
        drop(tx);
        if tx_not_supported(&e) {
            return Err(TransactedError::Unsupported(e));
        }
        return Err(TransactedError::Failed(e));
    }
    if let Err(e) = tx.rename(stage, root) {
        drop(tx);
        if tx_not_supported(&e) {
            return Err(TransactedError::Unsupported(e));
        }
        return Err(TransactedError::Failed(e));
    }
    match tx.commit() {
        Ok(()) => Ok(Mode::Transacted),
        Err(e) if tx_not_supported(&e) => Err(TransactedError::Unsupported(e)),
        Err(e) => Err(TransactedError::Failed(e)),
    }
}

/// Attempts a KTM-transacted handle-bound retirement of `old`.
pub fn retire_transacted(old: &Path, guard_exe: Option<&str>) -> Result<Mode, TransactedError> {
    let tx = match Transaction::begin() {
        Ok(tx) => tx,
        Err(e) if tx_not_supported(&e) => return Err(TransactedError::Unsupported(e)),
        Err(e) => return Err(TransactedError::Failed(e)),
    };
    if let Err(e) = unlink_node(Some(&tx), old, guard_exe) {
        drop(tx);
        if tx_not_supported(&e) {
            return Err(TransactedError::Unsupported(e));
        }
        return Err(TransactedError::Failed(e));
    }
    match tx.commit() {
        Ok(()) => Ok(Mode::Transacted),
        Err(e) if tx_not_supported(&e) => Err(TransactedError::Unsupported(e)),
        Err(e) => Err(TransactedError::Failed(e)),
    }
}
