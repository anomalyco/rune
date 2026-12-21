// Split `window::cpu_first` facade module mounted by `tests` harness.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::window::cpu_first::*;
#[path = "../../src/window/cpu_first_tests.rs"]
mod tests;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)]
#[path = "../../src/window"]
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
#[path = "../../src/window"]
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
