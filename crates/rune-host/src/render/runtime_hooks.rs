//! Host-owned renderer and CPU-painter hook dispatch and subtree-capture entry points relocated
//! out of `crate::runtime` ahead of extracting `crates/rune-runtime`.
//!
//! Keeps `Renderer`, `Gpu`, `CpuPainter`, and `SubtreeReadbackQueue` implementations inside
//! `crate::render` while preserving the existing lazy `OnceLock` + `USED_SHADER` / `USED_VIDEO` /
//! `subtree_capture_used` latches so Thin LTO dead-strips unused shader, GPU surface, and subtree
//! readback paths automatically.

#![forbid(unsafe_code)]

#[cfg(all(target_os = "windows", feature = "media"))]
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::cpu_boot::CpuPainter;
use super::subtree_readback::SubtreeReadbackQueue;
use super::{ElementShaderDraw, Gpu, Renderer};
use crate::runtime::RuntimeCore;
use crate::runtime::hooks::HookSlot;

/// Dispatch table for renderer-typed custom [`ElementShader`](crate::ElementShader) status
/// polling/watching, prewarming, and draw-list upload.
#[doc(hidden)] pub struct ElementShaderHooks {
    #[doc(hidden)] pub flush_statuses: fn(&mut Renderer, &Gpu, &mut RuntimeCore) -> bool,
    #[doc(hidden)] pub watch_shaders: fn(&mut Renderer, &Gpu, &mut RuntimeCore),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub set_sync: fn(&mut Renderer, bool),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub set_prewarm_shaders: fn(&mut Renderer, &[crate::ShaderSpec]),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub apply_prewarm_shaders: fn(
        &mut Vec<crate::ShaderSpec>,
        &[crate::ShaderSpec],
        Option<(&Gpu, &mut Renderer)>,
        &mut RuntimeCore,
    ),
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    #[doc(hidden)] pub set_element_shaders: fn(&mut Renderer, &[ElementShaderDraw]),
}

static ELEMENT_SHADER_HOOK: HookSlot<ElementShaderHooks> = HookSlot::new();

fn flush_element_shader_statuses_impl(
    renderer: &mut Renderer,
    gpu: &Gpu,
    rt: &mut RuntimeCore,
) -> bool {
    rt.sync_shader_statuses_from(|watched, report| {
        renderer.sync_element_shader_statuses(&gpu.device, watched, report);
    })
}

fn watch_element_shaders_impl(renderer: &mut Renderer, gpu: &Gpu, rt: &mut RuntimeCore) {
    let changed = rt.sync_shader_statuses_from(|watched, report| {
        renderer.watch_element_shaders(&gpu.device, watched, report);
    });
    if changed {
        rt.live_wake().notify();
    }
}

fn set_sync_element_shaders_impl(renderer: &mut Renderer, sync: bool) {
    renderer.set_sync_element_shaders(sync);
}

fn set_prewarm_shaders_impl(renderer: &mut Renderer, specs: &[crate::ShaderSpec]) {
    renderer.set_prewarm_shaders(specs.iter().cloned());
}

fn apply_prewarm_shaders_impl(
    retained: &mut Vec<crate::ShaderSpec>,
    incoming: &[crate::ShaderSpec],
    gpu_and_renderer: Option<(&Gpu, &mut Renderer)>,
    rt: &mut RuntimeCore,
) {
    let changed =
        rune_render_core::element_shader::merge_prewarm_specs(retained, incoming.iter().cloned());
    if let Some((gpu, renderer)) = gpu_and_renderer {
        renderer.set_frame_wake(rt.live_wake());
        if changed {
            renderer.set_prewarm_shaders(retained.iter().cloned());
        }
        for spec in incoming {
            renderer.prewarm_shader(&gpu.device, spec);
        }
        watch_element_shaders_impl(renderer, gpu, rt);
    }
}

fn set_element_shaders_impl(renderer: &mut Renderer, shaders: &[ElementShaderDraw]) {
    renderer.set_element_shaders(shaders);
}

#[cold]
#[inline(never)]
fn register_element_shader_cold() {
    crate::gpu::register_wgsl_compiler();
    ELEMENT_SHADER_HOOK.register(ElementShaderHooks {
        flush_statuses: flush_element_shader_statuses_impl,
        watch_shaders: watch_element_shaders_impl,
        set_sync: set_sync_element_shaders_impl,
        set_prewarm_shaders: set_prewarm_shaders_impl,
        apply_prewarm_shaders: apply_prewarm_shaders_impl,
        set_element_shaders: set_element_shaders_impl,
    });
}

#[inline(always)]
fn element_shader() -> Option<&'static ElementShaderHooks> {
    if let Some(h) = ELEMENT_SHADER_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::USED_SHADER.load(Ordering::Relaxed) {
        register_element_shader_cold();
        return ELEMENT_SHADER_HOOK.get();
    }
    None
}

#[inline]
#[doc(hidden)] pub fn flush_element_shader_statuses(
    renderer: &mut Renderer,
    gpu: &Gpu,
    rt: &mut RuntimeCore,
) -> bool {
    let Some(h) = element_shader() else {
        return false;
    };
    (h.flush_statuses)(renderer, gpu, rt)
}

#[inline]
#[doc(hidden)] pub fn watch_element_shaders(renderer: &mut Renderer, gpu: &Gpu, rt: &mut RuntimeCore) {
    if let Some(h) = element_shader() {
        (h.watch_shaders)(renderer, gpu, rt);
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn set_sync_element_shaders(renderer: &mut Renderer, sync: bool) {
    if let Some(h) = element_shader() {
        (h.set_sync)(renderer, sync);
    }
}

/// Forwards `specs` to `renderer.set_prewarm_shaders(...)` whenever the shader hook is registered
/// (including empty slices so reused renderers clear previously registered specs cleanly), and
/// skips when no shader API has been registered in this process.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn set_prewarm_shaders(renderer: &mut Renderer, specs: &[crate::ShaderSpec]) {
    let Some(h) = element_shader() else {
        debug_assert!(
            specs.is_empty(),
            "prewarm shaders set without shader hook registered"
        );
        return;
    };
    (h.set_prewarm_shaders)(renderer, specs);
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn apply_prewarm_shaders(
    retained: &mut Vec<crate::ShaderSpec>,
    incoming: &[crate::ShaderSpec],
    gpu_and_renderer: Option<(&Gpu, &mut Renderer)>,
    rt: &mut RuntimeCore,
) {
    let Some(h) = element_shader() else {
        debug_assert!(
            incoming.is_empty(),
            "prewarm shaders applied without shader hook registered"
        );
        return;
    };
    (h.apply_prewarm_shaders)(retained, incoming, gpu_and_renderer, rt);
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn set_element_shaders(renderer: &mut Renderer, shaders: &[ElementShaderDraw]) {
    let Some(h) = element_shader() else {
        debug_assert!(
            shaders.is_empty(),
            "element shaders uploaded without shader hook registered"
        );
        return;
    };
    (h.set_element_shaders)(renderer, shaders);
}

/// Dispatch table for renderer-typed `El::video` / `El::native_surface` GPU surface preparation.
#[cfg(feature = "native-surface")]
#[doc(hidden)] pub struct GpuSurfaceHooks {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub build_gpu_surfaces: fn(&mut Renderer, &rune_gpu::Device, &RuntimeCore),
    #[doc(hidden)] pub prepare_gpu_surfaces:
        fn(&mut Renderer, &rune_gpu::Device, &rune_gpu::Queue, &RuntimeCore, (u32, u32)),
}

#[cfg(feature = "native-surface")]
static GPU_SURFACE_HOOK: HookSlot<GpuSurfaceHooks> = HookSlot::new();

#[cfg(feature = "native-surface")]
fn build_gpu_surfaces_impl(renderer: &mut Renderer, device: &rune_gpu::Device, rt: &RuntimeCore) {
    renderer.build_surfaces(device, &rt.surfaces, rt.live_notifier());
}

#[cfg(feature = "native-surface")]
fn prepare_gpu_surfaces_impl(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    rt: &RuntimeCore,
    size: (u32, u32),
) {
    renderer.prepare_surfaces(device, queue, &rt.surfaces, size);
}

#[cfg(feature = "native-surface")]
#[cold]
#[inline(never)]
fn register_gpu_surfaces_cold() {
    super::facade::surface_backend::ensure_surface_backend_hooks();
    GPU_SURFACE_HOOK.register(GpuSurfaceHooks {
        build_gpu_surfaces: build_gpu_surfaces_impl,
        prepare_gpu_surfaces: prepare_gpu_surfaces_impl,
    });
}

#[cfg(feature = "native-surface")]
#[inline(always)]
fn gpu_surfaces() -> Option<&'static GpuSurfaceHooks> {
    if let Some(h) = GPU_SURFACE_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::USED_VIDEO.load(Ordering::Relaxed) {
        register_gpu_surfaces_cold();
        return GPU_SURFACE_HOOK.get();
    }
    None
}

#[cfg(feature = "native-surface")]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn build_gpu_surfaces(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    rt: &RuntimeCore,
) {
    let Some(h) = gpu_surfaces() else {
        debug_assert!(
            rt.surfaces.is_empty(),
            "GPU surfaces queued without video hook registered"
        );
        return;
    };
    (h.build_gpu_surfaces)(renderer, device, rt);
}

#[cfg(feature = "native-surface")]
#[inline]
#[doc(hidden)] pub fn prepare_gpu_surfaces(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    rt: &RuntimeCore,
    size: (u32, u32),
) {
    let Some(h) = gpu_surfaces() else {
        debug_assert!(
            rt.surfaces.is_empty(),
            "GPU surfaces prepared without video hook registered"
        );
        return;
    };
    (h.prepare_gpu_surfaces)(renderer, device, queue, rt, size);
}

/// Enables live `crate::video` playback for a windowed shell (`window/host/init.rs`,
/// `platform/ios/driver.rs`, or `platform/web.rs`) without registering `VIDEO_HOOK`.
///
/// `crate::video::enable_playback()` flips the live-playback atomic and invokes the backend's
/// `enable()` only through an internal `OnceLock` populated on first `Player` creation, so
/// `Player`-free builds keep LTO dead-stripping while apps that create a `Player` before
/// rendering any `El::video` surface never deadlock waiting on `VIDEO_HOOK`.
#[cfg(feature = "media")]
#[cfg_attr(
    any(
        all(target_arch = "wasm32", not(feature = "web-video")),
        target_os = "android",
    ),
    allow(dead_code)
)]
#[inline]
#[doc(hidden)] pub fn enable_video_playback() {
    crate::video::enable_playback();
}

/// Dispatch table for Windows DirectComposition video layers (`window::win32::video_layer`),
/// mirroring the lazy `USED_VIDEO` latch so apps without `El::video` or `El::native_surface`
/// dead-strip the Win32 video-layer backend under Thin LTO.
#[cfg(all(target_os = "windows", feature = "media"))]
#[doc(hidden)] pub struct VideoLayerHooks {
    #[doc(hidden)] pub video_layer:
        fn(&Arc<crate::video::Shared>, Option<(u32, u32)>) -> crate::video::LayerStatus,
    #[doc(hidden)] pub video_layer_showing: fn(&Arc<crate::video::Shared>, (u32, u32)) -> bool,
    #[doc(hidden)] pub video_unlayer: fn(&Arc<crate::video::Shared>, &crate::NativeSurface),
}

#[cfg(all(target_os = "windows", feature = "media"))]
static VIDEO_LAYER_HOOK: HookSlot<VideoLayerHooks> = HookSlot::new();

#[cfg(all(target_os = "windows", feature = "media"))]
#[cold]
#[inline(never)]
fn register_video_layer_cold() {
    VIDEO_LAYER_HOOK.register(VideoLayerHooks {
        video_layer: crate::video::layer,
        video_layer_showing: crate::video::layer_showing,
        video_unlayer: crate::video::unlayer,
    });
}

/// Returns the registered Windows video-layer hooks, or `None` if no video/surface element or
/// `Runtime::surfaces` API has been used in this process.
#[cfg(all(target_os = "windows", feature = "media"))]
#[inline(always)]
#[doc(hidden)] pub fn video_layer() -> Option<&'static VideoLayerHooks> {
    if let Some(h) = VIDEO_LAYER_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::USED_VIDEO.load(Ordering::Relaxed) {
        register_video_layer_cold();
        return VIDEO_LAYER_HOOK.get();
    }
    None
}

/// Validates pending [`Tx::capture_subtree`](crate::Tx::capture_subtree) requests against
/// `renderer.max_texture_dim()` and submits prepared captures to `queue`, cancelling immediately
/// on a lost device and resolving any same-turn validation or submit failures.
///
/// Returns `true` if at least one request resolved immediately so the host schedules a redraw.
#[inline]
#[doc(hidden)] pub fn submit_gpu_subtree_captures(
    rt: &mut RuntimeCore,
    queue: &mut SubtreeReadbackQueue,
    gpu: &Gpu,
    renderer: &mut Renderer,
    wake: impl Fn() + Send + Sync + Clone + 'static,
) -> bool {
    // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
    if !cfg!(feature = "hot") && !crate::el::used::subtree_capture_used() {
        return false;
    }
    if gpu.is_lost() {
        return rt.cancel_pending_subtree_captures("GPU device lost");
    }
    let (prepared, mut resolved) = rt.prepare_pending_subtree_captures_with(renderer.max_texture_dim());
    if !prepared.is_empty() {
        let immediate = queue.submit_prepared(
            gpu,
            renderer,
            &mut rt.images,
            &mut rt.text.atlas,
            &prepared,
            wake,
        );
        resolved |= rt.resolve_subtree_captures(immediate);
    }
    resolved
}

/// Drains all in-flight captures from `queue` as failed with `reason`, then cancels any pending
/// unstarted requests with the same `reason`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn fail_gpu_subtree_captures(
    rt: &mut RuntimeCore,
    queue: &mut SubtreeReadbackQueue,
    reason: &str,
) {
    // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
    if !cfg!(feature = "hot") && !crate::el::used::subtree_capture_used() {
        return;
    }
    let failed = queue.fail_all(reason);
    rt.resolve_subtree_captures(failed);
    rt.cancel_pending_subtree_captures(reason);
}

// Placed here rather than `cpu_boot/subtree.rs` because `cpu_boot::subtree` is gated behind
// `#[cfg(feature = "cpu-boot")]`, while `CpuPainter` is exported for both real and stub builds.
impl CpuPainter {
    /// Captures the isolated element subtree named `key` from `rt` into straight-alpha sRGB
    /// [`Pixels`](crate::Pixels) at `rt`'s physical scale, with transparent background outside the
    /// element and excluding surrounding siblings, ancestor backgrounds, and overlays.
    ///
    /// Uses this painter's worker pool without disturbing its retained window buffer or tile cache.
    pub fn capture_subtree<S: 'static>(
        &mut self,
        rt: &mut crate::Runtime<S>,
        key: &str,
    ) -> Result<crate::Pixels, String> {
        crate::el::used::mark_subtree_capture();
        self.capture_subtree_core(rt.core_mut(), key)
    }

    #[doc(hidden)] pub fn capture_subtree_core(
        &mut self,
        rt: &mut RuntimeCore,
        key: &str,
    ) -> Result<crate::Pixels, String> {
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        debug_assert!(cfg!(feature = "hot") || crate::el::used::subtree_capture_used());
        let capture = rt.prepare_subtree_capture(key)?;
        self.capture_prepared_subtree(&capture, key, &mut rt.text.atlas, &rt.images)
    }

    #[doc(hidden)] pub fn capture_subtree_with_core(
        &mut self,
        rt: &mut RuntimeCore,
        key: &str,
        options: crate::el::SubtreeCaptureOptions,
    ) -> Result<crate::Pixels, String> {
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        debug_assert!(cfg!(feature = "hot") || crate::el::used::subtree_capture_used());
        let capture = rt.prepare_subtree_capture_with(key, options)?;
        self.capture_prepared_subtree(&capture, key, &mut rt.text.atlas, &rt.images)
    }

    #[doc(hidden)] pub fn capture_el_with_core(
        &mut self,
        rt: &mut RuntimeCore,
        root: crate::El,
        size: (f32, f32),
        options: crate::el::SubtreeCaptureOptions,
    ) -> Result<crate::Pixels, String> {
        debug_assert!(cfg!(feature = "hot") || crate::el::used::subtree_capture_used());
        let capture = rt.prepare_detached_capture(root, size, options)?;
        self.capture_prepared_subtree(&capture, "detached", &mut rt.text.atlas, &rt.images)
    }
}
