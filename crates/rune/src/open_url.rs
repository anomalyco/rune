//! Compatibility shim re-exporting [`rune_shell::open_url`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::open_url::*;
#[cfg(test)]
#[path = "open_url/tests.rs"]
mod tests;
#[cfg(test)]
#[doc(hidden)]
#[path = "open_url"]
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
    #[cfg(test)]
    #[path = "incoming_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "open_url"]
pub mod instance {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::open_url::instance::*;
    #[cfg(test)]
    #[path = "instance/tests.rs"]
    mod tests;
    #[cfg(test)]
    #[cfg(all(feature = "desktop-shell", test, target_os = "linux"))]
    #[path = "instance/handoff_tests.rs"]
    mod handoff_tests;
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "instance/frame_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "instance/windows_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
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
        #[cfg(test)]
        #[cfg(all(test, target_os = "macos"))]
        #[path = "instance/linux_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "instance/dbus_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(target_os = "linux")]
    #[doc(hidden)]
    #[path = "."]
    pub mod file_uri {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_shell::open_url::instance::file_uri::*;
        #[allow(unused_imports)]
        use std::path::PathBuf;
        #[cfg(test)]
        #[path = "instance/file_uri_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "open_url"]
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
    #[cfg(test)]
    #[cfg(all(feature = "desktop-shell", test))]
    #[path = "scheme/tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "open_url"]
pub mod wayland {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::open_url::wayland::*;
    #[cfg(test)]
    #[path = "wayland_tests.rs"]
    mod tests;
}
