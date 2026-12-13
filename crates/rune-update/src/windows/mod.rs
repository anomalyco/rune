//! Windows self-updater backend root (implemented in Phase C3).

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::config::UpdaterConfig;
use crate::platform::Platform;

pub fn platform(_exe: &Path, _config: &UpdaterConfig) -> Option<Arc<dyn Platform>> {
    None
}

pub fn run_if_asked(_data_dir: impl FnOnce() -> Option<PathBuf>) {}
