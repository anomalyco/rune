//! Compatibility shim re-exporting [`rune_shell::file_dialog`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::file_dialog::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::collections::VecDeque;
#[cfg(test)]
#[allow(unused_imports)]
use std::path::PathBuf;
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::{Arc, Mutex};
#[cfg(test)]
#[allow(unused_imports)]
use crate::Tx;
#[cfg(test)]
#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
#[allow(unused_imports)]
use portal::{
    show as native, show_choice as native_choice, show_files as native_files,
    show_folders as native_folders, show_outcome as portal_show_outcome, show_save as native_save,
    show_standalone_outcome as portal_show_standalone_outcome,
};
#[cfg(test)]
#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
#[allow(unused_imports)]
use macos::{
    show as native, show_choice as native_choice, show_files as native_files,
    show_folders as native_folders, show_outcome as macos_show_outcome, show_save as native_save,
    show_standalone_outcome as macos_show_standalone_outcome,
};
#[cfg(test)]
#[cfg(all(feature = "native-file-dialog", target_os = "windows"))]
#[allow(unused_imports)]
use windows::{
    show as native, show_choice as native_choice, show_files as native_files,
    show_folders as native_folders, show_outcome as windows_show_outcome, show_save as native_save,
};
#[cfg(test)]
#[path = "file_dialog/erased_tests.rs"]
mod erased_tests;
#[cfg(test)]
#[path = "file_dialog/handle_tests.rs"]
mod handle_tests;
#[cfg(test)]
#[path = "file_dialog/photos_tests.rs"]
mod photos_tests;
#[cfg(test)]
#[path = "file_dialog/tests.rs"]
mod tests;
#[cfg(test)]
#[path = "file_dialog/scripted_tests.rs"]
mod scripted_tests;
#[cfg(test)]
#[cfg(all(not(target_arch = "wasm32"), any(all(feature = "native-file-dialog", target_os = "linux"), all(feature = "desktop-shell", test))))]
#[doc(hidden)]
#[path = "file_dialog"]
pub mod portal_format {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::file_dialog::portal_format::*;
    #[allow(unused_imports)]
    use super::filter::{FilterPattern, parse_filter_pattern};
    #[allow(unused_imports)]
    use super::choice::usable_checkboxes;
    #[allow(unused_imports)]
    use super::FileDialogOptions;
    #[cfg(unix)]
    #[allow(unused_imports)]
    use super::{FileDialogError, SaveFileChoice};
    #[cfg(unix)]
    #[allow(unused_imports)]
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    #[cfg(unix)]
    #[allow(unused_imports)]
    use std::path::{Path, PathBuf};
    #[cfg(test)]
    #[path = "portal_format_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(not(target_arch = "wasm32"), any(all(feature = "native-file-dialog", target_os = "macos"), all(feature = "desktop-shell", test))))]
#[doc(hidden)]
#[path = "file_dialog"]
pub mod macos {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::file_dialog::macos::*;
    #[allow(unused_imports)]
    use std::path::PathBuf;
    #[allow(unused_imports)]
    use super::filter::extension_only_filter;
    #[allow(unused_imports)]
    use super::choice::usable_checkboxes;
    #[allow(unused_imports)]
    use super::{
        DialogAnswer, DialogOutcome, FileDialogCheckbox, FileDialogChoice, FileDialogKind,
        FileDialogOptions,
    };
    #[cfg(test)]
    #[path = "macos/tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
}
#[cfg(test)]
#[cfg(any(all(feature = "native-file-dialog", target_os = "windows"), all(feature = "desktop-shell", test, target_os = "windows")))]
#[doc(hidden)]
#[path = "file_dialog"]
pub mod windows {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::file_dialog::windows::*;
    #[allow(unused_imports)]
    use std::cell::Cell;
    #[cfg(feature = "native-file-dialog")]
    #[allow(unused_imports)]
    use std::ffi::c_void;
    #[allow(unused_imports)]
    use std::fmt::Write as _;
    #[allow(unused_imports)]
    use std::future::Future;
    #[allow(unused_imports)]
    use std::path::{Path, PathBuf};
    #[allow(unused_imports)]
    use std::pin::Pin;
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex};
    #[allow(unused_imports)]
    use std::task::{Context, Poll, Waker};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use std::ptr;
    #[allow(unused_imports)]
    use rune_core::com::{ComPtr, HResult, co_create};
    #[allow(unused_imports)]
    use rune_core::text::encode_wide_nul;
    #[allow(unused_imports)]
    use rune_win32::Win32::Foundation::{ERROR_CANCELLED, HWND, LPARAM};
    #[allow(unused_imports)]
    use rune_win32::Win32::System::Com::CLSCTX_INPROC_SERVER;
    #[allow(unused_imports)]
    use rune_win32::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    #[allow(unused_imports)]
    use rune_win32::Win32::UI::Shell::{
        FILEOPENDIALOGOPTIONS, FOS_ALLOWMULTISELECT, FOS_DONTADDTORECENT, FOS_FORCEFILESYSTEM,
        FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
    };
    #[allow(unused_imports)]
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        EnumThreadWindows, IsWindowVisible, PostMessageW, WM_CLOSE,
    };
    #[allow(unused_imports)]
    use rune_win32::core::BOOL;
    #[allow(unused_imports)]
    use crate::platform::win32::win_com::shell::{
        CLSID_FILE_OPEN_DIALOG, CLSID_FILE_SAVE_DIALOG, IFileDialog, IFileDialogCustomize,
        IFileOpenDialog, IFileSaveDialog, IShellItem, IShellItemArray, create_shell_item_from_path,
    };
    #[allow(unused_imports)]
    use crate::platform::win32::win_com::{CoTaskMemWide, ComGuard, take_out_ptr};
    #[allow(unused_imports)]
    use super::filter::{FilterPattern, parse_filter_pattern};
    #[allow(unused_imports)]
    use super::choice::usable_checkboxes;
    #[allow(unused_imports)]
    use super::{
        DialogAnswer, DialogOutcome, FileDialogChoice, FileDialogError, FileDialogKind,
        FileDialogOptions,
    };
    #[cfg(feature = "native-file-dialog")]
    #[allow(unused_imports)]
    use super::{
        FileDialogChoiceResult, FileDialogFilesResult, FileDialogResult, SaveFileDialogResult,
        default_checked_ids,
    };
    #[allow(unused_imports)]
    use super::SaveFileChoice;
    #[cfg(test)]
    #[path = "windows_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "file_dialog"]
pub mod presenter {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::file_dialog::presenter::*;
    #[allow(unused_imports)]
    use std::future::Future;
    #[allow(unused_imports)]
    use std::pin::Pin;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use std::task::{Context, Poll};
    #[allow(unused_imports)]
    use crate::runtime::Waker;
    #[allow(unused_imports)]
    use super::{DialogAnswer, DialogOutcome, FileDialogKind, FileDialogOptions};
    #[cfg(not(feature = "native-file-dialog"))]
    #[allow(unused_imports)]
    use super::FileDialogError;
    #[cfg(all(
    feature = "native-file-dialog",
    not(any(target_os = "linux", target_os = "macos", target_os = "windows"))
    ))]
    #[allow(unused_imports)]
    use super::{native, native_files, native_folders, native_save};
    #[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
    #[allow(unused_imports)]
    use super::{portal_show_outcome, portal_show_standalone_outcome};
    #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
    #[allow(unused_imports)]
    use super::{macos_show_outcome, macos_show_standalone_outcome};
    #[cfg(all(feature = "native-file-dialog", target_os = "windows"))]
    #[allow(unused_imports)]
    use super::windows_show_outcome;
    #[cfg(test)]
    #[path = "presenter_tests.rs"]
    mod tests;
}
