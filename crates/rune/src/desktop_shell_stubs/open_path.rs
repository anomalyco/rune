//! Lean compile-time stub for `crate::open_path` when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenPathError {
    Empty,
    Invalid,
    Unsupported,
    Failed(String),
}

impl std::fmt::Display for OpenPathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("empty path"),
            Self::Invalid => f.write_str("not a valid path"),
            Self::Unsupported => f.write_str("opening local paths is not supported on this platform"),
            Self::Failed(why) => write!(f, "couldn't open the path: {why}"),
        }
    }
}

impl std::error::Error for OpenPathError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathAction {
    Open,
    Reveal,
}

impl PathAction {
    #[inline(always)]
    pub(crate) fn verb(self) -> &'static str {
        match self {
            Self::Open => "open_path",
            Self::Reveal => "reveal_path",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathRequest {
    pub path: PathBuf,
    pub action: PathAction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenWithRequest {
    pub application: PathBuf,
    pub paths: Vec<PathBuf>,
}

impl crate::Tx {
    #[inline(always)]
    pub fn open_path(&mut self, _path: impl AsRef<Path>) -> Result<(), OpenPathError> {
        if crate::compose::offscreen_dialogs_suppressed() {
            Ok(())
        } else {
            Err(OpenPathError::Unsupported)
        }
    }

    #[inline(always)]
    pub fn reveal_path(&mut self, _path: impl AsRef<Path>) -> Result<(), OpenPathError> {
        if crate::compose::offscreen_dialogs_suppressed() {
            Ok(())
        } else {
            Err(OpenPathError::Unsupported)
        }
    }

    #[inline(always)]
    pub fn open_paths_with(
        &mut self,
        _application: impl AsRef<OsStr>,
        _paths: impl IntoIterator<Item = impl AsRef<Path>>,
    ) -> Result<(), OpenPathError> {
        if crate::compose::offscreen_dialogs_suppressed() {
            Ok(())
        } else {
            Err(OpenPathError::Unsupported)
        }
    }
}

#[inline(always)]
pub fn open_path(_path: impl AsRef<Path>) -> Result<(), OpenPathError> {
    Err(OpenPathError::Unsupported)
}

#[inline(always)]
pub fn reveal_path(_path: impl AsRef<Path>) -> Result<(), OpenPathError> {
    Err(OpenPathError::Unsupported)
}

#[inline(always)]
pub fn open_paths_with(
    _application: impl AsRef<OsStr>,
    _paths: impl IntoIterator<Item = impl AsRef<Path>>,
) -> Result<(), OpenPathError> {
    Err(OpenPathError::Unsupported)
}

impl crate::runtime::RuntimeCore {
    #[inline(always)]
    pub(crate) fn open_paths(&mut self, _requests: Vec<PathRequest>) {}

    #[inline(always)]
    pub(crate) fn open_paths_with(&mut self, _requests: Vec<OpenWithRequest>) {}
}
