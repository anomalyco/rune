//! Windows Authenticode verification module root (implemented in Phase C3).

#![forbid(unsafe_code)]

use std::path::Path;

use crate::model::UpdateError;
use crate::trust::WindowsPublisherPolicy;

pub fn verify_file(_path: &Path, _policy: &WindowsPublisherPolicy) -> Result<(), UpdateError> {
    Err(UpdateError::unsupported(
        "Windows Authenticode verification is implemented in Phase C3",
    ))
}
