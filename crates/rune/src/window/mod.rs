//! Compatibility shim re-exporting [`rune_host::window`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::window::*;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::time::Instant;
#[cfg(test)]
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use std::sync::Weak;
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
#[cfg(test)]
#[cfg(test)]
#[allow(unused_imports)]
use std::time::Duration;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use std::{cell::RefCell, rc::Rc};
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::application::ApplicationHandler;
#[cfg(test)]
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::event::{MouseButton, TouchPhase};
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::event::{StartCause, WindowEvent};
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
#[cfg(test)]
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use raw_window_handle::HasWindowHandle;
#[cfg(test)]
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::window::Window;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::window::WindowId;
#[cfg(test)]
#[allow(unused_imports)]
use crate::app::WindowRequest;
#[cfg(test)]
#[cfg(test)]
#[allow(unused_imports)]
use crate::el::Tx;
#[cfg(test)]
#[cfg(all(test, target_os = "linux", feature = "test-gpu-noop"))]
#[allow(unused_imports)]
use crate::frame::surface_stats::SurfaceMeter;
#[cfg(test)]
#[allow(unused_imports)]
use crate::frame::surface_stats::SurfaceStats;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::render::Gpu;
#[cfg(test)]
#[cfg(test)]
#[allow(unused_imports)]
use crate::runtime::Runtime;
#[cfg(test)]
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::runtime::{AppDriver, RuntimeCore};
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::app::Args;
#[cfg(test)]
#[cfg(test)]
#[allow(unused_imports)]
use crate::app::Chrome;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::windows::WindowSpec;
#[cfg(test)]
#[allow(unused_imports)]
use crate::windows::{AnyWindowSpec, Display};
#[cfg(test)]
#[cfg(all(test, target_os = "linux", feature = "test-gpu-noop"))]
#[allow(unused_imports)]
use surface::acquire;
#[cfg(test)]
#[cfg(test)]
#[allow(unused_imports)]
use chrome::uses_drag_regions;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use host::Host;
#[cfg(test)]
#[cfg(test)]
#[allow(unused_imports)]
use host::setup_waker;
#[cfg(test)]
#[cfg(test)]
#[allow(unused_imports)]
use state::{WakeFacts, WakeWork};
#[cfg(test)]
#[cfg(test)]
#[allow(unused_imports)]
use surface::{SurfaceRetries, composing};
#[cfg(test)]
#[path = "dispatch_env_tests.rs"]
mod dispatch_env_tests;
#[cfg(test)]
#[path = "gpu_surface_tests.rs"]
#[allow(unsafe_code)]
mod gpu_surface_tests;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
#[cfg(test)]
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
    #[cfg(test)]
    #[path = "app_drag_tests.rs"]
    mod tests;
}
#[cfg(test)]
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
    #[cfg(test)]
    #[allow(unused_imports)]
    use cleanup::{begin_quit_cleanup_hosts_with_hide, hide_early_for_quit_cleanup};
    #[cfg(test)]
    #[allow(unused_imports)]
    use exit::{prepare_fast_exit_wayland_with, run_display_close};
    #[cfg(test)]
    #[path = "app_events_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "quit_request_tests.rs"]
    mod quit_request_tests;
    #[cfg(test)]
    #[path = "quit_cleanup_tests.rs"]
    mod quit_cleanup_tests;
    #[cfg(test)]
    #[path = "wayland_teardown_tests.rs"]
    mod wayland_teardown_tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod backdrop {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::backdrop::*;
    #[cfg(test)]
    #[allow(unused_imports)]
    use crate::*;
    #[cfg(test)]
    #[path = "backdrop_tests.rs"]
    mod tests;
}
#[cfg(test)]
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
    #[cfg(test)]
    #[path = "chrome/tests.rs"]
    mod tests;
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "chrome/float_on_open_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod full_screen {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::chrome::full_screen::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "chrome/full_screen_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)]
    #[path = "."]
    pub mod linux_wm_state {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::chrome::linux_wm_state::*;
        #[allow(unused_imports)]
        use crate::window::wm_state::{DecorationMode, TiledEdges, WindowActions, WindowManagerState};
        #[cfg(test)]
        #[path = "chrome/linux_wm_state_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "chrome/mac_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "chrome/platform_sync_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod color_scheme {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::color_scheme::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicU8, Ordering};
    #[cfg(test)]
    #[path = "color_scheme_tests.rs"]
    mod tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "color_scheme_macos_auto_tests.rs"]
    mod macos_auto_tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod cpu_first {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::cpu_first::*;
    #[cfg(test)]
    #[path = "cpu_first_tests.rs"]
    mod tests;
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "cpu_first/frame_host_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "cpu_first/gate_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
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
    #[cfg(test)]
    #[path = "dev_state_tests.rs"]
    mod tests;
}
#[cfg(test)]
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
    #[path = "display_queue_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
}
#[cfg(test)]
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
    #[cfg(test)]
    #[path = "displays_tests.rs"]
    #[allow(unsafe_code)]
    mod tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod edr {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::displays::edr::*;
        #[allow(unused_imports)]
        use crate::EdrHeadroom;
        #[allow(unused_imports)]
        use crate::el::Tx;
        #[cfg(test)]
        #[path = "displays/edr_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod watch {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::displays::watch::*;
        #[allow(unused_imports)]
        use rune_core::fx::FxHashMap;
        #[allow(unused_imports)]
        use crate::windows::Display;
        #[cfg(test)]
        #[path = "displays/watch_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
}
#[cfg(test)]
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
    #[cfg(test)]
    #[path = "event_loop_tests.rs"]
    mod tests;
}
#[cfg(test)]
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
    #[cfg(test)]
    #[path = "file_drop_tests.rs"]
    mod tests;
}
#[cfg(test)]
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
    #[cfg(test)]
    #[path = "geometry_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod handle {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::handle::*;
    #[allow(unused_imports)]
    use super::*;
    #[cfg(test)]
    #[path = "handle/attention_tests.rs"]
    mod attention_tests;
    #[cfg(test)]
    #[path = "handle/minimized_tests.rs"]
    #[allow(unsafe_code)]
    mod minimized_tests;
    #[cfg(test)]
    #[path = "handle_tests.rs"]
    mod tests;
    #[cfg(test)]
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
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod tabbing {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::handle::tabbing::*;
        #[allow(unused_imports)]
        use super::WindowHandle;
        #[cfg(test)]
        #[path = "handle/tabbing_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod handler {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::handler::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use super::*;
    #[cfg(test)]
    #[cfg(not(target_arch = "wasm32"))]
    #[path = "handler_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod host {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::host::*;
    #[allow(unused_imports)]
    use std::cell::RefCell;
    #[allow(unused_imports)]
    use std::rc::Rc;
    #[allow(unused_imports)]
    use std::sync::{Arc, Weak};
    #[allow(unused_imports)]
    use winit::keyboard::ModifiersState;
    #[allow(unused_imports)]
    use super::file_drop::FileDrop;
    #[allow(unused_imports)]
    use super::handle::WindowHandle;
    #[allow(unused_imports)]
    use super::state::{Life, ReopenState, Rest};
    #[allow(unused_imports)]
    use super::surface::Win;
    #[allow(unused_imports)]
    use super::{WakeGate, sync_screen_origin_core};
    #[allow(unused_imports)]
    use crate::frame::clock::FrameClock;
    #[allow(unused_imports)]
    use crate::frame::surface_stats::SurfaceMeter;
    #[allow(unused_imports)]
    use crate::render::{Gpu, Renderer};
    #[allow(unused_imports)]
    use crate::runtime::Waker;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[allow(unused_imports)]
    use crate::app::{Args, Chrome};
    #[allow(unused_imports)]
    use crate::windows::WindowOptions;
    #[allow(unused_imports)]
    use init::{HostInit, HostWaker};
    #[cfg(test)]
    #[path = "host/active_trim_tests.rs"]
    mod active_trim_tests;
    #[cfg(test)]
    #[path = "host/frame_move_tests.rs"]
    mod frame_move_tests;
    #[cfg(test)]
    #[path = "host/park_gpu_tests.rs"]
    mod park_gpu_tests;
    #[cfg(test)]
    #[path = "host/rest_atlas_reclaim_tests.rs"]
    mod rest_atlas_reclaim_tests;
    #[cfg(test)]
    #[path = "host/rest_tests.rs"]
    mod rest_tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod app {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::app::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, atomic::AtomicBool};
        #[cfg(test)]
        #[allow(unused_imports)]
        use crate::app::Shared;
        #[allow(unused_imports)]
        use crate::app::WindowRequests;
        #[cfg(test)]
        #[allow(unused_imports)]
        use crate::el::Tx;
        #[cfg(test)]
        #[allow(unused_imports)]
        use crate::app::shared_runtime::HostRuntime;
        #[cfg(test)]
        #[allow(unused_imports)]
        use crate::runtime::Runtime;
        #[allow(unused_imports)]
        use crate::overlay::runtime_hooks::shell_presenters::NativeMenuGuard;
        #[allow(unused_imports)]
        use crate::runtime::{AppDriver, RuntimeCore};
        #[allow(unused_imports)]
        use crate::window::DriverBridge;
        #[allow(unused_imports)]
        use crate::window::shell_hooks::ShortcutsGuard;
        #[cfg(test)]
        #[path = "host/app/typed_tests.rs"]
        mod typed_tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod create {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::create::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, Weak, atomic::Ordering};
        #[allow(unused_imports)]
        use winit::event_loop::ActiveEventLoop;
        #[allow(unused_imports)]
        use winit::window::Window;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use crate::window::DriverBridge;
        #[allow(unused_imports)]
        use crate::render::{Gpu, Renderer, SurfaceSetupError, format_window_setup_error};
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::chrome;
        #[allow(unused_imports)]
        use crate::window::chrome::{frame_chrome, place_chrome};
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        #[allow(unused_imports)]
        use crate::window::chrome::float_on_open;
        #[cfg(target_os = "macos")]
        #[allow(unused_imports)]
        use crate::window::chrome::{mac, sync_chrome_core, uses_drag_regions};
        #[allow(unused_imports)]
        use crate::window::handle::native_window_number;
        #[allow(unused_imports)]
        use crate::window::state::{FirstFrame, apply_create_plan, create_visible};
        #[cfg(target_os = "macos")]
        #[allow(unused_imports)]
        use crate::window::surface::LaunchDrawables;
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        #[allow(unused_imports)]
        use crate::window::surface::native;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::surface::win;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::surface::configure;
        #[allow(unused_imports)]
        use crate::render::loss_latch::TerminalLoss;
        #[allow(unused_imports)]
        use crate::window::surface::{
            Backoff, BackoffEvent, HiddenPace, LoopFrame, Native, Redraw, SurfaceParams, SurfaceRetries, SurfaceStep,
            SURFACE_TRIES, TimerFrame, Win, alpha_pass, build_renderer, configure_surface, drawable_size, max_surface_dim,
            effective_srgb_blend_for_config, rebuild_renderer_core,
        };
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::win32::{covered_draw::CoveredDraw, cpu_frame, handover};
        #[allow(unused_imports)]
        use crate::window::{WakeEvent, sync_screen_origin_core};
        #[cfg(all(test, any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        #[path = "host/create/a11y_tests.rs"]
        mod a11y_tests;
        #[cfg(test)]
        #[path = "host/create/reattach_tests.rs"]
        #[allow(unsafe_code)]
        mod reattach_tests;
        #[cfg(test)]
        #[cfg(any(target_os = "macos", test))]
        #[doc(hidden)]
        #[path = "."]
        pub mod mac_post_frame {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::create::mac_post_frame::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[cfg(test)]
            #[path = "host/create/mac_post_frame_tests.rs"]
            mod tests;
        }
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod surface {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::create::surface::*;
            #[allow(unused_imports)]
            use super::*;
            #[cfg(target_os = "windows")]
            #[allow(unused_imports)]
            use super::recovery::{
                ReattachTargetInput, ReattachTargetPlan, plan_reattach_target,
                should_fallback_reattach_to_warp_hwnd,
            };
            #[allow(unused_imports)]
            use super::recovery::{report_software_fallback, report_surface_give_up, report_surface_replace_retry};
            #[cfg(test)]
            #[path = "host/create/surface_tests.rs"]
            mod diagnostic_tests;
        }
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod draw {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::draw::*;
        #[allow(unused_imports)]
        use std::sync::atomic::Ordering;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use super::render::{
            FrameProfile, PreparedWindowFrame, prepare_window_render, render_window_frame,
            submit_and_present_window,
        };
        #[allow(unused_imports)]
        use crate::frame::clock::FrameClock;
        #[allow(unused_imports)]
        use crate::frame::host_step::{
            self, Acquire, FrameHost, Gate, PostStepCheck, ReacquireReason, RenderPrep, StepInfo,
        };
        #[allow(unused_imports)]
        use crate::frame::stage::{FrameStage, FrameStageScope, StageGuard};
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
        use crate::window::state::{RestEvent, rest};
        #[cfg(not(target_os = "macos"))]
        #[allow(unused_imports)]
        use crate::window::surface::acquire;
        #[allow(unused_imports)]
        use crate::window::surface::{BackoffEvent, Missed, Presented, Win, reblend_core};
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        #[allow(unused_imports)]
        use crate::window::surface::RedrawEvent;
        #[cfg(target_os = "macos")]
        #[allow(unused_imports)]
        use crate::window::surface::{
            TIMER_FRAME, TimeoutCause, acquire_with_cause, configure,
            frame_needs_drawable_copy_src, sync_metal_copy_src_before_acquire, upgrade_metal_copy_src,
        };
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::win32::{covered_draw::CoveredDrawEvent, slot};
        #[allow(unused_imports)]
        use quiet::QuietTick;
        #[allow(unused_imports)]
        use missed::{LostPresent, apply_lost_present_core};
        #[cfg(test)]
        #[allow(unused_imports)]
        use missed::{MissState, apply_missed_core};
        #[cfg(test)]
        #[allow(unused_imports)]
        use quiet::{UnchangedPacing, quiet_tick_eligible, settle_unchanged_core};
        #[cfg(test)]
        #[allow(unused_imports)]
        use quiet_app::{
            allows_quiet_app_platform, latch_post_acquire_live_core, note_post_acquire_ready,
            quiet_frame_unchanged_with,
        };
        #[cfg(test)]
        #[allow(unused_imports)]
        use settle::{evaluate_window_keep_active, window_frame_rests};
        #[cfg(test)]
        #[path = "host/draw_tests.rs"]
        mod tests;
        #[cfg(test)]
        #[path = "host/draw/material_gate_tests.rs"]
        mod material_gate_tests;
        #[cfg(test)]
        #[path = "host/draw/trackpad_pacing_tests.rs"]
        mod trackpad_pacing_tests;
        #[cfg(test)]
        #[path = "host/draw/quiet_compositor_tests.rs"]
        mod quiet_compositor_tests;
        #[cfg(test)]
        #[path = "host/draw/display_hz_tests.rs"]
        mod display_hz_tests;
        #[cfg(test)]
        #[path = "host/draw/skip_tests.rs"]
        mod skip_tests;
        #[cfg(test)]
        #[path = "host/draw/live_resize_tick_tests.rs"]
        mod live_resize_tick_tests;
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod quiet {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::draw::quiet::*;
            #[allow(unused_imports)]
            use super::*;
            #[cfg(test)]
            #[path = "host/draw/quiet_inline_tests.rs"]
            mod tests;
        }
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod settle {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::draw::settle::*;
            #[allow(unused_imports)]
            use super::*;
            #[cfg(all(test, not(target_arch = "wasm32")))]
            #[path = "host/draw/settle_drawable_tests.rs"]
            mod settle_drawable_tests;
        }
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod settle_pace {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::draw::settle_pace::*;
            #[allow(unused_imports)]
            use super::*;
            #[cfg(any(
    test,
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ),
))]
            #[allow(unused_imports)]
            use std::time::Duration;
            #[cfg(any(
    test,
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ),
))]
            #[allow(unused_imports)]
            use crate::window::surface::poll_pace::{self, REFRESH_TTL, VSyncGrid};
            #[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ),
))]
            #[allow(unused_imports)]
            use machine::{PresentTiming, SettlePaceAction};
            #[cfg(test)]
            #[path = "host/draw/settle_pace_tests.rs"]
            mod tests;
        }
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod events {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::events::*;
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod a11y {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::events::a11y::*;
            #[allow(unused_imports)]
            use super::*;
            #[cfg(test)]
            #[path = "host/events/a11y_inline_tests.rs"]
            mod tests;
        }
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod window {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::events::window::*;
            #[allow(unused_imports)]
            use super::super::*;
            #[allow(unused_imports)]
            use super::*;
            #[cfg(test)]
            #[path = "host/events/window/geometry_tests.rs"]
            mod geometry_tests;
            #[cfg(test)]
            #[path = "host/events/window/ime_tests.rs"]
            mod ime_tests;
            #[cfg(test)]
            #[path = "host/events/window/pointer_tests.rs"]
            mod pointer_tests;
        }
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod gpu_loss {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::gpu_loss::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, Weak};
        #[allow(unused_imports)]
        use winit::keyboard::ModifiersState;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use super::create::set_window_alpha;
        #[allow(unused_imports)]
        use crate::render::SurfaceSetupError;
        #[allow(unused_imports)]
        use crate::render::loss_latch::{GpuFailureKind, GpuLossPolicy};
        #[allow(unused_imports)]
        use crate::window::DriverBridge;
        #[allow(unused_imports)]
        use crate::window::file_drop::FileDrop;
        #[allow(unused_imports)]
        use crate::window::surface::{
            BackoffEvent, SurfaceParams, alpha_pass, configure_surface, drawable_size, effective_srgb_blend_for_config, max_surface_dim,
        };
        #[cfg(test)]
        #[path = "host/gpu_loss_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod lifecycle {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::lifecycle::*;
        #[allow(unused_imports)]
        pub(super) use super::{Host, WindowApp};
        #[allow(unused_imports)]
        pub(super) use crate::window::state::{
            Cover, Found, FrameHoldEffect, FrameHoldEvent, HoldFacts, Life, MinimizeEvent,
            RestEffect, RestEvent, Reveal, RevealEffect, found_for_window, hold, rest,
        };
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod close {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::lifecycle::close::*;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::window::DriverBridge;
            #[cfg(test)]
            #[path = "host/lifecycle/close_tests.rs"]
            mod tests;
            #[cfg(all(test, feature = "png"))]
            #[path = "host/lifecycle/close_budget_tests.rs"]
            mod budget_tests;
        }
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod offscreen {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::lifecycle::offscreen::*;
            #[allow(unused_imports)]
            use super::*;
            #[cfg(test)]
            #[path = "host/lifecycle/offscreen_tests.rs"]
            mod offscreen_tests;
        }
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod show {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::lifecycle::show::*;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::window::DriverBridge;
            #[cfg(test)]
            #[path = "host/lifecycle/show_tests.rs"]
            mod tests;
        }
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod transparency {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::lifecycle::transparency::*;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::WindowBackdrop;
            #[allow(unused_imports)]
            use crate::window::host::create::set_window_alpha;
            #[allow(unused_imports)]
            use crate::window::surface::{
                alpha_pass, configure_checked, effective_srgb_blend_for_config,
                surface_config_with_present_mode,
            };
            #[cfg(test)]
            #[path = "host/lifecycle/transparency_tests.rs"]
            mod tests;
        }
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod minimized_gpu {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::minimized_gpu::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use crate::gpu::fallback::GpuMode;
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        use crate::render::Gpu;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "host/minimized_gpu_inline_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod opacity {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::opacity::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::Ordering;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use super::stepping::FrameMove;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::opacity::{OpacityRequest, should_land_opacity_on_occlude};
        #[cfg(test)]
        #[path = "host/opacity_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod present {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::present::*;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use crate::window::driver_bridge::DriverBridge;
        #[allow(unused_imports)]
        use crate::PresentedOutcome;
        #[allow(unused_imports)]
        use crate::compose::precheck_pose_arm_stream;
        #[allow(unused_imports)]
        use crate::present::{FrameId, PosePlan, PoseRejectReason};
        #[allow(unused_imports)]
        use crate::render::pose::StagedPoseOp;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "host/present/lease_tests.rs"]
        mod lease_tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod render {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::render::*;
        #[cfg(any(target_os = "macos", feature = "frame-profile"))]
        #[allow(unused_imports)]
        use super::stepping::FrameMove;
        #[allow(unused_imports)]
        use super::{CompositorFrame, Host};
        #[allow(unused_imports)]
        use crate::frame::host_step::{
            RenderPrep, StepInfo, create_frame_encoder, draw_ui, prepare_gpu_resources_with,
        };
        #[allow(unused_imports)]
        use crate::frame::stage::{FrameStage, StageGuard};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::surface::damage;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::win32::handover;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use self::quiet_blit::{
            EmptyDamageBlitGate, can_prepare_unchanged_present_blit, has_no_effects,
            try_draw_empty_damage_blit_core, try_draw_unchanged_present_blit_core,
            ui_baseline_ready_for_unchanged_draw,
        };
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[allow(unused_imports)]
        use self::quiet_blit::retained_ready_for_unchanged_blit;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "host/render/quiet_blit_tests.rs"]
        mod quiet_blit_tests;
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod submit {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::render::submit::*;
            #[allow(unused_imports)]
            use super::*;
            #[cfg(test)]
            #[path = "host/render/submit_tests.rs"]
            mod submit_tests;
        }
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod shared {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::shared::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use super::app::TypedWindowApp;
        #[allow(unused_imports)]
        use super::{Host, HostInit, HostWaker, SpecGeometry};
        #[allow(unused_imports)]
        use crate::SharedWindowSpec;
        #[allow(unused_imports)]
        use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults, shared_runtime_for_spec};
        #[allow(unused_imports)]
        use crate::app::{Args, Shared};
        #[allow(unused_imports)]
        use crate::runtime::{Env, SharedState};
        #[allow(unused_imports)]
        use crate::window::WindowHandle;
        #[allow(unused_imports)]
        use crate::window::shell_hooks::{IncomingListeners, ShortcutsGuard};
        #[cfg(test)]
        #[path = "host/shared_tests.rs"]
        mod tests;
        #[cfg(test)]
        #[path = "host/shared_compositor_tests.rs"]
        mod compositor_tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod shell_requests {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::shell_requests::*;
        #[allow(unused_imports)]
        use winit::event_loop::ActiveEventLoop;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use crate::window::driver_bridge::DriverBridge;
        #[allow(unused_imports)]
        use crate::window::state::{Rest, RestEvent};
        #[allow(unused_imports)]
        use crate::window::surface::Redraw;
        #[cfg(test)]
        #[path = "host/shell_requests_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod window_script {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::window_script::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::tooling::Ev;
        #[allow(unused_imports)]
        use crate::tooling::window_hooks::WindowScriptCore as WindowScript;
        #[allow(unused_imports)]
        use super::tooling_hooks::{WINDOW_SCRIPT_NO_FRAME as NO_FRAME, WindowScriptTurn as Turn};
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use winit::event::WindowEvent;
        #[allow(unused_imports)]
        use crate::runtime::{AppDriver, RuntimeCore};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use super::tooling_hooks::{WindowScriptSession, WindowScriptTarget};
        #[cfg(test)]
        #[path = "host/window_script_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod keyboard_dispatch {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::keyboard_dispatch::*;
    #[cfg(test)]
    #[path = "keyboard_dispatch_tests.rs"]
    mod tests;
}
#[cfg(test)]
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
    #[cfg(test)]
    #[path = "keys_tests.rs"]
    mod layout_tests;
}
#[cfg(test)]
#[cfg(target_os = "linux")]
#[doc(hidden)]
#[path = "."]
pub mod linux {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::linux::*;
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "linux/cpu_frame_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "linux/handover_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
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
    #[cfg(test)]
    #[path = "macos_tests.rs"]
    mod tests;
}
#[cfg(test)]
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
    #[cfg(test)]
    #[path = "panic_trap_tests.rs"]
    mod tests;
}
#[cfg(test)]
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
    #[cfg(test)]
    #[path = "placement_tests.rs"]
    mod tests;
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "placement/visibility_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod pointer_dispatch {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::pointer_dispatch::*;
    #[cfg(test)]
    #[path = "pointer_dispatch_tests.rs"]
    mod tests;
}
#[cfg(test)]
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
    #[cfg(test)]
    #[allow(unused_imports)]
    use crate::runtime::LockEffect;
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[allow(unused_imports)]
    use crate::window::surface::Win;
    #[allow(unused_imports)]
    use crate::{PointerGrab, PointerMode};
    #[cfg(test)]
    #[path = "pointer_lock_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod resize_sync {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::resize_sync::*;
    #[cfg(test)]
    #[path = "resize_sync_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod retire {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::retire::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Arc, Weak};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::render::residency::{LayerSurfacePools, ResidencyDetail};
    #[allow(unused_imports)]
    use crate::render::{Gpu, Renderer};
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(test)]
    #[path = "retire_tests.rs"]
    pub(crate) mod tests;
    #[cfg(test)]
    #[path = "retire_staging_tests.rs"]
    mod staging_tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod session_lock {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::session_lock::*;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
    #[allow(unused_imports)]
    use super::WakeEvent;
    #[allow(unused_imports)]
    use super::shell_hooks::{self, HandleState, HubCommand, OnSessionLockEvent, SessionLockEvent};
    #[allow(unused_imports)]
    use crate::platform::session_lock_machine::{self, Effect, Event, State};
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[allow(unused_imports)]
    use crate::platform::session_lock::{SessionLockWire, UNLOCK_SYNC_EXIT_TIMEOUT, WireOutcome};
    #[cfg(test)]
    #[path = "session_lock_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod spec {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::spec::*;
    #[allow(unused_imports)]
    use crate::app::{App, AppSpec};
    #[cfg(test)]
    #[path = "spec_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod limits {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::spec::limits::*;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[allow(unused_imports)]
        use super::WindowOptions;
        #[cfg(test)]
        #[allow(unused_imports)]
        use crate::*;
        #[cfg(test)]
        #[path = "spec/limits_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod options {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::spec::options::*;
        #[allow(unused_imports)]
        use super::Display;
        #[cfg(test)]
        #[path = "spec/options_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod resize_edges {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::spec::resize_edges::*;
        #[allow(unused_imports)]
        use super::WindowOptions;
        #[cfg(test)]
        #[path = "spec/resize_edges_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod transient {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::spec::transient::*;
        #[allow(unused_imports)]
        use std::fmt;
        #[cfg(test)]
        #[path = "spec/transient_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod state {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::state::*;
    #[cfg(test)]
    #[path = "state/covered_tests.rs"]
    mod covered_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "state/heap_trim_tests.rs"]
    mod heap_trim_tests;
    #[cfg(test)]
    #[path = "state/wake_tests.rs"]
    mod wake_tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod frame {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::state::frame::*;
        #[allow(unused_imports)]
        use rune_motion::Spring;
        #[cfg(test)]
        #[path = "state/frame_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod hold {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::state::hold::*;
        #[cfg(test)]
        #[allow(unused_imports)]
        use crate::*;
        #[cfg(test)]
        #[path = "state/hold_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod life {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::state::life::*;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use super::sight::Cover;
        #[allow(unused_imports)]
        use super::sight::Sight;
        #[cfg(test)]
        #[path = "state/life_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod opacity {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::state::opacity::*;
        #[cfg(test)]
        #[allow(unused_imports)]
        use crate::*;
        #[cfg(test)]
        #[path = "state/opacity_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod reopen {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::state::reopen::*;
        #[allow(unused_imports)]
        use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize, Position};
        #[allow(unused_imports)]
        use winit::window::{Fullscreen, WindowAttributes};
        #[allow(unused_imports)]
        use crate::windows::OpenAs;
        #[cfg(test)]
        #[path = "state/reopen_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod rest {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::state::rest::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "state/rest_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod reveal {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::state::reveal::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use super::{Cover, Life};
        #[cfg(test)]
        #[path = "state/reveal_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod surface {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::surface::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use crate::render::Gpu;
    #[allow(unused_imports)]
    use crate::render::Renderer;
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[cfg(test)]
    #[path = "surface/backoff_tests.rs"]
    mod backoff_tests;
    #[cfg(all(test, target_os = "macos"))]
    #[path = "surface/occluded_surface_tests.rs"]
    mod occluded_surface_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "surface/present_mode_tests.rs"]
    mod present_mode_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "surface/wide_color_compact_tests.rs"]
    mod wide_color_compact_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "surface/wide_color_tests.rs"]
    mod wide_color_tests;
    #[cfg(test)]
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod corners {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::corners::*;
        #[allow(unused_imports)]
        use super::Win;
        #[allow(unused_imports)]
        use crate::window::host::Host;
        #[cfg(test)]
        #[path = "surface/corners_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(any(feature = "partial-damage", test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod damage {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::damage::*;
        #[allow(unused_imports)]
        use crate::pixels::DirtyAtlasRect;
        #[allow(unused_imports)]
        use crate::render::{Instance, Kind};
        #[allow(unused_imports)]
        use diff::{
            Scratch, add, area_u64, bounds_from_quad, changed_with_occlude_inline, checked_bounds,
            clip_bounds, cluster_many, intersect_rect, join,
        };
        #[cfg(test)]
        #[allow(unused_imports)]
        use diff::{bounds, changed, changed_general, changed_with_prefix, middle_union};
        #[cfg(test)]
        #[path = "surface/damage_fast_bail_tests.rs"]
        mod fast_bail_tests;
        #[cfg(test)]
        #[path = "surface/damage_fast_diff_tests.rs"]
        mod fast_diff_tests;
        #[cfg(test)]
        #[path = "surface/damage/flat_rect_tests.rs"]
        mod flat_rect_tests;
        #[cfg(test)]
        #[path = "surface/damage_occlude_tests.rs"]
        mod occlude_tests;
        #[cfg(test)]
        #[path = "surface/damage/primitive_clusters_tests.rs"]
        mod primitive_clusters_tests;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "surface/damage/scroll_tests.rs"]
        mod scroll_tests;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "surface/damage/scroll_horizontal_tests.rs"]
        mod scroll_horizontal_tests;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "surface/damage/scroll_nested_tests.rs"]
        mod scroll_nested_tests;
        #[cfg(all(test, not(target_arch = "wasm32")))] #[path = "surface/damage/bimodal_slide_tests.rs"] mod bimodal_slide_tests;
        #[cfg(all(test, not(target_arch = "wasm32"), feature = "cpu-boot"))] #[path = "surface/spatial_damage_tests.rs"] mod spatial_damage_tests;
        #[cfg(test)]
        #[path = "surface/damage_tests.rs"]
        mod tests;
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod diff {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::surface::damage::diff::*;
            #[allow(unused_imports)]
            pub(super) use super::{
                Area, InlineArea, MANY, MOST_PCT, RECTS, RectList, SCRATCH_MIN_CAP,
                SCRATCH_SHRINK_FRAMES, exceeds_most_pct, max_area_px,
            };
            #[cfg(test)]
            #[doc(hidden)]
            #[path = "."]
            pub mod layers {
                #[allow(unused_imports, ambiguous_glob_reexports)]
                pub use rune_host::window::surface::damage::diff::layers::*;
                #[allow(unused_imports)]
                use crate::render::{
                    Instance, Kind, LAYER_DROP_SHADOW_PARAM, LAYER_FADE_STOPS_PARAM, LAYER_MASK_PARAM,
                    LAYER_MOTION_BLUR_PARAM, layer_blur,
                };
                #[allow(unused_imports)]
                use super::super::occlude;
                #[allow(unused_imports)]
                use super::{
                    Area, Counts, Scratch, area_u64, bounds, checked_bounds, clip_bounds, intersect_rect, join,
                    max_area_px, primitive_clusters,
                };
                #[cfg(test)]
                #[path = "surface/damage/diff/layers_tests.rs"]
                mod tests;
            }
            #[cfg(test)]
            #[doc(hidden)]
            #[path = "."]
            pub mod primitive_clusters {
                #[allow(unused_imports, ambiguous_glob_reexports)]
                pub use rune_host::window::surface::damage::diff::primitive_clusters::*;
                #[allow(unused_imports)]
                use crate::render::{Instance, Kind};
                #[allow(unused_imports)]
                use super::super::{InlineArea, MANY, RECTS};
                #[allow(unused_imports)]
                use super::flat_rect::{MAX_SYM_HOLES, finalize_with_holes_inline, push_hole, push_rect_diff};
                #[allow(unused_imports)]
                use super::many_flat::{ManySymPair, extract_many_sym_pairs};
                #[allow(unused_imports)]
                use super::{
                    area_u64, bounds, bounds_from_quad, clip_bounds, intersect_rect, join, layer_is_in_place,
                    push_near,
                };
                #[cfg(test)]
                #[path = "surface/damage/primitive_clusters_reorder_tests.rs"]
                mod reorder_tests;
            }
        }
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod plan {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::surface::damage::plan::*;
            #[allow(unused_imports)]
            use super::*;
            #[cfg(all(test, not(target_arch = "wasm32")))]
            #[path = "surface/damage/plan_tests.rs"]
            mod tests;
        }
    }
    #[cfg(test)]
    #[cfg(any(test, target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)]
    #[path = "."]
    pub mod frame_cap {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::frame_cap::*;
        #[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ),
))]
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "surface/frame_cap_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod hidden_drawable {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::hidden_drawable::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "surface/hidden_drawable_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod launch_display {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::launch_display::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "surface/launch_display_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod launch_drawables {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::launch_drawables::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "surface/launch_drawables_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod loop_frame {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::loop_frame::*;
        #[cfg(test)]
        #[path = "surface/loop_frame_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod metal_alpha {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::metal_alpha::*;
        #[allow(unused_imports)]
        use rune_runtime::native_view::{NativeViewDraw, NativeViewPlacement};
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "surface/metal_alpha_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod native {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::native::*;
        #[cfg(target_os = "macos")]
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[cfg(all(test, target_os = "macos"))]
        #[path = "surface/native_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod pacing {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::pacing::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use crate::frame::surface_stats::SurfaceMeter;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use crate::render::Gpu;
        #[cfg(test)]
        #[allow(unused_imports)]
        use crate::runtime::Runtime;
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "surface/pacing_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod poll_pace {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::poll_pace::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::surface::{
            TIMER_FRAME, motion_wake_wall_core, poll_wake_wall_core, timer_deadline_core,
        };
        #[cfg(test)]
        #[path = "surface/poll_pace_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod presented {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::presented::*;
        #[allow(unused_imports)]
        use rune_runtime::native_view::{NativeViewDraw, NativeViewId, NativeViewPlacement};
        #[cfg(test)]
        #[allow(unused_imports)]
        use crate::compose::Compositor;
        #[allow(unused_imports)]
        use crate::runtime::{Runtime, RuntimeCore};
        #[allow(unused_imports)]
        use visible::{no_visible_dirty_image, visible_instances_digest};
        #[cfg(test)]
        #[path = "surface/presented_surface_tests.rs"]
        mod surface_tests;
        #[cfg(all(test, feature = "media"))]
        #[path = "surface/presented_tests.rs"]
        mod tests;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "surface/presented_tooltip_fade_tests.rs"]
        mod tooltip_fade_tests;
    }
    #[cfg(test)]
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod redraw {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::redraw::*;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[cfg(test)]
        #[path = "surface/redraw_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod slot_wake {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::slot_wake::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicU64, Ordering};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "surface/slot_wake_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod usage {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::usage::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "surface/usage_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod win {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::surface::win::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use winit::window::Window;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::render::Gpu;
        #[allow(unused_imports)]
        use crate::window::state::FirstFrame;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::win32::covered_draw::CoveredDraw;
        #[cfg(test)]
        #[path = "surface/win_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod system_chrome {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::system_chrome::*;
    #[cfg(test)]
    #[allow(unused_imports)]
    use crate::*;
    #[cfg(test)]
    #[path = "system_chrome_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod titlebar {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::titlebar::*;
    #[cfg(test)]
    #[allow(unused_imports)]
    use crate::app::Chrome;
    #[cfg(test)]
    #[path = "titlebar/set_tests.rs"]
    mod set_tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod caption {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::titlebar::caption::*;
        #[cfg(test)]
        #[allow(unused_imports)]
        use crate::Color;
        #[cfg(test)]
        #[allow(unused_imports)]
        use crate::el::el;
        #[cfg(test)]
        #[allow(unused_imports)]
        use super::CaptionButton;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[allow(unused_imports)]
        use super::{Caption, linux};
        #[cfg(test)]
        #[allow(unused_imports)]
        use rune_el::runtime_pods::titlebar::caption::{
            ROUND_CIRCLE, no_transition, symbol_el, symbol_el_flat,
        };
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[allow(unused_imports)]
        use rune_el::runtime_pods::titlebar::caption::{
            acting, button_el, csd_border, edges, system_headerbar,
        };
        #[cfg(test)]
        #[path = "titlebar/caption_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod linux {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::titlebar::linux::*;
        #[allow(unused_imports)]
        use std::sync::Mutex;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicU64, Ordering};
        #[cfg(any(test, target_os = "linux"))]
        #[allow(unused_imports)]
        use super::CaptionButton;
        #[cfg(test)]
        #[path = "titlebar/linux_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod wake {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::wake::*;
    #[allow(unused_imports)]
    use super::*;
    #[cfg(test)]
    #[path = "wake_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "."]
pub mod wayland_wake {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::wayland_wake::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::window::AnyHost;
    #[cfg(test)]
    #[path = "wayland_wake_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(target_os = "windows")]
#[doc(hidden)]
#[path = "."]
pub mod win32 {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::win32::*;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod compositor_pace {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::win32::compositor_pace::*;
        #[allow(unused_imports)]
        use crate::platform::win32::compositor_clock::{
            self, ClockCounters, ClockSubscription,
        };
        #[allow(unused_imports)]
        use crate::platform::win32::vblank_clock::{MonitorKey, monitor_key_for_window};
        #[allow(unused_imports)]
        use crate::runtime::Waker;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::surface::{
            Win, Win32ClockKind, env_win32_compositor_clock_override, resolve_win32_pacer_clock,
        };
        #[allow(unused_imports)]
        use rune_present::pacing::compositor_clock::{
            CompositorAdmission, CompositorPacer, CompositorPacerRollback, CompositorSkip,
            FlipSequentialDecision, MAX_CONSECUTIVE_FAILURES,
        };
        #[cfg(test)]
        #[path = "win32/compositor_pace_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod cpu_frame {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::win32::cpu_frame::*;
        #[allow(unused_imports)]
        use pacing::{CpuPacing, Effect, Event, RefreshGrid};
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use winit::event_loop::ActiveEventLoop;
        #[allow(unused_imports)]
        use winit::window::Window;
        #[allow(unused_imports)]
        use super::covered_draw::CoveredDrawEvent;
        #[allow(unused_imports)]
        use super::handover::{
            CpuGpuState, CpuLastFrame, GpuJob, NeedsGpuEscalation, NeedsGpuPaint, SurfaceMode,
            Win32NeedsGpuDecision, warm_instances, win32_needs_gpu_decision,
        };
        #[allow(unused_imports)]
        use crate::frame::host_step::{Gate, RenderPrep, StepInfo};
        #[allow(unused_imports)]
        use crate::platform::win32::dib::{
            AsyncPresenter, Blit, Dib, Prefault, PresentOutcome, cpu_dib_capacity, exceeds_dib_limit,
        };
        #[allow(unused_imports)]
        use crate::platform::win32::paint_wake::{
            BlitDecision, FullBlitReasons, acknowledge_os_expose, decide_cpu_blit,
        };
        #[allow(unused_imports)]
        use crate::render::cpu_boot::{CpuPainter, NeedsGpu};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::chrome;
        #[allow(unused_imports)]
        use crate::window::cpu_first::NeedsGpuLogGate;
        #[allow(unused_imports)]
        use crate::window::cpu_first::frame_host::{
            CpuFrameBackend, CpuFrameState, CpuPaintOpts, CpuPaintOutcome, CpuWinInit, PreparedFrame,
            fill_cpu_masks, initial_cpu_render_tier, install_cpu_win, log_needs_gpu, mark_first_paint,
            note_cpu_frame_rest_with_delay, paint_cpu_buffer, run_cpu_frame, sync_cpu_win_after_create,
        };
        #[allow(unused_imports)]
        use crate::window::host::Host;
        #[allow(unused_imports)]
        use crate::window::state::{Life, Rest, rest};
        #[allow(unused_imports)]
        use crate::window::surface::{
            BackoffEvent, Native, TIMER_FRAME, Win, drawable_size, max_surface_dim, native, win,
        };
        #[allow(unused_imports)]
        use crate::window::{DriverBridge, WakeEvent};
        #[cfg(test)]
        #[path = "win32/cpu_frame_tests.rs"]
        mod tests;
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod pacing {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::win32::cpu_frame::pacing::*;
            #[allow(unused_imports)]
            use crate::time::Instant;
            #[allow(unused_imports)]
            use crate::window::poll_pace::{self, VSyncGrid};
            #[cfg(test)]
            #[path = "win32/cpu_frame/pacing_tests.rs"]
            mod tests;
        }
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod handover {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::win32::handover::*;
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
        #[cfg(test)]
        #[path = "win32/handover_tests.rs"]
        mod tests;
        #[cfg(test)]
        #[path = "win32/handover_gpu_tests.rs"]
        mod gpu_tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod look {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::win32::look::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::state::Life;
        #[cfg(test)]
        #[path = "win32/look_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod modal_tick {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::win32::modal_tick::*;
        #[allow(unused_imports)]
        use crate::platform::win32::{ModalDemand, hwnd, set_modal_tick_demand, set_pending_surface_resize};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::host::Host;
        #[allow(unused_imports)]
        use crate::window::surface::Redraw;
        #[cfg(test)]
        #[path = "win32/modal_tick_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod post_frame_machine {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::win32::post_frame_machine::*;
        #[allow(unused_imports)]
        use core::time::Duration;
        #[cfg(test)]
        #[path = "win32/post_frame_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod present_time {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::win32::present_time::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use rune_gpu::win_com::{
            DXGI_ERROR_FRAME_STATISTICS_DISJOINT, DXGI_ERROR_UNSUPPORTED, DXGI_FRAME_STATISTICS,
            DXGI_FRAME_STATISTICS_MEDIA, DxWrapper, IDXGISwapChain3, IDXGISwapChainMedia,
        };
        #[allow(unused_imports)]
        use rune_win32::Win32::System::Performance::{
            QueryPerformanceCounter, QueryPerformanceFrequency,
        };
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "win32/present_time_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod resize_sync {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::win32::resize_sync::*;
        #[allow(unused_imports)]
        use gpu::{DragDevice, DragSlot, DragTargetRing, SharedDragTarget};
        #[allow(unused_imports)]
        use present::DxgiDragSwapChain;
        #[allow(unused_imports)]
        use crate::machine::Seq;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "win32/resize_sync/entry_tests.rs"]
        mod entry_tests;
        #[cfg(test)]
        #[path = "win32/resize_sync/preprime_tests.rs"]
        mod preprime_tests;
        #[cfg(test)]
        #[path = "win32/resize_sync/tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod slot {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::win32::slot::*;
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
        #[cfg(test)]
        #[path = "win32/slot_tests.rs"]
        #[allow(unsafe_code)]
        mod tests;
        #[cfg(test)]
        #[path = "win32/slot_tp_tests.rs"]
        mod tp_tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod alpha {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::win32::alpha::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use rune_runtime::native_view::{NativeViewDraw, NativeViewPlacement};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[cfg(test)]
        #[path = "win32/alpha_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(feature = "media")]
    #[doc(hidden)]
    #[path = "."]
    pub mod video_layer {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::win32::video_layer::*;
        #[allow(unused_imports)]
        use crate::native_surface::{NativeSurface, SurfaceDraw, place};
        #[allow(unused_imports)]
        use crate::platform::win32::dcomp_handover::Handover;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::video::{LayerStatus, LayerSurface};
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use rune_gpu::win_com::IDCompositionVisual;
        #[cfg(test)]
        #[path = "win32/video_layer_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod wm_state {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::wm_state::*;
    #[cfg(test)]
    #[allow(unused_imports)]
    use crate::*;
    #[cfg(test)]
    #[path = "wm_state_tests.rs"]
    mod tests;
}
