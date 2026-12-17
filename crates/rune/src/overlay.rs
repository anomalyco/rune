//! Compatibility shim re-exporting [`rune_host::overlay`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::overlay::*;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use std::cell::RefCell;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use std::rc::Rc;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use std::sync::Weak;
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::{Arc, Mutex};
#[cfg(test)]
#[allow(unused_imports)]
use std::time::Duration;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::dpi::LogicalSize;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::event::{StartCause, WindowEvent};
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::event_loop::ActiveEventLoop;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use winit::window::{Window, WindowId, WindowLevel};
#[cfg(test)]
#[cfg(all(test, not(target_arch = "wasm32")))]
#[allow(unused_imports)]
use crate::el::El;
#[cfg(test)]
#[allow(unused_imports)]
use crate::el::{Align, Tx};
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::frame::clock::FrameClock;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::render::{Gpu, Renderer};
#[cfg(test)]
#[cfg(all(test, not(target_arch = "wasm32")))]
#[allow(unused_imports)]
use crate::runtime::Cx;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::runtime::RuntimeCore;
#[cfg(test)]
#[allow(unused_imports)]
use crate::runtime::Waker;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::time::Instant;
#[cfg(test)]
#[cfg(target_os = "windows")]
#[allow(unused_imports)]
use crate::window::slot::{Slot, SlotWake, Take};
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::window::{AnyHost, WakeEvent};
#[cfg(test)]
#[allow(unused_imports)]
use crate::{DisplayTarget, OverlayInput, OverlayPlacement, OverlaySupport};
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::{KeyPolicy, OverlayOptions};
#[cfg(test)]
#[cfg(test)]
#[allow(unused_imports)]
use crate::app::AppSpec;
#[cfg(test)]
#[cfg(test)]
#[allow(unused_imports)]
use crate::compose::{Compositor, Frame};
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::window::retire::Retire;
#[cfg(test)]
#[cfg(test)]
#[allow(unused_imports)]
use app::Overlay;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use app::OverlayApp;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use frame::{OverlayRenderArgs, idle_after, render_frame};
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use placement::{monitor, position};
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use presence::{Presence, Release};
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "overlay/retire_tests.rs"]
mod retire_tests;
#[cfg(test)]
#[path = "overlay/availability_tests.rs"]
mod availability_tests;
#[cfg(test)]
#[path = "overlay/tests.rs"]
mod tests;
#[cfg(test)]
#[path = "overlay/rest_tests.rs"]
mod rest_tests;
#[cfg(test)]
#[path = "overlay/state_walk_tests.rs"]
mod state_walk_tests;
#[cfg(all(test, target_os = "macos"))]
#[path = "overlay/lost_release_tests.rs"]
mod lost_release_tests;
#[cfg(test)]
#[path = "overlay/drag_out_tests.rs"]
mod drag_out_tests;
#[cfg(test)]
#[path = "overlay/fade_tests.rs"]
mod fade_tests;
#[cfg(test)]
#[path = "overlay/handle_tests.rs"]
mod handle_tests;
#[cfg(test)]
#[path = "overlay/occlusion_tests.rs"]
mod occlusion_tests;
#[cfg(test)]
#[path = "overlay/reveal_tests.rs"]
mod reveal_tests;
#[cfg(test)]
#[path = "overlay/wake_tests.rs"]
mod wake_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "overlay/follow_pointer_tests.rs"]
mod follow_pointer_tests;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod after_hidden {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::after_hidden::*;
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[cfg(test)]
    #[path = "after_hidden_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod after_presented {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::after_presented::*;
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    use crate::PresentedOutcome;
    #[allow(unused_imports)]
    use crate::frame::after_presented::WaitKind;
    #[allow(unused_imports)]
    use crate::window::DriverBridge;
    #[cfg(test)]
    #[path = "after_presented_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod app {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::app::*;
    #[allow(unused_imports)]
    use std::collections::VecDeque;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use super::frame::OverlayRenderArgs;
    #[allow(unused_imports)]
    use super::requests::{AfterCommitted, AfterHidden, AfterPresented};
    #[allow(unused_imports)]
    use super::{Availability, CommittedOutcome, Shared};
    #[allow(unused_imports)]
    use crate::compose::Compositor;
    #[allow(unused_imports)]
    use crate::el::Tx;
    #[allow(unused_imports)]
    use crate::runtime::{AppDriver, Runtime, RuntimeCore, Waker};
    #[allow(unused_imports)]
    use crate::window::DriverBridge;
    #[allow(unused_imports)]
    #[cfg(test)]
    pub(crate) use harness_tests::Overlay;
    #[cfg(test)]
    #[path = "app/harness_tests.rs"]
    mod harness_tests;
    #[cfg(all(
    test,
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
    #[path = "clipboard_tests.rs"]
    #[allow(unsafe_code)]
    mod clipboard_tests;
    #[cfg(test)]
    #[path = "primary_selection_tests.rs"]
    mod primary_selection_tests;
    #[cfg(test)]
    #[path = "app_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "overlay"]
pub mod committed {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::committed::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use std::collections::VecDeque;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use super::*;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "committed_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod cpu {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::cpu::*;
    #[cfg(any(target_os = "windows", test))]
    #[allow(unused_imports)]
    use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene, Target};
    #[cfg(any(target_os = "windows", test))]
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[allow(unused_imports)]
    use crate::RendererKind;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::platform::win32::layered::{LayeredPresenter, LayeredSeam};
    #[cfg(all(test, not(target_os = "windows")))]
    #[allow(unused_imports)]
    use crate::platform::win32_layered::{LayeredPresenter, LayeredSeam};
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::platform::win32::backdrop::BackdropInputs as WinBackdropInputs;
    #[cfg(all(test, not(target_os = "windows")))]
    #[allow(unused_imports)]
    use crate::platform::win32_backdrop::BackdropInputs as WinBackdropInputs;
    #[cfg(test)]
    #[path = "cpu_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod draw {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::draw::*;
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    use crate::window::DriverBridge;
    #[allow(unused_imports)]
    use crate::frame::host_step;
    #[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[allow(unused_imports)]
    use warm::{deliver_layer_ime, sync_layer_ime};
    #[cfg(test)]
    #[allow(unused_imports)]
    use warm::layer_resize_scale;
    #[cfg(test)]
    #[path = "draw_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod file_dialog {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::file_dialog::*;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use winit::event_loop::ActiveEventLoop;
    #[allow(unused_imports)]
    use super::{OverlayApp, OverlayCore};
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[allow(unused_imports)]
    use crate::window::DriverBridge;
    #[cfg(test)]
    #[path = "file_dialog_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod frame {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::frame::*;
    #[allow(unused_imports)]
    use super::app::OverlayApp;
    #[allow(unused_imports)]
    use super::{Backing, Live};
    #[allow(unused_imports)]
    use crate::window::DriverBridge;
    #[allow(unused_imports)]
    use crate::frame::clock::FrameClock;
    #[allow(unused_imports)]
    use crate::render::{Gpu, Renderer};
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(test)]
    #[allow(unused_imports)]
    use crate::window::Presented;
    #[cfg(test)]
    #[path = "frame_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod gpu_loss {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::gpu_loss::*;
    #[allow(unused_imports)]
    use std::sync::{Arc, Weak, atomic::Ordering};
    #[allow(unused_imports)]
    use super::{Availability, OverlayApp, OverlayCore};
    #[allow(unused_imports)]
    use crate::render::loss_latch::GpuFailureKind;
    #[cfg(test)]
    #[path = "gpu_loss_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod input {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::input::*;
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    use crate::window::DriverBridge;
    #[cfg(test)]
    #[path = "hold_tests.rs"]
    mod hold_tests;
    #[cfg(test)]
    #[path = "input_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod native {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::overlay::input::native::*;
        #[allow(unused_imports)]
        use std::borrow::Cow;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::window::DriverBridge;
        #[cfg(test)]
        #[path = "input/native_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod keys {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::keys::*;
    #[allow(unused_imports)]
    use super::requests::{KeyRequest, Visibility};
    #[allow(unused_imports)]
    use crate::{KeyPolicy, OverlaySupport};
    #[cfg(test)]
    #[path = "keys_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod layer_configure {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::layer_configure::*;
    #[allow(unused_imports)]
    use super::*;
    #[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[allow(unused_imports)]
    use crate::platform::layer_shell_machine::scale::SurfaceScale;
    #[cfg(test)]
    #[path = "layer_configure_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod lifetime {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::lifetime::*;
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    use crate::window::DriverBridge;
    #[cfg(test)]
    #[path = "lifetime_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "fit_tests.rs"]
    mod fit_tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "overlay"]
pub mod options {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::options::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::window::shell_hooks::OnMaterials;
    #[allow(unused_imports)]
    use crate::{Align, Cx, El, ScreenEdge};
    #[cfg(test)]
    #[path = "options_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod placement {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::placement::*;
    #[allow(unused_imports)]
    use winit::dpi::PhysicalPosition;
    #[allow(unused_imports)]
    use winit::event_loop::ActiveEventLoop;
    #[allow(unused_imports)]
    use super::{Placement, ScreenEdge, options};
    #[allow(unused_imports)]
    use crate::el::Align;
    #[allow(unused_imports)]
    use crate::{DisplayTarget, OverlayOptions, OverlayPlacement};
    #[cfg(test)]
    #[path = "placement_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod pointer_inject {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::pointer_inject::*;
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    use crate::window::DriverBridge;
    #[allow(unused_imports)]
    use crate::input::host_events;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::{Mods, PointerButton, PointerInput, WheelDelta};
    #[cfg(test)]
    #[path = "pointer_inject_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod presence {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::presence::*;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(test)]
    #[path = "presence_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "overlay"]
pub mod sizing {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::sizing::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use super::options::{sanitize_coord, sanitize_dim};
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::OverlayPlacement;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "sizing_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod toplevel {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::toplevel::*;
    #[allow(unused_imports)]
    use super::*;
    #[cfg(test)]
    #[path = "toplevel_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "overlay"]
pub mod wayland_layer {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::wayland_layer::*;
    #[allow(unused_imports)]
    use crate::overlay::OverlaySpec;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use crate::overlay::Placement;
    #[allow(unused_imports)]
    use crate::{OverlayPlacement, ScreenEdge};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "wayland_layer_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
#[path = "overlay"]
pub mod xwayland {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::xwayland::*;
    #[allow(unused_imports)]
    use super::*;
    #[cfg(test)]
    #[path = "xwayland_tests.rs"]
    mod tests;
}
