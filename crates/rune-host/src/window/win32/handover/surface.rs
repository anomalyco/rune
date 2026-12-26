//! A Windows window surface mode: GPU, CPU or handing over, and its swap-chain alpha policy.

#[cfg(target_os = "windows")]
use super::*;

/// Where a window's frames go. Windows that need the GPU from their first frame (a compositor,
/// a translucent window, an overlay) are `Gpu` from the start, as on every other platform.
#[cfg(target_os = "windows")]
#[derive(Default)]
#[doc(hidden)] pub enum SurfaceMode {
    #[default]
    Gpu,
    /// The CPU renderer draws; `job` is the GPU being made for it.
    Cpu { cpu: Cpu, job: GpuJob },
    /// The GPU's swap chain is on the window's visual, uncommitted. The next frame is drawn by
    /// both renderers, and then nothing is drawn until the GPU has finished it (`done`): a
    /// window that animates would otherwise replace it every frame and never hand over. The turn
    /// that finds it done commits. `readback` is that frame's pixels on their way back, to count
    /// how many differ from the CPU's.
    /// `since`: when the GPU came; `nudged`: when a frame was last asked for, while none has been
    /// drawn by both (`Host::watch_handover`); `done`'s instant: when that frame was submitted.
    /// `paused`: input or async font fallbacks interrupted an in-flight submission; the CPU draws
    /// the pending work and then the GPU retries the updated frame (the visual stays uncommitted
    /// until then so DWM keeps showing the CPU's frames).
    HandingOver { cpu: Cpu, handover: Handover, done: Option<(Arc<AtomicBool>, Instant)>, readback: Option<Readback>, since: Instant, nudged: Option<Instant>, tries: u8, paused: bool },
    /// The GPU draws through the committed visual, which lives as long as the window's surface.
    Handed { handover: Handover },
    /// The GPU's swap chain was made again (a lost device) on the same visual: committed once its
    /// first frame has presented and finished (`Host::draw`).
    Rebinding { handover: Handover },
}

/// A GPU frame copied into a buffer the CPU can read: rows `row` bytes apart, `size` pixels.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub struct Readback {
    #[doc(hidden)] pub buffer: rune_gpu::Buffer,
    #[doc(hidden)] pub row: u32,
    #[doc(hidden)] pub size: (u32, u32),
}

/// The GPU a CPU window is waiting for. Every step has a deadline (`Host::watch_handover`), and
/// every way it ends is logged: handed over (`gpu.window.handed`), or failed with a reason
/// (`gpu.window.failed`, note `gpu.window.why`) and tried again after `RETRY_AFTER`, `TRIES`
/// times in all, then the CPU for good.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub enum GpuJob {
    /// Not started: the first frame isn't out yet, or a failed try (`tries` so far) waits for
    /// `retry_at`.
    Waiting { tries: u8, retry_at: Option<Instant> },
    /// Automatic idle handover skipped because only software adapters (WARP) exist on this
    /// machine. Never retries on idle; transitions to urgent `Building` when a frame hits
    /// `NeedsGpu`.
    SoftwareDeferred,
    /// Being made on `thread` since `since`; it reports through `slot`. `raised`: the thread runs
    /// at normal priority now (`RAISE_AFTER`). `latest`: the last CPU frame's instances, which the
    /// thread draws once before it reports (`warm_frame`). `animating`: the last CPU frame moved
    /// something. `ready`: since when the GPU has waited for a frame that doesn't (`gpu_ready`).
    /// `urgent`: started or escalated by a frame waiting for the GPU (bypasses `QUIET_WAIT`).
    /// `allow_software`: whether a software adapter (WARP) may be accepted if hardware fails;
    /// false for automatic idle and cosmetic-only hardware probes, true for hard `NeedsGpu`
    /// escalation or explicit adapter overrides.
    Building { slot: Arc<Mutex<Option<PrepareOutcome>>>, latest: Arc<Mutex<super::WarmInstances>>, thread: std::thread::JoinHandle<()>, since: Instant, raised: bool, tries: u8, animating: bool, ready: Option<Instant>, urgent: bool, allow_software: bool },
    /// It failed `TRIES` times: the window stays on the CPU.
    Failed,
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub type PrepareOutcome = PrepareResult<Box<Prepared>>;

/// What the GPU thread makes for a window. `handover` is `Some` on DirectComposition and
/// `None` when `WGPU_DX12_PRESENTATION_SYSTEM=hwnd` or automatic WARP fallback selects a plain
/// HWND swap chain (opaque only).
/// Fields drop in order: `renderer` and `surface` before `handover` and `gpu`.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub struct Prepared {
    #[doc(hidden)] pub renderer: Renderer,
    #[doc(hidden)] pub surface: rune_gpu::Surface<'static>,
    #[doc(hidden)] pub config: rune_gpu::SurfaceConfiguration,
    #[doc(hidden)] pub handover: Option<Handover>,
    #[doc(hidden)] pub gpu: Arc<Gpu>,
}

// SAFETY: wgpu's objects are `Send`; a new `Renderer` has no native surface renderer (the one
// part that isn't), and `Handover` is used by one thread at a time.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
unsafe impl Send for Prepared {}

#[cfg(target_os = "windows")]
impl SurfaceMode {
    /// Whether the CPU renderer draws this window's frames now.
    #[doc(hidden)] pub fn cpu_draws(&self) -> bool { matches!(self, SurfaceMode::Cpu { .. } | SurfaceMode::HandingOver { .. }) }

    /// Drains, detaches the worker-owned memory DC, and joins any active Win32 CPU present worker
    /// strictly before `DestroyWindow` or fast-exit window teardown.
    #[doc(hidden)] pub fn shutdown_cpu_presenter(&mut self) {
        match self {
            SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. } => {
                cpu.presenter.shutdown_free_later();
            }
            SurfaceMode::Gpu | SurfaceMode::Handed { .. } | SurfaceMode::Rebinding { .. } => {}
        }
    }

    /// Consumes any pending off-thread Win32 CPU `BitBlt` failure wake and latches `backing_lost`
    /// so the next draw recovers with a full synchronous `Blit::All`.
    #[doc(hidden)] pub fn take_cpu_present_failed_wake(&mut self) -> bool {
        match self {
            SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. } => {
                if cpu.presenter.take_failed_wake() {
                    cpu.backing_lost = true;
                    true
                } else {
                    false
                }
            }
            SurfaceMode::Gpu | SurfaceMode::Handed { .. } | SurfaceMode::Rebinding { .. } => false,
        }
    }

    /// Mutable access to the active CPU painter for rest/trim layer-cache reclamation (skipped
    /// during `HandingOver`, when the GPU renderer owns `resident_caches`).
    #[doc(hidden)] pub fn cpu_painter_mut(&mut self) -> Option<&mut crate::render::cpu_boot::CpuPainter> {
        match self {
            SurfaceMode::Cpu { cpu, .. } => Some(&mut cpu.painter),
            SurfaceMode::Gpu | SurfaceMode::HandingOver { .. } | SurfaceMode::Handed { .. } | SurfaceMode::Rebinding { .. } => None,
        }
    }

    /// The visual a handed-over window's swap chain goes on.
    #[doc(hidden)] pub fn visual(&self) -> Option<*mut std::ffi::c_void> {
        match self {
            SurfaceMode::Handed { handover } | SurfaceMode::Rebinding { handover } => Some(handover.visual()),
            SurfaceMode::Gpu | SurfaceMode::Cpu { .. } | SurfaceMode::HandingOver { .. } => None,
        }
    }

    /// The DirectComposition tree of a handed-over window, for a playing clip's own layer
    /// (`video_layer`).
    #[doc(hidden)] pub fn handover(&self) -> Option<&Handover> {
        match self {
            SurfaceMode::Handed { handover } | SurfaceMode::Rebinding { handover } => Some(handover),
            SurfaceMode::Gpu | SurfaceMode::Cpu { .. } | SurfaceMode::HandingOver { .. } => None,
        }
    }

    #[cfg(feature = "windows-system-material")]
    #[doc(hidden)] pub fn handover_mut(&mut self) -> Option<&mut Handover> {
        match self {
            SurfaceMode::Handed { handover } | SurfaceMode::Rebinding { handover } => Some(handover),
            SurfaceMode::Gpu | SurfaceMode::Cpu { .. } | SurfaceMode::HandingOver { .. } => None,
        }
    }

    /// Fast, zero-COM check for whether any owned `Handover` has already been marked invalid.
    #[doc(hidden)] pub fn handover_invalidated(&self) -> bool {
        self.handover().is_some_and(Handover::is_invalidated)
    }

    /// Queries `IDCompositionDevice::CheckDeviceState` on any owned `Handover`. Returns `true`
    /// when no `Handover` is owned (plain HWND or CPU surface).
    #[doc(hidden)] pub fn is_handover_valid(&self) -> bool {
        self.handover().is_none_or(Handover::is_device_valid)
    }

    /// Snapshot of an owned `Handover`'s device validity, target slot, and monotonic generation.
    #[doc(hidden)] pub fn handover_status(&self) -> Option<crate::window::host::create::HandoverStatus> {
        self.handover().map(|handover| crate::window::host::create::HandoverStatus {
            valid: handover.is_device_valid(),
            topmost: handover.topmost(),
            generation: handover.generation(),
        })
    }

    /// Marks an owned `Handover` invalid so the next recovery tears it down and reconstructs a
    /// fresh composition device/target instead of reusing a broken visual.
    #[doc(hidden)] pub fn invalidate_handover(&self) {
        if let Some(handover) = self.handover() {
            handover.invalidate();
        }
    }

    /// Detaches and returns an owned `Handover`, resetting `self` to `SurfaceMode::Gpu` so the
    /// caller can drop the old-generation COM objects in order before creating a replacement
    /// target or plain HWND swap chain.
    #[doc(hidden)] pub fn take_handover(&mut self) -> Option<Handover> {
        match self {
            SurfaceMode::Handed { .. } | SurfaceMode::Rebinding { .. } => {
                match std::mem::take(self) {
                    SurfaceMode::Handed { handover } | SurfaceMode::Rebinding { handover } => Some(handover),
                    SurfaceMode::Gpu | SurfaceMode::Cpu { .. } | SurfaceMode::HandingOver { .. } => unreachable!(),
                }
            }
            SurfaceMode::Gpu | SurfaceMode::Cpu { .. } | SurfaceMode::HandingOver { .. } => None,
        }
    }

    /// Installs a freshly constructed `Handover` in `Rebinding` state so it commits only once the
    /// replacement swap chain presents its first valid frame.
    #[doc(hidden)] pub fn install_rebinding(&mut self, handover: Handover) {
        *self = SurfaceMode::Rebinding { handover };
    }

    /// A new swap chain went on the handed-over window's visual (`Host::reattach`).
    #[doc(hidden)] pub fn rebind(&mut self) {
        if let SurfaceMode::Handed { .. } = self {
            let SurfaceMode::Handed { handover } = std::mem::take(self) else { unreachable!() };
            *self = SurfaceMode::Rebinding { handover };
        }
    }
}

#[cfg(target_os = "windows")]
impl Win {
    /// When the hand-over next has something to do (`Host::watch_handover`).
    #[doc(hidden)] pub fn handover_deadline(&self, now: Instant) -> Option<Instant> {
        match &self.native.mode {
            SurfaceMode::Cpu { job: GpuJob::Building { ready: Some(at), urgent: false, .. }, .. } => Some(*at + QUIET_WAIT),
            SurfaceMode::Cpu { job: GpuJob::Building { since, raised: false, .. }, .. } => Some(*since + RAISE_AFTER),
            SurfaceMode::Cpu { job: GpuJob::Building { since, .. }, .. } => Some(*since + BUILD_SLOW).filter(|&at| at > now),
            SurfaceMode::HandingOver { done: None, since, nudged, .. } => Some(nudged.unwrap_or(*since) + NUDGE_EVERY),
            SurfaceMode::HandingOver { done: Some((_, at)), .. } => Some(*at + FINISH_LIMIT),
            SurfaceMode::Cpu { job: GpuJob::Waiting { retry_at, .. }, .. } => retry_at.filter(|&at| at > now),
            SurfaceMode::Cpu { job: GpuJob::SoftwareDeferred | GpuJob::Failed, .. } | SurfaceMode::Gpu | SurfaceMode::Handed { .. } | SurfaceMode::Rebinding { .. } => None,
        }
    }
}

/// Whether the window's swap chain composites premultiplied for good, so the display's refresh
/// rate doesn't follow its presents. With G-SYNC in windowed mode (NVIDIA's, off by default) the
/// display refreshes when the focused window presents an opaque flip-model or DirectComposition
/// swap chain, so lone presents (a hover) swing the rate, and many OLED panels' brightness with it
/// (an issue filed on that hardware). A premultiplied DirectComposition swap chain keeps G-SYNC
/// off (measured there). It costs DWM a blend of the regions the window
/// presents, and nothing while it rests. A fixed-rate display (blade's Iris panel) needs nothing:
/// its refresh doesn't depend on who presents.
#[doc(hidden)] pub const fn vrr_guard(vendor: u32) -> bool { vendor == 0x10DE }

/// Initial swap-chain alpha mode override for opaque Windows DirectComposition surfaces on NVIDIA
/// adapters (`vrr_guard`): selects `PreMultiplied` at initial configuration whenever the surface
/// supports it so the swap chain never starts opaque (`Auto`) and never requires a late rebind on
/// the first redraw.
#[doc(hidden)] pub const fn vrr_alpha_mode(
    vendor: u32,
    translucent: Option<rune_gpu::CompositeAlphaMode>,
) -> Option<rune_gpu::CompositeAlphaMode> {
    if vrr_guard(vendor) && matches!(translucent, Some(rune_gpu::CompositeAlphaMode::PreMultiplied)) {
        Some(rune_gpu::CompositeAlphaMode::PreMultiplied)
    } else {
        None
    }
}

/// Whether `VideoLayers` holds the swap chain in `PreMultiplied` alpha rather than downgrading
/// back to `Opaque` after `OPAQUE_AFTER`: true for transparent windows (whose swap-chain alpha
/// mode is fixed by window transparency) and NVIDIA DirectComposition surfaces (`vrr_guard`),
/// whenever the configured surface actually composites `PreMultiplied`.
#[doc(hidden)] pub const fn hold_premultiplied(
    transparent: bool,
    vendor: u32,
    alpha_mode: rune_gpu::CompositeAlphaMode,
) -> bool {
    (transparent || vrr_guard(vendor))
        && matches!(alpha_mode, rune_gpu::CompositeAlphaMode::PreMultiplied)
}
