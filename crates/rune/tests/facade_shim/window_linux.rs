// Split `window::linux` facade module mounted by `tests` harness.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::window::linux::*;
#[doc(hidden)]
#[path = "../../src/window"]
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
#[path = "../../src/window"]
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
