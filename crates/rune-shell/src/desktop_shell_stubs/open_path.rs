use std::ffi::OsStr;
use std::path::Path;
pub use rune_el::open_path::{
    OpenPathError, OpenWithRequest, PathAction, PathRequest, TrashError, TrashFailure, TrashRequest,
};


#[inline(always)]
pub fn open_path(_path: impl AsRef<Path>) -> Result<(), OpenPathError> {
    Err(OpenPathError::Unsupported)
}

#[inline(always)]
pub fn reveal_path(_path: impl AsRef<Path>) -> Result<(), OpenPathError> {
    Err(OpenPathError::Unsupported)
}

#[inline(always)]
pub fn quick_look_path(path: impl AsRef<Path>) -> Result<(), OpenPathError> {
    let _ = rune_el::open_path::check_quick_look_path(path.as_ref())?;
    Err(OpenPathError::Unsupported)
}

#[inline(always)]
pub fn open_paths_with(
    _application: impl AsRef<OsStr>,
    _paths: impl IntoIterator<Item = impl AsRef<Path>>,
) -> Result<(), OpenPathError> {
    Err(OpenPathError::Unsupported)
}

#[inline(always)]
pub fn trash_paths(
    _paths: impl IntoIterator<Item = impl AsRef<Path>>,
) -> Result<(), TrashError> {
    Err(TrashError::Unsupported)
}
