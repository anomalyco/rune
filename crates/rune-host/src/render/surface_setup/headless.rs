//! Headless and offscreen-software GPU acquisition with adapter fallback.
//!
//! Erases the caller's headless setup closure behind a stack-borrowed `&mut dyn FnMut` so the
//! shared test cache, instance fallback policy, and adapter-fallback entry point compile once
//! instead of monomorphizing per caller closure and output type `T`.

use std::sync::Arc;

use super::SurfaceSetupError;
#[cfg(not(target_arch = "wasm32"))]
use super::apple_unavailable_backend_error;
use crate::render::Gpu;

#[cfg(target_arch = "wasm32")]
#[cold]
#[inline(never)]
fn wasm_headless_unsupported() -> SurfaceSetupError {
    SurfaceSetupError {
        kind: rune_gpu::fallback::Failure::DeviceCreate,
        message: "synchronous GPU initialization is unsupported on web; use App::run".into(),
    }
}

impl Gpu {
    /// Picks a headless GPU and runs `setup` (typically building a `Renderer`), walking remaining
    /// adapters (other hardware first, software/WARP last) when `setup` fails with a
    /// fallback-eligible failure such as `Failure::ShaderRejected`.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn for_headless_setup<T>(
        wanted: rune_gpu::Features,
        setup: impl FnMut(&Gpu) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Arc<Gpu>, T), SurfaceSetupError> {
        Self::for_headless_setup_with_policy(wanted, true, setup)
    }

    /// Like [`Self::for_headless_setup`], gating Linux lazy software-GL rescue on
    /// `allow_software_gl` so callers with a `CpuPainter` fallback reject software GL under
    /// automatic selection while preserving hardware Vulkan, hardware GL, `lavapipe`, and WARP.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn for_headless_setup_with_policy<T>(
        wanted: rune_gpu::Features,
        allow_software_gl: bool,
        mut setup: impl FnMut(&Gpu) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Arc<Gpu>, T), SurfaceSetupError> {
        let mut out = None;
        let gpu = Self::for_headless_setup_with_policy_dyn(wanted, allow_software_gl, &mut |gpu| {
            out = Some(setup(gpu)?);
            Ok(())
        })?;
        Ok((gpu, out.expect("headless setup returned Ok without producing output")))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    fn for_headless_setup_with_policy_dyn(
        wanted: rune_gpu::Features,
        allow_software_gl: bool,
        setup: &mut dyn FnMut(&Gpu) -> Result<(), SurfaceSetupError>,
    ) -> Result<Arc<Gpu>, SurfaceSetupError> {
        if let Some(err) = apple_unavailable_backend_error() {
            return Err(err);
        }
        #[cfg(any(test, feature = "test-hooks"))]
        if wanted.is_empty() {
            use std::sync::Mutex;
            static SHARED_TEST_HEADLESS_GPU: Mutex<Option<Arc<Gpu>>> = Mutex::new(None);
            static SHARED_TEST_HEADLESS_INIT: Mutex<()> = Mutex::new(());
            let compatible = |gpu: &Arc<Gpu>| {
                !gpu.is_lost()
                    && (allow_software_gl
                        || gpu.backend() != rune_gpu::Backend::Gl
                        || !crate::gpu::pick::is_software_info(&gpu.adapter.get_info()))
            };
            let take_cached = || {
                SHARED_TEST_HEADLESS_GPU
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .filter(|gpu| compatible(gpu))
                    .cloned()
            };
            let clear_if_same = |failed: &Arc<Gpu>| {
                let mut slot = SHARED_TEST_HEADLESS_GPU
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if slot.as_ref().is_some_and(|existing| Arc::ptr_eq(existing, failed)) {
                    *slot = None;
                }
            };
            if let Some(gpu) = take_cached() {
                if setup(&gpu).is_ok() {
                    return Ok(gpu);
                }
                clear_if_same(&gpu);
            } else {
                let _init_guard = SHARED_TEST_HEADLESS_INIT
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(gpu) = take_cached() {
                    drop(_init_guard);
                    if setup(&gpu).is_ok() {
                        return Ok(gpu);
                    }
                    clear_if_same(&gpu);
                } else {
                    let gpu = Arc::new(Self::open_headless_dyn(wanted, allow_software_gl, setup)?);
                    if !gpu.is_lost() {
                        let mut slot = SHARED_TEST_HEADLESS_GPU
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if slot.as_ref().is_none_or(|existing| existing.is_lost()) {
                            *slot = Some(Arc::clone(&gpu));
                        }
                    }
                    return Ok(gpu);
                }
            }
        }
        Self::open_headless_dyn(wanted, allow_software_gl, setup).map(Arc::new)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    fn open_headless_dyn(
        wanted: rune_gpu::Features,
        allow_software_gl: bool,
        setup: &mut dyn FnMut(&Gpu) -> Result<(), SurfaceSetupError>,
    ) -> Result<Gpu, SurfaceSetupError> {
        let instance = Self::instance_for(wanted);
        let fallback = Self::instance_fallback_with_policy(&instance, allow_software_gl);
        let (gpu, (), ()) = Self::try_setup_on_with_fallback_inner(
            instance,
            (),
            None,
            false,
            wanted,
            false,
            allow_software_gl,
            |_| Ok(()),
            fallback,
            |_| None,
            |gpu, _| setup(gpu),
        )?;
        Ok(gpu)
    }

    /// Parameterized software-adapter setup helper so offscreen GPU tests can verify software
    /// fallback without opening a native window.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn try_software_setup_on<S, T>(
        instance: rune_gpu::Instance,
        surface: S,
        wanted: rune_gpu::Features,
        surface_ref: impl Fn(&S) -> Option<&rune_gpu::Surface<'_>>,
        mut setup: impl FnMut(&Gpu, &S) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, S, T), SurfaceSetupError> {
        let adapter = Self::pick_software_adapter(&instance, surface_ref(&surface))?;
        let (device, queue) = Self::create_device_serialized(&adapter, wanted)
            .map_err(|message| SurfaceSetupError { kind: crate::gpu::fallback::Failure::DeviceCreate, message })?;
        let draws_surfaces = surface_ref(&surface).is_some();
        let gpu = Gpu::made(instance, adapter, device, queue, draws_surfaces);
        match setup(&gpu, &surface) {
            Ok(value) => {
                #[cfg(feature = "native-surface")]
                crate::native_surface::note_device(&gpu.device, draws_surfaces);
                Ok((gpu, surface, value))
            }
            Err(err) => {
                drop((surface, gpu));
                Err(err)
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    #[inline]
    #[doc(hidden)] pub fn for_headless_setup<T>(
        _: rune_gpu::Features,
        _: impl FnMut(&Gpu) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Arc<Gpu>, T), SurfaceSetupError> {
        Err(wasm_headless_unsupported())
    }

    #[cfg(target_arch = "wasm32")]
    #[inline]
    #[doc(hidden)] pub fn for_headless_setup_with_policy<T>(
        wanted: rune_gpu::Features,
        _allow_software_gl: bool,
        setup: impl FnMut(&Gpu) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Arc<Gpu>, T), SurfaceSetupError> {
        Self::for_headless_setup(wanted, setup)
    }
}
