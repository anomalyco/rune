//! `warm_gpu` away from macOS: a GPU device and Rune's renderer made on a thread ahead of a
//! surface that may show soon, and the slot the next surface takes them from (`Gpu::for_surface`).
//! Unclaimed, they go after `LINGER`, so an app that warms on a hint and then shows nothing
//! holds no device for long. A hidden overlay that gives its surface back parks its device and
//! renderer here too (`park`), for `PARKED` rather than `LINGER`: an overlay shown for each
//! dictation takes the same device every time instead of making one per show (hex#1268).
//!
//! Lifecycle and worker ownership live in [`super::warm_machine::WarmSlot`]: launch stays
//! non-blocking, while exit calls [`shutdown`] to cancel in-flight work and wait with a bound
//! for every warm-up worker (`rune-gpu-warm`, `rune-gpu-window`, `rune-gpu-parked`) to exit.

#[path = "warm/adapter_probe.rs"]
#[doc(hidden)] pub mod adapter_probe;

use super::{
    Gpu, Renderer,
    loss_latch::{GpuFailureKind, GpuLossLatch},
    warm_machine::{BuildOutcome, Clock, ShutdownOutcome, SlotHandle, SystemClock, WarmSlot},
    warmup::WarmRenderer,
};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// How long a built warmed device waits unclaimed for a surface once ready (or from the last
/// `warm_gpu` while parked).
#[doc(hidden)] pub const LINGER: Duration = Duration::from_secs(30);

/// How long a parked device waits for the next surface.
#[doc(hidden)] pub const PARKED: Duration = Duration::from_secs(5 * 60);

/// The format overlays and windows draw in on Windows and Linux (`surface_config`, after
/// `srgb_blend` drops the sRGB suffix); a surface in another one rebuilds the pipeline.
#[doc(hidden)] pub const FORMAT: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Bgra8Unorm;

/// Initial offscreen warm-up format for `backend`: GLES 3.0 guarantees `Rgba8Unorm` render
/// attachments (matching GL surface formats), while DX12 and Vulkan use `Bgra8Unorm`.
#[doc(hidden)] pub const fn warm_format(backend: rune_gpu::Backend) -> rune_gpu::TextureFormat {
    match backend {
        rune_gpu::Backend::Gl => rune_gpu::TextureFormat::Rgba8Unorm,
        _ => FORMAT,
    }
}

/// Ready device and renderer waiting in a [`WarmSlot`], with optional owning
/// [`GpuLossLatch`] for [`crate::AppHandle::warm_gpu_with`].
#[doc(hidden)] pub struct Warmed {
    /// Declared before `gpu` so `WarmRenderer` (`effect_warm`, `pinned_building`) cancels and
    /// joins background workers strictly before `Gpu` (`DevicePipelineGuard`, `wgpu::Device`)
    /// tears down.
    #[doc(hidden)] pub renderer: Option<WarmRenderer>,
    #[doc(hidden)] pub gpu: Option<Gpu>,
    #[doc(hidden)] pub owner: Option<Arc<GpuLossLatch>>,
    /// Set to `true` only when `take_from_slot` unpacks this payload. Any other drop (clean
    /// `LINGER` expiry, `Discard`, `Cancel`, `Shutdown`) detaches `owner` cleanly first so
    /// drop-triggered `DeviceLostReason::Destroyed` never falsely trips `owner`.
    #[doc(hidden)] pub claimed: bool,
}

impl Warmed {
    #[doc(hidden)] pub fn new(gpu: Gpu, renderer: WarmRenderer, owner: Option<Arc<GpuLossLatch>>) -> Self {
        Self { renderer: Some(renderer), gpu: Some(gpu), owner, claimed: false }
    }

    #[doc(hidden)] pub fn gpu(&self) -> &Gpu {
        self.gpu.as_ref().expect("warmed gpu")
    }
}

impl Drop for Warmed {
    fn drop(&mut self) {
        // Cancel and join renderer background workers before detaching or dropping `gpu`.
        drop(self.renderer.take());
        if !self.claimed
            && let (Some(gpu), Some(owner)) = (&self.gpu, &self.owner)
        {
            gpu.prepare_clean_drop_for(owner, true);
        }
    }
}

static SLOT: WarmSlot<Warmed, SystemClock> = WarmSlot::new(SystemClock);
/// The device a window's or overlay's surface draws with, while one does.
static LIVE: Mutex<Weak<Gpu>> = Mutex::new(Weak::new());

#[doc(hidden)] pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Some surface draws with `gpu`: a warm-up while it lives would make a second device.
#[doc(hidden)] pub fn surface_gpu(gpu: &Arc<Gpu>) {
    *lock(&LIVE) = Arc::downgrade(gpu);
}

/// The device a surface draws with now, if any. A lost one is no device to share, so it reads as
/// none and `warm` makes another.
#[doc(hidden)] pub fn live() -> Option<Arc<Gpu>> {
    lock(&LIVE).upgrade().filter(|gpu| !gpu.is_lost())
}

#[doc(hidden)] pub type PrepareFn = Box<dyn FnOnce(&rune_gpu::Device) + Send>;
type CheckWarmedFn = Box<dyn FnOnce(&Warmed) -> bool + Send>;

/// Starts making a device with `features` (whichever the adapter has) and the renderer,
/// unless a surface's device lives or one is being made or waits; once built, the warmed one
/// waits `LINGER` unclaimed (extended while parked by later calls). `prepare` runs on the warming thread with the new device, or the
/// live one, so an app can make its own pipelines off the UI thread.
#[doc(hidden)] pub fn warm(features: rune_gpu::Features, prepare: Option<PrepareFn>) {
    warm_with_owner(features, None, prepare);
}

/// App-attributed form of [`warm`] used by [`crate::AppHandle::warm_gpu_with`].
///
/// Under `owner = Some(latch)` (`GpuLossPolicy::Terminal`):
/// - refuses immediately once `latch` is failed without touching `SLOT`/`LIVE` or running `prepare`;
/// - on a live GPU, checks `sample_removal()`/`is_lost()`, attaches `latch` around `prepare` with
///   a post-`prepare` `PollType::Poll`, and detaches this worker's hold cleanly afterwards;
/// - on cold start, retains `owner` with the build and parked `Warmed` payload, attaching `owner`
///   as soon as `Gpu` is created (before renderer creation, `prepare`, and parking), latching
///   `InitFailed` on creation error, dropping without parking if `prepare` fails the device, and
///   extending `LINGER` without replacing the initiating owner/callback if a build is already
///   running or parked.
#[doc(hidden)] pub fn warm_with_owner(
    features: rune_gpu::Features,
    owner: Option<Arc<GpuLossLatch>>,
    prepare: Option<PrepareFn>,
) {
    if owner.as_ref().is_some_and(|l| l.is_failed()) {
        return;
    }
    if let Some(gpu) = lock(&LIVE).upgrade() {
        if let Some(latch) = owner {
            if gpu.sample_removal() || gpu.is_lost() {
                if !latch.is_failed() {
                    let _ = latch.record_device_lost(false, "the live GPU device was lost before warm-up");
                }
                return;
            }
            if let Some(prepare) = prepare {
                run_prepare_on_live(&SLOT, gpu, latch, prepare);
            }
            return;
        }
        if !gpu.is_lost() {
            if let Some(prepare) = prepare {
                WarmSlot::spawn_attached(&SLOT, "rune-gpu-warm", move || prepare(&gpu.device)).ok();
            }
            return;
        }
    }
    warm_on_slot_outcome(
        &SLOT,
        LINGER,
        owner,
        move |owner| make_owned(features, owner, false),
        prepare,
    );
}

/// Runs `prepare` on a live GPU for a `Terminal` owner on a tracked attached worker, polling
/// `gpu.device` after `prepare` so synchronous validation/destroy errors trip `latch` immediately.
#[doc(hidden)] pub fn run_prepare_on_live<H: SlotHandle<Warmed, C>, C: Clock + 'static>(
    handle: H,
    gpu: Arc<Gpu>,
    latch: Arc<GpuLossLatch>,
    prepare: PrepareFn,
) {
    if latch.is_failed() || gpu.sample_removal() || gpu.is_lost() {
        if !latch.is_failed() {
            let _ = latch.record_device_lost(false, "the live GPU device was lost before warm-up");
        }
        return;
    }
    latch.rearm();
    gpu.attach_terminal_latch(Arc::clone(&latch));
    let gpu_worker = Arc::clone(&gpu);
    let latch_worker = Arc::clone(&latch);
    let spawned = WarmSlot::spawn_attached(handle, "rune-gpu-warm", move || {
        prepare_on_live_inline(&gpu_worker, &latch_worker, prepare);
    });
    if !matches!(spawned, Ok(true)) {
        gpu.detach_terminal_latch(&latch);
    }
}

/// Synchronous body of live-GPU `Terminal` `prepare` (also directly unit-testable without threads).
#[doc(hidden)] pub fn prepare_on_live_inline(
    gpu: &Gpu,
    latch: &Arc<GpuLossLatch>,
    prepare: impl FnOnce(&rune_gpu::Device),
) {
    if latch.is_failed() || gpu.sample_removal() || gpu.is_lost() {
        if !latch.is_failed() {
            let _ = latch.record_device_lost(false, "the live GPU device was lost before warm-up");
        }
        gpu.detach_terminal_latch(latch);
        return;
    }
    prepare(&gpu.device);
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
    if (gpu.sample_removal() || gpu.is_lost()) && !latch.is_failed() {
        let _ = latch.record_device_lost(false, "the GPU device was lost during warm-up preparation");
    }
    gpu.detach_terminal_latch(latch);
}

/// Parameterized cold-start warm helper over any [`WarmSlot`] (used by `warm_with_owner` and by
/// isolated unit/noop tests with injected clocks and mock `make` functions).
#[doc(hidden)] pub fn warm_on_slot<H: SlotHandle<Warmed, C>, C: Clock + 'static>(
    handle: H,
    linger: Duration,
    owner: Option<Arc<GpuLossLatch>>,
    make: impl FnOnce(Option<Arc<GpuLossLatch>>) -> Option<Warmed> + Send + 'static,
    prepare: Option<PrepareFn>,
) {
    warm_on_slot_outcome(
        handle,
        linger,
        owner,
        move |owner| make(owner).map_or(BuildOutcome::Failed, BuildOutcome::Ready),
        prepare,
    );
}

fn warm_on_slot_outcome<H: SlotHandle<Warmed, C>, C: Clock + 'static>(
    handle: H,
    linger: Duration,
    owner: Option<Arc<GpuLossLatch>>,
    make: impl FnOnce(Option<Arc<GpuLossLatch>>) -> BuildOutcome<Warmed> + Send + 'static,
    prepare: Option<PrepareFn>,
) {
    if owner.as_ref().is_some_and(|l| l.is_failed()) {
        return;
    }
    let has_owner = owner.is_some();
    let check_prepare: Option<CheckWarmedFn> =
        if prepare.is_some() || has_owner {
            Some(Box::new(move |warmed: &Warmed| {
                if let Some(owner) = &warmed.owner
                    && (owner.is_failed() || warmed.gpu().sample_removal() || warmed.gpu().is_lost())
                {
                    if !owner.is_failed() {
                        let _ = owner.record_device_lost(
                            false,
                            "the warmed GPU device was lost before preparation",
                        );
                    }
                    return false;
                }
                if let Some(prepare) = prepare {
                    prepare(&warmed.gpu().device);
                }
                if let Some(owner) = &warmed.owner {
                    rune_gpu::health::poll(&warmed.gpu().device, rune_gpu::PollType::Poll).ok();
                    if warmed.gpu().sample_removal() || warmed.gpu().is_lost() || owner.is_failed() {
                        if !owner.is_failed() {
                            let _ = owner.record_device_lost(
                                false,
                                "the warmed GPU device was lost during preparation",
                            );
                        }
                        return false;
                    }
                }
                !warmed.gpu().is_lost()
            }))
        } else {
            None
        };
    WarmSlot::start_warm_checked_outcome(
        handle,
        linger,
        move || make(owner),
        check_prepare,
    );
}

/// `warm`, then `frame`, then `done`, on a thread of its own, once a device waits in the slot
/// or none could be made: a window that opened on the CPU takes it from there
/// (`window::linux::handover`), and `Gpu::for_surface` makes one itself when the slot is empty.
///
/// When `hardware_only` is true (automatic idle handover), software-only adapters are rejected
/// before `request_device`, shader compilation, and the 8x8 clear pass, reporting
/// `WarmOutcome::NoHardwareAdapter` to `done` without poisoning other windows' warm slots.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn warm_then(
    features: rune_gpu::Features,
    hardware_only: bool,
    frame: impl FnOnce(&Gpu, &mut Renderer) + Send + 'static,
    done: impl FnOnce(super::warm_machine::WarmOutcome) + Send + 'static,
) -> std::io::Result<()> {
    WarmSlot::warm_then_checked(
        &SLOT,
        LINGER,
        hardware_only,
        move || make_owned(features, None, hardware_only),
        move |mut warmed| {
            warmed.claimed = true;
            let renderer = warmed.renderer.take()?;
            let mut renderer = Renderer::from_warm(renderer);
            frame(warmed.gpu(), &mut renderer);
            let warm = renderer.into_warm()?;
            if warmed.gpu().is_lost() {
                if let Some(owner) = &warmed.owner {
                    if !owner.is_failed() {
                        let _ = owner.record_device_lost(false, "the warmed GPU device was lost");
                    }
                    warmed.gpu().detach_terminal_latch(owner);
                }
                return None;
            }
            warmed.renderer = Some(warm);
            warmed.claimed = false;
            Some(warmed)
        },
        done,
    )
}

/// Whether a surface made now finds a device: a warmed one waits in the slot, or another
/// surface's lives. Without either, every adapter refused a device (`make`), and a surface made
/// now would only ask them again.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn made() -> bool {
    live().is_some() || SLOT.has_ready()
}

/// A hidden overlay's device and renderer, its surface already dropped, for the next surface to
/// take within `linger`. The device first finishes its work, so what the dropped surface and
/// its swapchain left is freed now rather than whenever the device next runs. When something
/// already waits in the slot, this one goes; so does a device that died while it was hidden.
#[doc(hidden)] pub fn park(gpu: Gpu, mut renderer: Renderer, linger: Duration) {
    if gpu.is_lost() || SLOT.is_stopped() { return; }
    renderer.clear_for_park();
    gpu.queue.submit(std::iter::empty());
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).ok();
    let Some(renderer) = renderer.into_warm() else { return };
    SLOT.park(&SLOT, Warmed::new(gpu, renderer, None), linger);
}

/// A device for a future surface on a GPU that drives a display, with the renderer, and one
/// pass run offscreen, so the device has drawn (`GpuEvent::Drew`).
fn make_owned(
    features: rune_gpu::Features,
    owner: Option<Arc<GpuLossLatch>>,
    hardware_only: bool,
) -> BuildOutcome<Warmed> {
    make_owned_with_backend_error(
        features,
        owner,
        hardware_only,
        super::surface_setup::apple_unavailable_backend_error,
    )
}

#[doc(hidden)] pub fn make_owned_with_backend_error(
    features: rune_gpu::Features,
    owner: Option<Arc<GpuLossLatch>>,
    hardware_only: bool,
    unavailable_backend: impl FnOnce() -> Option<super::SurfaceSetupError>,
) -> BuildOutcome<Warmed> {
    if SLOT.is_stopped() || owner.as_ref().is_some_and(|l| l.is_failed()) {
        return BuildOutcome::Failed;
    }
    if let Some(err) = unavailable_backend() {
        if let Some(owner) = &owner {
            let _ = owner.record_failure(GpuFailureKind::InitFailed, err.message);
        }
        return BuildOutcome::Failed;
    }
    #[cfg(target_os = "linux")]
    if Gpu::defer_linux_gl_warmup() {
        return BuildOutcome::Failed;
    }
    #[cfg(target_os = "linux")]
    let linux_pre_display = Gpu::linux_pre_display_gl_deferred();
    #[cfg(not(target_os = "linux"))]
    let linux_pre_display = false;
    let probe_hardware_only = adapter_probe::effective_hardware_only(hardware_only, linux_pre_display);
    super::gpu_events::starting();
    let instance = Gpu::instance_for(features);
    if SLOT.is_stopped() { return BuildOutcome::Failed; }
    let gpu = match adapter_probe::classify_display_device(
        Gpu::try_for_display_with_requirement(instance, features, probe_hardware_only),
        hardware_only,
        linux_pre_display,
    ) {
        adapter_probe::DisplayDeviceDecision::Ready(gpu) => gpu,
        adapter_probe::DisplayDeviceDecision::NoHardwareAdapter => {
            return BuildOutcome::NoHardwareAdapter;
        }
        adapter_probe::DisplayDeviceDecision::DeferredPreDisplay => {
            return BuildOutcome::Failed;
        }
        adapter_probe::DisplayDeviceDecision::NoAdapter(err) => {
            if let Some(owner) = &owner {
                let _ = owner.record_failure(GpuFailureKind::InitFailed, err);
            }
            return BuildOutcome::NoAdapter;
        }
        adapter_probe::DisplayDeviceDecision::Failed(err) => {
            if let Some(owner) = &owner {
                let _ = owner.record_failure(GpuFailureKind::InitFailed, err);
            }
            return BuildOutcome::Failed;
        }
    };
    if let Some(owner) = &owner {
        owner.rearm();
        gpu.attach_terminal_latch(Arc::clone(owner));
    }
    if SLOT.is_stopped() {
        if let Some(owner) = &owner {
            gpu.prepare_clean_drop_for(owner, true);
        }
        return BuildOutcome::Failed;
    }
    let format = warm_format(gpu.backend());
    let renderer = match Renderer::try_new_warm(&gpu.device, format) {
        Ok(mut renderer) => {
            renderer.device_key = gpu.device_key();
            renderer
        }
        Err(err) => {
            if let Some(owner) = &owner {
                let _ = owner.record_failure(GpuFailureKind::InitFailed, err.to_string());
                gpu.detach_terminal_latch(owner);
            }
            return BuildOutcome::Failed;
        }
    };
    if SLOT.is_stopped() {
        if let Some(owner) = &owner {
            gpu.prepare_clean_drop_for(owner, true);
        }
        return BuildOutcome::Failed;
    }
    let target = super::Offscreen::with_format(&gpu.device, 8, 8, format);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    drop(encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
        label: Some("rune warm-up"),
        color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
            view: &target.view, depth_slice: None, resolve_target: None,
            ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
        })],
        ..Default::default()
    }));
    let submission = gpu.queue.submit([encoder.finish()]);
    if SLOT.is_stopped() {
        if let Some(owner) = &owner {
            gpu.prepare_clean_drop_for(owner, true);
        }
        return BuildOutcome::Failed;
    }
    rune_gpu::health::poll(
        &gpu.device,
        rune_gpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(Duration::from_secs(2)),
        },
    )
    .ok();
    if let Some(owner) = &owner
        && (gpu.sample_removal() || gpu.is_lost() || owner.is_failed())
    {
        if !owner.is_failed() {
            let _ = owner.record_device_lost(false, "the GPU device was lost during warm-up");
        }
        gpu.detach_terminal_latch(owner);
        return BuildOutcome::Failed;
    }
    if !SLOT.is_stopped() {
        super::gpu_events::presented();
    }
    BuildOutcome::Ready(Warmed::new(gpu, renderer, owner))
}

/// Takes a warmed/parked device from `slot`. If a `Terminal` owner's parked device died while
/// waiting, polls and trips its owner latch before returning `None` so the owning surface refuses
/// fallback device creation. On healthy take, detaches the warm-up's latch registration before
/// transferring ownership to the taking surface.
#[doc(hidden)] pub fn take_from_slot<C: Clock + 'static>(slot: &WarmSlot<Warmed, C>) -> Option<(Gpu, Renderer)> {
    let mut warmed = slot.take()?;
    warmed.claimed = true;
    let renderer = warmed.renderer.take()?;
    if let Some(owner) = warmed.owner.take() {
        rune_gpu::health::poll(&warmed.gpu().device, rune_gpu::PollType::Poll).ok();
        if warmed.gpu().sample_removal() || warmed.gpu().is_lost() || owner.is_failed() {
            if !owner.is_failed() {
                let _ = owner.record_device_lost(false, "the warmed GPU device was lost while waiting");
            }
            warmed.gpu().detach_terminal_latch(&owner);
            drop(renderer);
            return None;
        }
        // Clean handoff to the taking surface: detach the warm-up registration so the surface
        // owns its own attach/detach lifecycle (and a different Recover surface won't inherit it).
        warmed.gpu().detach_terminal_latch(&owner);
    } else if warmed.gpu().is_lost() {
        drop(renderer);
        return None;
    }
    // Safety-free move out of a Drop struct: replace gpu? Warmed implements Drop, so unpack via
    // take helper or Option<Gpu>.
    let gpu = warmed.gpu.take()?;
    Some((gpu, Renderer::from_warm(renderer)))
}

/// What `warm` made, waiting for it if it's still making it. A device that died while it waited
/// trips any owning `Terminal` latch and is dropped.
#[doc(hidden)] pub fn take() -> Option<(Gpu, Renderer)> {
    take_from_slot(&SLOT)
}

/// Starts prewarming the primary hardware GPU and renderer off the UI thread ahead of the first
/// window on Windows (DX12) and Linux (Vulkan).
#[doc(hidden)] pub fn start() {
    start_for(crate::CpuFirst::Auto);
}

/// Starts prewarming the primary GPU and renderer according to `mode` on Windows and Linux.
/// Skips `CpuFirst::Only` (window opens on CPU only) and avoids speculative software adapters on
/// `CpuFirst::Auto`.
#[doc(hidden)] pub fn start_for(mode: crate::CpuFirst) {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        let resolved = mode.resolve(crate::env::var("RUNE_CPU_FIRST").as_deref());
        if resolved == crate::CpuFirst::Only || live().is_some() {
            return;
        }
        // Keep speculative prewarm hardware-only for both `Auto` and `Gpu` so software adapters
        // (WARP / llvmpipe) are never warmed speculatively, and preserve `NoHardwareAdapter` +
        // `running_hardware_only` slot metadata for Linux handover classification.
        let hardware_only = matches!(resolved, crate::CpuFirst::Auto | crate::CpuFirst::Gpu);
        WarmSlot::start_warm_outcome(&SLOT, LINGER, hardware_only, move || {
            make_owned(rune_gpu::Features::empty(), None, hardware_only)
        });
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    let _ = mode;
}

/// Non-blocking discard: what's parked goes, and a thread still making one drops it when done.
#[cfg_attr(any(test, feature = "test-hooks"), allow(dead_code))]
#[doc(hidden)] pub fn discard() {
    SLOT.discard();
}

/// Non-blocking early cancellation called as soon as `Windows::exiting` starts so in-flight
/// warm-up stops scheduling follow-up work while windows tear down.
#[doc(hidden)] pub fn cancel() {
    SLOT.cancel();
}

/// Exit-time shutdown: cancels any in-flight warm-up and waits up to `timeout` for every
/// tracked worker thread to finish.
#[doc(hidden)] pub fn shutdown(timeout: Duration) -> ShutdownOutcome {
    SLOT.shutdown(timeout)
}

/// Re-opens the global warm slot after a clean exit shutdown (used when another `App::run`
/// starts in the same process).
#[doc(hidden)] pub fn reopen() {
    SLOT.reopen();
}


#[cfg(test)]
mod format_tests {
    #[test]
    fn warm_format_uses_rgba8_for_gl_and_bgra8_for_other_backends() {
        assert_eq!(super::warm_format(rune_gpu::Backend::Gl), rune_gpu::TextureFormat::Rgba8Unorm);
        assert_eq!(super::warm_format(rune_gpu::Backend::Vulkan), rune_gpu::TextureFormat::Bgra8Unorm);
        assert_eq!(super::warm_format(rune_gpu::Backend::Dx12), rune_gpu::TextureFormat::Bgra8Unorm);
    }
}
