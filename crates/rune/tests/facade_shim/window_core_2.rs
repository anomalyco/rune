// Split `window` facade chunk 2 included by `window_core.rs`.

#[doc(hidden)]
#[path = "."]
pub mod state {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::state::*;
    #[path = "state/covered_tests.rs"]
    mod covered_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "state/heap_trim_tests.rs"]
    mod heap_trim_tests;
    #[path = "state/wake_tests.rs"]
    mod wake_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod frame {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::state::frame::*;
        #[allow(unused_imports)]
        use rune_motion::Spring;
        #[path = "state/frame_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod hold {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::state::hold::*;
        #[allow(unused_imports)]
        use crate::*;
        #[path = "state/hold_tests.rs"]
        mod tests;
    }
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
        #[path = "state/life_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod opacity {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::state::opacity::*;
        #[allow(unused_imports)]
        use crate::*;
        #[path = "state/opacity_tests.rs"]
        mod tests;
    }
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
        #[path = "state/reopen_tests.rs"]
        mod tests;
    }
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
        #[path = "state/rest_tests.rs"]
        mod tests;
    }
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
        #[path = "state/reveal_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[path = "."]
pub mod system_chrome {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::system_chrome::*;
    #[allow(unused_imports)]
    use crate::*;
    #[path = "system_chrome_tests.rs"]
    mod tests;
}
#[doc(hidden)]
#[path = "."]
pub mod titlebar {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::titlebar::*;
    #[allow(unused_imports)]
    use crate::app::Chrome;
    #[path = "titlebar/set_tests.rs"]
    mod set_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod caption {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::titlebar::caption::*;
        #[allow(unused_imports)]
        use crate::Color;
        #[allow(unused_imports)]
        use crate::el::el;
        #[allow(unused_imports)]
        use super::CaptionButton;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[allow(unused_imports)]
        use super::{Caption, linux};
        #[allow(unused_imports)]
        use rune_el::runtime_pods::titlebar::caption::{
            ROUND_CIRCLE, no_transition, symbol_el, symbol_el_flat,
        };
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[allow(unused_imports)]
        use rune_el::runtime_pods::titlebar::caption::{
            acting, button_el, csd_border, edges, system_headerbar,
        };
        #[path = "titlebar/caption_tests.rs"]
        mod tests;
    }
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
        #[path = "titlebar/linux_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[path = "."]
pub mod wake {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::wake::*;
    #[allow(unused_imports)]
    use super::*;
    #[path = "wake_tests.rs"]
    mod tests;
}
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
    #[path = "wayland_wake_tests.rs"]
    mod tests;
}
#[cfg(target_os = "windows")]
#[doc(hidden)]
#[path = "."]
pub mod win32 {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::win32::*;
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
        #[path = "win32/compositor_pace_tests.rs"]
        mod tests;
    }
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
        #[path = "win32/cpu_frame_tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod pacing {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::win32::cpu_frame::pacing::*;
            #[allow(unused_imports)]
            use crate::time::Instant;
            #[allow(unused_imports)]
            use crate::window::poll_pace::{self, VSyncGrid};
            #[path = "win32/cpu_frame/pacing_tests.rs"]
            mod tests;
        }
    }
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
        #[path = "win32/handover_tests.rs"]
        mod tests;
        #[path = "win32/handover_gpu_tests.rs"]
        mod gpu_tests;
    }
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
        #[path = "win32/look_tests.rs"]
        mod tests;
    }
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
        #[path = "win32/modal_tick_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod post_frame_machine {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::win32::post_frame_machine::*;
        #[allow(unused_imports)]
        use core::time::Duration;
        #[path = "win32/post_frame_tests.rs"]
        mod tests;
    }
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
        #[path = "win32/present_time_tests.rs"]
        mod tests;
    }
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
        #[path = "win32/resize_sync/entry_tests.rs"]
        mod entry_tests;
        #[path = "win32/resize_sync/preprime_tests.rs"]
        mod preprime_tests;
        #[path = "win32/resize_sync/tests.rs"]
        mod tests;
    }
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
        #[allow(unsafe_code)]
        #[path = "win32/slot_tests.rs"]
        mod tests;
        #[path = "win32/slot_tp_tests.rs"]
        mod tp_tests;
    }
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
        #[path = "win32/alpha_tests.rs"]
        mod tests;
    }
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
        #[path = "win32/video_layer_tests.rs"]
        mod tests;
    }
}
#[doc(hidden)]
#[path = "."]
pub mod wm_state {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::wm_state::*;
    #[allow(unused_imports)]
    use crate::*;
    #[path = "wm_state_tests.rs"]
    mod tests;
}
