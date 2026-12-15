//! Compositor hook: an app takes over drawing each frame (lighting, effect layers) while Rune
//! keeps layout, animation, input, the window and the headless tooling. `rune::run` never
//! builds one, so the default path is unchanged; `rune::run_with` or `App::compositor` attaches
//! one.
//!
//! Rune re-exports `wgpu` at [`crate::wgpu`] so compositors can name the exact `wgpu` version and
//! features Rune built with without adding a separate `wgpu` dependency.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use crate::render::{EffectBackdropHook, Instance, Kind, Renderer};
use crate::runtime::{Runtime, RuntimeCore};
pub use crate::runtime::{PaintBuffers, ScaledPaint};

mod effect;
mod paint;
pub use effect::{
    EffectCompositor, EffectPainter, EffectRegistry, PaintFrame, StatelessCompositor,
};
pub(crate) use paint::{draw_default_ui, precheck_pose_arm_stream};

/// Draws a frame in place of Rune's default.
///
/// To paint custom content at `El::effect` slots, draw the frame with `Renderer::draw_with` and
/// paint in its hook: it runs at each slot in painter order, inside the slot's isolated layers,
/// so the slot's opacity (an exit fade included), clip and transform already apply. Keep
/// resources per `EffectSite::mark`, read the slot's `EffectSite::data`, and drop a mark's
/// resources once a frame passes without it:
///
/// ```
/// # use std::collections::{HashMap, HashSet};
/// # use rune::{Compositor, Frame, render::EffectSite, wgpu};
/// # struct App;
/// # struct Wave;
/// # impl Wave {
/// #     fn new(_: &wgpu::Device) -> Self { Self }
/// #     fn draw(&mut self, _: &wgpu::Device, _: &wgpu::Queue, _: &mut wgpu::RenderPass<'_>, _: &EffectSite<'_>, _: [f32; 4]) {}
/// # }
/// struct Hud { waves: HashMap<u32, Wave>, seen: HashSet<u32> }
///
/// impl Compositor<App> for Hud {
///     fn render(&mut self, f: &mut Frame<'_, App>) {
///         let (device, queue, clear) = (f.device, f.queue, f.rt.clear_color());
///         f.prepare_ui();
///         self.seen.clear();
///         f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
///             self.seen.insert(site.mark);
///             let wave = self.waves.entry(site.mark).or_insert_with(|| Wave::new(device));
///             wave.draw(device, queue, pass, site, site.data);
///         });
///         self.waves.retain(|mark, _| self.seen.contains(mark));
///     }
/// }
/// ```
pub trait Compositor<S: 'static>: 'static {
    /// Device features to request when the adapter has them (e.g. `TIMESTAMP_QUERY`).
    /// `IMMEDIATES` also raises `max_immediate_size` to the adapter's (4 KB on Metal): per-draw
    /// values set with `RenderPass::set_immediates` travel inside the pass without another command
    /// buffer. Experimental bits (`wgpu::Features::all_experimental_mask()`, e.g.
    /// `EXPERIMENTAL_RAY_QUERY`) are dropped unless the app opts in via
    /// [`crate::App::gpu_experimental_features`] or [`crate::set_gpu_experimental_features`] with
    /// `unsafe { wgpu::ExperimentalFeatures::enabled() }`; always check `f.device.features()`, and
    /// raise feature-gated limits with [`crate::App::gpu_limits`].
    fn features(&self) -> rune_gpu::Features { rune_gpu::Features::empty() }

    /// Draws the frame into `f.target`. Runs after `Runtime::frame` built the instances, in the
    /// window and headless alike. Nothing has been recorded yet; `El::pixels` images are uploaded.
    /// `f.device` can change between frames (an overlay shown again on another GPU, or a lost
    /// device recreated after [`Compositor::release_gpu`]): keep resources made on it with
    /// `f.device_key()`, and make them again when it changes. Never compare `wgpu::Device`s for
    /// this: wgpu compares them by id, and every Rune GPU has its own instance, whose first device
    /// has the same id as the last one's (hex#982).
    fn render(&mut self, f: &mut Frame<'_, S>);

    /// Whether the next native app wake needs offscreen work. Rune handles any waiting
    /// platform input first, before the wake's synthetic updates enter the runtime.
    #[cfg(not(target_arch = "wasm32"))]
    fn offscreen_work_pending(&self) -> bool { false }

    /// Services work on a native app wake after queued updates, independently of surface
    /// acquisition, presentation, or a platform redraw event. The runtime is the window's own;
    /// any call to `Runtime::frame` is the compositor's responsibility. A renderer is supplied
    /// if the window already has a live GPU, including while its surface is unavailable.
    ///
    /// Return `None` when idle. After a completed turn the host flushes native effects before
    /// calling `offscreen_wake_finished`. Never block waiting for another UI turn here.
    #[cfg(not(target_arch = "wasm32"))]
    fn offscreen_wake(&mut self, _rt: &mut Runtime<S>, _gpu: Option<(&crate::render::Gpu, &mut Renderer)>) -> Option<OffscreenUpdate> {
        None
    }

    /// Called after the host processes effects from a completed offscreen turn.
    #[cfg(not(target_arch = "wasm32"))]
    fn offscreen_wake_finished(&mut self, _rt: &Runtime<S>) {}

    /// Drops GPU resources owned by the compositor (textures, buffers, pipelines, bind groups,
    /// effect/light renderers) right after Rune drops its `wgpu::Device` and before recreating a
    /// replacement device.
    ///
    /// On Windows D3D12, a removed `ID3D12Device` stays the adapter's sole process-wide device
    /// while any resource made on it remains alive, causing `D3D12CreateDevice` on that adapter
    /// to fail until those resources are dropped. The default does nothing so existing compositors
    /// keep building without changes.
    fn release_gpu(&mut self) {}

    /// True while something the compositor draws moves on its own: the window keeps its display
    /// link running. False lets it go idle (no frames at rest) and rest: a due `wake_after`
    /// runs `poll` alone and draws only when that poll changed something.
    ///
    /// For exactly one more frame (a render that ran out of room and draws again), call
    /// [`Frame::request_redraw`] inside [`Compositor::render`] instead of flipping this flag:
    /// the host draws one follow-up frame and returns to idle automatically. For a frame once GPU
    /// work finishes (a readback), don't keep this
    /// true while waiting: wait on a worker with a [`GpuHandle`] (`Queue::on_submitted_work_done`
    /// and `Device::poll`), then wake the window once with the app's `Waker` (`AppSpec::setup`)
    /// or `AppHandle::wake`, so it stays idle meanwhile.
    fn animating(&self) -> bool { false }

    /// Whether the last frame drew anything of the compositor's own, besides `Frame::draw_ui`.
    /// False lets the window treat it as Rune's default frame: a due timer whose frame would
    /// build the same instances draws nothing, as in a window with no compositor. A compositor
    /// that only sometimes draws (Office pages in their slots) says false while it doesn't.
    ///
    /// While this is `false` and the frame contains no `El::effect` slots or non-zero `El::mark`s,
    /// Windows drag-resize sync may supply a capacited `Frame::target` whose texture is larger
    /// than `Frame::size` (active region `(0, 0)..Frame::size`). `Frame::draw_ui`, `Renderer::draw`,
    /// and `Renderer::draw_with` restrict rendering to `(0, 0)..Frame::size` automatically.
    /// Compositors returning `false` should either trigger custom passes via `El::effect` or
    /// `El::mark`, or scope custom render passes and attachments to `(0, 0)..Frame::size`;
    /// otherwise keep the default `true`.
    fn draws_own(&self) -> bool { true }

    /// Opts in to partial frames: a frame where only small regions change redraws only them into
    /// the frame the window keeps, and on Windows presents only them, as a window without a
    /// compositor does. False by default: every frame draws the whole window.
    ///
    /// Return true only when everything the compositor paints into `Frame::target` goes through
    /// `Frame::draw_ui`, `Renderer::draw`, `Renderer::draw_with` or
    /// `Renderer::draw_with_backdrop`, and its hooks keep inside `EffectSite::scissor`. Then, on
    /// a frame whose effect slots each paint what they painted in the last (the same picture for
    /// a slot whose `EffectSite` is unchanged), call `Frame::effects_unchanged` before drawing:
    /// `Renderer::draw_with` redraws only what changed, calling the hook for slots that reach it
    /// (and for slots inside an isolated layer it redraws, with the layer). A frame with effect
    /// slots that doesn't call it draws whole, as does one with a slot that asks for a backdrop
    /// (`El::effect_backdrop`), or one drawn with another `clear` than the window's; frames with a
    /// backdrop slot still draw whole, but may present only the dirty rectangles when every
    /// backdrop slot lies inside one. Windows only; overlays and the web draw whole frames.
    fn partial_frames(&self) -> bool {
        false
    }
    /// Printed after a headless run (e.g. GPU timings).
    fn summary(&mut self, _device: &rune_gpu::Device) -> Option<String> {
        None
    }
    /// Internal dispatch hook table used by native window hosts so apps without a compositor
    /// do not root the compositor render/offscreen bridge in `WindowApp`'s vtable.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    fn __rune_compositor_hooks(&self) -> &'static (dyn std::any::Any + Send + Sync) {
        compositor_hooks_any::<S>()
    }
}

/// Function-pointer bridge populated only when a concrete [`Compositor<S>`] is coerced to
/// `dyn Compositor<S>`, keeping `crate::frame::compositor::render` and `offscreen_wake` out of
/// `WindowApp`'s vtable in apps without a compositor.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct CompositorHooks<S: 'static> {
    pub(crate) render: fn(&mut dyn Compositor<S>, &mut crate::runtime::HostRuntime<S>, crate::frame::compositor::CompositorArgs<'_>) -> bool,
    pub(crate) offscreen_wake: fn(&mut dyn Compositor<S>, &mut crate::runtime::HostRuntime<S>, Option<(&crate::render::Gpu, &mut Renderer)>) -> Option<OffscreenUpdate>,
    pub(crate) offscreen_wake_finished: fn(&mut dyn Compositor<S>, &mut crate::runtime::HostRuntime<S>),
}

#[cfg(not(target_arch = "wasm32"))]
fn compositor_render_hook<S: 'static>(comp: &mut dyn Compositor<S>, rt: &mut crate::runtime::HostRuntime<S>, args: crate::frame::compositor::CompositorArgs<'_>) -> bool {
    rt.with_runtime_mut(|rt| crate::frame::compositor::render(Some(comp), rt, args))
}

#[cfg(not(target_arch = "wasm32"))]
fn compositor_offscreen_wake_hook<S: 'static>(comp: &mut dyn Compositor<S>, rt: &mut crate::runtime::HostRuntime<S>, gpu: Option<(&crate::render::Gpu, &mut Renderer)>) -> Option<OffscreenUpdate> {
    rt.with_runtime_mut(|rt| comp.offscreen_wake(rt, gpu))
}

#[cfg(not(target_arch = "wasm32"))]
fn compositor_offscreen_wake_finished_hook<S: 'static>(comp: &mut dyn Compositor<S>, rt: &mut crate::runtime::HostRuntime<S>) {
    rt.with_runtime_mut(|rt| comp.offscreen_wake_finished(rt));
}

#[cfg(not(target_arch = "wasm32"))]
struct CompositorHooksStorage<S: 'static>(std::marker::PhantomData<fn() -> S>);

#[cfg(not(target_arch = "wasm32"))]
impl<S: 'static> CompositorHooksStorage<S> {
    const HOOKS: CompositorHooks<S> = CompositorHooks {
        render: compositor_render_hook::<S>,
        offscreen_wake: compositor_offscreen_wake_hook::<S>,
        offscreen_wake_finished: compositor_offscreen_wake_finished_hook::<S>,
    };
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
fn compositor_hooks_any<S: 'static>() -> &'static (dyn std::any::Any + Send + Sync) {
    &CompositorHooksStorage::<S>::HOOKS
}

/// The results of one completed native offscreen turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OffscreenUpdate {
    /// Also schedule an ordinary draw if the window is visible.
    pub redraw: bool,
    /// The offscreen pass used the window's renderer. Its next onscreen pass must redraw the
    /// whole surface, since atlas changes may already have been consumed by the offscreen pass.
    pub used_window_renderer: bool,
}

#[cfg(not(target_arch = "wasm32"))]
std::thread_local! {
    static OFFSCREEN_DIALOGS_SUPPRESSED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static OFFSCREEN_REFUSAL_KEYS_SUPPRESSED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct OffscreenGuard(&'static std::thread::LocalKey<std::cell::Cell<usize>>);

#[cfg(not(target_arch = "wasm32"))]
impl OffscreenGuard {
    fn enter(key: &'static std::thread::LocalKey<std::cell::Cell<usize>>) -> Self {
        key.with(|depth| depth.set(depth.get() + 1));
        Self(key)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for OffscreenGuard {
    fn drop(&mut self) {
        self.0.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Suppresses native dialogs, print sheets, and external link/path launches on the current thread
/// while an offscreen automation turn runs. Re-entrant and panic-safe.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn suppress_offscreen_dialogs() -> OffscreenGuard {
    OffscreenGuard::enter(&OFFSCREEN_DIALOGS_SUPPRESSED)
}

/// Whether the current thread is inside an offscreen turn that must not activate native UI.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn offscreen_dialogs_suppressed() -> bool {
    OFFSCREEN_DIALOGS_SUPPRESSED.with(|depth| depth.get() > 0)
}

#[cfg(target_arch = "wasm32")]
pub(crate) const fn offscreen_dialogs_suppressed() -> bool { false }

/// Drops synthetic `Tx::send_key` requests latched while running an offscreen refusal callback
/// (including any nested `Tx::element_at` or `App::on_panic` hook). Re-entrant and panic-safe.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn suppress_offscreen_refusal_keys() -> OffscreenGuard {
    OffscreenGuard::enter(&OFFSCREEN_REFUSAL_KEYS_SUPPRESSED)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn offscreen_refusal_keys_suppressed() -> bool {
    OFFSCREEN_REFUSAL_KEYS_SUPPRESSED.with(|depth| depth.get() > 0)
}

#[cfg(target_arch = "wasm32")]
pub(crate) const fn offscreen_refusal_keys_suppressed() -> bool { false }

/// One frame handed to a compositor.
pub struct Frame<'a, S: 'static> {
    pub device: &'a rune_gpu::Device,
    pub queue: &'a rune_gpu::Queue,
    pub encoder: &'a mut rune_gpu::CommandEncoder,
    /// The window surface or the offscreen target. Its texture can be larger than `size` on
    /// Windows drag-resize frames when `Compositor::draws_own` is `false` (see `draws_own`).
    pub target: &'a rune_gpu::TextureView,
    pub format: rune_gpu::TextureFormat,
    /// Target size in device pixels.
    pub size: (u32, u32),
    /// Real seconds since the previous frame (0 on the first).
    pub dt: f64,
    /// CPU milliseconds `Runtime::frame` took this frame (handlers, view, layout, animation).
    pub update_ms: f64,
    /// Instances, `marks`, the clock (`t`), the pointer, element rects and app state.
    pub rt: &'a mut Runtime<S>,
    /// Rune's own renderer: `prepare_lists`, `encode_layers`, then `draw_range` draw complete
    /// painter scopes into any target (`add_format` for non-target formats). Layer begin/end
    /// records must remain balanced; do not partition a scope by primitive kind.
    pub ui: &'a mut Renderer,
}

pub use rune_render::DeviceKey;

/// What a [`GpuHandle`] lends: a Rune GPU's device and queue. The GPU holds the only strong
/// reference, so no handle keeps a device alive after Rune lets it go.
pub(crate) struct Lease {
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
    /// D3D12 removes a device before wgpu hears of it, as `Gpu::is_lost` knows.
    removal: rune_gpu::health::Removal,
}

impl Lease {
    pub(crate) fn new(device: &rune_gpu::Device, queue: &rune_gpu::Queue) -> Arc<Lease> {
        Arc::new(Lease { device: device.clone(), queue: queue.clone(), removal: rune_gpu::health::Removal::watch(device) })
    }
}

/// Rune's device and queue for work off the frame: worker threads upload buffers and atlases and
/// build pipelines ahead of the compositor that draws with them. `Clone`, and `Send + Sync` off
/// the web; take one from [`Frame::gpu_handle`] whenever [`Frame::device_key`] changes, or, on
/// macOS, before the first frame from [`prewarm_gpu_with`](crate::prewarm_gpu_with).
///
/// - **Borrow, don't keep.** [`GpuHandle::with`] lends the device and queue for one closure. Keep
///   what it makes (buffers, textures, pipelines), not clones of the device or queue.
/// - **Loss.** [`GpuHandle::is_lost`] turns true, and `with` returns `None`, once the device is
///   lost (a driver reset, a failed Metal command buffer, `Device::destroy`) or Rune has let it go
///   (replaced after a loss, its window closed, `GpuLossPolicy::Terminal`). Drop what you made on
///   it then, as [`Compositor::release_gpu`] drops the compositor's: everything made on a device
///   keeps it alive, and on D3D12 a removed device blocks its replacement until it's gone. The
///   compositor's next frame has a new key and a new handle to build on.
/// - **Matching frames.** What a handle made draws in frames whose `device_key` is its
///   [`GpuHandle::key`].
/// - **Pipelines.** Build them on a worker too, while Rune draws the first frames. Pass a
///   `wgpu::PipelineCache` when `device.features()` has `PIPELINE_CACHE` (device-dependent on
///   Rune's native Metal backend—check `device.features()` rather than assuming support, as
///   devices without `MTLBinaryArchive` / `architecture` omit it; wgpu's Metal backend doesn't
///   expose it): save its `get_data` and pass it back on the next launch, and pipelines it holds
///   are made without compiling. Stale data (another GPU, OS or Rune build) just compiles again.
/// - **Ordering.** `Queue::write_buffer` and `write_texture` calls land ahead of the queue's next
///   submission, so a resource handed to the compositor after `with` returns has its bytes in the
///   frame that draws it. Command buffers a worker submits run in submission order with Rune's
///   frames; wait for them off the frame with `Queue::on_submitted_work_done` and `Device::poll`.
///
/// ```no_run
/// # use rune::compose::{Compositor, DeviceKey, Frame, GpuHandle};
/// # use rune::wgpu;
/// # use std::sync::mpsc::Sender;
/// struct Pages { key: Option<DeviceKey>, worker: Sender<GpuHandle> }
///
/// impl Compositor<()> for Pages {
///     fn render(&mut self, f: &mut Frame<'_, ()>) {
///         if self.key != Some(f.device_key()) && let Some(gpu) = f.gpu_handle() {
///             self.key = Some(gpu.key());
///             self.worker.send(gpu).ok(); // the worker builds on this device from now on
///         }
///         f.draw_ui();
///     }
/// }
///
/// // On the worker thread:
/// fn upload(gpu: &GpuHandle, bytes: &[u8]) -> Option<wgpu::Buffer> {
///     gpu.with(|device, queue| {
///         let buffer = device.create_buffer(&wgpu::BufferDescriptor {
///             label: Some("scene"), size: bytes.len() as u64,
///             usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
///         });
///         queue.write_buffer(&buffer, 0, bytes);
///         buffer
///     })
/// }
/// ```
#[derive(Clone)]
pub struct GpuHandle {
    lease: Weak<Lease>,
    lost: Arc<AtomicBool>,
    key: DeviceKey,
}

impl GpuHandle {
    pub(crate) fn new(lease: Weak<Lease>, lost: Arc<AtomicBool>, key: DeviceKey) -> GpuHandle {
        GpuHandle { lease, lost, key }
    }

    /// The [`Frame::device_key`] of the frames this device draws.
    pub fn key(&self) -> DeviceKey {
        self.key
    }

    /// Whether the device was lost or Rune let it go: drop what was made on it.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire) || self.lease.upgrade().is_none_or(|lease| lease.removal.removed())
    }

    /// Runs `f` with the device and queue, or returns `None` once [`GpuHandle::is_lost`]. The
    /// device stays alive while `f` runs, even if Rune lets it go meanwhile, so keep `f` short.
    #[inline(never)]
    fn upgrade_live(&self) -> Option<Arc<Lease>> {
        if self.lost.load(Ordering::Acquire) { return None }
        self.lease.upgrade().filter(|lease| !lease.removal.removed())
    }

    pub fn with<R>(&self, f: impl FnOnce(&rune_gpu::Device, &rune_gpu::Queue) -> R) -> Option<R> {
        let lease = self.upgrade_live()?;
        Some(f(&lease.device, &lease.queue))
    }
}

impl std::fmt::Debug for GpuHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuHandle").field("key", &self.key).field("lost", &self.is_lost()).finish()
    }
}

impl<S: 'static> Frame<'_, S> {
    /// Key of the window rendering this frame ([`Runtime::window_key`], [`Cx::window_key`](crate::Cx::window_key), [`Tx::window_key`](crate::Tx::window_key)).
    pub fn window_key(&self) -> Option<&str> { self.rt.window_key() }
    /// The device `device` is, as a key that changes whenever the frame moves to another one.
    #[inline] pub fn device_key(&self) -> DeviceKey { self.ui.device_key() }

    /// A handle to this frame's device and queue for worker threads ([`GpuHandle`]), when the
    /// renderer belongs to a Rune host; `None` for a standalone [`Renderer::new`].
    #[inline] pub fn gpu_handle(&self) -> Option<GpuHandle> { self.ui.gpu_handle() }

    /// The `wgpu::Instance` that created this frame's device, when the renderer belongs to a Rune
    /// host.
    ///
    /// Returns `Some` across all Rune-managed hosts: Windows (DX12 wgpu), Linux (Vulkan wgpu),
    /// macOS wgpu (`GpuBackend::Wgpu`), macOS and iOS native Metal (`GpuBackend::Metal`, wrapped
    /// through wgpu's custom backend), and browser WebGPU and WebGL2 (`wasm32`). Returns `None`
    /// when `Frame::ui` is a standalone [`Renderer::new`] or [`Renderer::try_new`] with no
    /// attached GPU.
    ///
    /// On macOS, Rune's default native Metal backend implements the wgpu subset Rune uses; an
    /// embedded renderer that needs render bundles, indirect draws, occlusion queries, or other
    /// wgpu features should opt into `App::gpu_backend(GpuBackend::Wgpu)` and
    /// `prewarm_gpu_on(GpuBackend::Wgpu)`.
    ///
    /// ```no_run
    /// # use rune::compose::{Compositor, DeviceKey, Frame};
    /// # use rune::wgpu;
    /// # struct Engine;
    /// # impl Engine {
    /// #     fn new(_: wgpu::Instance, _: wgpu::Adapter, _: wgpu::Device, _: wgpu::Queue) -> Self { Self }
    /// # }
    /// struct Embedded {
    ///     key: Option<DeviceKey>,
    ///     engine: Option<Engine>,
    /// }
    ///
    /// impl Compositor<()> for Embedded {
    ///     fn render(&mut self, f: &mut Frame<'_, ()>) {
    ///         if self.key != Some(f.device_key())
    ///             && let (Some(inst), Some(adap)) = (f.instance(), f.adapter())
    ///         {
    ///             self.engine = Some(Engine::new(
    ///                 inst.clone(),
    ///                 adap.clone(),
    ///                 f.device.clone(),
    ///                 f.queue.clone(),
    ///             ));
    ///             f.restore_device_callbacks();
    ///             self.key = Some(f.device_key());
    ///         }
    ///         f.draw_ui();
    ///     }
    ///
    ///     fn release_gpu(&mut self) {
    ///         self.engine = None;
    ///         self.key = None;
    ///     }
    /// }
    /// ```
    #[inline] pub fn instance(&self) -> Option<&rune_gpu::Instance> { self.ui.gpu_instance() }

    /// The `wgpu::Adapter` that created this frame's device, when the renderer belongs to a Rune
    /// host.
    ///
    /// Returns `Some` across Windows (DX12 wgpu), Linux (Vulkan wgpu), macOS wgpu
    /// (`GpuBackend::Wgpu`), macOS and iOS native Metal (`GpuBackend::Metal`, wrapped through
    /// wgpu's custom backend), and browser WebGPU and WebGL2 (`wasm32`). Returns `None` when
    /// `Frame::ui` is a standalone [`Renderer::new`] or [`Renderer::try_new`] with no attached
    /// GPU.
    ///
    /// On macOS, embedded engines needing render bundles, indirect draws, or occlusion queries
    /// should opt into `App::gpu_backend(GpuBackend::Wgpu)` and
    /// `prewarm_gpu_on(GpuBackend::Wgpu)`.
    ///
    /// ```no_run
    /// # use rune::compose::Frame;
    /// # use rune::wgpu;
    /// # fn inspect<S: 'static>(f: &Frame<'_, S>) -> Option<wgpu::AdapterInfo> {
    /// f.adapter().map(wgpu::Adapter::get_info)
    /// # }
    /// ```
    #[inline] pub fn adapter(&self) -> Option<&rune_gpu::Adapter> { self.ui.gpu_adapter() }

    /// Re-installs Rune's device-lost and uncaptured-error callbacks on `self.device`.
    ///
    /// Call this right after initializing an embedded renderer that overwrites wgpu's single-slot
    /// `Device::set_device_lost_callback` or `Device::on_uncaptured_error` handlers so Rune keeps
    /// owning window recovery and bounded error logging:
    ///
    /// - On native wgpu (Windows DX12, Linux Vulkan, macOS `GpuBackend::Wgpu`): re-registers
    ///   Rune's device-lost callback against the same `Gpu::is_lost` flag, and re-registers
    ///   Rune's bounded uncaptured-error logger with the same deduplication state on surface
    ///   devices (headless devices keep wgpu's validation panic).
    /// - On macOS/iOS native Metal (`GpuBackend::Metal`): the same, through the backend's own
    ///   device-lost callback and uncaptured-error handler.
    /// - On browser WebGPU (`wasm32`): clears any foreign JS `device.onuncapturederror` handler
    ///   while leaving Rune's `addEventListener('uncapturederror', ...)` and `device.lost.then`
    ///   watchers intact without adding duplicates.
    /// - On browser WebGL2 (`wasm32`): re-registers Rune's `console.error` uncaptured-error
    ///   logger (keeping the same deduplication log) and device-lost callback.
    /// - On a standalone [`Renderer`] with no attached GPU: no-op.
    ///
    /// ```no_run
    /// # use rune::compose::Frame;
    /// # use rune::wgpu;
    /// # fn attach_external<S: 'static>(f: &mut Frame<'_, S>, init_engine: impl FnOnce(&wgpu::Instance, &wgpu::Adapter, &wgpu::Device, &wgpu::Queue)) {
    /// if let (Some(inst), Some(adap)) = (f.instance(), f.adapter()) {
    ///     init_engine(inst, adap, f.device, f.queue);
    ///     f.restore_device_callbacks();
    /// }
    /// # }
    /// ```
    #[inline] pub fn restore_device_callbacks(&self) { self.ui.restore_device_callbacks(self.device); }
    /// Active per-device Vulkan `wgpu::PipelineCache` (call [`Self::note_pipeline_compiled`] after builds).
    pub fn pipeline_cache(&self) -> Option<rune_gpu::PipelineCache> { crate::render::wgpu_pipeline_cache(self.device) }
    /// Marks `self.device`'s persistent `wgpu::PipelineCache` dirty for async save after present.
    pub fn note_pipeline_compiled(&self) { crate::render::note_pipeline_compiled(self.device); }

    /// True when the frame is sRGB-blended (`App::srgb_blend`): `target` is a non-sRGB view and
    /// premultiplied colours, in `ui` passes and in layers, are sRGB-encoded. False: linear
    /// premultiplied values, encoded by the `*Srgb` target on write. Build effect pipelines and
    /// encode their output to match (`FxRenderer::set_srgb_blend` in rune-fx).
    #[inline] pub fn srgb_blend(&self) -> bool { self.ui.srgb_blend() }

    /// Packed explicit scroll-fade stops for this frame (`FxRenderer::set_fade_stops` in rune-fx
    /// or `clip_alpha_stops` in `CLIP_WGSL`).
    #[inline] pub fn fade_stops(&self) -> [f32; 2] { self.rt.fade_stops() }

    /// `queue.write_buffer` without its per-call staging buffer: `data` goes through Rune's
    /// reused staging memory and lands in `buffer` at `offset` ahead of the commands recorded
    /// into `encoder` after this call. `offset` and `data.len()` are multiples of 4.
    #[inline] pub fn write_buffer(&mut self, buffer: &rune_gpu::Buffer, offset: u64, data: &[u8]) { self.ui.write_buffer(self.device, self.queue, self.encoder, buffer, offset, data); }

    /// Iterates every `El::effect` slot in this frame's laid-out instances, in painter order.
    ///
    /// Call this before opening compositor passes or calling `Renderer::prepare` to find slots by
    /// [`EffectSlot::mark`], size offscreen targets from [`EffectSlot::rect`] and
    /// [`EffectSlot::scale`], or read [`EffectSlot::data`] in the same frame layout ran. Does not
    /// require `Runtime::track_marks`.
    ///
    /// This borrows `&Frame`. To encode into `f.encoder` while iterating without cloning, call
    /// [`Runtime::effect_slots`] on `f.rt` directly (borrowing only `f.rt`).
    pub fn effect_slots(&self) -> impl Iterator<Item = EffectSlot<'_>> {
        self.rt.effect_slots()
    }

    /// Finds the first `El::effect` slot in this frame tagged `mark`, in painter order.
    ///
    /// Convenience over [`Self::effect_slots`] when each mark identifies one slot. If multiple
    /// slots can share a mark (such as an outgoing slot playing its exit transition beside its
    /// replacement), iterate [`Self::effect_slots`] or [`Runtime::effect_slots`] instead.
    pub fn effect_slot(&self, mark: u32) -> Option<EffectSlot<'_>> {
        self.rt.effect_slot(mark)
    }

    /// Imports `surface`'s current frame onto this frame's GPU device as `wgpu::Texture` plane(s),
    /// reusing Rune's per-device importer and texture cache across frames (zero-copy
    /// `CVMetalTextureCache` on macOS on both [`GpuBackend::Metal`](crate::GpuBackend::Metal) and
    /// [`GpuBackend::Wgpu`](crate::GpuBackend::Wgpu), pooled copy on Windows shared textures and
    /// Linux dmabufs, in-place NV12 planes for Windows hardware-decoded video, and texture upload
    /// for [`ByteFrame`](crate::native_surface::ByteFrame)).
    ///
    /// Returns `Ok(None)` when `surface` holds no frame, `Ok(Some(imported))` with the plane
    /// texture(s) and colour/orientation metadata when a frame is present, or `Err` if importing
    /// failed (the same error is recorded on
    /// [`NativeSurface::last_error`](crate::NativeSurface::last_error)).
    ///
    /// Repeated calls for an unchanged frame return the cached texture(s) without re-importing or
    /// re-copying. Importer state belongs to this frame's device (`self.device_key()`) and drops
    /// automatically on device loss. When `surface` lives inside `self.rt.state`, either clone the
    /// cheap `NativeSurface` handle or call `f.ui.surface_texture(f.device, f.queue, &f.rt.state.surface)`.
    ///
    /// Samples the surface's already-pushed frame mailbox; it does not pull a
    /// [`Player`](crate::Player)-backed surface unless that surface is also drawn in the view tree.
    ///
    /// ```no_run
    /// # use rune::compose::{Compositor, DeviceKey, Frame};
    /// # use rune::{NativeSurface, wgpu};
    /// struct Scene {
    ///     surface: NativeSurface,
    ///     device_key: Option<DeviceKey>,
    ///     revision: Option<u64>,
    ///     view: Option<wgpu::TextureView>,
    /// }
    ///
    /// impl Compositor<()> for Scene {
    ///     fn render(&mut self, f: &mut Frame<'_, ()>) {
    ///         if let Ok(Some(imported)) = f.surface_texture(&self.surface) {
    ///             if self.device_key != Some(f.device_key()) || self.revision != Some(imported.revision()) {
    ///                 self.view = Some(imported.texture().create_view(&Default::default()));
    ///                 self.device_key = Some(f.device_key());
    ///                 self.revision = Some(imported.revision());
    ///             }
    ///         }
    ///         f.draw_ui();
    ///     }
    ///
    ///     fn release_gpu(&mut self) {
    ///         self.view = None;
    ///         self.device_key = None;
    ///         self.revision = None;
    ///     }
    /// }
    /// ```
    #[cfg(feature = "media")]
    #[inline]
    pub fn surface_texture(&mut self, surface: &crate::NativeSurface) -> Result<Option<crate::native_surface::ImportedSurface>, String> {
        frame_surface_texture(self.ui, self.device, self.queue, self.encoder, surface)
    }

    /// Every effect slot of this frame paints what it painted in the last: with
    /// [`Compositor::partial_frames`], `Renderer::draw_with` then redraws only the regions that
    /// changed, and calls the hook only for slots that reach one. Call it before drawing, on
    /// frames where nothing a slot shows changed (a slot that moved or resized is redrawn where it
    /// was and is: its instance changed). Frames with a backdrop slot (`El::effect_backdrop`)
    /// still draw whole, but may present only the dirty rectangles when every backdrop slot lies
    /// inside one. Without `partial_frames` it does nothing.
    #[inline] pub fn effects_unchanged(&mut self) { self.ui.effects_unchanged(); }

    /// Schedules one follow-up frame without keeping [`Compositor::animating`] true.
    ///
    /// Use this inside [`Compositor::render`] when the compositor needs exactly one more
    /// frame (for example, to finish a chunk of work or show a newly prepared resource) and
    /// wants the window to return to idle automatically after that frame instead of tracking
    /// a one-shot flag in [`Compositor::animating`].
    ///
    /// For work finishing later on a background thread, keep [`Compositor::animating`] false
    /// and wake the window once with [`Waker`](crate::Waker) or
    /// [`AppHandle::wake`](crate::AppHandle::wake).
    #[inline] pub fn request_redraw(&mut self) { self.rt.core_mut().frame.request_compositor_redraw(); }

    /// Repaints the window's live UI into an isolated [`ScaledPaint`] at `scale` device pixels per
    /// view point (with grayscale text smoothing for off-window / 3D-plane textures) without
    /// changing the window's `env.scale` or live frame state.
    ///
    /// Pass the result to [`Self::draw_scaled_range_with`],
    /// [`Renderer::prepare_scaled`], or [`Renderer::prepare_lists`] to draw complete painter
    /// scopes into an app-owned texture.
    #[inline] pub fn paint_at_scale(&mut self, scale: f32) -> Result<ScaledPaint, String> { self.rt.paint_at_scale(scale) }

    /// Repaints the window-point rectangle `rect` (`[x, y, width, height]`) of the window's live
    /// UI into an isolated, origin-translated [`ScaledPaint`] at `scale` device pixels per view
    /// point without modifying the live frame.
    ///
    /// Capture limits apply only to `rect`'s scaled pixel size while preserving ancestor clips,
    /// siblings, and overlays and culling elements outside `rect`.
    #[inline] pub fn paint_rect_at_scale(&mut self, rect: [f32; 4], scale: f32) -> Result<ScaledPaint, String> { self.rt.paint_rect_at_scale(rect, scale) }

    /// Repaints the mounted element subtree named `key` into an isolated, origin-translated
    /// [`ScaledPaint`] at `scale` device pixels per view point without modifying the live frame.
    #[inline] pub fn paint_subtree_at_scale(&mut self, key: &str, scale: f32) -> Result<ScaledPaint, String> { self.rt.paint_subtree_at_scale(key, scale) }

    /// Repaints the window's UI at `scale` device pixels per view point and encodes it directly
    /// into `view` on this frame's `encoder` with grayscale text blending (`lcd_frame = false`),
    /// returning the painted `(width, height)` in device pixels.
    ///
    /// The window's own `env.scale`, live instances, and subsequent draws (such as
    /// [`Self::draw_ui`]) on the same `encoder` remain unaffected.
    #[inline]
    pub fn draw_ui_at_scale(&mut self, view: &rune_gpu::TextureView, format: rune_gpu::TextureFormat, load: rune_gpu::LoadOp<rune_gpu::Color>, scale: f32) -> Result<(u32, u32), String> {
        draw_ui_scaled_core(self.scaled_draw_ctx(), None, view, format, load, scale)
    }

    /// Repaints the window-point rectangle `rect` (`[x, y, width, height]`) of the window's UI at
    /// `scale` device pixels per view point and encodes it directly into `view` on this frame's
    /// `encoder`, returning the painted `(width, height)` in device pixels.
    #[inline]
    pub fn draw_ui_rect_at_scale(&mut self, view: &rune_gpu::TextureView, format: rune_gpu::TextureFormat, load: rune_gpu::LoadOp<rune_gpu::Color>, rect: [f32; 4], scale: f32) -> Result<(u32, u32), String> {
        draw_ui_scaled_core(self.scaled_draw_ctx(), Some(rect), view, format, load, scale)
    }

    /// Draws `range` of a [`ScaledPaint`] into an app-owned `view` on this frame's `encoder` with
    /// grayscale text blending (`lcd_frame = false`), calling `hook` at each `El::effect` slot.
    ///
    /// Restores the renderer's per-frame settings (and re-prepares the window's native surfaces if
    /// any were present) so [`Self::draw_ui`] or other window-scale passes on the same `encoder`
    /// stay unaffected.
    #[inline]
    pub fn draw_scaled_range_with(&mut self, scaled: &ScaledPaint, view: &rune_gpu::TextureView, format: rune_gpu::TextureFormat, load: rune_gpu::LoadOp<rune_gpu::Color>, range: std::ops::Range<u32>, hook: &mut EffectBackdropHook<'_>) {
        draw_scaled_range_core(self.scaled_draw_ctx(), scaled, view, format, load, range, hook);
    }

    #[inline(always)]
    fn scaled_draw_ctx(&mut self) -> ScaledDrawCtx<'_> {
        ScaledDrawCtx { core: self.rt.core_mut(), ui: self.ui, device: self.device, queue: self.queue, encoder: self.encoder, size: self.size }
    }
}

struct ScaledDrawCtx<'a> { core: &'a mut RuntimeCore, ui: &'a mut Renderer, device: &'a rune_gpu::Device, queue: &'a rune_gpu::Queue, encoder: &'a mut rune_gpu::CommandEncoder, size: (u32, u32) }

#[cfg(feature = "media")]
#[inline(never)]
fn frame_surface_texture(ui: &mut Renderer, device: &rune_gpu::Device, queue: &rune_gpu::Queue, encoder: &mut rune_gpu::CommandEncoder, surface: &crate::NativeSurface) -> Result<Option<crate::native_surface::ImportedSurface>, String> {
    let imported = ui.surface_texture(device, queue, surface)?;
    if let Some(s) = &imported { let _ = s.encode_wait(encoder); }
    Ok(imported)
}

#[inline(never)]
fn draw_ui_scaled_core(ctx: ScaledDrawCtx<'_>, rect: Option<[f32; 4]>, view: &rune_gpu::TextureView, format: rune_gpu::TextureFormat, load: rune_gpu::LoadOp<rune_gpu::Color>, scale: f32) -> Result<(u32, u32), String> {
    let scaled = match rect { Some(r) => ctx.core.paint_rect_at_scale(r, scale)?, None => ctx.core.paint_at_scale(scale)? };
    let (size, range) = (scaled.size, scaled.instance_range());
    draw_scaled_range_core(ctx, &scaled, view, format, load, range, &mut |_, _| {});
    Ok(size)
}

#[inline(never)]
fn draw_scaled_range_core(ctx: ScaledDrawCtx<'_>, scaled: &ScaledPaint, view: &rune_gpu::TextureView, format: rune_gpu::TextureFormat, load: rune_gpu::LoadOp<rune_gpu::Color>, range: std::ops::Range<u32>, hook: &mut EffectBackdropHook<'_>) {
    ctx.core.frame.clear_default_ui_prepared();
    let paint = ctx.core.paint_buffers_mut();
    #[cfg(feature = "media")]
    let had_live_surfaces = !paint.surfaces.is_empty();
    #[cfg(not(feature = "media"))]
    let _ = ctx.size;
    ctx.ui.draw_scaled_target_range_with(ctx.device, ctx.queue, ctx.encoder, paint.images, paint.atlas, scaled, view, format, load, range, hook);
    #[cfg(feature = "media")]
    if had_live_surfaces || !scaled.surfaces.is_empty() { ctx.ui.prepare_surfaces(ctx.device, ctx.queue, paint.surfaces, ctx.size); }
}

/// One `El::effect` slot present in a frame's laid-out instances ([`Frame::effect_slots`],
/// [`Frame::effect_slot`], [`Runtime::effect_slots`], [`Runtime::effect_slot`]).
///
/// Use this before opening compositor passes or calling `Renderer::prepare` to size offscreen
/// targets (for example an MSAA + depth 3D scene) from [`Self::rect`] and [`Self::scale`] in the
/// same frame the slot is laid out. When drawing the slot inside Rune's pass via
/// `Renderer::draw_with`, [`EffectSite`](crate::render::EffectSite) supplies the pass's target
/// `format` (`Frame::format` on the frame target, `Renderer::layer_format` inside an isolated layer),
/// `origin`, `size`, `in_layer` and `backdrop`.
///
/// ```no_run
/// # use rune::{Compositor, Frame, render::EffectSite, wgpu};
/// # const VIEWPORT: u32 = 1;
/// # struct App;
/// # struct Scene;
/// # impl Scene {
/// #     fn render_offscreen(&mut self, _: &wgpu::Device, _: &wgpu::Queue, _: &mut wgpu::CommandEncoder, _: [f32; 4], _: f32) {}
/// #     fn blit(&mut self, _: &mut wgpu::RenderPass<'_>, _: &EffectSite<'_>) {}
/// # }
/// impl Compositor<App> for Scene {
///     fn render(&mut self, f: &mut Frame<'_, App>) {
///         if let Some(slot) = f.effect_slot(VIEWPORT) {
///             let (rect, scale) = (slot.rect, slot.scale);
///             self.render_offscreen(f.device, f.queue, f.encoder, rect, scale);
///         }
///         let clear = f.rt.clear_color();
///         f.prepare_ui();
///         f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
///             if site.mark == VIEWPORT {
///                 self.blit(pass, site);
///             }
///         });
///     }
/// }
/// ```
pub use rune_render::EffectSlot;
pub(crate) use rune_render::effect_slots_in;

#[inline(never)]
pub(crate) fn find_effect_slot(instances: &[Instance], mark: u32) -> Option<EffectSlot<'_>> {
    effect_slots_in(instances).find(|slot| slot.mark == mark)
}

impl<S: 'static> Runtime<S> {
    #[inline] pub fn effect_slots(&self) -> impl Iterator<Item = EffectSlot<'_>> { effect_slots_in(&self.instances) }
    #[inline] pub fn effect_slot(&self, mark: u32) -> Option<EffectSlot<'_>> { find_effect_slot(&self.instances, mark) }
}

pub fn is_glyph(i: &Instance) -> bool {
    i.kind() == Some(Kind::Glyph)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "compose_tests.rs"]
mod tests;
