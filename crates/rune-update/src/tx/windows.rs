//! Windows transactional bundle swap backend (implemented in Phase C3).

#![forbid(unsafe_code)]

use std::path::Path;

use crate::model::UpdateError;

use super::SwapHandle;

pub fn swap(_live_path: &Path, _staged_path: &Path) -> Result<SwapHandle, UpdateError> {
    Err(UpdateError::unsupported(
        "Windows BundleTx swap backend is wired in Phase C3",
    ))
}

pub fn commit(_handle: &SwapHandle) -> Result<(), UpdateError> {
    Err(UpdateError::unsupported(
        "Windows BundleTx commit backend is wired in Phase C3",
    ))
}

pub fn rollback(_handle: &SwapHandle) -> Result<(), UpdateError> {
    Err(UpdateError::unsupported(
        "Windows BundleTx rollback backend is wired in Phase C3",
    ))
}
