//! Shared host frame sequencer: one definition of the order every host (window, overlay, Apple
//! layer, headless, virtual desktop, and web) drives a frame through.
//!
//! The sequence is governed by an explicit phase state machine ([`Phase`], [`Event`],
//! [`Effect`], [`step`]) so every ordering invariant — acquiring a drawable before stepping on
//! normal frames, stepping before acquiring on quiet timer frames without double-stepping on a
//! miss, dropping the old drawable before post-step reconfiguration and re-acquisition, and
//! reporting presentation to [`FrameClock`] and interaction timing — is enforced in one place.
//! Each host supplies only its host-specific work through [`FrameHost`].

mod machine;

pub(crate) use machine::*;

use crate::frame::clock::FrameClock;
use crate::machine::Effects;
use crate::render::{Gpu, Renderer};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::Missed;

/// Host-specific callbacks driven in one shared order by [`run`].
pub(crate) trait FrameHost {
    /// Acquired drawable handle held across the step and dropped before any post-step
    /// reconfiguration/re-acquisition. Zero-sized `()` for offscreen and CPU hosts.
    type Drawable;
    /// Prepared render state passed from [`Self::prepare_render`] through [`Self::render`] to
    /// [`Self::submit_and_present`].
    type Prepared;

    /// Decides whether a frame proceeds and which path it takes (normal draw, quiet resting timer,
    /// pre-stepped multi-window render, or skip).
    fn gate(&mut self) -> Gate;

    /// Moves an animated window frame before surface reconfiguration and drawable acquisition.
    #[inline]
    fn before_acquire(&mut self) {}

    /// Whether the surface/renderer blend mode or format needs updating before acquisition.
    #[inline]
    fn needs_reblend(&self) -> bool { false }

    /// Reconfigures the surface and rebuilds the renderer to match `rt.srgb_blend()`. Returns
    /// `false` when the surface refused the new configuration.
    #[inline]
    fn reblend(&mut self) -> bool { true }

    /// Steps a resting timer frame before acquiring a drawable (only called after
    /// [`Gate::QuietTimer`]).
    #[inline]
    fn step_quiet(&mut self) -> StepInfo {
        unreachable!("host returned Gate::QuietTimer without implementing step_quiet")
    }

    /// Whether the quiet timer frame produced identical pixels and needs no presentation.
    #[inline]
    fn is_unchanged(&mut self, _info: &StepInfo) -> bool { false }

    /// Syncs platform state and stops pacing when a quiet timer frame skips presentation.
    #[inline]
    fn on_unchanged(&mut self, _info: &StepInfo) {}

    /// Prepares pacing or present-worker state once a quiet timer frame discovers it must draw.
    #[inline]
    fn on_quiet_will_draw(&mut self) {}

    /// Acquires the next drawable.
    fn acquire(&mut self) -> Acquire<Self::Drawable>;

    /// Advances the frame clock and runs the runtime pass for this frame.
    fn step_runtime(&mut self) -> StepInfo;

    /// Checks after stepping whether the acquired drawable must be replaced (macOS native
    /// materials or `Tx::set_srgb_blend`) or treated as missed.
    #[inline]
    fn post_step_check(&mut self, _info: &mut StepInfo) -> PostStepCheck { PostStepCheck::Keep }

    /// Rebuilds or reconfigures after [`run`] has dropped the old drawable, right before the
    /// replacement [`Self::acquire`]. Returning `false` ends the frame with
    /// `Missed::Unconfigured`.
    #[inline]
    fn prepare_reacquire(&mut self, _reason: ReacquireReason, _info: &mut StepInfo) -> bool { true }

    /// Called immediately after [`run`] drops an acquired drawable early (before post-step
    /// reacquisition, diagnostic miss, or Wayland content-resize hold) so hosts can release
    /// frame-texture tracking before any surface teardown or reconfiguration.
    #[inline]
    fn on_drawable_dropped(&mut self) {}

    /// Handles a missed acquire or failed reconfiguration. `stepped` is `true` iff the runtime
    /// already stepped for this frame, so the host must not step it a second time.
    #[inline]
    fn on_missed(&mut self, _missed: Missed, _stepped: bool) {}

    /// Syncs host state and requests after stepping (clipboard, IME, cursor, secure input, help,
    /// hit regions, unsupported request dropping, headless popups/placement).
    #[inline]
    fn sync_after_step(&mut self, _info: &mut StepInfo) {}

    /// Uploads images, prepares native surfaces, and creates the view and command encoder.
    fn prepare_render(&mut self, drawable: Self::Drawable, info: &mut StepInfo) -> RenderPrep<Self::Prepared>;

    /// Encodes either the app's custom compositor or the default UI pass. Returns `true` when a
    /// compositor reported that it is still animating.
    fn render(&mut self, prepared: &mut Self::Prepared, info: &StepInfo) -> bool;

    /// Submits GPU work, presents the drawable, performs any post-present GPU sync, and returns
    /// the submission timestamp recorded on the frame clock and interaction tracker.
    fn submit_and_present(&mut self, prepared: Self::Prepared, info: &StepInfo) -> Instant;

    /// Supplies the wall-clock [`FrameClock`] (when the host has one) and [`RuntimeCore`] so
    /// [`run`] itself records presentation on both the clock and interaction latency tracker.
    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore);

    /// Updates idle/presented state, frame reports, traces, and next-frame scheduling.
    #[inline]
    fn settle(&mut self, _submitted: Instant, _info: &StepInfo) {}
}

#[inline(always)]
fn run_pre_reblend<H: FrameHost>(phase: &mut Phase, host: &mut H) -> bool {
    let ok = !host.needs_reblend() || host.reblend();
    let event = if ok { Event::ReblendOk } else { Event::ReblendFailed };
    match step(phase, event) {
        Effects::One(Effect::Acquire) => true,
        Effects::One(Effect::Missed { missed, stepped }) => {
            host.on_missed(missed, stepped);
            false
        }
        _ => unreachable!(),
    }
}

#[inline(always)]
fn run_acquire<H: FrameHost>(phase: &mut Phase, host: &mut H) -> Option<H::Drawable> {
    match host.acquire() {
        Acquire::Ready(drawable) => {
            let _ = step(phase, Event::Acquired);
            Some(drawable)
        }
        Acquire::Missed(missed) => {
            let Effects::One(Effect::Missed { missed, stepped }) = step(phase, Event::AcquireMissed(missed)) else { unreachable!() };
            host.on_missed(missed, stepped);
            None
        }
    }
}

/// Runs one frame through the shared [`step`] state machine for `host`.
#[inline]
pub(crate) fn run<H: FrameHost>(host: &mut H) -> Outcome {
    let mut phase = Phase::Start;
    let Effects::One(Effect::Gate) = step(&mut phase, Event::Begin) else { unreachable!() };
    let gate = host.gate();
    let (mut drawable, mut info) = match step(&mut phase, Event::Gate(gate.kind())) {
        Effects::None => return phase.outcome(),
        Effects::One(Effect::FrameMove) => {
            host.before_acquire();
            let Effects::One(Effect::PreReblend) = step(&mut phase, Event::FrameMoved) else { unreachable!() };
            if !run_pre_reblend(&mut phase, host) {
                return phase.outcome();
            }
            let Some(drawable) = run_acquire(&mut phase, host) else {
                return phase.outcome();
            };
            debug_assert_eq!(phase, Phase::Stepping);
            let info = host.step_runtime();
            let Effects::One(Effect::PostStepCheck) = step(&mut phase, Event::Stepped) else { unreachable!() };
            (drawable, info)
        }
        Effects::One(Effect::QuietStep) => {
            let info = host.step_quiet();
            let event = if host.is_unchanged(&info) { Event::QuietUnchanged } else { Event::QuietChanged };
            match step(&mut phase, event) {
                Effects::One(Effect::Unchanged) => {
                    host.on_unchanged(&info);
                    return phase.outcome();
                }
                Effects::One(Effect::Acquire) => {
                    host.on_quiet_will_draw();
                    let Some(drawable) = run_acquire(&mut phase, host) else {
                        return phase.outcome();
                    };
                    (drawable, info)
                }
                _ => unreachable!(),
            }
        }
        Effects::One(Effect::PreReblend) => {
            let Gate::PreStepped(info) = gate else { unreachable!() };
            if !run_pre_reblend(&mut phase, host) {
                return phase.outcome();
            }
            let Some(drawable) = run_acquire(&mut phase, host) else {
                return phase.outcome();
            };
            (drawable, info)
        }
        _ => unreachable!(),
    };

    loop {
        let event = match host.post_step_check(&mut info) {
            PostStepCheck::Keep => Event::PostStepKeep,
            PostStepCheck::Reacquire(reason) => Event::PostStepReacquire(reason),
            #[cfg(any(test, feature = "frame-profile"))]
            PostStepCheck::Missed(missed) => Event::PostStepMissed(missed),
            #[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            PostStepCheck::Hold => Event::PostStepHold,
        };
        match step(&mut phase, event) {
            Effects::One(Effect::Sync) => break,
            Effects::One(Effect::DropAndReacquire(reason)) => {
                drop(drawable);
                host.on_drawable_dropped();
                let reacquired = if host.prepare_reacquire(reason, &mut info) {
                    host.acquire()
                } else {
                    Acquire::Missed(Missed::Unconfigured)
                };
                match reacquired {
                    Acquire::Ready(next) => {
                        drawable = next;
                        let Effects::One(Effect::PostStepCheck) = step(&mut phase, Event::Reacquired) else { unreachable!() };
                    }
                    Acquire::Missed(missed) => {
                        let Effects::One(Effect::Missed { missed, stepped }) = step(&mut phase, Event::ReacquireMissed(missed)) else { unreachable!() };
                        host.on_missed(missed, stepped);
                        return phase.outcome();
                    }
                }
            }
            #[cfg(any(test, feature = "frame-profile"))]
            Effects::One(Effect::DropAndMiss(missed)) => {
                drop(drawable);
                host.on_drawable_dropped();
                host.on_missed(missed, true);
                return phase.outcome();
            }
            #[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            Effects::One(Effect::DropAndHold) => {
                drop(drawable);
                host.on_drawable_dropped();
                return phase.outcome();
            }
            _ => unreachable!(),
        }
    }

    host.sync_after_step(&mut info);
    let Effects::One(Effect::Prepare) = step(&mut phase, Event::Synced) else { unreachable!() };
    let mut prepared = match host.prepare_render(drawable, &mut info) {
        RenderPrep::Ready(prepared) => {
            let Effects::One(Effect::Render) = step(&mut phase, Event::Prepared) else { unreachable!() };
            prepared
        }
        #[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32"))]
        RenderPrep::Abort => {
            let Effects::None = step(&mut phase, Event::PrepareAborted) else { unreachable!() };
            return phase.outcome();
        }
    };
    let comp_animating = host.render(&mut prepared, &info);
    info.animating |= comp_animating;
    let Effects::One(Effect::Present) = step(&mut phase, Event::Rendered) else { unreachable!() };
    let submitted = host.submit_and_present(prepared, &info);
    let Effects::One(Effect::RecordPresented) = step(&mut phase, Event::Presented) else { unreachable!() };
    {
        let (clock, rt) = host.present_targets();
        if let Some(clock) = clock {
            clock.presented_core(rt, submitted);
        }
        rt.interaction_presented(submitted, info.presents_at);
    }
    let Effects::One(Effect::Settle) = step(&mut phase, Event::Recorded) else { unreachable!() };
    host.settle(submitted, &info);
    let Effects::None = step(&mut phase, Event::Settled) else { unreachable!() };
    phase.outcome()
}

/// Uploads dirty images, optionally kicks off asynchronous native-surface pipeline compilation,
/// runs `before_surfaces` (for example Windows DirectComposition video layers), prepares native
/// surfaces, and registers the frame wake for off-thread pipeline builds.
#[inline]
pub(crate) fn prepare_gpu_resources_with(
    renderer: &mut Renderer,
    gpu: &Gpu,
    rt: &mut RuntimeCore,
    size: (u32, u32),
    async_surfaces: bool,
    before_surfaces: impl FnOnce(&mut Renderer, &RuntimeCore),
) {
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    #[cfg(feature = "media")]
    if async_surfaces {
        renderer.build_surfaces(&gpu.device, &rt.surfaces, rt.live_notifier());
    }
    before_surfaces(renderer, rt);
    #[cfg(feature = "media")]
    renderer.prepare_surfaces(&gpu.device, &gpu.queue, &rt.surfaces, size);
    #[cfg(not(feature = "media"))]
    let _ = size;
    sync_effect_slices(renderer, rt);
    renderer.set_sync_element_shaders(rt.has_pending_frame_captures());
    if async_surfaces {
        renderer.set_frame_wake(rt.live_wake());
    }
    watch_element_shaders(renderer, gpu, rt);
}

/// Polls settled async element-shader compilations on `renderer` and syncs their statuses into
/// `rt` before a frame's view runs. Returns `true` when at least one shader watched by the last
/// committed view changed status (marking `rt` dirty and disabling loop-only stepping).
#[inline]
pub(crate) fn flush_element_shader_statuses(
    renderer: &mut Renderer,
    gpu: &Gpu,
    rt: &mut RuntimeCore,
) -> bool {
    rt.sync_shader_statuses_from(|watched, report| {
        renderer.sync_element_shader_statuses(&gpu.device, watched, report);
    })
}

/// Registers `rt`'s watched shader hashes on `renderer` so queued or in-flight background
/// prewarm compiles wake `rt.live_wake()` on settlement, and notifies `rt` immediately if any
/// newly watched shader is already cached (`Ready`) or known `Failed`.
#[inline]
pub(crate) fn watch_element_shaders(
    renderer: &mut Renderer,
    gpu: &Gpu,
    rt: &mut RuntimeCore,
) {
    let changed = rt.sync_shader_statuses_from(|watched, report| {
        renderer.watch_element_shaders(&gpu.device, watched, report);
    });
    if changed {
        rt.live_wake().notify();
    }
}

/// Syncs per-frame shader, mask, motion-blur, scroll-fade-blur, and backdrop-filter slices from
/// `rt` into `renderer`, skipping any slice whose pending records already match.
#[inline]
pub(crate) fn sync_effect_slices(renderer: &mut Renderer, rt: &RuntimeCore) {
    renderer.core.sync_effect_slices(
        rt.element_shaders(),
        rt.layer_masks(),
        rt.layer_motion_blurs(),
        rt.layer_scroll_fade_blurs(),
        rt.layer_drop_shadows(),
        rt.backdrop_filters(),
    );
    renderer.set_presence_blur_cohort(rt.presence_blur_cohort());
}

/// Uploads dirty images and prepares native surfaces (with async build and frame wake when
/// `async_surfaces` is true).
#[inline]
pub(crate) fn prepare_gpu_resources(
    renderer: &mut Renderer,
    gpu: &Gpu,
    rt: &mut RuntimeCore,
    size: (u32, u32),
    async_surfaces: bool,
) {
    prepare_gpu_resources_with(renderer, gpu, rt, size, async_surfaces, |_, _| {});
}

/// Intel PCI vendor ID (`0x8086`), polled periodically on D3D12 to avoid Iris Xe's per-frame
/// post-poll cost while still bounding deferred `wgpu-core` resource retirement.
#[cfg(not(target_arch = "wasm32"))]
const INTEL_VENDOR_ID: u32 = 0x8086;

/// Frame cadence for periodic non-blocking `Device::poll(Poll)` on Intel D3D12 (`0x8086`): pays
/// zero poll overhead on 59/60 frames while guaranteeing bounded `LifetimeTracker` retirement
/// across sustained motion, tab switches, and sidebar toggles.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const INTEL_DX12_POLL_INTERVAL: u32 = 60;

/// When [`create_frame_encoder`] runs a non-blocking `Device::poll(Poll)` relative to
/// `Device::create_command_encoder`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EncoderPoll {
    Skip,
    BeforeCreate,
    AfterCreate,
    /// Polls once before encoder creation every `N`th submitted frame (`N >= 1`).
    Periodic(u32),
}

/// Selects the per-frame `Device::poll(Poll)` order for `(backend, vendor)`.
///
/// wgpu 30 retires completed encoders only in `Device::maintain` (otherwise called at the end of
/// `Queue::submit`). Live Vulkan polls *after* `create_command_encoder` (bounds Mesa ANV's
/// binding-table pool without NVIDIA Vulkan churn). Live non-Intel D3D12 polls *before*
/// `create_command_encoder` so frame `N - 1`'s allocator returns to `free_encoders` before frame
/// `N` pops, keeping NVIDIA's monotonic `WC32` pool bounded and separate from `PendingWrites`.
/// Live Intel D3D12 (`0x8086`) polls once every [`INTEL_DX12_POLL_INTERVAL`] frames before
/// creation, paying zero overhead on 59/60 frames while preventing unbounded deferred destruction
/// buildup. Metal, GL, WebGPU, Noop, and lost devices skip polling.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) const fn encoder_poll_order(backend: wgpu::Backend, vendor: u32, lost: bool) -> EncoderPoll {
    if lost { return EncoderPoll::Skip; }
    match backend {
        wgpu::Backend::Vulkan => EncoderPoll::AfterCreate,
        wgpu::Backend::Dx12 if vendor == INTEL_VENDOR_ID => {
            EncoderPoll::Periodic(INTEL_DX12_POLL_INTERVAL)
        }
        wgpu::Backend::Dx12 => EncoderPoll::BeforeCreate,
        _ => EncoderPoll::Skip,
    }
}

/// Caches the PCI vendor ID for a D3D12 adapter by its boot-unique `LUID` (no per-frame alloc).
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn cached_adapter_vendor(gpu: &Gpu) -> u32 {
    thread_local! {
        static LAST: std::cell::Cell<Option<(i32, u32, u32)>> = const { std::cell::Cell::new(None) };
    }
    // SAFETY: `as_hal` borrows the live D3D12 device; `GetAdapterLuid` reads its immutable LUID.
    let luid = unsafe { gpu.device.as_hal::<wgpu::hal::api::Dx12>().map(|h| h.raw_device().GetAdapterLuid()) };
    if let Some(l) = luid && let Some((hi, lo, v)) = LAST.get() && hi == l.HighPart && lo == l.LowPart {
        return v;
    }
    let vendor = gpu.adapter.get_info().vendor;
    if let Some(l) = luid { LAST.set(Some((l.HighPart, l.LowPart, vendor))); }
    vendor
}

#[cfg(all(not(target_arch = "wasm32"), not(target_os = "windows")))]
fn cached_adapter_vendor(gpu: &Gpu) -> u32 { gpu.adapter.get_info().vendor }

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn create_frame_encoder_with<E>(
    backend: wgpu::Backend,
    vendor: u32,
    lost: bool,
    counter: &std::sync::atomic::AtomicU32,
    create: impl FnOnce() -> E,
    poll: impl FnOnce() -> Result<wgpu::PollStatus, rune_gpu::health::PollFailed>,
    mark_lost: impl FnOnce(),
) -> E {
    match encoder_poll_order(backend, vendor, lost) {
        EncoderPoll::Skip => create(),
        EncoderPoll::BeforeCreate => {
            if matches!(poll(), Err(rune_gpu::health::PollFailed::Lost)) { mark_lost(); }
            create()
        }
        EncoderPoll::AfterCreate => {
            let encoder = create();
            if matches!(poll(), Err(rune_gpu::health::PollFailed::Lost)) { mark_lost(); }
            encoder
        }
        EncoderPoll::Periodic(interval) => {
            let tick = counter
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                .wrapping_add(1);
            if interval > 0
                && tick % interval == 0
                && matches!(poll(), Err(rune_gpu::health::PollFailed::Lost))
            {
                mark_lost();
            }
            create()
        }
    }
}

/// Creates a frame command encoder and runs a non-blocking `Device::poll(Poll)` on live Vulkan
/// (after creation), non-Intel D3D12 (before creation), and Intel D3D12 (every
/// [`INTEL_DX12_POLL_INTERVAL`] frames before creation) to recycle completed allocators and
/// bound deferred destruction retirement.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn create_frame_encoder(gpu: &Gpu) -> wgpu::CommandEncoder {
    let (backend, lost) = (gpu.backend(), gpu.is_lost());
    let vendor = if !lost && matches!(backend, wgpu::Backend::Dx12) { cached_adapter_vendor(gpu) } else { 0 };
    create_frame_encoder_with(
        backend,
        vendor,
        lost,
        gpu.encoder_poll_counter(),
        || gpu.device.create_command_encoder(&Default::default()),
        || rune_gpu::health::poll(&gpu.device, wgpu::PollType::Poll),
        || gpu.mark_lost(),
    )
}

/// Default UI render pass when a host has no custom [`crate::Compositor`]: uploads glyph atlas
/// and instance buffers, then draws into `target` with `clear`.
#[inline]
pub(crate) fn draw_ui(
    renderer: &mut Renderer,
    gpu: &Gpu,
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
    rt: &mut RuntimeCore,
    size: (u32, u32),
    clear: [f32; 4],
) {
    crate::compose::draw_default_ui(
        renderer,
        &gpu.device,
        &gpu.queue,
        encoder,
        target,
        rt,
        size,
        clear,
    );
}

#[cfg(test)]
#[path = "host_step_tests.rs"]
mod tests;
