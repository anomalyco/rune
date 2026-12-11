//! Native adapter selection and lazy GL fallback on Linux.

use crate::render::{Gpu, SurfaceSetupError};
#[cfg(target_os = "linux")]
use crate::render::surface_setup::InstanceFallback;

#[cfg(target_os = "linux")]
use super::{
    allow_linux_lazy_gl_for_display, defer_linux_gl_warmup, is_cached_vulkan_instance,
    linux_display_gen,
};

impl Gpu {
    /// Whether pre-window `warm_gpu` on Linux should defer until `EventLoop::run_app` registers
    /// the windowing display handle (avoids creating a surfaceless EGL GL device).
    #[cfg(target_os = "linux")]
    pub(crate) fn defer_linux_gl_warmup() -> bool {
        defer_linux_gl_warmup(Self::active_backends(), linux_display_gen())
    }

    /// Whether pre-display warm-up on Linux deferred lazy GL fallback because no windowing
    /// display handle is registered yet (`display_gen == 0`).
    #[cfg(target_os = "linux")]
    pub(crate) fn linux_pre_display_gl_deferred() -> bool {
        linux_display_gen() == 0 && crate::gpu::backend::linux_lazy_gl_enabled()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn is_cached_vulkan_instance(instance: &wgpu::Instance) -> bool {
        is_cached_vulkan_instance(instance)
    }

    #[cfg(target_os = "linux")]
    pub(in crate::render::device) fn allow_linux_gl_for_pick(instance: &wgpu::Instance, presented: bool) -> bool {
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
    pub(in crate::render::device) fn pick_quiet_with_linux_gl_locked(
        instance: &mut wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
        presented: bool,
        hardware_only: bool,
    ) -> Result<crate::gpu::pick::Pick, crate::gpu::pick::PickError> {
        #[cfg(target_os = "linux")]
        {
            let primary = crate::gpu::pick::pick_quiet(instance, surface, presented);
            let allow_gl = surface.is_none() && Self::allow_linux_gl_for_pick(instance, presented);
            let mut gl_inst = None;
            let choice = crate::gpu::fallback::pick_with_lazy_gl(
                primary,
                allow_gl,
                |p| p.policy() == crate::gpu::fallback::Policy::Pinned,
                |p| crate::gpu::pick::is_software_info(&p.adapter.get_info()),
                || {
                    let gl = Self::wgpu_instance_on(wgpu::Backends::GL, false);
                    let picked = crate::gpu::pick::pick_quiet(&gl, None, presented)?;
                    gl_inst = Some(gl);
                    Ok(picked)
                },
            )
            .map_err(crate::gpu::pick::PickError::Unavailable)?;
            let (pick, chosen_gl) = match choice {
                crate::gpu::fallback::LazyGlChoice::Primary(pick) => (pick, None),
                crate::gpu::fallback::LazyGlChoice::Gl(pick) => (pick, gl_inst),
            };
            if hardware_only && pick.policy() == crate::gpu::fallback::Policy::Automatic {
                let info = pick.adapter.get_info();
                if crate::gpu::pick::is_software_info(&info) {
                    let label = if info.name.is_empty() {
                        format!("{:?}", info.device_type)
                    } else {
                        info.name
                    };
                    return Err(crate::gpu::pick::PickError::NoHardwareAdapter(format!(
                        "only software GPU adapter available ({label})"
                    )));
                }
            }
            if let Some(gl) = chosen_gl {
                *instance = gl;
            }
            Ok(pick)
        }
        #[cfg(not(target_os = "linux"))]
        crate::gpu::pick::pick_quiet_with_requirement(instance, surface, presented, hardware_only)
    }

    /// Lazily switches `instance` to `Backends::GL` after all Vulkan adapters failed device
    /// creation in `try_picked_once_locked`. Caller must hold `GPU_INIT`.
    pub(in crate::render::device) fn try_linux_gl_fallback_locked(
        instance: &mut wgpu::Instance,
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
            *instance = Self::wgpu_instance_on(wgpu::Backends::GL, false);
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
    pub(in crate::render) fn linux_gl_instance_fallback(
        can_switch_gl: bool,
        allow_widen: bool,
        kind: crate::gpu::fallback::Failure,
    ) -> Option<InstanceFallback> {
        use crate::gpu::fallback::Failure;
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
            Some(InstanceFallback::SwitchBackend(
                Self::wgpu_instance_for(wgpu::Backends::GL),
            ))
        } else {
            None
        }
    }

    /// Picks the initial adapter for `try_setup_on_with_fallback`. On Linux, keeps the default
    /// `Backends::VULKAN`-only probe untouched whenever a usable hardware Vulkan adapter exists
    /// (zero `libEGL` init), and lazily creates a `Backends::GL` instance only when no hardware
    /// Vulkan adapter is found (recreating a window surface on GL only if GL has a better adapter).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::render) fn pick_first_adapter_for_setup<S>(
        instance: &mut wgpu::Instance,
        surface: &mut Option<S>,
        tried_linux_gl: &mut bool,
        policy_override: Option<crate::gpu::fallback::Policy>,
        translucent: bool,
        make_surface: &mut impl FnMut(&wgpu::Instance) -> Result<S, String>,
        surface_ref: impl Fn(&S) -> Option<&wgpu::Surface<'_>>,
    ) -> Result<(wgpu::Adapter, crate::gpu::fallback::Policy, Option<String>), SurfaceSetupError> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (tried_linux_gl, make_surface);
            let surf = surface.as_ref().and_then(&surface_ref);
            Self::pick_first_adapter(instance, surf, policy_override, translucent)
        }
        #[cfg(target_os = "linux")]
        {
            use crate::gpu::fallback::{self, Failure, LazyGlChoice, Policy};
            let surf = surface.as_ref().and_then(&surface_ref);
            let allow_gl = !*tried_linux_gl
                && crate::gpu::backend::linux_lazy_gl_enabled()
                && is_cached_vulkan_instance(instance)
                && !Self::is_direct_driver_instance(instance);
            if !allow_gl {
                return Self::pick_first_adapter(instance, surf, policy_override, translucent);
            }
            let has_surface = surf.is_some();
            let primary = Self::pick_first_adapter_quiet(instance, surf, policy_override, translucent);
            let pinned_by_env = Self::env_fallback_policy() == Policy::Pinned;
            let vk_had_adapter = primary.is_ok();
            let mut switched: Option<(wgpu::Instance, Option<S>)> = None;
            let mut restore_err: Option<SurfaceSetupError> = None;
            let choice = fallback::pick_with_lazy_gl(
                primary,
                true,
                |_| pinned_by_env,
                |(adapter, _, _)| fallback::is_software_adapter(&adapter.get_info()),
                || {
                    *tried_linux_gl = true;
                    let gl = Self::wgpu_instance_for(wgpu::Backends::GL);
                    let gl_adapters = Self::enumerate_adapters_serialized(&gl);
                    let worth_trying = if vk_had_adapter {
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
                        Ok(picked) if !vk_had_adapter || !fallback::is_software_adapter(&picked.0.get_info()) => {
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
                return Err(err);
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
                    Err(err)
                }
            }
        }
    }
}
