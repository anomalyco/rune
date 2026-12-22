//! Linux: the GPU made in the background for a window that opened on the CPU (`cpu_frame`), and
//! the hand-over of the window to it.
//!
//! After the first CPU frame, on the loop's first idle turn, a thread makes what a window's GPU
//! frames start from (`render::warm`: the Vulkan instance, which loads every installed driver,
//! the device, Rune's renderer), so none of that runs before the first frame or on the UI thread.
//! When it's there the UI thread makes the window's Vulkan surface and swap chain on the same
//! `wl_surface` or X11 window (`Host::reattach`, as after a lost device) and draws the next frame
//! with the GPU. The display shows the CPU's last frame until that one presents: on Wayland a
//! surface keeps its buffer until the next is committed, on X11 a window keeps its pixels.
//!
//! One side at a time may send the window's pixels to the display, and the window changes sides
//! once, at one point, on the UI thread: `SurfaceMode::switch` in `Host::gpu_ready`, before the
//! Vulkan surface is made. The switch retires the CPU's frames (`platform::cpu_frames::Retired`
//! can send nothing), so no resize, scale change, redraw, timer or input that comes after it can
//! put a CPU frame beside the driver's swap chain. On a Wayland compositor with explicit
//! synchronization that would be a protocol error, which ends the app (`platform::cpu_frames`).
//!
//! A GPU that gives no device leaves the window on the CPU, fully live, its surface untouched.
//! So does a software one (lavapipe, llvmpipe: `wgpu::DeviceType::Cpu`) under `CpuFirst::Auto`
//! with no adapter named (`WGPU_ADAPTER_NAME`): `CpuPainter` draws the same frames for a fraction
//! of its CPU time, so the window stays on the CPU (`GpuJob::SoftwareDeferred`) until a frame
//! needs what only the GPU draws, and that frame takes the software GPU.
//! A device whose surface can't be made (after the switch) gives the window back to the CPU only
//! where a surface that came and went is known to leave nothing behind (`Retired::revive`); with
//! explicit synchronization the window stays the GPU's and its surface is tried again as a lost
//! one is (`Host::replace_lost_surface`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::cpu_frame::{Cpu, RetiredCpu};
use crate::gpu::fallback::Policy;
use crate::machine::Effects;
use crate::render::{Gpu, Renderer};
use crate::time::Instant;
use crate::window::CpuFirst;
use crate::window::WakeEvent;
use crate::window::host::Host;
use crate::window::surface::Win;
use crate::window::warm_frame::{WarmInstances, warm_frame_prepared, warm_instances};

/// Where a window's frames go. Windows that need the GPU from their first frame (a translucent
/// window, a second window) are `Gpu` from the start; a visible translucent window whose
/// pre-swapchain GPU startup fails under `CpuFirst::Auto`/`Only` (automatic adapter selection)
/// falls back to `SurfaceMode::Cpu { job: GpuJob::Failed, .. }`.
#[derive(Default)]
#[doc(hidden)] pub enum SurfaceMode {
    #[default]
    Gpu,
    /// The CPU renderer draws; `job` is the GPU being made for it.
    Cpu { cpu: Cpu, job: GpuJob },
    /// The window is the GPU's (`switch`): it has the window's surface, or is making it, and draws
    /// the next frame; the display shows the CPU's last one until that presents (`handed`).
    /// `tries`: how many times a GPU was made for this window.
    Handing { cpu: RetiredCpu, tries: u8 },
}

/// The GPU a CPU window is waiting for. Every way it ends is logged: handed over
/// (`gpu.window.handed`), or failed with a reason (`gpu.window.failed`, note `gpu.window.why`)
/// and tried again after `RETRY_AFTER`, `TRIES` times in all, then the CPU for good.
#[doc(hidden)] pub enum GpuJob {
    /// Not started: the first frame isn't out yet, or a failed try (`tries` so far) waits for
    /// `retry_at`.
    Waiting { tries: u8, retry_at: Option<Instant> },
    /// Being made on a thread, which wakes the loop when it's done (`WakeEvent::GpuReady`).
    /// `latest`: what the window draws now, for the frame that thread draws once before it
    /// reports (`warm_frame`); each CPU frame leaves its own here. `pick`: what the thread found
    /// and whether a software GPU is to be left alone (`Pick`). `since`: when this build began,
    /// so `BUILD_SLOW` marks a slow background build once instead of spinning silently.
    Building { tries: u8, latest: Arc<Mutex<Latest>>, pick: Arc<Pick>, since: Instant, slow_logged: bool },
    /// The GPU made after the first frame was a software one, and the window stays on the CPU
    /// (`defers_software`). Not tried again on idle; a frame that needs the GPU takes it
    /// (`Host::start_gpu_for_needs_gpu`).
    SoftwareDeferred,
    /// It failed `TRIES` times: the window stays on the CPU.
    Failed,
}

/// A CPU frame as the GPU thread's warm frame draws it: its instances (`warm_instances`) and
/// the window's size in device pixels.
#[derive(Default)]
#[doc(hidden)] pub struct Latest {
    #[doc(hidden)] pub instances: WarmInstances,
    #[doc(hidden)] pub size: (u32, u32),
}

/// Explicit state machine shared between the background GPU thread and the UI thread for one
/// `GpuJob::Building` attempt, keeping the warm-frame decision and `gpu_ready`'s handover
/// decision in lockstep so `gpu_ready` never switches to an unwarmed software GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PickState {
    /// The worker has not yet inspected the adapter (`defer_software`: true for an automatic idle
    /// hand-over, false once a frame needs the GPU or software GPUs are allowed).
    Pending { defer_software: bool },
    /// The worker found a software adapter while `defer_software` was true and skipped
    /// `warm_frame`. `needs_gpu_arrived` records whether a `NeedsGpu` frame arrived after the
    /// worker skipped warming and before `gpu_ready` consumed the result.
    Deferred { needs_gpu_arrived: bool },
    /// The worker accepted the adapter and is running (or finished) `warm_frame` off-thread.
    Warmed,
    /// No GPU adapter was available (neither hardware nor software qualified).
    NoAdapter,
}

/// Events fed into [`step_pick`] by the GPU thread and the UI thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PickEvent {
    /// A frame hit `NeedsGpu` on the UI thread while `GpuJob::Building` is in flight.
    NeedsGpu,
    /// The GPU thread obtained a device and asks whether to run `warm_frame`.
    AdapterFound { software: bool },
    /// The idle `hardware_only` probe rejected software-only adapters before `request_device`
    /// and shader compilation (so no device was created or parked in the warm slot).
    NoHardwareAdapter,
    /// No qualifying GPU adapter was available (missing drivers or zero matching adapters).
    NoAdapter,
    /// The UI thread's `gpu_ready` consumes the finished worker's outcome.
    Ready,
}

/// Effects returned by [`step_pick`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PickEffect {
    /// GPU thread: run `warm_frame` off-thread before signalling `GpuReady`.
    RunWarmFrame,
    /// GPU thread: skip `warm_frame` (software GPU deferred on idle).
    SkipWarmFrame,
    /// UI thread (`gpu_ready`): stay on CPU in `GpuJob::SoftwareDeferred`.
    DeferSoftware,
    /// UI thread (`gpu_ready`): no GPU adapter exists; settle on CPU immediately under automatic policy.
    NoAdapter,
    /// UI thread (`gpu_ready`): switch to the warmed GPU (`SurfaceMode::switch` + `reattach`).
    SwitchToGpu,
    /// UI thread (`gpu_ready`): `NeedsGpu` arrived after the worker skipped `warm_frame`;
    /// restart `start_gpu(false)` so the worker runs `warm_frame` off-thread before switching.
    RestartForWarmFrame,
}

/// Pure transition for [`PickState`]: the warm-frame decision and `gpu_ready`'s switch decision
/// share one state, so `SwitchToGpu` is never emitted after `SkipWarmFrame`.
#[doc(hidden)] pub fn step_pick(state: &mut PickState, event: PickEvent) -> Effects<PickEffect> {
    match (*state, event) {
        (PickState::Pending { .. }, PickEvent::NeedsGpu) => {
            *state = PickState::Pending { defer_software: false };
            Effects::none()
        }
        (PickState::Deferred { .. }, PickEvent::NeedsGpu) => {
            *state = PickState::Deferred { needs_gpu_arrived: true };
            Effects::none()
        }
        (PickState::Warmed | PickState::NoAdapter, PickEvent::NeedsGpu) => Effects::none(),
        (PickState::Pending { defer_software: true }, PickEvent::AdapterFound { software: true }) => {
            *state = PickState::Deferred { needs_gpu_arrived: false };
            Effects::one(PickEffect::SkipWarmFrame)
        }
        (PickState::Pending { .. }, PickEvent::AdapterFound { .. }) => {
            *state = PickState::Warmed;
            Effects::one(PickEffect::RunWarmFrame)
        }
        (PickState::Deferred { .. } | PickState::NoAdapter, PickEvent::AdapterFound { .. }) => {
            Effects::one(PickEffect::SkipWarmFrame)
        }
        (PickState::Warmed, PickEvent::AdapterFound { .. }) => {
            Effects::one(PickEffect::RunWarmFrame)
        }
        (PickState::Pending { defer_software: true }, PickEvent::NoHardwareAdapter) => {
            *state = PickState::Deferred { needs_gpu_arrived: false };
            Effects::none()
        }
        (PickState::Pending { defer_software: false }, PickEvent::NoHardwareAdapter) => {
            *state = PickState::Deferred { needs_gpu_arrived: true };
            Effects::none()
        }
        (PickState::Pending { .. }, PickEvent::NoAdapter) => {
            *state = PickState::NoAdapter;
            Effects::none()
        }
        (
            PickState::Deferred { .. } | PickState::Warmed | PickState::NoAdapter,
            PickEvent::NoHardwareAdapter | PickEvent::NoAdapter,
        ) => Effects::none(),
        (PickState::Deferred { needs_gpu_arrived: false }, PickEvent::Ready) => {
            Effects::one(PickEffect::DeferSoftware)
        }
        (PickState::Deferred { needs_gpu_arrived: true }, PickEvent::Ready) => {
            Effects::one(PickEffect::RestartForWarmFrame)
        }
        (PickState::NoAdapter, PickEvent::Ready) => Effects::one(PickEffect::NoAdapter),
        (PickState::Warmed | PickState::Pending { .. }, PickEvent::Ready) => {
            Effects::one(PickEffect::SwitchToGpu)
        }
    }
}

/// Synchronized [`PickState`] shared between the GPU worker thread and the UI thread.
#[doc(hidden)] pub struct Pick {
    #[doc(hidden)] pub state: Mutex<PickState>,
}

impl Default for Pick {
    fn default() -> Self { Self::new(false) }
}

impl Pick {
    #[doc(hidden)] pub fn new(defer_software: bool) -> Self {
        Pick { state: Mutex::new(PickState::Pending { defer_software }) }
    }

    #[doc(hidden)] pub fn step(&self, event: PickEvent) -> Effects<PickEffect> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        step_pick(&mut state, event)
    }
}

/// Whether an idle hand-over leaves a software GPU (`wgpu::DeviceType::Cpu`) or deferred adapter
/// alone: under `CpuFirst::Auto` or `CpuFirst::Gpu` with the adapter Rune's own choice
/// (`Policy::Automatic`). A named adapter (`Policy::Pinned`) is what was asked for, and `Only`
/// starts no idle hand-over.
#[doc(hidden)] pub fn defers_software(mode: CpuFirst, policy: Policy) -> bool {
    matches!(mode, CpuFirst::Auto | CpuFirst::Gpu) && policy == Policy::Automatic
}

/// Whether [`PickEffect::NoAdapter`] settles permanently on CPU without scheduling retries: true
/// under `Policy::Automatic`, false under `Policy::Pinned` so a pinned adapter keeps retrying.
#[doc(hidden)] pub const fn no_adapter_is_permanent(policy: Policy) -> bool {
    matches!(policy, Policy::Automatic)
}

/// Whether `info` stays on the CPU renderer during an automatic Linux idle hand-over: software
/// rasterizers (`lavapipe`/`llvmpipe`) and NVIDIA Kepler GPUs running on Mesa `NVK`.
#[doc(hidden)] pub fn should_defer_adapter(info: &rune_gpu::AdapterInfo) -> bool {
    crate::gpu::pick::is_auto_deferred_info(info)
}

/// Whether an automatic Linux idle hand-over with `(mode, policy)` defers `info` onto the CPU
/// renderer instead of switching to it.
#[doc(hidden)] pub fn should_defer_handover(
    mode: CpuFirst,
    policy: Policy,
    info: &rune_gpu::AdapterInfo,
) -> bool {
    defers_software(mode, policy) && should_defer_adapter(info)
}

/// Past this, a GPU thread still making the GPU is logged as slow (it can't be stopped),
/// matching Win32's background build deadline in `window::win32::handover`.
#[doc(hidden)] pub const BUILD_SLOW: Duration = Duration::from_secs(20);
/// A failed try is made again after this long.
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// Tries in all before the window stays on the CPU.
const TRIES: u8 = 3;

/// Action produced by `SurfaceMode::watch_step` at the start of an event-loop turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WatchAction {
    /// Nothing is due right now.
    None,
    /// `GpuJob::Building` exceeded `BUILD_SLOW` for the first time: mark `gpu.window.slow`.
    MarkBuildSlow,
    /// `GpuJob::Waiting` backoff elapsed and frame 1 is ready: start a retry.
    StartRetry,
    /// A GPU attached during `SurfaceMode::Handing` was lost before presenting its first frame.
    FailLostHanding { tries: u8 },
}

/// Classification of the attached GPU device right after `reattach` in `Host::gpu_ready`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum AttachedGpuCheck {
    Healthy,
    LostTerminal,
    LostRecover,
}

#[doc(hidden)] pub const fn check_attached_gpu(gpu_lost: bool, terminal: bool) -> AttachedGpuCheck {
    if !gpu_lost {
        AttachedGpuCheck::Healthy
    } else if terminal {
        AttachedGpuCheck::LostTerminal
    } else {
        AttachedGpuCheck::LostRecover
    }
}

/// The GPU's first frame on its way back, with the CPU frame the window showed until then, to
/// count how many pixels differ (`RUNE_CPU_BOOT_DRIFT=1`).
#[doc(hidden)] pub struct Readback {
    buffer: rune_gpu::Buffer,
    row: u32,
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub cpu: Vec<u8>,
}

impl SurfaceMode {
    /// Whether the CPU renderer draws this window's frames now.
    #[doc(hidden)] pub fn cpu_draws(&self) -> bool { matches!(self, SurfaceMode::Cpu { .. }) }

    /// Commits pending double-buffered surface state (such as `xdg_toplevel` size limits) on a
    /// Wayland CPU-first window without attaching a new buffer; no-op once the GPU owns it.
    #[doc(hidden)] pub fn commit_surface(&self) {
        if let SurfaceMode::Cpu { cpu, .. } = self {
            cpu.frames.commit();
        }
    }

    /// The CPU's side of the window, while the window is the CPU's: the only way to its frames.
    #[doc(hidden)] pub fn cpu(&mut self) -> Option<&mut Cpu> {
        match self {
            SurfaceMode::Cpu { cpu, .. } => Some(cpu),
            SurfaceMode::Gpu | SurfaceMode::Handing { .. } => None,
        }
    }

    /// Mutable access to the active CPU painter for rest/trim layer-cache reclamation.
    #[doc(hidden)] pub fn cpu_painter_mut(&mut self) -> Option<&mut crate::render::cpu_boot::CpuPainter> {
        self.cpu().map(|c| &mut c.painter)
    }

    /// The one point where a window goes from the CPU to the GPU: its CPU frames are retired, and
    /// from here nothing of the CPU's reaches the display. Only a window whose GPU was being made
    /// switches; its try's number comes back.
    #[doc(hidden)] pub fn switch(&mut self) -> Option<u8> {
        let SurfaceMode::Cpu { job: GpuJob::Building { tries, .. }, .. } = self else { return None };
        let tries = *tries;
        let SurfaceMode::Cpu { cpu, .. } = std::mem::take(self) else { unreachable!("checked above") };
        *self = SurfaceMode::Handing { cpu: cpu.retire(), tries };
        Some(tries)
    }

    /// A window that switched and whose GPU surface then couldn't be made, and is gone: back to
    /// the CPU with `job`, where the display allows that (`RetiredCpu::revive`). False: it stays
    /// the GPU's.
    #[doc(hidden)] pub fn switch_back(&mut self, job: GpuJob) -> bool {
        let SurfaceMode::Handing { .. } = self else { return false };
        let SurfaceMode::Handing { cpu, tries } = std::mem::take(self) else { unreachable!("checked above") };
        match cpu.revive() {
            Ok(cpu) => {
                *self = SurfaceMode::Cpu { cpu, job };
                true
            }
            Err(cpu) => {
                *self = SurfaceMode::Handing { cpu, tries };
                false
            }
        }
    }

    /// When the hand-over next has something to do (`Host::watch_handover`).
    #[doc(hidden)] pub fn handover_deadline(&self, now: Instant) -> Option<Instant> {
        match self {
            SurfaceMode::Cpu { job: GpuJob::Building { since, slow_logged: false, .. }, .. } => {
                Some(*since + BUILD_SLOW).filter(|&at| at > now)
            }
            SurfaceMode::Cpu { job: GpuJob::Waiting { retry_at, .. }, .. } => {
                retry_at.filter(|&at| at > now)
            }
            SurfaceMode::Cpu { .. } | SurfaceMode::Gpu | SurfaceMode::Handing { .. } => None,
        }
    }

    /// Advances time- and health-driven hand-over checks at the start of a turn.
    #[doc(hidden)] pub fn watch_step(&mut self, now: Instant, first_frame_ready: bool, gpu_lost: bool) -> WatchAction {
        match self {
            SurfaceMode::Cpu { job: GpuJob::Building { since, slow_logged, .. }, .. } => {
                if !*slow_logged && now >= *since + BUILD_SLOW {
                    *slow_logged = true;
                    WatchAction::MarkBuildSlow
                } else {
                    WatchAction::None
                }
            }
            SurfaceMode::Cpu { job: GpuJob::Waiting { retry_at: Some(at), .. }, .. } => {
                if now >= *at && first_frame_ready {
                    WatchAction::StartRetry
                } else {
                    WatchAction::None
                }
            }
            SurfaceMode::Handing { tries, .. } if gpu_lost => {
                WatchAction::FailLostHanding { tries: *tries }
            }
            SurfaceMode::Cpu { .. } | SurfaceMode::Gpu | SurfaceMode::Handing { .. } => {
                WatchAction::None
            }
        }
    }
}

impl Host {
    /// The first idle turn after the window's first CPU frame: the GPU starts on its thread
    /// (`CpuFirst::Only` or `RUNE_CPU_FIRST=only`: not until a frame needs it).
    #[doc(hidden)] pub fn cpu_idle(&mut self) {
        if self.poll_gpu_loss() { return; }
        if self.gpu_owed() { self.start_gpu(self.idle_defers_software()); }
    }

    /// Whether a hand-over started on idle (or retried) leaves a software GPU alone.
    fn idle_defers_software(&self) -> bool {
        defers_software(self.effective_cpu_first(), crate::gpu::pick::env_policy())
    }

    /// A cosmetic-only `NeedsGpu` frame arrived while no GPU decision is settled yet: start a
    /// hardware-only probe (`defer = true`) if `Waiting` (respecting retry backoff mid-session),
    /// and leave an in-flight `Building` probe untouched so hardware GPUs still promote while
    /// software adapters defer cleanly into `GpuJob::SoftwareDeferred`.
    #[doc(hidden)] pub fn start_gpu_probe_hardware_only(&mut self, first_frame_ready: bool) {
        if self.poll_gpu_loss() { return; }
        let now = crate::time::now();
        let should_start = self.win.as_ref().is_some_and(|w| {
            matches!(
                w.native.mode,
                SurfaceMode::Cpu { job: GpuJob::Waiting { retry_at, .. }, .. }
                    if !first_frame_ready || retry_at.is_none_or(|at| at <= now)
            )
        });
        if should_start {
            self.start_gpu(self.idle_defers_software());
        }
    }

    /// A frame needs hard GPU content: the GPU starts now if it hasn't, software or not.
    /// A window left on the CPU by a software GPU starts again; a thread at work keeps the GPU it
    /// finds.
    #[doc(hidden)] pub fn start_gpu_for_needs_gpu(&mut self) {
        if self.poll_gpu_loss() { return; }
        let Some(w) = self.win.as_mut() else { return };
        let SurfaceMode::Cpu { job, .. } = &mut w.native.mode else { return };
        match job {
            GpuJob::Building { pick, .. } => {
                for _ in pick.step(PickEvent::NeedsGpu) {}
                return;
            }
            GpuJob::SoftwareDeferred => *job = GpuJob::Waiting { tries: 0, retry_at: None },
            GpuJob::Waiting { .. } | GpuJob::Failed => {}
        }
        self.start_gpu(false);
    }

    /// Whether the GPU is due to start now (`cpu_idle`).
    #[doc(hidden)] pub fn gpu_owed(&self) -> bool {
        let Some(w) = self.win.as_ref() else { return false };
        let SurfaceMode::Cpu { job: GpuJob::Waiting { retry_at, .. }, .. } = &w.native.mode else { return false };
        let due = w.first_frame.ready() && retry_at.is_none_or(|at| at <= crate::time::now());
        self.effective_cpu_first().gpu_owed(due)
    }

    /// Starts making the GPU for this window on a thread. `defer`: a software GPU leaves the
    /// window on the CPU (`defers_software`).
    #[doc(hidden)] pub fn start_gpu(&mut self, defer: bool) {
        if self.poll_gpu_loss() { return; }
        let Some(w) = self.win.as_ref() else { return };
        let SurfaceMode::Cpu { job: GpuJob::Waiting { tries, retry_at }, .. } = &w.native.mode else { return };
        let (tries, retried) = (*tries, retry_at.is_some());
        if retried { crate::marks::mark("gpu.window.retry"); }
        let handle = self.native_handle.clone();
        // The frame the GPU thread draws once, offscreen, before it reports: what the window
        // shows by then. In an app whose view has layers the GPU's first frame makes their
        // pipelines, and made on this thread at the hand-over they held the window still for as
        // long as the driver took (a quarter of a second on a software GPU, far more through a
        // translation layer).
        let srgb = self.app.rt().srgb_blend();
        let latest = Arc::new(Mutex::new(Latest { instances: warm_instances(&self.app.rt().instances), size: (w.config.width, w.config.height) }));
        let drawn = latest.clone();
        let pick = Arc::new(Pick::new(defer));
        let found = pick.clone();
        let finished = pick.clone();
        let frame = move |gpu: &Gpu, renderer: &mut Renderer| {
            if gpu.is_lost() || gpu.sample_removal() { return; }
            let info = gpu.adapter.get_info();
            let software = should_defer_adapter(&info);
            let run_warm = found
                .step(PickEvent::AdapterFound { software })
                .into_iter()
                .any(|e| e == PickEffect::RunWarmFrame);
            // A GPU the window won't take draws nothing for it.
            if !run_warm { return; }
            let Latest { instances, size } = std::mem::take(&mut *drawn.lock().unwrap_or_else(|e| e.into_inner()));
            // The format a window's swap chain has here (`surface_config`); GLES uses RGBA8.
            let format = match (info.backend, srgb) {
                (rune_gpu::Backend::Gl, true) => rune_gpu::TextureFormat::Rgba8Unorm,
                (rune_gpu::Backend::Gl, false) => rune_gpu::TextureFormat::Rgba8UnormSrgb,
                (_, true) => rune_gpu::TextureFormat::Bgra8Unorm,
                (_, false) => rune_gpu::TextureFormat::Bgra8UnormSrgb,
            };
            warm_frame_prepared(gpu, renderer, format, srgb, size, &instances);
            crate::marks::mark("gpu.window.warmed");
        };
        let started = crate::render::warm_gpu_then(
            self.app.compositor_features(),
            defer,
            frame,
            move |outcome| {
                match outcome {
                    crate::render::WarmOutcome::NoHardwareAdapter => {
                        for _ in finished.step(PickEvent::NoHardwareAdapter) {}
                    }
                    crate::render::WarmOutcome::NoAdapter => {
                        for _ in finished.step(PickEvent::NoAdapter) {}
                    }
                    crate::render::WarmOutcome::Ready | crate::render::WarmOutcome::Failed => {}
                }
                handle.send(WakeEvent::GpuReady);
            },
        );
        let Some(w) = self.win.as_mut() else { return };
        let SurfaceMode::Cpu { job, .. } = &mut w.native.mode else { return };
        match started {
            Ok(()) => {
                crate::marks::mark("gpu.window.start");
                *job = GpuJob::Building { tries: tries + 1, latest, pick, since: crate::time::now(), slow_logged: false };
            }
            Err(error) => self.fail_gpu(format!("its thread couldn't start: {error}"), tries + 1, false),
        }
    }

    /// The GPU thread finished. With a device, the window goes to the GPU (`SurfaceMode::switch`),
    /// its surface and swap chain are made with that device, and the next frame is the GPU's.
    /// With none, the window's surface is left alone and the CPU goes on drawing.
    #[doc(hidden)] pub fn gpu_ready(&mut self) {
        if self.poll_gpu_loss() { return; }
        let Some(w) = self.win.as_mut() else { return };
        let SurfaceMode::Cpu { job, .. } = &mut w.native.mode else { return };
        let GpuJob::Building { tries, pick, .. } = job else { return };
        let (tries, pick) = (*tries, pick.clone());
        crate::marks::mark("gpu.window.ready");
        for effect in pick.step(PickEvent::Ready) {
            match effect {
                PickEffect::DeferSoftware => {
                    // Only software adapters qualified: the CPU renderer goes on drawing the
                    // window without creating a software device or compiling shaders on idle.
                    if let SurfaceMode::Cpu { job, .. } = &mut w.native.mode {
                        *job = GpuJob::SoftwareDeferred;
                    }
                    if self.app.rt_mut().set_render_tier(Some(crate::RenderTier::SoftwareCpu)) {
                        w.request_redraw();
                    }
                    crate::marks::mark("gpu.window.software_deferred");
                    if std::env::var_os("RUNE_GPU_LOG").is_some_and(|v| v != "0") { eprintln!("rune: the GPU is software or deferred: the window stays on the CPU renderer until a frame needs the GPU"); }
                    if !w.first_frame.ready() {
                        w.request_redraw();
                    }
                    return;
                }
                PickEffect::NoAdapter => {
                    let permanent = no_adapter_is_permanent(crate::gpu::pick::env_policy());
                    return self.fail_gpu("no GPU adapter available".into(), tries, permanent);
                }
                PickEffect::RestartForWarmFrame => {
                    // NeedsGpu arrived while the idle hardware-only probe rejected software (or
                    // skipped warm_frame on a parked software GPU): restart with software allowed
                    // so the worker builds and warms layer/effect shaders off-thread before switching.
                    if let SurfaceMode::Cpu { job, .. } = &mut w.native.mode {
                        *job = GpuJob::Waiting { tries: 0, retry_at: None };
                    }
                    self.start_gpu(false);
                    return;
                }
                PickEffect::SwitchToGpu | PickEffect::RunWarmFrame | PickEffect::SkipWarmFrame => {}
            }
        }
        // Every adapter refused a device: a surface made now would only ask them again, on this
        // thread, and would put a driver on a window the CPU keeps drawing.
        if !crate::render::warm_gpu_made() { return self.fail_gpu("no GPU gave a device".into(), tries, false); }
        // The switch comes before the Vulkan surface, not after it: a driver may put its own
        // objects on the window as soon as its surface or swap chain exists.
        if w.native.mode.switch().is_none() { return; }
        crate::marks::mark("gpu.window.switched");
        // In the log where a protocol trace has it in order with the display's requests.
        if std::env::var_os("RUNE_GPU_LOG").is_some_and(|v| v != "0") { eprintln!("rune: the window is the GPU's from here: the CPU sends the display nothing more"); }
        if let Err(error) = self.reattach(crate::gpu::fallback::GpuMode::Hardware) { return self.fail_surface(error.message, tries); }
        let gpu_lost = self.gpu.as_ref().is_some_and(|(gpu, _)| gpu.is_lost() || gpu.sample_removal());
        match check_attached_gpu(gpu_lost, self.is_terminal_gpu_policy()) {
            AttachedGpuCheck::Healthy => {}
            AttachedGpuCheck::LostTerminal => {
                self.latch_loss_latch(
                    crate::render::loss_latch::GpuFailureKind::InitFailed,
                    "the GPU device was lost before handover",
                );
                return;
            }
            AttachedGpuCheck::LostRecover => {
                return self.fail_surface("the GPU device was lost before handover".into(), tries);
            }
        }
        let gpu_info = self.gpu.as_ref().map(|(gpu, _)| std::sync::Arc::new(gpu.adapter.get_info()));
        let gpu_tier = gpu_info.as_deref().map(crate::render::render_tier_for_adapter);
        if gpu_tier == Some(crate::RenderTier::SoftwareGpu) && let Some(w) = self.win.as_mut() { w.surface_retries.note_software(); }
        {
            let rt = self.app.rt_mut();
            rt.set_renderer_kind(crate::RendererKind::Gpu);
            rt.set_render_tier(gpu_tier);
        }
        self.sync_gpu_adapter_info(gpu_info);
        self.wayland_backdrop_ready();
        self.sync_window_backdrop(false);
        crate::marks::mark("gpu.window.attached");
        if let Some(w) = self.win.as_ref() { w.request_redraw(); }
    }

    /// The window switched to the GPU and its surface couldn't be made (`why`); what the try
    /// made of one is gone again (`reattach` drops it). Where the display allows, the CPU takes
    /// the window back and the GPU is tried again later (`fail_gpu`). With explicit
    /// synchronization it doesn't: the window stays the GPU's, shows the CPU's last frame, and
    /// its surface is made again as a lost one is, with that path's tries and its end
    /// (`replace_lost_surface`: the window is given up and the app told why).
    fn fail_surface(&mut self, why: String, tries: u8) {
        if self.is_terminal_gpu_policy() {
            self.latch_loss_latch(crate::render::loss_latch::GpuFailureKind::SurfaceFailed, why);
            return;
        }
        let Some(w) = self.win.as_mut() else { return };
        if w.native.mode.switch_back(GpuJob::Waiting { tries, retry_at: None }) { return self.fail_gpu(why, tries, false); }
        let msg = format!("the window's GPU surface couldn't be made; it is tried again (the compositor takes no CPU frame once a GPU surface was tried): {why}");
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
            Some(self.native_handle.key()),
            &msg,
        );
        crate::marks::mark("gpu.window.failed");
        if !crate::marks::noted("gpu.window.why") { crate::marks::note("gpu.window.why", Box::leak(why.into_boxed_str())); }
        w.surface = None;
        w.swap_generation = 0;
        w.surface_ok = false;
        self.recover_wake.disconnect();
        let old_gpu = self.gpu.take().map(|(gpu, renderer)| {
            drop(renderer);
            gpu
        });
        crate::window::host::create::evict_stale_gpu_pool(&self.gpu_pool, old_gpu.as_ref());
        self.app.release_compositor_gpu();
        drop(old_gpu);
        self.native_handle.set_gpu_adapter_info(None);
        self.shared.set_gpu_adapter_info(None);
        self.app.rt_mut().reset_shader_statuses();
        crate::window::host::create::apply_reattach_failure_render_tier(self.app.rt_mut(), false);
        w.request_redraw();
    }

    /// The GPU couldn't take over (`why`), on its `tries`th try: the window goes on with the CPU
    /// renderer, and tries again after `RETRY_AFTER`, or stays there after `TRIES` tries.
    fn fail_gpu(&mut self, why: String, tries: u8, permanent: bool) {
        let policy = if self.is_terminal_gpu_policy() { crate::GpuLossPolicy::Terminal } else { crate::GpuLossPolicy::Recover };
        if matches!(crate::window::host::gpu_loss::decide_handover_failure(policy, tries, TRIES), crate::window::host::gpu_loss::HandoverFailureAction::LatchTerminal) {
            if let Some(w) = self.win.as_mut() && let SurfaceMode::Cpu { job, .. } = &mut w.native.mode {
                *job = GpuJob::Failed;
            }
            self.latch_loss_latch(crate::render::loss_latch::GpuFailureKind::InitFailed, why);
            return;
        }
        let permanently_failed = tries >= TRIES || permanent;
        let msg = if permanent && tries < TRIES {
            format!("the window stays on the CPU renderer: {why}")
        } else {
            format!("the window stays on the CPU renderer for now (try {tries} of {TRIES}): {why}")
        };
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
            Some(self.native_handle.key()),
            &msg,
        );
        crate::marks::mark("gpu.window.failed");
        if !crate::marks::noted("gpu.window.why") { crate::marks::note("gpu.window.why", Box::leak(why.into_boxed_str())); }
        let Some(w) = self.win.as_mut() else { return };
        if let SurfaceMode::Cpu { job, .. } = &mut w.native.mode {
            *job = if !permanently_failed { GpuJob::Waiting { tries, retry_at: Some(crate::time::now() + RETRY_AFTER) } } else { GpuJob::Failed };
        }
        // If `tries >= TRIES` while `!w.first_frame.ready()`, the redraw requested below lets
        // `draw_cpu` paint degraded frame 1 when allowed, or call `give_up_surface` if frame 1
        // requires unavailable GPU-only content (such as `NativeSurface` or a non-degradable
        // blocker).
        // Whatever the try made of a surface and device goes; the display kept the CPU's frame.
        // If `reattach` already ran `rebuild_renderer_core` before a lost-device `switch_back`,
        // restore CPU glyph fills and invalidate both atlases so the CPU painter keeps drawing
        // and the next GPU try uploads everything cleanly.
        w.surface = None;
        w.swap_generation = 0;
        self.recover_wake.disconnect();
        let old_gpu = self.gpu.take().map(|(gpu, renderer)| {
            drop(renderer);
            gpu
        });
        crate::window::host::create::evict_stale_gpu_pool(&self.gpu_pool, old_gpu.as_ref());
        self.app.release_compositor_gpu();
        drop(old_gpu);
        crate::window::cpu_takes_atlases_back(self.app.rt_mut());
        self.native_handle.set_gpu_adapter_info(None);
        self.shared.set_gpu_adapter_info(None);
        {
            let rt = self.app.rt_mut();
            rt.set_renderer_kind(crate::RendererKind::Cpu);
            rt.reset_shader_statuses();
            crate::window::host::create::apply_reattach_failure_render_tier(rt, permanently_failed);
        }
        w.request_redraw();
    }

    /// At the start of a turn (`Win::handover_deadline` wakes the loop for it): marks a slow
    /// background GPU build once past `BUILD_SLOW`, retries a failed try when its backoff ends,
    /// and catches a lost GPU attached during `SurfaceMode::Handing`.
    #[doc(hidden)] pub fn watch_handover(&mut self, now: Instant) {
        if self.poll_gpu_loss() { return; }
        let gpu = self.gpu.as_ref().map(|(gpu, _)| gpu);
        let action = {
            let Some(w) = self.win.as_mut() else { return };
            let gpu_lost = matches!(w.native.mode, SurfaceMode::Handing { .. })
                && gpu.is_some_and(|gpu| gpu.is_lost() || gpu.sample_removal());
            w.native.mode.watch_step(now, w.first_frame.ready(), gpu_lost)
        };
        match action {
            WatchAction::None => {}
            WatchAction::MarkBuildSlow => {
                crate::marks::mark("gpu.window.slow");
            }
            WatchAction::StartRetry => {
                let defer = self.idle_defers_software();
                self.start_gpu(defer);
            }
            WatchAction::FailLostHanding { tries } => {
                if self.is_terminal_gpu_policy() {
                    self.latch_loss_latch(
                        crate::render::loss_latch::GpuFailureKind::InitFailed,
                        "the GPU device was lost before handover",
                    );
                } else {
                    self.fail_surface("the GPU device was lost before handover".into(), tries);
                }
            }
        }
    }
}

impl Win {
    /// When the hand-over next has something to do (`Host::watch_handover`).
    #[doc(hidden)] pub fn handover_deadline(&self, now: Instant) -> Option<Instant> {
        self.native.mode.handover_deadline(now)
    }
}

/// In the frame the GPU draws to take the window over, when the drift is asked for
/// (`RUNE_CPU_BOOT_DRIFT=1`): a copy of that frame is added to `encoder`, and comes back with
/// the CPU frame the window shows.
#[doc(hidden)] pub fn readback(l: &Win, gpu: &Gpu, encoder: &mut rune_gpu::CommandEncoder, frame: &rune_gpu::SurfaceTexture) -> Option<Readback> {
    let SurfaceMode::Handing { cpu, .. } = &l.native.mode else { return None };
    let wanted = crate::render::cpu_boot::drift_wanted() && l.config.usage.contains(rune_gpu::TextureUsages::COPY_SRC)
        && l.config.format.remove_srgb_suffix() == rune_gpu::TextureFormat::Bgra8Unorm;
    if !wanted { return None; }
    let (cpu, size) = cpu.frames.last()?;
    if size != (l.config.width, l.config.height) {
        eprintln!("rune: cpu boot drift: none to count, the window changed size as the GPU took it over");
        return None;
    }
    let (width, height) = size;
    let row = (width * 4).div_ceil(rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT) * rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = gpu.device.create_buffer(&rune_gpu::BufferDescriptor { label: Some("rune hand-over readback"), size: u64::from(row) * u64::from(height), usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    encoder.copy_texture_to_buffer(frame.texture.as_image_copy(), rune_gpu::TexelCopyBufferInfo { buffer: &buffer, layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(height) } },
        rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 });
    Some(Readback { buffer, row, size, cpu })
}

/// The GPU's first frame for a window that opened on the CPU was presented: the window is the
/// GPU's, and the CPU's side goes (its buffers after the driver's, in the display's order).
#[doc(hidden)] pub fn handed(l: &mut Win, gpu: &Arc<Gpu>, readback: Option<Readback>) {
    if !matches!(l.native.mode, SurfaceMode::Handing { .. }) { return; }
    l.native.mode = SurfaceMode::Gpu;
    crate::marks::mark("gpu.window.handed");
    if let Some(readback) = readback { count_drift(gpu.clone(), readback); }
}

/// On a worker: maps the GPU frame's copy and counts the pixels that differ from the CPU frame
/// the window showed before it (`cpu_boot::drift` logs one line and keeps `last_drift`). The two
/// are the same frame only while the view is at rest.
fn count_drift(gpu: Arc<Gpu>, readback: Readback) {
    let spawned = std::thread::Builder::new().name("rune-drift".into()).spawn(move || {
        let slice = readback.buffer.slice(..);
        slice.map_async(rune_gpu::MapMode::Read, |_| {});
        if rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).is_err() { return; }
        let (width, height) = readback.size;
        let Ok(gpu_px) = slice.get_mapped_range() else { return };
        crate::render::cpu_boot::drift(crate::render::cpu_boot::Pixels::bgra(&readback.cpu, width, height, width as usize * 4), crate::render::cpu_boot::Pixels::bgra(&gpu_px, width, height, readback.row as usize));
    });
    if let Err(error) = spawned { eprintln!("rune: could not count the hand-over's drift: {error}"); }
}
