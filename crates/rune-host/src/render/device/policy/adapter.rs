//! Native adapter selection and lazy GL fallback on Linux.

use crate::render::Gpu;
#[cfg(target_os = "linux")]
use crate::render::SurfaceSetupError;
#[cfg(target_os = "linux")]
use crate::render::surface_setup::InstanceFallback;

#[cfg(target_os = "linux")]
use super::{
    allow_linux_lazy_gl_for_display, defer_linux_gl_warmup, is_cached_vulkan_instance,
    linux_display_gen,
};

impl Gpu {
    /// Pure policy for whether lazy Linux GL fallback may rescue a Vulkan-less host with a
    /// software GL adapter (`llvmpipe`/`softpipe`/`swrast`).
    ///
    /// Returns `false` under automatic selection when a `CpuPainter` fallback is eligible so
    /// Vulkan-less hosts (such as headless Xvfb+llvmpipe or transparent Linux windows without
    /// Vulkan) fall back to `CpuPainter` instead of wgpu GLES on Mesa software GL while keeping
    /// hardware Vulkan, hardware GL, software Vulkan (`lavapipe`), and Windows WARP unchanged.
    /// Explicit overrides (`!cpu_fallback_eligible` / `CpuFirst::Off`, `WGPU_ADAPTER_NAME`,
    /// `RUNE_GPU_BACKEND=gl|gles`, `WGPU_BACKEND=gl`) return `true`.
    #[doc(hidden)] pub fn allow_lazy_software_gl_for(
        cpu_fallback_eligible: bool,
        env_policy: crate::gpu::fallback::Policy,
        rune_gpu_backend: Option<&str>,
        wgpu_backend: Option<&str>,
    ) -> bool {
        if !cpu_fallback_eligible {
            return true;
        }
        if env_policy == crate::gpu::fallback::Policy::Pinned {
            return true;
        }
        if crate::gpu::backend::wgpu_backends_override_for(rune_gpu_backend).is_some() {
            return true;
        }
        wgpu_backend.is_some_and(|raw| {
            raw.split(',').any(|token| {
                let t = token.trim();
                t.eq_ignore_ascii_case("gl")
                    || t.eq_ignore_ascii_case("gles")
                    || t.eq_ignore_ascii_case("opengl")
            })
        })
    }

    /// Evaluates [`Self::allow_lazy_software_gl_for`] against the current process environment.
    #[doc(hidden)] pub fn allow_lazy_software_gl(cpu_fallback_eligible: bool) -> bool {
        Self::allow_lazy_software_gl_for(
            cpu_fallback_eligible,
            crate::gpu::pick::env_policy(),
            rune_core::env::var("RUNE_GPU_BACKEND").as_deref(),
            rune_core::env::var("WGPU_BACKEND").as_deref(),
        )
    }

    /// Whether pre-window `warm_gpu` on Linux should defer until `EventLoop::run_app` registers
    /// the windowing display handle (avoids creating a surfaceless EGL GL device).
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn defer_linux_gl_warmup() -> bool {
        defer_linux_gl_warmup(Self::active_backends(), linux_display_gen())
    }

    /// Whether pre-display warm-up on Linux deferred lazy GL fallback because no windowing
    /// display handle is registered yet (`display_gen == 0`).
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn linux_pre_display_gl_deferred() -> bool {
        linux_display_gen() == 0 && crate::gpu::backend::linux_lazy_gl_enabled()
    }

    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn is_cached_vulkan_instance(instance: &rune_gpu::Instance) -> bool {
        is_cached_vulkan_instance(instance)
    }

    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn allow_linux_gl_for_pick(instance: &rune_gpu::Instance, presented: bool) -> bool {
        crate::gpu::backend::linux_lazy_gl_enabled()
            && is_cached_vulkan_instance(instance)
            && allow_linux_lazy_gl_for_display(presented, linux_display_gen())
    }

    /// Runs hardware-aware `pick_quiet` on `instance`, lazily probing a cached `Backends::GL`
    /// instance on Linux only when no usable hardware Vulkan adapter is found (never loading
    /// `libEGL` on healthy Vulkan machines, and skipping GL during pre-display warm-up when
    /// `display_gen == 0`). When `hardware_only` is true (with `Policy::Automatic`), rejects
    /// software-only results with `PickError::NoHardwareAdapter` before `request_device`.
    /// Caller must hold `GPU_INIT`.
    #[doc(hidden)] pub fn pick_quiet_with_linux_gl_locked(
        instance: &mut rune_gpu::Instance,
        surface: Option<&rune_gpu::Surface<'_>>,
        presented: bool,
        hardware_only: bool,
        app_choice: Option<Option<usize>>,
    ) -> Result<crate::gpu::pick::Pick, crate::gpu::pick::PickError> {
        #[cfg(target_os = "linux")]
        {
            let primary_raw = crate::gpu::pick::pick_quiet_with_requirement_and_choice(
                instance,
                surface,
                presented,
                hardware_only,
                app_choice,
            );
            let primary_no_hw = matches!(primary_raw, Err(crate::gpu::pick::PickError::NoHardwareAdapter(_)));
            let primary_probe_failed = matches!(primary_raw, Err(crate::gpu::pick::PickError::ProbeFailed(_)));
            let primary = primary_raw.map_err(crate::gpu::pick::PickError::into_message);
            let allow_gl = surface.is_none() && Self::allow_linux_gl_for_pick(instance, presented);
            let mut gl_inst = None;
            let mut gl_probe_failed = false;
            let choice = crate::gpu::fallback::pick_with_lazy_gl(
                primary,
                allow_gl,
                true,
                |p| p.policy() == crate::gpu::fallback::Policy::Pinned,
                |p| crate::gpu::pick::is_auto_deferred_info(&p.adapter.get_info()),
                || {
                    let gl = Self::wgpu_instance_on(rune_gpu::Backends::GL, false);
                    // Pass `Some(None)` so the GL fallback never re-enters a user selector while
                    // `GPU_INIT` is held (and never applies a Vulkan index to GL adapters).
                    let picked = crate::gpu::pick::pick_quiet_with_requirement_and_choice(
                        &gl,
                        None,
                        presented,
                        false,
                        Some(None),
                    )
                    .map_err(|err| {
                        gl_probe_failed = matches!(err, crate::gpu::pick::PickError::ProbeFailed(_));
                        err.into_message()
                    })?;
                    gl_inst = Some(gl);
                    Ok(picked)
                },
            )
            .map_err(|msg| {
                if primary_no_hw {
                    crate::gpu::pick::PickError::NoHardwareAdapter(msg)
                } else if primary_probe_failed || gl_probe_failed {
                    crate::gpu::pick::PickError::ProbeFailed(msg)
                } else {
                    crate::gpu::pick::PickError::Unavailable(msg)
                }
            })?;
            let (pick, chosen_gl) = match choice {
                crate::gpu::fallback::LazyGlChoice::Primary(pick) => (pick, None),
                crate::gpu::fallback::LazyGlChoice::Gl(pick) => (pick, gl_inst),
            };
            if hardware_only && pick.policy() == crate::gpu::fallback::Policy::Automatic {
                let info = pick.adapter.get_info();
                let is_software = crate::gpu::pick::is_software_info(&info);
                if is_software || rune_gpu::present_policy::is_nvidia_kepler_nvk(&info) {
                    let label = if info.name.is_empty() {
                        format!("{:?}", info.device_type)
                    } else {
                        info.name
                    };
                    let reason = if is_software {
                        format!("only software GPU adapter available ({label})")
                    } else {
                        format!("deferred NVIDIA Kepler NVK adapter ({label})")
                    };
                    return Err(crate::gpu::pick::PickError::NoHardwareAdapter(reason));
                }
            }
            if let Some(gl) = chosen_gl {
                *instance = gl;
            }
            Ok(pick)
        }
        #[cfg(not(target_os = "linux"))]
        crate::gpu::pick::pick_quiet_with_requirement_and_choice(
            instance,
            surface,
            presented,
            hardware_only,
            app_choice,
        )
    }

    /// Lazily switches `instance` to `Backends::GL` after all Vulkan adapters failed device
    /// creation in `try_picked_once_locked`. Caller must hold `GPU_INIT`.
    #[doc(hidden)] pub fn try_linux_gl_fallback_locked(
        instance: &mut rune_gpu::Instance,
        tried_gl: &mut bool,
        tried: &mut Vec<crate::gpu::fallback::Candidate>,
        allow_fallback: bool,
        presented: bool,
    ) -> bool {
        #[cfg(target_os = "linux")]
        {
            if !allow_fallback || *tried_gl || !Self::allow_linux_gl_for_pick(instance, presented) {
                return false;
            }
            *tried_gl = true;
            tried.clear();
            *instance = Self::wgpu_instance_on(rune_gpu::Backends::GL, false);
            true
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (instance, tried_gl, tried, allow_fallback, presented);
            false
        }
    }

    /// Returns a lazy `Backends::GL` `SwitchBackend` fallback for `surface_setup::instance_fallback`
    /// on Linux once Vulkan adapters on an unlimited instance fail.
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn linux_gl_instance_fallback(
        can_switch_gl: bool,
        allow_widen: bool,
        allow_software_gl: bool,
        kind: crate::gpu::fallback::Failure,
    ) -> Option<InstanceFallback> {
        use crate::gpu::fallback::{self, Failure};
        if can_switch_gl
            && allow_widen
            && matches!(
                kind,
                Failure::DeviceCreate
                    | Failure::SurfaceUnsupported
                    | Failure::SurfaceRefused
                    | Failure::ShaderRejected
            )
        {
            let gl = Self::wgpu_instance_for(rune_gpu::Backends::GL);
            if !allow_software_gl {
                let has_hw = Self::enumerate_adapters_serialized(&gl)
                    .iter()
                    .any(|a| !fallback::is_software_adapter(&a.get_info()));
                if !has_hw {
                    return None;
                }
            }
            Some(InstanceFallback::SwitchBackend(gl))
        } else {
            None
        }
    }

    /// Picks the initial adapter for `try_setup_on_with_fallback`. On Linux, keeps the default
    /// `Backends::VULKAN`-only probe untouched whenever a usable hardware Vulkan adapter exists
    /// (zero `libEGL` init), and lazily creates a `Backends::GL` instance only when no hardware
    /// Vulkan adapter is found (recreating a window surface on GL only if GL has a better adapter).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn pick_first_adapter_for_setup<S>(
        instance: &mut rune_gpu::Instance,
        surface: &mut Option<S>,
        tried_linux_gl: &mut bool,
        policy_override: Option<crate::gpu::fallback::Policy>,
        translucent: bool,
        allow_software_gl: bool,
        hardware_only: bool,
        make_surface: &mut impl FnMut(&rune_gpu::Instance) -> Result<S, String>,
        surface_ref: impl Fn(&S) -> Option<&rune_gpu::Surface<'_>>,
    ) -> Result<(rune_gpu::Adapter, crate::gpu::fallback::Policy, Option<String>), crate::render::surface_setup::SurfaceSetupFailure> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (tried_linux_gl, allow_software_gl, make_surface);
            let surf = surface.as_ref().and_then(&surface_ref);
            Self::pick_first_adapter_with_requirement(instance, surf, policy_override, translucent, hardware_only)
        }
        #[cfg(target_os = "linux")]
        {
            use crate::gpu::fallback::{self, Failure, LazyGlChoice, Policy};
            let surf = surface.as_ref().and_then(&surface_ref);
            let allow_gl = !*tried_linux_gl
                && !hardware_only
                && crate::gpu::backend::linux_lazy_gl_enabled()
                && is_cached_vulkan_instance(instance)
                && !Self::is_direct_driver_instance(instance);
            if !allow_gl {
                return Self::pick_first_adapter_with_requirement(instance, surf, policy_override, translucent, hardware_only);
            }
            let has_surface = surf.is_some();
            let primary = Self::pick_first_adapter_quiet(instance, surf, policy_override, translucent);
            let pinned_by_env = Self::env_fallback_policy() == Policy::Pinned;
            let vk_had_adapter = primary.is_ok();
            let mut switched: Option<(rune_gpu::Instance, Option<S>)> = None;
            let mut restore_err: Option<SurfaceSetupError> = None;
            let choice = fallback::pick_with_lazy_gl(
                primary,
                true,
                allow_software_gl,
                |_| pinned_by_env,
                |(adapter, _, _)| fallback::is_software_adapter(&adapter.get_info()),
                || {
                    *tried_linux_gl = true;
                    let gl = Self::wgpu_instance_for(rune_gpu::Backends::GL);
                    let gl_adapters = Self::enumerate_adapters_serialized(&gl);
                    let worth_trying = if vk_had_adapter || !allow_software_gl {
                        gl_adapters.iter().any(|a| !fallback::is_software_adapter(&a.get_info()))
                    } else {
                        !gl_adapters.is_empty()
                    };
                    if !worth_trying {
                        return Err(SurfaceSetupError {
                            kind: Failure::DeviceCreate,
                            message: "no better GL adapter".into(),
                        });
                    }
                    if !has_surface {
                        let picked = Self::pick_first_adapter_quiet(&gl, None, policy_override, translucent)?;
                        switched = Some((gl, None));
                        return Ok(picked);
                    }
                    drop(surface.take());
                    let gl_surface = match make_surface(&gl) {
                        Ok(s) => s,
                        Err(message) => {
                            if vk_had_adapter
                                && let Err(msg) = make_surface(instance).map(|s| *surface = Some(s))
                            {
                                restore_err = Some(SurfaceSetupError {
                                    kind: Failure::SurfaceCreate,
                                    message: msg,
                                });
                            }
                            return Err(SurfaceSetupError {
                                kind: Failure::SurfaceCreate,
                                message,
                            });
                        }
                    };
                    match Self::pick_first_adapter_quiet(&gl, surface_ref(&gl_surface), policy_override, translucent) {
                        Ok(picked) if (!vk_had_adapter && allow_software_gl) || !fallback::is_software_adapter(&picked.0.get_info()) => {
                            switched = Some((gl, Some(gl_surface)));
                            Ok(picked)
                        }
                        res => {
                            drop(gl_surface);
                            if vk_had_adapter
                                && let Err(msg) = make_surface(instance).map(|s| *surface = Some(s))
                            {
                                restore_err = Some(SurfaceSetupError {
                                    kind: Failure::SurfaceCreate,
                                    message: msg,
                                });
                            }
                            Err(res.err().unwrap_or_else(|| SurfaceSetupError {
                                kind: Failure::DeviceCreate,
                                message: "no hardware GL adapter for surface".into(),
                            }))
                        }
                    }
                },
            );
            if let Some(err) = restore_err {
                return Err(err.into());
            }
            match choice {
                Ok(LazyGlChoice::Primary(picked)) => Ok(picked),
                Ok(LazyGlChoice::Gl(picked)) => {
                    let (gl, gl_surface) = switched.expect("lazy GL pick must record its instance");
                    *instance = gl;
                    if let Some(s) = gl_surface {
                        *surface = Some(s);
                    }
                    Ok(picked)
                }
                Err(err) => {
                    crate::gpu::pick::report_failure(&err.message);
                    Err(err.into())
                }
            }
        }
    }
}
