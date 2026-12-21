// Split `overlay` facade module included by `render_core.rs`.

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/overlay"]
pub mod overlay {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::overlay::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use std::cell::RefCell;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use std::rc::Rc;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use std::sync::Weak;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::dpi::LogicalSize;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::event::{StartCause, WindowEvent};
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::event_loop::ActiveEventLoop;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use winit::window::{Window, WindowId, WindowLevel};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[allow(unused_imports)]
    use crate::el::El;
    #[allow(unused_imports)]
    use crate::el::{Align, Tx};
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::frame::clock::FrameClock;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::render::{Gpu, Renderer};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[allow(unused_imports)]
    use crate::runtime::Cx;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[allow(unused_imports)]
    use crate::runtime::Waker;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(target_os = "windows")]
    #[allow(unused_imports)]
    use crate::window::slot::{Slot, SlotWake, Take};
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::window::{AnyHost, WakeEvent};
    #[allow(unused_imports)]
    use crate::{DisplayTarget, OverlayInput, OverlayPlacement, OverlaySupport};
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::{KeyPolicy, OverlayOptions};
    #[allow(unused_imports)]
    use crate::app::AppSpec;
    #[allow(unused_imports)]
    use crate::compose::{Compositor, Frame};
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use crate::window::retire::Retire;
    #[allow(unused_imports)]
    use app::Overlay;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use app::OverlayApp;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use frame::{OverlayRenderArgs, idle_after, render_frame};
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use placement::{monitor, position};
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[allow(unused_imports)]
    use presence::{Presence, Release};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "retire_tests.rs"]
    mod retire_tests;
    #[path = "availability_tests.rs"]
    mod availability_tests;
    #[path = "tests.rs"]
    mod tests;
    #[path = "rest_tests.rs"]
    mod rest_tests;
    #[path = "state_walk_tests.rs"]
    mod state_walk_tests;
    #[cfg(all(test, target_os = "macos"))]
    #[path = "lost_release_tests.rs"]
    mod lost_release_tests;
    #[path = "drag_out_tests.rs"]
    mod drag_out_tests;
    #[path = "fade_tests.rs"]
    mod fade_tests;
    #[path = "handle_tests.rs"]
    mod handle_tests;
    #[path = "occlusion_tests.rs"]
    mod occlusion_tests;
    #[path = "reveal_tests.rs"]
    mod reveal_tests;
    #[path = "wake_tests.rs"]
    mod wake_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "follow_pointer_tests.rs"]
    mod follow_pointer_tests;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod after_hidden {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::overlay::after_hidden::*;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[path = "after_hidden_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "after_presented_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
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
        pub(crate) use harness_tests::Overlay;
        #[path = "app/harness_tests.rs"]
        mod harness_tests;
        #[cfg(all(
            test,
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            ))]
        #[allow(unsafe_code)]
        #[path = "clipboard_tests.rs"]
        mod clipboard_tests;
        #[path = "primary_selection_tests.rs"]
        mod primary_selection_tests;
        #[path = "app_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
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
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "cpu_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[allow(unused_imports)]
        use warm::layer_resize_scale;
        #[path = "draw_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "file_dialog_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[allow(unused_imports)]
        use crate::window::Presented;
        #[path = "frame_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod gpu_loss {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::overlay::gpu_loss::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, Weak, atomic::Ordering};
        #[allow(unused_imports)]
        use super::{Availability, OverlayApp, OverlayCore};
        #[allow(unused_imports)]
        use crate::render::loss_latch::GpuFailureKind;
        #[path = "gpu_loss_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod input {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::overlay::input::*;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::window::DriverBridge;
        #[path = "hold_tests.rs"]
        mod hold_tests;
        #[path = "input_tests.rs"]
        mod tests;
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
            #[path = "input/native_tests.rs"]
            mod tests;
        }
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod keys {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::overlay::keys::*;
        #[allow(unused_imports)]
        use super::requests::{KeyRequest, Visibility};
        #[allow(unused_imports)]
        use crate::{KeyPolicy, OverlaySupport};
        #[path = "keys_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "layer_configure_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod lifetime {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::overlay::lifetime::*;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::window::DriverBridge;
        #[path = "lifetime_tests.rs"]
        mod tests;
        #[path = "fit_tests.rs"]
        mod fit_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod options {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::overlay::options::*;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        #[allow(unused_imports)]
        use crate::window::shell_hooks::OnMaterials;
        #[allow(unused_imports)]
        use crate::{Align, Cx, El, ScreenEdge};
        #[path = "options_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "placement_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "pointer_inject_tests.rs"]
        mod tests;
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod presence {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::overlay::presence::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[path = "presence_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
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
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod toplevel {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::overlay::toplevel::*;
        #[allow(unused_imports)]
        use super::*;
        #[path = "toplevel_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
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
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod xwayland {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::overlay::xwayland::*;
        #[allow(unused_imports)]
        use super::*;
        #[path = "xwayland_tests.rs"]
        mod tests;
    }
}
