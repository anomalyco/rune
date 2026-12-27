//! Making a GPU device ahead of a surface (`warm_gpu`, `prewarm_gpu_with`, `warm_gpu_cache`,
//! `shutdown_gpu`), wrapping [`rune_render_core::WarmRenderer`].

#[doc(hidden)] pub use rune_render_core::WarmRenderer;

use super::Renderer;

#[cfg(not(target_arch = "wasm32"))]
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<super::Gpu>();
    assert_send::<WarmRenderer>();
    #[cfg(not(target_vendor = "apple"))]
    assert_send::<Renderer>();
};

impl Renderer {
    /// Attaches a `WarmRenderer` as a `Renderer` with no native surface renderer.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(never)]
    #[doc(hidden)] pub fn from_warm(warm: WarmRenderer) -> Renderer {
        super::ensure_host_services();
        Renderer {
            core: Box::new(rune_render_core::RendererCore::from_warm(warm)),
            gpu_host: None,
        }
    }

    /// Attaches a boxed `WarmRenderer` inside its own uninlined frame on Apple targets, where
    /// `Renderer` is `!Send` whenever `rune-render/media` is enabled (even without `rune/media`
    /// via feature unification, because `SurfaceImporter` holds `CfRef<CVMetalTextureCache>`),
    /// keeping `WarmRenderer` and `Renderer` temporaries off the caller's stack frame.
    #[cfg(all(not(target_arch = "wasm32"), target_vendor = "apple"))]
    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")), allow(dead_code))]
    #[allow(clippy::boxed_local)]
    #[inline(never)]
    #[doc(hidden)] pub fn from_warm_boxed(warm: Box<WarmRenderer>) -> Box<Renderer> {
        super::ensure_host_services();
        Box::new(Renderer {
            core: Box::new(rune_render_core::RendererCore::from_warm(*warm)),
            gpu_host: None,
        })
    }

    /// Drops surface-specific textures and scratch buffers before parking this renderer.
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    #[doc(hidden)] pub fn clear_for_park(&mut self) {
        self.core.clear_for_park();
    }

    /// Extracts the `Send` core when no native surface renderer has been created.
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    #[doc(hidden)] pub fn into_warm(self) -> Option<WarmRenderer> {
        self.core.into_warm()
    }
}

/// A window's or overlay's surface draws with `gpu`, which `warm_gpu` then leaves alone.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn surface_gpu(gpu: &std::sync::Arc<super::Gpu>) {
    super::prewarm::surface_gpu(gpu);
}

/// The active non-lost `Gpu` currently backing a live window or overlay surface, if any.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn live_surface_gpu() -> Option<std::sync::Arc<super::Gpu>> {
    super::prewarm::live()
}

/// Takes any prewarmed or parked `(Gpu, Renderer)` pair from the startup prewarm slot without
/// discarding it (used by `--first-pixels` headless runs when a prewarmed GPU is already in flight).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn take_prewarmed_gpu() -> Option<(super::Gpu, Renderer)> {
    super::prewarm::take()
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn take_parked_gpu_for_test() -> Option<(super::Gpu, super::Renderer)> {
    #[cfg(not(target_os = "macos"))]
    {
        super::prewarm::take()
    }
    #[cfg(target_os = "macos")]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn park_gpu(gpu: super::Gpu, renderer: super::Renderer) {
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    super::prewarm::park(gpu, renderer, super::prewarm::PARKED);
    #[cfg(any(target_os = "macos", target_arch = "wasm32"))]
    drop((renderer, gpu));
}

pub fn warm_gpu(features: rune_gpu::Features) {
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    super::prewarm::warm(features, None);
    #[cfg(any(target_os = "macos", target_arch = "wasm32"))]
    let _ = features;
}

pub fn warm_gpu_with(
    features: rune_gpu::Features,
    prepare: impl FnOnce(&rune_gpu::Device) + Send + 'static,
) {
    crate::gpu::register_wgsl_compiler();
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    super::prewarm::warm(features, Some(Box::new(prepare)));
    #[cfg(any(target_os = "macos", target_arch = "wasm32"))]
    let _ = (features, prepare);
}

pub fn prewarm_gpu_with(prepare: impl FnOnce(crate::compose::GpuHandle) + Send + 'static) {
    crate::gpu::register_wgsl_compiler();
    #[cfg(target_os = "macos")]
    super::prewarm::prepare(Box::new(prepare));
    #[cfg(not(target_os = "macos"))]
    let _ = prepare;
    super::device::prewarm_gpu();
}

#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
#[doc(hidden)] pub fn warm_gpu_with_owner(
    features: rune_gpu::Features,
    owner: Option<std::sync::Arc<super::loss_latch::GpuLossLatch>>,
    prepare: Box<dyn FnOnce(&rune_gpu::Device) + Send>,
) {
    super::prewarm::warm_with_owner(features, owner, Some(prepare));
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn warm_gpu_then(
    features: rune_gpu::Features,
    hardware_only: bool,
    frame: impl FnOnce(&super::Gpu, &mut Renderer) + Send + 'static,
    done: impl FnOnce(super::warm_machine::WarmOutcome) + Send + 'static,
) -> std::io::Result<()> {
    super::prewarm::warm_then(features, hardware_only, frame, done)
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn warm_gpu_made() -> bool {
    super::prewarm::made()
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub(crate) fn warm_and_flush_pipelines(
    gpu: &super::Gpu,
    renderer: &mut Renderer,
    flush_timeout: std::time::Duration,
) {
    renderer.core.start_pinned(&gpu.device);
    renderer.core.wait_pinned();
    renderer.core.prewarm_compact_glyph_pipeline(&gpu.device);
    if !matches!(gpu.device_type(), rune_gpu::DeviceType::Cpu) {
        renderer.core.set_prewarm_effects(super::PrewarmEffects::ALL);
        renderer.core.bench_trigger_effect_warm(&gpu.device);
        renderer.core.bench_wait_effect_warm();
    }
    rune_render_core::pipelines::cache::disk::flush_pipeline_cache_sync(&gpu.device, flush_timeout);
}

#[cfg(target_os = "macos")]
#[inline(never)]
fn warm_unix_gpu_cache() -> Result<(), String> {
    let mode = crate::CpuFirst::Auto;
    let env = crate::env::var("RUNE_CPU_FIRST");
    let policy = crate::gpu::pick::env_policy();
    let resolved = mode.resolve(env.as_deref());
    // Match `render::prewarm`: skip `RUNE_CPU_FIRST=only` without touching ObjC/Metal, then run
    // the Metal/IOKit deferral probe inside `autoreleasepool` and pass `resolved` to
    // `with_intel_deferral` so `gpu`/`off` do not defer Intel adapters.
    if cfg!(feature = "cpu-boot")
        && super::device::should_skip_macos_prewarm(mode, env.as_deref(), policy, || true)
    {
        return Ok(());
    }
    rune_objc::autoreleasepool(|| {
        if cfg!(feature = "cpu-boot")
            && super::device::should_skip_macos_prewarm(mode, env.as_deref(), policy, || {
                crate::platform::macos::has_metal_device_for(resolved)
            })
        {
            return Ok(());
        }
        if let Some(err) = super::surface_setup::apple_unavailable_backend_error() {
            return Err(err.message);
        }
        let gpu = crate::window::macos::with_intel_deferral(resolved, || {
            super::Gpu::try_for_display(super::Gpu::instance(), rune_gpu::Features::empty())
        })?;
        let mut renderer = Renderer::try_new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm)?;
        renderer.attach_gpu(&gpu);
        warm_and_flush_pipelines(&gpu, &mut renderer, std::time::Duration::from_secs(5));
        drop(renderer);
        drop(gpu);
        Ok(())
    })
}

#[cfg(target_os = "linux")]
#[inline(never)]
fn warm_unix_gpu_cache() -> Result<(), String> {
    if super::Gpu::defer_linux_gl_warmup() {
        return Ok(());
    }
    let features = rune_gpu::Features::empty();
    let gpu = match super::Gpu::try_for_display_with_requirement(
        super::Gpu::instance_for(features),
        features,
        true,
    ) {
        Ok(gpu) => gpu,
        Err(super::device::DisplayDeviceError::NoHardwareAdapter(_)) => return Ok(()),
        Err(
            super::device::DisplayDeviceError::NoAdapter(err)
            | super::device::DisplayDeviceError::Failed(err),
        ) => return Err(err),
    };
    let mut renderer = Renderer::try_new(&gpu.device, super::prewarm::warm_format(gpu.backend()))?;
    renderer.attach_gpu(&gpu);
    warm_and_flush_pipelines(&gpu, &mut renderer, std::time::Duration::from_secs(5));
    drop(renderer);
    drop(gpu);
    Ok(())
}

pub fn warm_gpu_cache() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        crate::window::warm_gpu_cache()
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        warm_unix_gpu_cache()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        Ok(())
    }
}

pub fn shutdown_gpu() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        matches!(
            super::device::shutdown_prewarm(),
            super::warm_machine::ShutdownOutcome::Drained
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        true
    }
}
