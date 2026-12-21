// Split `platform::win32_drop_target` facade module mounted by `tests` harness.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::platform::win32_drop_target::*;
#[cfg(target_os = "windows")]
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod imp {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_drop_target::imp::*;
    #[allow(unused_imports)]
    use std::cell::{Cell, RefCell};
    #[allow(unused_imports)]
    use std::collections::hash_map::Entry;
    #[allow(unused_imports)]
    use std::ffi::c_void;
    #[allow(unused_imports)]
    use std::path::PathBuf;
    #[allow(unused_imports)]
    use std::ptr;
    #[allow(unused_imports)]
    use std::sync::atomic::AtomicU32;
    #[allow(unused_imports)]
    use rune_core::com::ole::IDataObject;
    #[allow(unused_imports)]
    use rune_core::com::{
        ComInterface, ComPtr, ComServer, Guid, HResult, base_from_slot, co_create,
        iunknown_vtbl_for_slot,
    };
    #[allow(unused_imports)]
    use rune_core::fx::FxHashMap;
    #[allow(unused_imports)]
    use rune_core::machine::Attempt;
    #[allow(unused_imports)]
    use rune_win32::Win32::Foundation::{HWND, POINT, POINTL};
    #[allow(unused_imports)]
    use rune_win32::Win32::System::Com::CLSCTX_INPROC_SERVER;
    #[allow(unused_imports)]
    use rune_win32::Win32::System::Ole::{
        DROPEFFECT, DROPEFFECT_NONE, OleInitialize, OleUninitialize, RegisterDragDrop, RevokeDragDrop,
    };
    #[allow(unused_imports)]
    use rune_win32::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    #[allow(unused_imports)]
    use winit::platform::windows::WindowExtWindows;
    #[allow(unused_imports)]
    use rune_transfer::drag_out::{DragOperation, DragOperations};
    #[allow(unused_imports)]
    use crate::el::{DropDescription, DropFeedback};
    #[allow(unused_imports)]
    use crate::platform::win32::win_com::shell::{
        CLSID_DRAG_DROP_HELPER, IDropTarget, IDropTargetHelper, IDropTargetVtbl,
    };
    #[allow(unused_imports)]
    use crate::window::FileStep;
    #[allow(unused_imports)]
    use super::ole::{MK_ALT, build_drop_description, drop_description_format, write_wide_fixed};
    #[allow(unused_imports)]
    use super::ole::{
        OleApartment, guard_com, hdrop_paths, mods_from_key_state, operation_from_effect,
        operations_from_effect, read_allowed, resolve_effect, write_drop_description, write_effect,
    };
    #[allow(unused_imports)]
    use super::session::{DescriptionPost, EndedSession, EnterInput, HelperEnterPost, SessionMachine};
    #[path = "win32/drop_target_tests.rs"]
    mod tests;
}
#[cfg(target_os = "windows")]
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod promise {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_drop_target::promise::*;
    #[allow(unused_imports)]
    use std::io::{self, Write};
    #[allow(unused_imports)]
    use std::path::{Path, PathBuf};
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use rune_core::com::ole::{IDataObject, IStream};
    #[allow(unused_imports)]
    use rune_core::com::{ComPtr, HResult};
    #[allow(unused_imports)]
    use rune_win32::Win32::Foundation::{DV_E_FORMATETC, DV_E_LINDEX};
    #[allow(unused_imports)]
    use rune_win32::Win32::System::Com::{
        DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL, TYMED_ISTREAM,
    };
    #[allow(unused_imports)]
    use rune_win32::Win32::UI::Shell::{FD_ATTRIBUTES, FD_FILESIZE, FILEDESCRIPTORW};
    #[allow(unused_imports)]
    use crate::platform::win32::win_com::OleMediumGuard as MediumGuard;
    #[allow(unused_imports)]
    use crate::platform::win32::win_com::shell::{data_get_data, data_query_get_data, stream_read};
    #[allow(unused_imports)]
    use rune_win32::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
    #[allow(unused_imports)]
    use rune_win32::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    #[allow(unused_imports)]
    use rune_transfer::drag_out::promise::{
        sanitize_promise_name, sweep_stale_staging_dirs_in, unique_sanitized_names,
    };
    #[allow(unused_imports)]
    use rune_transfer::drag_out::windows_promise::{
        file_contents_format, file_descriptor_format, rune_promise_marker_format,
    };
    #[path = "win32/drop_target/promise_tests.rs"]
    mod tests;
}
#[cfg(target_os = "windows")]
#[doc(hidden)]
#[path = "../../src/platform"]
pub mod session {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_drop_target::session::*;
    #[allow(unused_imports)]
    use rune_core::machine::{Attempt, Seq};
    #[allow(unused_imports)]
    use rune_transfer::drag_out::{DragOperation, DragOperations};
    #[allow(unused_imports)]
    use crate::el::{DropDescription, DropFeedback};
    #[path = "win32/drop_target/session_tests.rs"]
    mod tests;
}
