//! macOS transactional bundle swap backend (implemented in Phase C2).

#![forbid(unsafe_code)]

use std::path::Path;

use crate::model::UpdateError;

use super::SwapHandle;

pub fn swap(_live_path: &Path, _staged_path: &Path) -> Result<SwapHandle, UpdateError> {
    Err(UpdateError::unsupported(
        "macOS BundleTx swap backend is wired in Phase C2",
    ))
}

pub fn commit(_handle: &SwapHandle) -> Result<(), UpdateError> {
    Err(UpdateError::unsupported(
        "macOS BundleTx commit backend is wired in Phase C2",
    ))
}

pub fn rollback(_handle: &SwapHandle) -> Result<(), UpdateError> {
    Err(UpdateError::unsupported(
        "macOS BundleTx rollback backend is wired in Phase C2",
    ))
}
