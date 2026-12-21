// Split `platform` facade chunk 4 included by `platform_desktop.rs`.

#[cfg(target_os = "windows")]
#[doc(hidden)]
#[path = "."]
pub mod win32 {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32::*;
    #[allow(unused_imports)]
    use rune_win32::Win32::Foundation::{HWND, POINT};
    #[allow(unused_imports)]
    use rune_win32::Win32::UI::WindowsAndMessaging::*;
    #[allow(unused_imports)]
    use winit::platform::windows::WindowExtWindows;
    #[allow(unsafe_code)]
    #[path = "win32/maximize_no_activate_tests.rs"]
    mod maximize_no_activate_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod aspect_ratio {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::aspect_ratio::*;
        #[path = "win32/aspect_ratio_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod backdrop {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::backdrop::*;
        #[allow(unused_imports)]
        use crate::WindowBackdrop;
        #[path = "win32/backdrop_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod clicks {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::clicks::*;
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[path = "win32/clicks_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod cloak {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::cloak::*;
        #[allow(unused_imports)]
        use std::cell::Cell;
        #[allow(unused_imports)]
        use std::time::Instant;
        #[allow(unused_imports)]
        use rune_win32::Win32::Graphics::Dwm::{
            DWMWA_CLOAK, DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmSetWindowAttribute,
        };
        #[path = "win32/cloak_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod compositor_clock {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::compositor_clock::*;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicU64, Ordering};
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex, OnceLock};
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
        #[allow(unused_imports)]
        use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
        #[allow(unused_imports)]
        use rune_win32::Win32::System::Threading::{
            CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForSingleObject,
        };
        #[allow(unused_imports)]
        use crate::runtime::Waker;
        #[path = "win32/compositor_clock_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod dark_mode {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::dark_mode::*;
        #[allow(unused_imports)]
        use std::sync::{Mutex, Once, OnceLock};
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, LPARAM};
        #[allow(unused_imports)]
        use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED};
        #[allow(unsafe_code)]
        #[path = "win32/dark_mode_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod dcomp_handover {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::dcomp_handover::*;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        #[allow(unused_imports)]
        use rune_gpu::win_com::{
            ComInterface, ComUnknown, DxWrapper, Guid, HResult, IDCompositionDevice, IDCompositionTarget,
            IDCompositionVisual,
        };
        #[path = "win32/dcomp_handover_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod dib {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::dib::*;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use super::layered;
        #[cfg(all(test, not(target_os = "windows")))]
        #[allow(unused_imports)]
        use crate::platform::win32_layered as layered;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::HWND;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use rune_win32::Win32::Graphics::Gdi::{
            BITMAPINFO, BITMAPINFOHEADER, BitBlt, CombineRgn, CreateCompatibleDC, CreateDIBSection,
            CreateRectRgn, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HBITMAP, HDC, HGDIOBJ,
            HRGN, RGN_ERROR, RGN_OR, RGBQUAD, ReleaseDC, SRCCOPY, SelectClipRgn, SelectObject, SetRectRgn,
        };
        #[allow(unsafe_code)]
        #[path = "win32/dib_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod direct_manipulation {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::direct_manipulation::*;
        #[allow(unused_imports)]
        use crate::GesturePhase;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "win32/direct_manipulation_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod dpi_drag {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::dpi_drag::*;
        #[allow(unused_imports)]
        use std::cell::RefCell;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
        #[allow(unused_imports)]
        use rune_win32::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT, UpdateWindow};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{
            IsWindow, KillTimer, SC_MOVE, SC_SIZE, SWP_NOACTIVATE, SWP_NOZORDER,
            SetTimer, SetWindowPos, WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_ERASEBKGND, WM_EXITSIZEMOVE,
            WM_NCCALCSIZE, WM_PAINT, WM_SYSCOMMAND, WM_TIMER, WVR_VALIDRECTS,
        };
        #[allow(unused_imports)]
        use winit::platform::windows::{Win32Next, Win32ResizeModalHook, WindowExtWindows};
        #[allow(unused_imports)]
        use super::nccalcsize::NcCalcSize;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[path = "win32/dpi_drag_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod drop_target {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::drop_target::*;
        #[cfg(target_os = "windows")]
        #[doc(hidden)]
        #[path = "."]
        pub mod imp {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::win32::drop_target::imp::*;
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
        #[path = "."]
        pub mod promise {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::win32::drop_target::promise::*;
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
        #[path = "."]
        pub mod session {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::win32::drop_target::session::*;
            #[allow(unused_imports)]
            use rune_core::machine::{Attempt, Seq};
            #[allow(unused_imports)]
            use rune_transfer::drag_out::{DragOperation, DragOperations};
            #[allow(unused_imports)]
            use crate::el::{DropDescription, DropFeedback};
            #[path = "win32/drop_target/session_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod frame {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::frame::*;
        #[allow(unused_imports)]
        use std::cell::{Cell, RefCell};
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
        #[allow(unused_imports)]
        use rune_win32::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, ScreenToClient};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::Shell::{ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA, SHAppBarMessage};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::*;
        #[allow(unused_imports)]
        use winit::platform::windows::{Win32ChromeHook, Win32Next, WindowExtWindows};
        #[allow(unused_imports)]
        use crate::runtime::{DragHit, DragHitKind, drag_hit_at};
        #[allow(unused_imports)]
        use crate::titlebar::{Caption, CaptionButton, CaptionState};
        #[allow(unused_imports)]
        use procedure::handle_message;
        #[allow(unsafe_code)]
        #[path = "win32/frame_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod input_pane {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::input_pane::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "win32/input_pane_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod layered {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::layered::*;
        #[allow(unused_imports)]
        use crate::{KeyPolicy, OverlayInput};
        #[path = "win32/layered_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod minmaxinfo {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::minmaxinfo::*;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::LPARAM;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::MINMAXINFO;
        #[allow(unsafe_code)]
        #[path = "win32/minmaxinfo_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod nccalcsize {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::nccalcsize::*;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{LPARAM, RECT};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::NCCALCSIZE_PARAMS;
        #[allow(unsafe_code)]
        #[path = "win32/nccalcsize_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod opacity {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::opacity::*;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::HWND;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, SetLayeredWindowAttributes, SetWindowLongPtrW,
            WS_EX_LAYERED, WS_EX_TRANSPARENT,
        };
        #[path = "win32/opacity_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod overlay_window {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::overlay_window::*;
        #[allow(unused_imports)]
        use std::cell::{Cell, RefCell};
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::*;
        #[allow(unused_imports)]
        use winit::platform::windows::{Win32Next, Win32OverlayHook, WindowExtWindows, set_hwnd_overlay_hook};
        #[allow(unused_imports)]
        use super::{
            clicks, cloak, dark_mode, hwnd, last_error, layered, pointer_position, press_point,
            set_hwnd_exclude_from_capture, touch_input,
        };
        #[allow(unused_imports)]
        use crate::input::pointer_observer::FollowMode;
        #[allow(unused_imports)]
        use crate::{OverlayInput, OverlayLevel, OverlayOptions, OverlaySupport};
        #[path = "win32/overlay_window_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod paint_wake {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::paint_wake::*;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use std::cell::RefCell;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::HWND;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use rune_win32::Win32::Graphics::Gdi::{
            GetUpdateRect, RDW_INTERNALPAINT, RDW_NOINTERNALPAINT, RedrawWindow,
        };
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::IsWindow;
        #[path = "win32/paint_wake_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod placement {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::placement::*;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, POINT, RECT};
        #[allow(unused_imports)]
        use rune_win32::Win32::Graphics::Gdi::{
            ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
            MonitorFromWindow,
        };
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::HiDpi::GetDpiForWindow;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect,
            IsIconic, IsZoomed, SIZE_RESTORED, SW_MAXIMIZE, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowLongPtrW,
            SetWindowPos, ShowWindow, WINDOWPLACEMENT, WM_SIZE, WPF_RESTORETOMAXIMIZED, WS_EX_TOOLWINDOW,
            WS_MAXIMIZE,
        };
        #[allow(unsafe_code)]
        #[path = "win32/placement_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod pointer {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::pointer::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, Ordering}};
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use rune_win32::Win32::{Foundation::{ERROR_ACCESS_DENIED, GetLastError, LPARAM, LRESULT, POINT, RECT, WPARAM}, UI::WindowsAndMessaging::*};
        #[allow(unused_imports)]
        use crate::input::pointer_observer::{FollowMode, Observer};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[path = "win32/pointer_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod press_point {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::press_point::*;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::HWND;
        #[allow(unused_imports)]
        use winit::platform::windows::WindowExtWindows;
        #[path = "win32/press_point_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod touch_input {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::touch_input::*;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicU64, Ordering};
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::HWND;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{
            GetMessageExtraInfo, GetSystemMetrics, NID_EXTERNAL_TOUCH, NID_INTEGRATED_TOUCH, NID_READY,
            POINTER_INPUT_TYPE, SM_CONVERTIBLESLATEMODE, SM_DIGITIZER, SM_MAXIMUMTOUCHES, SM_MOUSEPRESENT,
        };
        #[allow(unused_imports)]
        use winit::platform::windows::{Win32PenInfo, Win32PointerSample, Win32TouchInfo};
        #[allow(unused_imports)]
        use crate::runtime::PrimaryPointer;
        #[path = "win32/touch_input_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod vblank_clock {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::vblank_clock::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, Condvar, Mutex};
        #[allow(unused_imports)]
        use crate::window::Win32ClockKind;
        #[path = "win32/vblank_clock_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod window_options {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::window_options::*;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unused_imports)]
        use rune_core::com::{ComPtr, co_create};
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::{HWND, RPC_E_CHANGED_MODE};
        #[allow(unused_imports)]
        use rune_win32::Win32::System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
            CoUninitialize,
        };
        #[allow(unused_imports)]
        use super::win_com::shell::{CLSID_TASKBAR_LIST, ITaskbarList};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
            SWP_NOZORDER, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
            WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        };
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{RegisterWindowMessageW, WM_NCDESTROY};
        #[allow(unused_imports)]
        use winit::platform::windows::{WindowExtWindows, set_hwnd_skip_taskbar_reapply};
        #[allow(unsafe_code)]
        #[path = "win32/window_options_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod winrt {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::winrt::*;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unsafe_code)]
        #[path = "win32/winrt_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod wm_paste {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::win32::wm_paste::*;
        #[allow(unused_imports)]
        use rune_win32::Win32::Foundation::HWND;
        #[allow(unused_imports)]
        use winit::platform::windows::{
            WindowExtWindows, set_hwnd_paste_waker, take_hwnd_pending_pastes,
        };
        #[path = "win32/wm_paste_tests.rs"]
        mod tests;
    }
}
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_aspect_ratio {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_aspect_ratio::*;
    #[path = "win32/aspect_ratio_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_backdrop {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_backdrop::*;
    #[allow(unused_imports)]
    use crate::WindowBackdrop;
    #[path = "win32/backdrop_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_clicks {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_clicks::*;
    #[allow(unused_imports)]
    use std::collections::VecDeque;
    #[path = "win32/clicks_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_direct_manipulation {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_direct_manipulation::*;
    #[allow(unused_imports)]
    use crate::GesturePhase;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[path = "win32/direct_manipulation_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_drop_target_session {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_drop_target_session::*;
    #[allow(unused_imports)]
    use rune_core::machine::{Attempt, Seq};
    #[allow(unused_imports)]
    use rune_transfer::drag_out::{DragOperation, DragOperations};
    #[allow(unused_imports)]
    use crate::el::{DropDescription, DropFeedback};
    #[path = "win32/drop_target/session_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_input_pane {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_input_pane::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[path = "win32/input_pane_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_layered {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_layered::*;
    #[allow(unused_imports)]
    use crate::{KeyPolicy, OverlayInput};
    #[path = "win32/layered_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_paint_wake {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_paint_wake::*;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use std::cell::RefCell;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use rune_win32::Win32::Foundation::HWND;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use rune_win32::Win32::Graphics::Gdi::{
        GetUpdateRect, RDW_INTERNALPAINT, RDW_NOINTERNALPAINT, RedrawWindow,
    };
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use rune_win32::Win32::UI::WindowsAndMessaging::IsWindow;
    #[path = "win32/paint_wake_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_post_frame_machine {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_post_frame_machine::*;
    #[allow(unused_imports)]
    use core::time::Duration;
    #[path = "../window/win32/post_frame_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "windows"), not(target_arch = "wasm32")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_vblank_clock {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_vblank_clock::*;
    #[allow(unused_imports)]
    use std::sync::{Arc, Condvar, Mutex};
    #[allow(unused_imports)]
    use crate::window::Win32ClockKind;
    #[path = "win32/vblank_clock_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_winrt {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_winrt::*;
    #[allow(unused_imports)]
    use std::sync::OnceLock;
    #[allow(unsafe_code)]
    #[path = "win32/winrt_tests.rs"]
    mod tests;
}
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_dib {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_dib::*;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use super::layered;
    #[cfg(all(test, not(target_os = "windows")))]
    #[allow(unused_imports)]
    use crate::platform::win32_layered as layered;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use rune_win32::Win32::Foundation::HWND;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use rune_win32::Win32::Graphics::Gdi::{
        BITMAPINFO, BITMAPINFOHEADER, BitBlt, CombineRgn, CreateCompatibleDC, CreateDIBSection,
        CreateRectRgn, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HBITMAP, HDC, HGDIOBJ,
        HRGN, RGN_ERROR, RGN_OR, RGBQUAD, ReleaseDC, SRCCOPY, SelectClipRgn, SelectObject, SetRectRgn,
    };
    #[allow(unsafe_code)]
    #[path = "win32/dib_tests.rs"]
    mod tests;
}
