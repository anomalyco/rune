// Split `platform` facade chunk 5 included by `platform_desktop.rs`.

#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_drop_target {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_drop_target::*;
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    #[path = "."]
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
    #[path = "."]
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
    #[path = "."]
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
}
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_slot {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_slot::*;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use std::sync::atomic::Ordering;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use rune_win32::Win32::Foundation::HANDLE;
    #[cfg(all(test, target_os = "windows"))]
    #[allow(unused_imports)]
    use rune_win32::Win32::System::Threading::PTP_WAIT;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use tp_wait::{
        BoundHandle, DirectDebit, MAX_TICKET, PollOnce, RepayResult, ReusableTpWait, WAIT_PENDING,
        WAIT_SIGNALLED, WAIT_TIMED_OUT, consume_or_mark_unpaid, poll_once, repay_surplus,
        unpack_result,
    };
    #[cfg(all(test, target_os = "windows"))]
    #[allow(unused_imports)]
    use tp_wait::{TpContext, WAIT_FAILED_OUTCOME, pack_result, relative_filetime, tp_wait_callback};
    #[allow(unsafe_code)]
    #[path = "../window/win32/slot_tests.rs"]
    mod tests;
    #[path = "../window/win32/slot_tp_tests.rs"]
    mod tp_tests;
}
#[cfg(all(test, not(target_os = "windows")))]
#[doc(hidden)]
#[path = "."]
pub mod win32_handover {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::win32_handover::*;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use super::cpu_frame::{Cpu, Shown};
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::platform::win32::dcomp_handover::Handover;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::platform::win32::dib::{Dib, free_later};
    #[allow(unused_imports)]
    use crate::gpu::fallback::Policy;
    #[allow(unused_imports)]
    use crate::render::cpu_boot::NeedsGpu;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::render::{Gpu, Renderer, SurfaceSetupError, format_window_setup_error, with_wine_hwnd_hint};
    #[allow(unused_imports)]
    use crate::window::CpuFirst;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::window::WakeEvent;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::window::host::{CompositorFrame, Host};
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::window::surface::{FRAME_LATENCY, Win, acquire, configure_checked, drawable_size, effective_srgb_blend_for_config, is_wide_color_config, max_surface_dim, reblend_core, rebuild_renderer_core, surface_config_with_present_mode};
    #[cfg_attr(not(any(target_os = "windows", test)), allow(unused_imports))]
    #[allow(unused_imports)]
    use waiting::{WaitingTurn, waiting_turn};
    #[path = "../window/win32/handover_tests.rs"]
    mod tests;
    #[path = "../window/win32/handover_gpu_tests.rs"]
    mod gpu_tests;
}
#[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
#[doc(hidden)]
#[path = "."]
pub mod x11 {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::x11::*;
    #[doc(hidden)]
    #[path = "."]
    pub mod activation {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::activation::*;
        #[path = "x11/activation_tests.rs"]
        mod tests;
    }
    #[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod appmenu {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::appmenu::*;
        #[path = "x11/appmenu_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod aspect_ratio {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::aspect_ratio::*;
        #[path = "x11/aspect_ratio_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod drag_source {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::drag_source::*;
        #[path = "x11/drag_source/protocol_tests.rs"]
        mod protocol_tests;
        #[path = "x11/drag_source/setup_tests.rs"]
        mod setup_tests;
        #[path = "x11/drag_source/tests.rs"]
        mod tests;
        #[cfg(all(test, unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        #[path = "x11/drag_source/wire_tests.rs"]
        mod wire_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod machine {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::platform::x11::drag_source::machine::*;
            #[allow(unused_imports)]
            use std::time::Duration;
            #[allow(unused_imports)]
            use super::protocol::{XdndAction, XdndAtoms, point_in_rect};
            #[allow(unused_imports)]
            use rune_transfer::drag_out::{DragOperation, DragOperations, DragOutcome};
            #[path = "x11/drag_source/machine/helper_tests.rs"]
            mod helper_tests;
        }
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod overlay {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::overlay::*;
        #[allow(unused_imports)]
        use crate::input::pointer_observer::FollowMode;
        #[allow(unused_imports)]
        use winit::platform::x11::{self as rw_x11, WindowExtX11, X11ConnectionHandle};
        #[allow(unused_imports)]
        use rune_x11::xproto::Rectangle;
        #[path = "x11/overlay_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod query {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::query::*;
        #[allow(unused_imports)]
        use std::sync::Mutex;
        #[path = "x11/query_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod resize_sync {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::resize_sync::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "x11/resize_sync_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod skip_taskbar {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::skip_taskbar::*;
        #[path = "x11/skip_taskbar_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod transient {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::transient::*;
        #[allow(unused_imports)]
        use crate::window::spec::TransientOutcome;
        #[path = "x11/transient_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod window_menu {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::window_menu::*;
        #[path = "x11/window_menu_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod wm_state {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::wm_state::*;
        #[allow(unused_imports)]
        use crate::window::wm_state::{DecorationMode, TiledEdges, WindowActions, WindowManagerState};
        #[path = "x11/wm_state_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod xwayland {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::x11::xwayland::*;
        #[allow(unused_imports)]
        use crate::NativeDisplayId;
        #[path = "x11/xwayland_tests.rs"]
        mod tests;
    }
}
