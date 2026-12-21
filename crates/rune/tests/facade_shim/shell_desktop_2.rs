// Split facade chunk 2 included by `shell_desktop.rs`.

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/system_material"]
pub mod system_material {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::system_material::*;
    #[allow(unused_imports)]
    use rune_motion::NodeId;
    #[cfg(all(test, any(feature = "desktop-shell", not(target_os = "macos"))))]
    #[allow(unsafe_code)]
    #[path = "cpu_tests.rs"]
    mod cpu_tests;
    #[cfg(all(test, any(feature = "desktop-shell", not(target_os = "macos"))))]
    #[allow(unsafe_code)]
    #[path = "params_tests.rs"]
    mod params_tests;
    #[cfg(all(test, any(feature = "desktop-shell", not(target_os = "macos"))))]
    #[path = "tests.rs"]
    mod tests;
    #[cfg(all(feature = "desktop-shell", any(test, all(target_os = "windows", feature = "windows-system-material"))))]
    #[doc(hidden)]
    #[path = "."]
    pub mod windows {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::system_material::windows::*;
        #[allow(unused_imports)]
        use super::{MAX_NATIVE_MATERIALS_CAP, MaterialDraw, MaterialParams, Mode, SystemMaterial};
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "windows/acrylic_tests.rs"]
        mod acrylic_tests;
        #[path = "windows/probe_tests.rs"]
        mod probe_tests;
        #[path = "windows/tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod policy {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::system_material::windows::policy::*;
            #[path = "windows/policy_tests.rs"]
            mod tests;
        }
    }
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/file_dialog"]
pub mod file_dialog {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::file_dialog::*;
    #[allow(unused_imports)]
    use std::collections::VecDeque;
    #[allow(unused_imports)]
    use std::path::PathBuf;
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex};
    #[allow(unused_imports)]
    use crate::Tx;
    #[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
    #[allow(unused_imports)]
    use portal::{
        show as native, show_choice as native_choice, show_files as native_files,
        show_folders as native_folders, show_outcome as portal_show_outcome, show_save as native_save,
        show_standalone_outcome as portal_show_standalone_outcome,
    };
    #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
    #[allow(unused_imports)]
    use macos::{
        show as native, show_choice as native_choice, show_files as native_files,
        show_folders as native_folders, show_outcome as macos_show_outcome, show_save as native_save,
        show_standalone_outcome as macos_show_standalone_outcome,
    };
    #[cfg(all(feature = "native-file-dialog", target_os = "windows"))]
    #[allow(unused_imports)]
    use windows::{
        show as native, show_choice as native_choice, show_files as native_files,
        show_folders as native_folders, show_outcome as windows_show_outcome, show_save as native_save,
    };
    #[path = "erased_tests.rs"]
    mod erased_tests;
    #[path = "handle_tests.rs"]
    mod handle_tests;
    #[path = "tests.rs"]
    mod tests;
    #[path = "scripted_tests.rs"]
    mod scripted_tests;
    #[cfg(all(not(target_arch = "wasm32"), any(all(feature = "native-file-dialog", target_os = "linux"), all(feature = "desktop-shell", test))))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "portal_format_tests.rs"]
        mod tests;
    }
    #[cfg(all(not(target_arch = "wasm32"), any(all(feature = "native-file-dialog", target_os = "macos"), all(feature = "desktop-shell", test))))]
    #[doc(hidden)]
    #[path = "."]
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
        #[allow(unsafe_code)]
        #[path = "macos/tests.rs"]
        mod tests;
    }
    #[cfg(any(all(feature = "native-file-dialog", target_os = "windows"), all(feature = "desktop-shell", test, target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[allow(unsafe_code)]
        #[path = "windows_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "presenter_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/open_url"]
pub mod open_url {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::open_url::*;
    #[path = "tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod incoming {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::open_url::incoming::*;
        #[allow(unused_imports)]
        use std::path::PathBuf;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use crate::app::{App, AppHandle};
        #[cfg(target_os = "macos")]
        #[allow(unused_imports)]
        use mac as platform;
        #[allow(unsafe_code)]
        #[path = "incoming_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod instance {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::open_url::instance::*;
        #[path = "instance/tests.rs"]
        mod tests;
        #[cfg(all(feature = "desktop-shell", test, target_os = "linux"))]
        #[path = "instance/handoff_tests.rs"]
        mod handoff_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod frame {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::open_url::instance::frame::*;
            #[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
            #[allow(unused_imports)]
            use std::ffi::OsString;
            #[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
            #[allow(unused_imports)]
            use std::path::{Path, PathBuf};
            #[path = "instance/frame_tests.rs"]
            mod tests;
        }
        #[cfg(all(feature = "desktop-shell", target_os = "windows"))]
        #[doc(hidden)]
        #[path = "."]
        pub mod windows {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::open_url::instance::windows::*;
            #[allow(unused_imports)]
            use std::sync::{Arc, Mutex, OnceLock};
            #[allow(unused_imports)]
            use std::time::{Duration, Instant};
            #[allow(unused_imports)]
            use rune_win32::Win32::Foundation::{
                CloseHandle, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY,
                ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT,
            };
            #[allow(unused_imports)]
            use rune_win32::Win32::Storage::FileSystem::{
                CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
            };
            #[allow(unused_imports)]
            use rune_win32::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
            #[allow(unused_imports)]
            use rune_win32::Win32::System::Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
            };
            #[allow(unused_imports)]
            use rune_win32::Win32::System::RemoteDesktop::ProcessIdToSessionId;
            #[allow(unused_imports)]
            use rune_win32::Win32::System::Threading::{
                CreateEventW, GetCurrentProcessId, INFINITE, OpenEventW, OpenProcess, PROCESS_SYNCHRONIZE, SetEvent, WaitForMultipleObjects,
                WaitForSingleObject,
            };
            #[allow(unused_imports)]
            use rune_win32::Win32::UI::WindowsAndMessaging::{
                AllowSetForegroundWindow, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongW, GetWindowThreadProcessId, IsIconic,
                IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindow, WS_EX_TOOLWINDOW,
            };
            #[allow(unused_imports)]
            use crate::machine::{Effects, Seq};
            #[allow(unused_imports)]
            use super::handoff::{ACCEPTED, ANSWER_WITHIN, DecodedMessage, HANDED_WAIT, MAX_MESSAGE, QUITTING, REACH_FOR, relaunched};
            #[allow(unused_imports)]
            use super::handoff::{MAGIC, MAGIC_V3};
            #[path = "instance/windows_tests.rs"]
            mod tests;
        }
        #[cfg(all(feature = "desktop-shell", any(target_os = "linux", target_os = "macos")))]
        #[doc(hidden)]
        #[path = "."]
        pub mod linux {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::open_url::instance::linux::*;
            #[allow(unused_imports)]
            use std::io::{ErrorKind, Read, Write};
            #[allow(unused_imports)]
            use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
            #[allow(unused_imports)]
            use std::os::unix::net::{UnixListener, UnixStream};
            #[allow(unused_imports)]
            use std::path::{Path, PathBuf};
            #[allow(unused_imports)]
            use std::sync::atomic::{AtomicBool, Ordering};
            #[allow(unused_imports)]
            use std::sync::{Mutex, OnceLock};
            #[allow(unused_imports)]
            use std::time::Duration;
            #[allow(unused_imports)]
            use super::handoff::{
                ACCEPTED, ANSWER_WITHIN, DecodedMessage, HANDED_WAIT, HEAD_LEN, MAGIC_LEN, MAGIC_V2, MAGIC_V3, MAX_MESSAGE,
                QUITTING, REACH_FOR, decode_v2, decode_v3, message, relaunched,
            };
            #[cfg(all(test, target_os = "macos"))]
            #[allow(unsafe_code)]
            #[path = "instance/linux_tests.rs"]
            mod tests;
        }
        #[cfg(all(feature = "desktop-shell", target_os = "linux", feature = "dbus"))]
        #[doc(hidden)]
        #[path = "."]
        pub mod dbus {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::open_url::instance::dbus::*;
            #[allow(unused_imports)]
            use std::sync::atomic::{AtomicBool, Ordering};
            #[allow(unused_imports)]
            use std::sync::{Arc, Mutex, mpsc};
            #[allow(unused_imports)]
            use std::time::Duration;
            #[allow(unused_imports)]
            use rune_dbus::{
                CallContext, Connection, DbusDecode, Decoder, EncodedBody, Interface, MethodError, PollSource,
                Value, VarDict, Wakeup, fdo, poll_until,
            };
            #[allow(unused_imports)]
            use super::handoff::{Launch, deliver, keep_token, loop_started};
            #[path = "instance/dbus_tests.rs"]
            mod tests;
        }
        #[cfg(target_os = "linux")]
        #[doc(hidden)]
        #[path = "."]
        pub mod file_uri {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_shell::open_url::instance::file_uri::*;
            #[allow(unused_imports)]
            use std::path::PathBuf;
            #[path = "instance/file_uri_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod scheme {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::open_url::scheme::*;
        #[cfg(all(feature = "desktop-shell", test))]
        #[allow(unused_imports)]
        use std::future::Future;
        #[cfg(all(feature = "desktop-shell", test))]
        #[allow(unused_imports)]
        use std::pin::Pin;
        #[cfg(all(feature = "desktop-shell", test))]
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[cfg(all(feature = "desktop-shell", test))]
        #[allow(unused_imports)]
        use std::task::{Context, Poll, Waker};
        #[cfg(all(feature = "desktop-shell", test))]
        #[path = "scheme/tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod wayland {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::open_url::wayland::*;
        #[path = "wayland_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/native_menu"]
pub mod native_menu {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_menu::*;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use crate::App;
    #[cfg(all(feature = "desktop-shell", test))]
    #[allow(unused_imports)]
    use crate::AppHandle;
    #[cfg(not(feature = "desktop-shell"))]
    #[allow(unused_imports)]
    use crate::app::Shared;
    #[cfg(any(feature = "devtools", test))]
    #[allow(unused_imports)]
    use crate::Shortcut;
    #[allow(unused_imports)]
    use crate::Tx;
    #[cfg(not(feature = "desktop-shell"))]
    #[allow(unused_imports)]
    use stubs::guard;
    #[allow(unused_imports)]
    use hub::{HubCore, MenusHubExt, Presence, enqueue_core, validate};
    #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
    #[allow(unused_imports)]
    use guard::{bar_state, ensure_default_menu};
    #[path = "erased_tests.rs"]
    mod erased_tests;
    #[path = "fallback_tests.rs"]
    mod fallback_tests;
    #[cfg(all(feature = "desktop-shell", test))]
    #[path = "key_equivalent_tests.rs"]
    mod key_equivalent_tests;
    #[cfg(all(feature = "desktop-shell", test))]
    #[allow(unsafe_code)]
    #[path = "tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod about_panel {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::native_menu::about_panel::*;
        #[allow(unsafe_code)]
        #[path = "about_panel_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod edit_actions {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::native_menu::edit_actions::*;
        #[allow(unused_imports)]
        use super::MenuItem;
        #[allow(unused_imports)]
        use crate::{TextSubstitutions, Tx};
        #[path = "edit_actions_tests.rs"]
        mod tests;
    }
    #[cfg(all(feature = "desktop-shell", any(test, target_os = "ios")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod ios {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::native_menu::ios::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex};
        #[allow(unused_imports)]
        use super::{Description, EntryKind, Location};
        #[cfg(target_os = "ios")]
        #[allow(unused_imports)]
        use super::MenuError;
        #[allow(unused_imports)]
        use crate::{PhysicalKeyCode, Shortcut};
        #[path = "ios_tests.rs"]
        mod tests;
    }
    #[cfg(all(feature = "desktop-shell", any(test, all(target_os = "linux", feature = "dbus"))))]
    #[doc(hidden)]
    #[path = "."]
    pub mod linux {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::native_menu::linux::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use super::plan::{AcceleratorEntry, chars_match_ci, group_named_menus, order_entries};
        #[allow(unused_imports)]
        use super::{Description, EntryKind};
        #[allow(unused_imports)]
        use crate::Shortcut;
        #[path = "linux_tests.rs"]
        mod tests;
    }
    #[cfg(all(feature = "desktop-shell", any(test, target_os = "windows")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win32 {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::native_menu::win32::*;
        #[allow(unused_imports)]
        use super::plan::{chars_match_ci, group_named_menus, order_entries};
        #[allow(unused_imports)]
        use super::{Description, EntryKind};
        #[allow(unused_imports)]
        use crate::Shortcut;
        #[allow(unsafe_code)]
        #[path = "win32_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/shortcuts"]
pub mod shortcuts {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::shortcuts::*;
    #[allow(unused_imports)]
    use service::{Hub, ShortcutHandler, ShortcutsCoreExt};
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[path = "tests.rs"]
    mod tests;
    #[path = "."]
    mod double_tap_tests_wrap {
        #[allow(unused_imports)]
        use rune_el::shortcuts::double_tap::*;
        #[allow(unused_imports)]
        use rune_el::shortcuts::double_tap::Effect;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::{ShortcutError, ShortcutId, ShortcutModifier, ShortcutPhase, DoublePress, KeyPlatform, KeySide, Modifier, PhysicalKeyCode, DEFAULT_DOUBLE_PRESS_INTERVAL};
        #[allow(unused_imports)]
        use std::rc::Rc;
        mod double_tap_tests;
    }
    #[path = "."]
    mod hold_tests_wrap {
        #[allow(unused_imports)]
        use rune_el::shortcuts::hold::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        mod hold_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod service {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::shortcuts::service::*;
        #[allow(unused_imports)]
        use super::{NativeBackend, ShortcutError, Sink};
        #[allow(unused_imports)]
        use super::{Backend, Shortcut, ShortcutId, ShortcutPhase, Trigger};
        #[allow(unused_imports)]
        use crate::{Tx, app::Shared};
        #[allow(unused_imports)]
        use crate::app::shell_hooks::{ErasedShellCore, QueueStateUpdate, ShortcutsGuard, ShortcutsGuardHost, ShortcutsReceiving};
        #[allow(unused_imports)]
        use crate::runtime::Waker;
        #[allow(unused_imports)]
        use delivery::{Delivery, sink};
        #[allow(unused_imports)]
        use engine::Engine;
        #[allow(unused_imports)]
        use engine::NATIVE;
        #[allow(unused_imports)]
        use machine::{AttachEffect, AttachEvent, Attachment, Bindings, step_attachment};
        #[allow(unused_imports)]
        use machine::{BindEffect, BindEvent, step_bindings};
        #[allow(unused_imports)]
        use std::{collections::HashMap, rc::Rc, sync::{Arc, Mutex, PoisonError, Weak, atomic::{AtomicU64, Ordering}}};
        #[cfg(all(test, not(target_os = "linux")))]
        #[allow(unused_imports)]
        use std::sync::atomic::AtomicBool;
        #[allow(unused_imports)]
        use std::sync::atomic::AtomicU32;
        #[cfg(not(target_os = "linux"))]
        #[allow(unused_imports)]
        use std::cell::RefCell;
        #[cfg(any(test, not(target_os = "linux")))]
        #[allow(unused_imports)]
        use std::sync::mpsc;
        #[path = "service/lifecycle_tests.rs"]
        mod lifecycle_tests;
        #[path = "service/machine_tests.rs"]
        mod machine_tests;
        #[path = "service/routing_tests.rs"]
        mod routing_tests;
        #[path = "service/host_handler_tests.rs"]
        mod host_handler_tests;
        #[path = "service/generation_tests.rs"]
        mod generation_tests;
        #[path = "service/closed_wake_tests.rs"]
        mod closed_wake_tests;
        #[cfg(all(test, target_os = "linux"))]
        #[path = "service/teardown_tests.rs"]
        mod teardown_tests;
        #[path = "service/tests.rs"]
        mod tests;
    }
    #[cfg(all(feature = "desktop-shell", any(all(target_os = "linux", feature = "dbus"), test)))]
    #[doc(hidden)]
    #[path = "."]
    pub mod wayland_session {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::shortcuts::wayland_session::*;
        #[allow(unused_imports)]
        use super::{ShortcutError, ShortcutId};
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        use std::{collections::{HashSet, VecDeque}, mem};
        #[path = "wayland_session_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/credentials"]
pub mod credentials {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::credentials::*;
    #[allow(unused_imports)]
    use std::collections::BTreeMap;
    #[allow(unused_imports)]
    use std::fmt;
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex, OnceLock};
    #[allow(unused_imports)]
    use rune_core::zeroize::Zeroizing;
    #[cfg(target_os = "android")]
    #[allow(unused_imports)]
    use android as system;
    #[cfg(target_vendor = "apple")]
    #[allow(unused_imports)]
    use apple as system;
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[allow(unused_imports)]
    use secret_service as system;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use windows as system;
    #[path = "account_tests.rs"]
    mod account_tests;
    #[path = "android_tests.rs"]
    mod android_tests;
    #[path = "delete_tests.rs"]
    mod delete_tests;
    #[path = "legacy_keyring_tests.rs"]
    mod legacy_keyring_tests;
    #[allow(unsafe_code)]
    #[path = "tests.rs"]
    mod tests;
}
