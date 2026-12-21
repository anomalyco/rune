// Shared `window` module-level imports mirroring `crates/rune/src/window/mod.rs` under
// `cfg(test)` so split `window` harnesses resolve `super::*` identically.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::window::*;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::time::Instant;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use std::sync::Weak;
#[allow(unused_imports)]
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
#[allow(unused_imports)]
use std::time::Duration;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use std::{cell::RefCell, rc::Rc};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::application::ApplicationHandler;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::event::{MouseButton, TouchPhase};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::event::{StartCause, WindowEvent};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use raw_window_handle::HasWindowHandle;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::window::Window;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::window::WindowId;
#[allow(unused_imports)]
use crate::app::WindowRequest;
#[allow(unused_imports)]
use crate::el::Tx;
#[cfg(all(test, target_os = "linux", feature = "test-gpu-noop"))]
#[allow(unused_imports)]
use crate::frame::surface_stats::SurfaceMeter;
#[allow(unused_imports)]
use crate::frame::surface_stats::SurfaceStats;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::render::Gpu;
#[allow(unused_imports)]
use crate::runtime::Runtime;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::runtime::{AppDriver, RuntimeCore};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::app::Args;
#[allow(unused_imports)]
use crate::app::Chrome;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::windows::WindowSpec;
#[allow(unused_imports)]
use crate::windows::{AnyWindowSpec, Display};
#[cfg(all(test, target_os = "linux", feature = "test-gpu-noop"))]
#[allow(unused_imports)]
use surface::acquire;
#[allow(unused_imports)]
use chrome::uses_drag_regions;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use host::Host;
#[allow(unused_imports)]
use host::setup_waker;
#[allow(unused_imports)]
use state::{WakeFacts, WakeWork};
#[allow(unused_imports)]
use surface::{SurfaceRetries, composing};
