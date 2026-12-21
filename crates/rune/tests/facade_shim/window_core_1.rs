// Split `window` facade chunk 1 included by `window_core.rs`.

#[path = "dispatch_env_tests.rs"]
mod dispatch_env_tests;
#[allow(unsafe_code)]
#[path = "gpu_surface_tests.rs"]
mod gpu_surface_tests;
#[path = "tests.rs"]
mod tests;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod app_drag {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::app_drag::*;
    #[allow(unused_imports)]
    use std::sync::OnceLock;
    #[allow(unused_imports)]
    use super::AnyHost;
    #[path = "app_drag_tests.rs"]
    mod tests;
}
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod app_events {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::app_events::*;
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    use cleanup::{
        CleanupStep, abort_quit_cleanup_hosts, begin_quit_cleanup_hosts, poll_quit_cleanup_hosts,
    };
    #[allow(unused_imports)]
    use cleanup::{begin_quit_cleanup_hosts_with_hide, hide_early_for_quit_cleanup};
    #[allow(unused_imports)]
    use exit::{prepare_fast_exit_wayland_with, run_display_close};
    #[path = "app_events_tests.rs"]
    mod tests;
    #[path = "quit_request_tests.rs"]
    mod quit_request_tests;
    #[path = "quit_cleanup_tests.rs"]
    mod quit_cleanup_tests;
    #[path = "wayland_teardown_tests.rs"]
    mod wayland_teardown_tests;
}
#[doc(hidden)]
#[path = "."]
pub mod backdrop {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::backdrop::*;
    #[allow(unused_imports)]
    use crate::*;
    #[path = "backdrop_tests.rs"]
    mod tests;
}
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod chrome {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::chrome::*;
    #[allow(unused_imports)]
    use winit::dpi::{LogicalSize, PhysicalSize};
    #[allow(unused_imports)]
    use winit::window::Window;
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[allow(unused_imports)]
    use crate::app::Chrome;
    #[allow(unused_imports)]
    use crate::window::surface::Win;
    #[path = "chrome/tests.rs"]
    mod tests;
    #[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)]
    #[path = "."]
    pub mod float_on_open {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::chrome::float_on_open::*;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use winit::dpi::{LogicalSize, PhysicalSize, Size};
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        #[allow(unused_imports)]
        use winit::window::Window;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use winit::window::WindowAttributes;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use crate::windows::WindowOptions;
        #[path = "chrome/float_on_open_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod full_screen {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::chrome::full_screen::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "chrome/full_screen_tests.rs"]
        mod tests;
    }
    #[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)]
    #[path = "."]
    pub mod linux_wm_state {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::chrome::linux_wm_state::*;
        #[allow(unused_imports)]
        use crate::window::wm_state::{DecorationMode, TiledEdges, WindowActions, WindowManagerState};
        #[path = "chrome/linux_wm_state_tests.rs"]
        mod tests;
    }
    #[cfg(target_os = "macos")]
    #[doc(hidden)]
    #[path = "."]
    pub mod mac {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::chrome::mac::*;
        #[allow(unused_imports)]
        use std::cell::{Cell, RefCell};
        #[allow(unused_imports)]
        use std::ffi::{CStr, c_void};
        #[allow(unused_imports)]
        use std::ptr::NonNull;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::sync::OnceLock;
        #[allow(unused_imports)]
        use rune_objc::app_kit::{NSApplication, NSView, NSWindow, NSWindowButton, NSWindowStyleMask};
        #[allow(unused_imports)]
        use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread, NSUserDefaults};
        #[allow(unused_imports)]
        use rune_objc::{
            AnyObject, BOOL, CGFloat, Class, ClassBuilder, Imp, NSRect, NSString, ObjcObject, RcBlock,
            Retained, Sel, Weak, autoreleasepool, class, from_objc_bool, lookup_class, msg_send, sel,
        };
        #[allow(unused_imports)]
        use winit::platform::macos::WindowExtMacOS;
        #[allow(unused_imports)]
        use winit::window::Window;
        #[allow(unused_imports)]
        use crate::platform::macos::{content_view, is_panel, is_panel_object, ns_window};
        #[allow(unsafe_code)]
        #[path = "chrome/mac_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod platform_sync {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::chrome::platform_sync::*;
        #[allow(unused_imports)]
        use crate::input::host_events;
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        use crate::window::surface::Win;
        #[path = "chrome/platform_sync_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[path = "."]
pub mod color_scheme {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::color_scheme::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicU8, Ordering};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "color_scheme_macos_auto_tests.rs"]
    mod macos_auto_tests;
}
#[doc(hidden)]
#[path = "."]
pub mod cpu_first {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::cpu_first::*;
    #[path = "cpu_first_tests.rs"]
    mod tests;
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod frame_host {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::cpu_first::frame_host::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use winit::window::Window;
        #[allow(unused_imports)]
        use super::gate::{CpuLoopStepGuard, evaluate_cpu_gate, settle_cache_counts, try_cpu_loop_step};
        #[allow(unused_imports)]
        use crate::frame::after_presented::WaitKind;
        #[allow(unused_imports)]
        use crate::frame::capture::CaptureClient;
        #[allow(unused_imports)]
        use crate::frame::clock::FrameClock;
        #[allow(unused_imports)]
        use crate::frame::host_step::{self, Acquire, FrameHost, Gate, RenderPrep, StepInfo};
        #[allow(unused_imports)]
        use crate::frame::stage::{FrameStage, FrameStageScope, StageGuard};
        #[allow(unused_imports)]
        use crate::render::cpu_boot::{
            CpuPainter, NeedsGpu, Painted, Scene, ScrollBlit, Target, UploadPlan,
        };
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::DriverBridge;
        #[allow(unused_imports)]
        use crate::window::chrome::sync_platform_core;
        #[allow(unused_imports)]
        use crate::window::handle::native_window_number;
        #[allow(unused_imports)]
        use crate::window::host::Host;
        #[allow(unused_imports)]
        use crate::window::state::{FirstFrame, Rest, RestEvent, rest};
        #[allow(unused_imports)]
        use crate::window::surface::{
            Backoff, BackoffEvent, FRAME_LATENCY, FrameDecision, HiddenPace, LoopFrame, Native, Presented,
            Redraw, SurfaceRetries, TimerFrame, Win,
        };
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        #[allow(unused_imports)]
        use crate::window::sync_screen_origin_core;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::win32::covered_draw::CoveredDraw;
        #[path = "cpu_first/frame_host_tests.rs"]
        mod tests;
    }
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod gate {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::cpu_first::gate::*;
        #[allow(unused_imports)]
        use crate::frame::clock::FrameClock;
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::host::Host;
        #[allow(unused_imports)]
        use crate::window::surface::{FrameDecision, LoopGate, PoseGate, TouchKind, decide_frame_path};
        #[path = "cpu_first/gate_tests.rs"]
        mod tests;
    }
}
#[cfg(all(
    any(debug_assertions, test),
    not(target_arch = "wasm32"),
    not(target_os = "ios"),
    not(target_os = "android")
    ))]
#[doc(hidden)]
#[path = "."]
pub mod dev_state {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::dev_state::*;
    #[allow(unused_imports)]
    use std::collections::HashMap;
    #[allow(unused_imports)]
    use std::ffi::OsStr;
    #[allow(unused_imports)]
    use std::io::{BufRead, BufReader, Read, Write};
    #[allow(unused_imports)]
    use std::net::{SocketAddr, TcpStream};
    #[allow(unused_imports)]
    use std::path::{Path, PathBuf};
    #[allow(unused_imports)]
    use std::sync::{Arc, OnceLock, mpsc};
    #[allow(unused_imports)]
    use std::thread::JoinHandle;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use crate::app::dev_state::{
        DESKTOP_MAX_FILE_BYTES, STATE_CONTROL_ENV, STATE_FILE_ENV, decode_desktop_bundle,
        encode_desktop_bundle,
    };
    #[allow(unused_imports)]
    use crate::app::{App, AppSpec, DevState, RuntimeConfig, Shared};
    #[path = "dev_state_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod display_queue {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::display_queue::*;
    #[allow(unused_imports)]
    use std::fmt;
    #[allow(unused_imports)]
    use std::marker::PhantomData;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::cell::RefCell;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[allow(unsafe_code)]
    #[path = "display_queue_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod displays {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::displays::*;
    #[allow(unused_imports)]
    use std::cell::RefCell;
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "x11")))]
    #[allow(unused_imports)]
    use std::sync::Mutex;
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use std::sync::{Arc, Weak};
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[allow(unused_imports)]
    use winit::platform::wayland::{ActiveEventLoopExtWayland, WindowExtWayland};
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::event_loop::ActiveEventLoop;
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::monitor::MonitorHandle;
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::window::Window;
    #[allow(unused_imports)]
    use crate::windows::Display;
    #[allow(unsafe_code)]
    #[path = "displays_tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod edr {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::displays::edr::*;
        #[allow(unused_imports)]
        use crate::EdrHeadroom;
        #[allow(unused_imports)]
        use crate::el::Tx;
        #[path = "displays/edr_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod watch {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::displays::watch::*;
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[allow(unused_imports)]
        use crate::windows::Display;
        #[allow(unsafe_code)]
        #[path = "displays/watch_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[path = "."]
pub mod event_loop {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::event_loop::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use std::rc::Rc;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::event_loop::{ControlFlow, EventLoop};
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::app::App;
    #[allow(unused_imports)]
    use crate::app::Args;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::windows::WindowSpec;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use super::{WakeEvent, Windows};
    #[allow(unused_imports)]
    use super::Factory;
    #[path = "event_loop_tests.rs"]
    mod tests;
}
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod file_drop {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::file_drop::*;
    #[allow(unused_imports)]
    use std::path::PathBuf;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use rune_transfer::drag_out::{DragOperation, DragOperations};
    #[path = "file_drop_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod geometry {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::geometry::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::event_loop::ActiveEventLoop;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use super::chrome::sync_chrome_core;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use super::host::Host;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use super::host::app::WindowApp;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use super::surface::Win;
    #[allow(unused_imports)]
    use crate::el::Tx;
    #[path = "geometry_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod handle {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::handle::*;
    #[allow(unused_imports)]
    use super::*;
    #[path = "handle/attention_tests.rs"]
    mod attention_tests;
    #[allow(unsafe_code)]
    #[path = "handle/minimized_tests.rs"]
    mod minimized_tests;
    #[path = "handle_tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod frame {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::handle::frame::*;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::render::GpuResourceUsage;
        #[allow(unused_imports)]
        use crate::render::residency::{
            LayerSurfacePools, ResidencyDetail, ResidencySample, WindowResidency,
        };
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "handle/frame_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod tabbing {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::handle::tabbing::*;
        #[allow(unused_imports)]
        use super::WindowHandle;
        #[path = "handle/tabbing_tests.rs"]
        mod tests;
    }
}
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod handler {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::handler::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use super::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[path = "handler_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod keyboard_dispatch {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::keyboard_dispatch::*;
    #[path = "keyboard_dispatch_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod keys {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::keys::*;
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::keyboard::{Key as WKey, ModifiersState, NativeKeyCode, PhysicalKey};
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::edit::{Key, KeyEvent, Mods};
    #[cfg(any(test, target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use rune_el::runtime_pods::window::web_char_base;
    #[path = "keys_tests.rs"]
    mod layout_tests;
}
#[cfg(target_os = "linux")]
#[doc(hidden)]
#[path = "."]
pub mod linux {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::linux::*;
    #[doc(hidden)]
    #[path = "."]
    pub mod cpu_frame {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::linux::cpu_frame::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use winit::event_loop::ActiveEventLoop;
        #[allow(unused_imports)]
        use winit::window::Window;
        #[allow(unused_imports)]
        use super::handover::{GpuJob, Latest, SurfaceMode};
        #[allow(unused_imports)]
        use crate::frame::host_step::{Gate, RenderPrep, StepInfo};
        #[allow(unused_imports)]
        use crate::platform::cpu_frames::{Frames, Put, Retired};
        #[allow(unused_imports)]
        use crate::render::cpu_boot::CpuPainter;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::cpu_first::{CpuGpuState, NeedsGpuEscalation, NeedsGpuLogGate, NeedsGpuPaint};
        #[allow(unused_imports)]
        use crate::window::cpu_first::frame_host::{
            CpuFrameBackend, CpuFrameState, CpuPaintOpts, CpuWinInit, PreparedFrame, backoff_to_refresh,
            initial_cpu_render_tier, install_cpu_win, log_needs_gpu, mark_first_paint, paint_cpu_frames,
            run_cpu_frame, sync_cpu_win_after_create,
        };
        #[allow(unused_imports)]
        use crate::window::host::Host;
        #[allow(unused_imports)]
        use crate::window::host::stepping::FrameMove;
        #[allow(unused_imports)]
        use crate::window::state::Life;
        #[allow(unused_imports)]
        use crate::window::surface::{BackoffEvent, Native, TIMER_FRAME, Win, drawable_size, max_surface_dim, native};
        #[allow(unused_imports)]
        use crate::window::warm_frame::warm_instances;
        #[path = "linux/cpu_frame_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod handover {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::linux::handover::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, Mutex};
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use super::cpu_frame::{Cpu, RetiredCpu};
        #[allow(unused_imports)]
        use crate::gpu::fallback::Policy;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::render::{Gpu, Renderer};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::CpuFirst;
        #[allow(unused_imports)]
        use crate::window::WakeEvent;
        #[allow(unused_imports)]
        use crate::window::host::Host;
        #[allow(unused_imports)]
        use crate::window::surface::Win;
        #[allow(unused_imports)]
        use crate::window::warm_frame::{WarmInstances, warm_frame_prepared, warm_instances};
        #[path = "linux/handover_tests.rs"]
        mod tests;
    }
}
#[cfg(any(target_os = "macos", all(test, not(target_arch = "wasm32"))))]
#[doc(hidden)]
#[path = "."]
pub mod macos {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::macos::*;
    #[allow(unused_imports)]
    use crate::gpu::fallback::Policy;
    #[allow(unused_imports)]
    use crate::window::CpuFirst;
    #[path = "macos_tests.rs"]
    mod tests;
}
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod panic_trap {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::panic_trap::*;
    #[allow(unused_imports)]
    use std::any::Any;
    #[allow(unused_imports)]
    use std::panic::{AssertUnwindSafe, catch_unwind};
    #[path = "panic_trap_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod placement {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::placement::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, Position, Size};
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::event_loop::ActiveEventLoop;
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::window::Window;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::window::WindowAttributes;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use super::host::Host;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use super::state::reopen::RestoredSize;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use super::surface::Win;
    #[allow(unused_imports)]
    use crate::el::Tx;
    #[allow(unused_imports)]
    use crate::windows::{OpenAs, WindowOptions, WindowPlacement};
    #[path = "placement_tests.rs"]
    mod tests;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod visibility {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::placement::visibility::*;
        #[allow(unused_imports)]
        use winit::dpi::{LogicalSize, PhysicalSize, Position, Size};
        #[allow(unused_imports)]
        use winit::event_loop::ActiveEventLoop;
        #[allow(unused_imports)]
        use crate::window::state::reopen::RestoredSize;
        #[path = "placement/visibility_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[path = "."]
pub mod pointer_dispatch {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::pointer_dispatch::*;
    #[path = "pointer_dispatch_tests.rs"]
    mod tests;
}
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod pointer_lock {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::pointer_lock::*;
    #[allow(unused_imports)]
    use winit::window::CursorGrabMode;
    #[allow(unused_imports)]
    use crate::el::Cursor;
    #[allow(unused_imports)]
    use crate::runtime::LockEffect;
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[allow(unused_imports)]
    use crate::window::surface::Win;
    #[allow(unused_imports)]
    use crate::{PointerGrab, PointerMode};
    #[path = "pointer_lock_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod resize_sync {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::resize_sync::*;
    #[path = "resize_sync_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod spec {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::spec::*;
    #[allow(unused_imports)]
    use crate::app::{App, AppSpec};
    #[path = "spec_tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod limits {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::spec::limits::*;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[allow(unused_imports)]
        use super::WindowOptions;
        #[allow(unused_imports)]
        use crate::*;
        #[path = "spec/limits_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod options {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::spec::options::*;
        #[allow(unused_imports)]
        use super::Display;
        #[path = "spec/options_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod resize_edges {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::spec::resize_edges::*;
        #[allow(unused_imports)]
        use super::WindowOptions;
        #[path = "spec/resize_edges_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod transient {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::spec::transient::*;
        #[allow(unused_imports)]
        use std::fmt;
        #[path = "spec/transient_tests.rs"]
        mod tests;
    }
}
