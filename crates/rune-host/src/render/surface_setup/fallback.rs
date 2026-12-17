//! Select a surface adapter and retry setup on the remaining candidates.

use super::{
    InstanceFallback, SurfaceSetupError, report_surface_adapter_fallback, should_refresh_stale_instance,
};
use crate::render::{Gpu, Renderer, gpu_events};

impl Gpu {
    /// Enters the fallback chain directly after an already-open or pooled GPU failed `setup` with
    /// `Decision::MoveOn`, excluding `excluded` so the failed adapter is not tried again.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn for_surface_setup_excluding<'w, T>(
        instance: rune_gpu::Instance,
        excluded: crate::gpu::fallback::Candidate,
        first_info: rune_gpu::AdapterInfo,
        first_kind: crate::gpu::fallback::Failure,
        first_error: String,
        wanted: rune_gpu::Features,
        translucent: bool,
        mut make_surface: impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        mut setup: impl FnMut(&Gpu, &rune_gpu::Surface<'w>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>, T), SurfaceSetupError> {
        use crate::gpu::fallback::State;
        let state = State::need_fallbacks(first_error);
        let mut fallback = Self::instance_fallback(&instance);
        let (gpu, surface, value) = Self::run_fallback_chain(
            instance,
            state,
            first_kind,
            false,
            None,
            vec![excluded],
            first_info,
            crate::gpu::pick::compositor_pci(),
            wanted,
            translucent,
            true,
            &mut make_surface,
            &mut fallback,
            |s| Some(s),
            &mut setup,
        )?;
        Self::log_surface_gpu(&gpu);
        Ok((gpu, surface, value))
    }

    #[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]
    #[doc(hidden)] pub fn for_surface_setup_from<'w, T>(
        early: Option<(Gpu, Renderer)>,
        wanted: rune_gpu::Features,
        translucent: bool,
        make_surface: impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        setup: impl FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>, T), SurfaceSetupError> {
        Self::for_surface_setup_from_policy(early, true, wanted, translucent, true, make_surface, setup)
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn for_surface_setup_from_policy<'w, T>(
        early: Option<(Gpu, Renderer)>,
        allow_fallback: bool,
        wanted: rune_gpu::Features,
        translucent: bool,
        allow_software_gl: bool,
        mut make_surface: impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        mut setup: impl FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>, T), SurfaceSetupError> {
        use crate::gpu::fallback::{self, Decision, Failure};
        let early = early.filter(|(gpu, _)| {
            !gpu.is_lost() && crate::gpu::backend::serves(&gpu.device, wanted)
        });
        let (instance, initial_surface) = match early {
            Some((early, renderer)) => match make_surface(&early.instance) {
                Ok(surface) => {
                    if crate::render::translucency::serves(&early, &surface, wanted, translucent) {
                        early.install_surface_error_policy();
                        match setup(&early, &surface, Some(renderer)) {
                            Ok(value) => {
                                Self::log_surface_gpu(&early);
                                return Ok((early, surface, value));
                            }
                            Err(err) => match if allow_fallback { fallback::decide(crate::gpu::pick::env_policy(), err.kind) } else { Decision::Stop } {
                                Decision::Stop => {
                                    drop((surface, early));
                                    return Err(err);
                                }
                                Decision::MoveOn => {
                                    let first_info = early.adapter.get_info();
                                    let first_candidate = Self::candidate_info(0, &early.adapter, Some(&surface));
                                    let instance = Self::current_instance_or(early.instance.clone(), wanted);
                                    drop((surface, early));
                                    gpu_events::starting();
                                    return Self::for_surface_setup_excluding(
                                        instance,
                                        first_candidate,
                                        first_info,
                                        err.kind,
                                        err.message,
                                        wanted,
                                        translucent,
                                        make_surface,
                                        |gpu, surface| setup(gpu, surface, None),
                                    );
                                }
                            },
                        }
                    } else if crate::gpu::health::instance_is_current(&early.instance) {
                        let instance = early.instance.clone();
                        drop((renderer, early));
                        (instance, surface)
                    } else {
                        drop((surface, renderer, early));
                        let instance = Self::instance_for(wanted);
                        Self::make_initial_surface_for_setup(
                            instance,
                            allow_fallback,
                            allow_software_gl,
                            &mut make_surface,
                        )?
                    }
                }
                Err(first_err) => {
                    if !allow_fallback {
                        drop((renderer, early));
                        return Err(SurfaceSetupError {
                            kind: Failure::SurfaceCreate,
                            message: first_err,
                        });
                    }
                    if crate::gpu::health::instance_is_current(&early.instance) {
                        let instance = early.instance.clone();
                        drop((renderer, early));
                        Self::recover_initial_surface_for_setup(
                            instance,
                            first_err,
                            allow_fallback,
                            allow_software_gl,
                            &mut make_surface,
                        )?
                    } else {
                        drop((renderer, early));
                        let instance = Self::instance_for(wanted);
                        Self::make_initial_surface_for_setup(
                            instance,
                            allow_fallback,
                            allow_software_gl,
                            &mut make_surface,
                        )?
                    }
                }
            },
            None => {
                let instance = Self::instance_for(wanted);
                Self::make_initial_surface_for_setup(
                    instance,
                    allow_fallback,
                    allow_software_gl,
                    &mut make_surface,
                )?
            }
        };
        Self::finish_surface_setup_on(
            instance,
            initial_surface,
            allow_fallback,
            true,
            wanted,
            translucent,
            allow_software_gl,
            make_surface,
            setup,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn finish_surface_setup_on<'w, T>(
        instance: rune_gpu::Instance,
        initial_surface: rune_gpu::Surface<'w>,
        allow_fallback: bool,
        allow_stale_refresh: bool,
        wanted: rune_gpu::Features,
        translucent: bool,
        allow_software_gl: bool,
        make_surface: impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        mut setup: impl FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>, T), SurfaceSetupError> {
        gpu_events::starting();
        let fallback = Self::instance_fallback_with_policy(&instance, allow_software_gl);
        let policy_override = (!allow_fallback).then_some(crate::gpu::fallback::Policy::Pinned);
        let (gpu, surface, value) = Self::try_setup_on_with_fallback_inner(
            instance,
            initial_surface,
            policy_override,
            !allow_stale_refresh,
            wanted,
            translucent,
            allow_software_gl,
            make_surface,
            fallback,
            |s| Some(s),
            |gpu, surface| setup(gpu, surface, None),
        )?;
        Self::log_surface_gpu(&gpu);
        Ok((gpu, surface, value))
    }

    /// Runs the first adapter pick + `setup`, walking remaining adapters on `MoveOn` failures and
    /// invoking `fallback_instance` once when the initial instance leaves no working adapter
    /// (Linux direct-driver Vulkan widening or Apple native Metal -> wgpu backend fallback).
    #[cfg(any(test, feature = "test-hooks"))]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn try_setup_on_with_fallback<S, T>(
        instance: rune_gpu::Instance,
        surface: S,
        policy_override: Option<crate::gpu::fallback::Policy>,
        wanted: rune_gpu::Features,
        translucent: bool,
        make_surface: impl FnMut(&rune_gpu::Instance) -> Result<S, String>,
        fallback_instance: impl FnMut(crate::gpu::fallback::Failure, bool, &str) -> Option<InstanceFallback>,
        surface_ref: impl Fn(&S) -> Option<&rune_gpu::Surface<'_>>,
        setup: impl FnMut(&Gpu, &S) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, S, T), SurfaceSetupError> {
        Self::try_setup_on_with_fallback_inner(
            instance,
            surface,
            policy_override,
            false,
            wanted,
            translucent,
            true,
            make_surface,
            fallback_instance,
            surface_ref,
            setup,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn try_setup_on_with_fallback_inner<S, T>(
        mut instance: rune_gpu::Instance,
        mut surface: S,
        policy_override: Option<crate::gpu::fallback::Policy>,
        mut refreshed_stale: bool,
        wanted: rune_gpu::Features,
        translucent: bool,
        allow_software_gl: bool,
        mut make_surface: impl FnMut(&rune_gpu::Instance) -> Result<S, String>,
        mut fallback_instance: impl FnMut(crate::gpu::fallback::Failure, bool, &str) -> Option<InstanceFallback>,
        surface_ref: impl Fn(&S) -> Option<&rune_gpu::Surface<'_>>,
        mut setup: impl FnMut(&Gpu, &S) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, S, T), SurfaceSetupError> {
        use crate::gpu::fallback::{self, Effect, Event, Failure, Policy, State};
        let mut widened = false;
        let mut tried_linux_gl = false;
        loop {
            let mut slot = Some(surface);
            let picked = Self::pick_first_adapter_for_setup(
                &mut instance,
                &mut slot,
                &mut tried_linux_gl,
                policy_override,
                translucent,
                allow_software_gl,
                &mut make_surface,
                &surface_ref,
            );
            let (adapter, policy, compositor) = match picked {
                Ok(picked) => {
                    surface = slot.expect("surface present after adapter pick");
                    picked
                }
                Err(err) => {
                    drop(slot);
                    if should_refresh_stale_instance(
                        refreshed_stale,
                        policy_override == Some(Policy::Pinned),
                        err.kind,
                        crate::gpu::health::instance_is_current(&instance),
                    ) {
                        refreshed_stale = true;
                        instance = Self::instance_for(wanted);
                        surface = make_surface(&instance).map_err(|message| {
                            SurfaceSetupError { kind: Failure::SurfaceCreate, message }
                        })?;
                        continue;
                    }
                    let allow_widen = policy_override != Some(Policy::Pinned)
                        && Self::env_fallback_policy() == Policy::Automatic;
                    if !widened && !tried_linux_gl && let Some(next) = fallback_instance(err.kind, allow_widen, &err.message) {
                        widened = true;
                        instance = match next {
                            InstanceFallback::Widen(inst) | InstanceFallback::SwitchBackend(inst) => inst,
                        };
                        surface = make_surface(&instance).map_err(|message| {
                            SurfaceSetupError { kind: Failure::SurfaceCreate, message }
                        })?;
                        continue;
                    }
                    return Err(err);
                }
            };
            let first_info = adapter.get_info();
            let first_candidate = Self::candidate_info(0, &adapter, surface_ref(&surface));
            let mut state = State::first(policy);
            let made = Self::create_device_serialized(&adapter, wanted);
            let (fail_kind, fail_msg, kept_surface, first_device_create_failed) = match made {
                Ok((device, queue)) => {
                    crate::marks::mark("gpu.device");
                    let draws_surfaces = surface_ref(&surface).is_some();
                    let gpu = Gpu::made(instance.clone(), adapter, device, queue, draws_surfaces);
                    match setup(&gpu, &surface) {
                        Ok(value) => {
                            let _ = fallback::step(&mut state, Event::Succeeded);
                            #[cfg(feature = "media")] crate::native_surface::note_device(&gpu.device, draws_surfaces);
                            return Ok((gpu, surface, value));
                        }
                        Err(err) => {
                            // Drop the failed surface and device before trying the next adapter
                            // so any partial DirectComposition target or swap chain is released
                            // first.
                            drop((surface, gpu));
                            (err.kind, err.message, None, false)
                        }
                    }
                }
                Err(error) => (Failure::DeviceCreate, error, Some(surface), true),
            };
            if should_refresh_stale_instance(
                refreshed_stale,
                policy_override == Some(Policy::Pinned),
                fail_kind,
                crate::gpu::health::instance_is_current(&instance),
            ) {
                refreshed_stale = true;
                drop(kept_surface);
                instance = Self::instance_for(wanted);
                surface = make_surface(&instance).map_err(|message| {
                    SurfaceSetupError { kind: Failure::SurfaceCreate, message }
                })?;
                continue;
            }
            let effects = fallback::step(&mut state, Event::Failed { kind: fail_kind, error: fail_msg });
            match effects.into_iter().next() {
                Some(Effect::EnumerateFallbacks) => {
                    let mut chain_fallback = |kind: Failure, allow_widen: bool, reason: &str| {
                        if widened {
                            None
                        } else {
                            let next = fallback_instance(kind, allow_widen, reason);
                            if next.is_some() {
                                widened = true;
                            }
                            next
                        }
                    };
                    return Self::run_fallback_chain(
                        instance,
                        state,
                        fail_kind,
                        first_device_create_failed,
                        kept_surface,
                        vec![first_candidate],
                        first_info,
                        compositor,
                        wanted,
                        translucent,
                        allow_software_gl,
                        &mut make_surface,
                        &mut chain_fallback,
                        &surface_ref,
                        &mut setup,
                    );
                }
                Some(Effect::FinishErr(message)) => {
                    if !widened
                        && let Some(InstanceFallback::SwitchBackend(next)) =
                            fallback_instance(fail_kind, false, &message)
                    {
                        widened = true;
                        drop(kept_surface);
                        instance = next;
                        surface = make_surface(&instance).map_err(|err_msg| {
                            SurfaceSetupError { kind: Failure::SurfaceCreate, message: err_msg }
                        })?;
                        continue;
                    }
                    return Err(SurfaceSetupError { kind: fail_kind, message });
                }
                other => unreachable!("unexpected fallback effect after first failure: {other:?}"),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_fallback_chain<S, T>(
        mut instance: rune_gpu::Instance,
        mut state: crate::gpu::fallback::State,
        first_kind: crate::gpu::fallback::Failure,
        first_device_create_failed: bool,
        mut pending_surface: Option<S>,
        mut tried: Vec<crate::gpu::fallback::Candidate>,
        first_info: rune_gpu::AdapterInfo,
        compositor: Option<String>,
        wanted: rune_gpu::Features,
        translucent: bool,
        allow_software_gl: bool,
        make_surface: &mut impl FnMut(&rune_gpu::Instance) -> Result<S, String>,
        fallback_instance: &mut impl FnMut(crate::gpu::fallback::Failure, bool, &str) -> Option<InstanceFallback>,
        surface_ref: impl Fn(&S) -> Option<&rune_gpu::Surface<'_>>,
        setup: &mut impl FnMut(&Gpu, &S) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, S, T), SurfaceSetupError> {
        #[cfg(not(target_os = "linux"))]
        let _ = allow_software_gl;
        use crate::gpu::fallback::{self, Candidate, Decision, Effect, Event, Failure, Policy, State};
        let surface = match pending_surface.take() {
            Some(surface) => surface,
            None => make_surface(&instance)
                .map_err(|message| SurfaceSetupError { kind: Failure::SurfaceCreate, message })?,
        };
        let mut adapters = Self::enumerate_adapters_serialized(&instance);
        let mut candidates: Vec<Candidate> = adapters
            .iter()
            .enumerate()
            .map(|(i, adapter)| Self::candidate_info(i, adapter, surface_ref(&surface)))
            .collect();
        let ordered = fallback::order_fallbacks(
            &tried,
            &candidates,
            &crate::gpu::pick::display_devices(),
            compositor.as_deref(),
            translucent,
        );
        pending_surface = Some(surface);
        let mut event = Event::Candidates(ordered);
        let mut last_kind = first_kind;
        let mut last_stopped = false;
        let mut widened = false;
        let mut switched_backend = false;
        #[cfg(target_vendor = "apple")]
        let mut all_device_create_failed = first_device_create_failed;
        #[cfg(not(target_vendor = "apple"))]
        let _ = first_device_create_failed;
        loop {
            let mut next_event = None;
            for effect in fallback::step(&mut state, event) {
                match effect {
                    Effect::TryCandidate(index) => {
                        let surface = match pending_surface.take() {
                            Some(surface) => surface,
                            None => match make_surface(&instance) {
                                Ok(surface) => surface,
                                Err(message) => {
                                    last_kind = Failure::SurfaceCreate;
                                    last_stopped = true;
                                    #[cfg(target_vendor = "apple")]
                                    {
                                        all_device_create_failed = false;
                                    }
                                    next_event = Some(Event::Failed { kind: Failure::SurfaceCreate, error: message });
                                    continue;
                                }
                            },
                        };
                        let candidate = &adapters[index];
                        match Self::create_device_serialized(candidate, wanted) {
                            Ok((device, queue)) => {
                                #[cfg(target_vendor = "apple")]
                                {
                                    all_device_create_failed = false;
                                }
                                let draws_surfaces = surface_ref(&surface).is_some();
                                let gpu = Gpu::made(instance.clone(), candidate.clone(), device, queue, draws_surfaces);
                                match setup(&gpu, &surface) {
                                    Ok(value) => {
                                        let first_error = state.first_error().unwrap_or("").to_owned();
                                        let _ = fallback::step(&mut state, Event::Succeeded);
                                        if !switched_backend {
                                            let info = gpu.adapter.get_info();
                                            let what = if draws_surfaces { "this surface" } else { "offscreen" };
                                            report_surface_adapter_fallback(
                                                &first_info,
                                                what,
                                                &first_error,
                                                &info,
                                            );
                                        }
                                        #[cfg(feature = "media")] crate::native_surface::note_device(&gpu.device, draws_surfaces);
                                        return Ok((gpu, surface, value));
                                    }
                                    Err(err) => {
                                        last_kind = err.kind;
                                        last_stopped = fallback::decide(Policy::Automatic, err.kind) == Decision::Stop;
                                        tried.push(candidates[index].clone());
                                        drop((surface, gpu));
                                        next_event = Some(Event::Failed { kind: err.kind, error: err.message });
                                    }
                                }
                            }
                            Err(error) => {
                                last_kind = Failure::DeviceCreate;
                                last_stopped = false;
                                tried.push(candidates[index].clone());
                                pending_surface = Some(surface);
                                next_event = Some(Event::Failed { kind: Failure::DeviceCreate, error });
                            }
                        }
                    }
                    Effect::FinishErr(message) => {
                        let kind = if last_stopped { last_kind } else { first_kind };
                        if !last_stopped && !widened
                            && let Some(next) = fallback_instance(kind, true, &message)
                        {
                            widened = true;
                            drop(pending_surface.take());
                            instance = match next {
                                InstanceFallback::Widen(inst) => inst,
                                InstanceFallback::SwitchBackend(inst) => {
                                    switched_backend = true;
                                    tried.clear();
                                    inst
                                }
                            };
                            let surface = make_surface(&instance).map_err(|err_msg| {
                                SurfaceSetupError { kind: Failure::SurfaceCreate, message: err_msg }
                            })?;
                            adapters = Self::enumerate_adapters_serialized(&instance);
                            candidates = adapters
                                .iter()
                                .enumerate()
                                .map(|(i, adapter)| Self::candidate_info(i, adapter, surface_ref(&surface)))
                                .collect();
                            let ordered = fallback::order_fallbacks(
                                &tried,
                                &candidates,
                                &crate::gpu::pick::display_devices(),
                                compositor.as_deref(),
                                translucent,
                            );
                            #[cfg(target_os = "linux")]
                            let ordered: Vec<usize> = if !allow_software_gl {
                                ordered
                                    .into_iter()
                                    .filter(|&i| !(candidates[i].backend == rune_gpu::Backend::Gl && candidates[i].is_software()))
                                    .collect()
                            } else {
                                ordered
                            };
                            pending_surface = Some(surface);
                            state = State::need_fallbacks(message);
                            next_event = Some(Event::Candidates(ordered));
                            continue;
                        }
                        #[cfg(target_vendor = "apple")]
                        if Self::should_latch_metal_unavailable(
                            true,
                            crate::gpu::backend::native_instance(&instance),
                            Policy::Automatic,
                            !last_stopped
                                && !widened
                                && !candidates.is_empty()
                                && candidates.iter().all(|c| tried.iter().any(|seen| seen.same_adapter(c))),
                            all_device_create_failed,
                            kind,
                        ) {
                            crate::gpu::backend::mark_metal_unavailable(message.as_str());
                        }
                        return Err(SurfaceSetupError { kind, message });
                    }
                    Effect::EnumerateFallbacks | Effect::FinishOk { .. } => {
                        unreachable!("unexpected fallback effect in run_fallback_chain")
                    }
                }
            }
            event = next_event.expect("fallback state machine must emit an effect");
        }
    }

    #[cfg(target_os = "linux")]
    fn can_switch_linux_gl_surface(instance: &rune_gpu::Instance) -> bool {
        crate::gpu::backend::linux_lazy_gl_enabled() && Self::is_cached_vulkan_instance(instance)
    }

    #[cfg(target_os = "linux")]
    fn probe_linux_gl_surface() -> GlProbe<rune_gpu::Instance, Vec<rune_gpu::Adapter>> {
        let gl = Self::wgpu_instance_for(rune_gpu::Backends::GL);
        let gl_adapters = Self::enumerate_adapters_serialized(&gl);
        let has_any = !gl_adapters.is_empty();
        let has_hardware = gl_adapters
            .iter()
            .any(|a| !crate::gpu::fallback::is_software_adapter(&a.get_info()));
        GlProbe { instance: gl, state: gl_adapters, has_any, has_hardware }
    }

    #[cfg(target_os = "linux")]
    fn gl_surface_supports_hardware(gl_adapters: &[rune_gpu::Adapter], gl_surface: &rune_gpu::Surface<'_>) -> bool {
        gl_adapters.iter().any(|a| {
            a.is_surface_supported(gl_surface)
                && !crate::gpu::fallback::is_software_adapter(&a.get_info())
        })
    }

    /// Creates an initial window surface on `instance`, recovering on Linux when a
    /// `Backends::VULKAN`-only instance fails `make_surface` (direct-driver Vulkan widening under
    /// automatic policy, then lazy `Backends::GL` fallback gated on `allow_software_gl`).
    ///
    /// Fast path: returns immediately on the first `Ok(surface)` with zero extra probes and zero
    /// `libEGL` loading on healthy Vulkan, macOS, Windows, and Android.
    fn make_initial_surface_for_setup<'w>(
        instance: rune_gpu::Instance,
        allow_fallback: bool,
        allow_software_gl: bool,
        make_surface: &mut impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
    ) -> Result<(rune_gpu::Instance, rune_gpu::Surface<'w>), SurfaceSetupError> {
        #[cfg(target_os = "linux")]
        {
            create_initial_surface_with_fallback(
                instance,
                allow_fallback,
                Self::env_fallback_policy(),
                allow_software_gl,
                make_surface,
                Self::is_direct_driver_instance,
                Self::widen_to_unlimited_instance,
                Self::can_switch_linux_gl_surface,
                Self::probe_linux_gl_surface,
                |gl_adapters, gl_surface| Self::gl_surface_supports_hardware(gl_adapters, gl_surface),
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (allow_fallback, allow_software_gl);
            let surface = make_surface(&instance).map_err(|message| SurfaceSetupError {
                kind: crate::gpu::fallback::Failure::SurfaceCreate,
                message,
            })?;
            Ok((instance, surface))
        }
    }

    fn recover_initial_surface_for_setup<'w>(
        instance: rune_gpu::Instance,
        first_err: String,
        allow_fallback: bool,
        allow_software_gl: bool,
        make_surface: &mut impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
    ) -> Result<(rune_gpu::Instance, rune_gpu::Surface<'w>), SurfaceSetupError> {
        #[cfg(target_os = "linux")]
        {
            recover_initial_surface_with_fallback(
                instance,
                first_err,
                allow_fallback,
                Self::env_fallback_policy(),
                allow_software_gl,
                make_surface,
                Self::is_direct_driver_instance,
                Self::widen_to_unlimited_instance,
                Self::can_switch_linux_gl_surface,
                Self::probe_linux_gl_surface,
                |gl_adapters, gl_surface| Self::gl_surface_supports_hardware(gl_adapters, gl_surface),
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (instance, allow_fallback, allow_software_gl, make_surface);
            Err(SurfaceSetupError {
                kind: crate::gpu::fallback::Failure::SurfaceCreate,
                message: first_err,
            })
        }
    }
}

/// Result of probing a lazy `Backends::GL` fallback instance for [`create_initial_surface_with_fallback`].
#[cfg_attr(not(any(target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct GlProbe<I, G> {
    #[doc(hidden)] pub instance: I,
    #[doc(hidden)] pub state: G,
    #[doc(hidden)] pub has_any: bool,
    #[doc(hidden)] pub has_hardware: bool,
}

/// Pure cross-platform initial surface creation state machine with direct-driver Vulkan widening
/// and lazy GL fallback.
#[cfg_attr(not(any(target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn create_initial_surface_with_fallback<I, S, G>(
    instance: I,
    allow_fallback: bool,
    policy: crate::gpu::fallback::Policy,
    allow_software_gl: bool,
    make_surface: &mut impl FnMut(&I) -> Result<S, String>,
    is_direct_driver: impl Fn(&I) -> bool,
    widen: impl FnOnce(&str) -> I,
    can_switch_gl: impl Fn(&I) -> bool,
    probe_gl: impl FnOnce() -> GlProbe<I, G>,
    gl_surface_supports_hardware: impl FnOnce(&G, &S) -> bool,
) -> Result<(I, S), SurfaceSetupError> {
    let first_err = match make_surface(&instance) {
        Ok(surface) => return Ok((instance, surface)),
        Err(err) => err,
    };
    recover_initial_surface_with_fallback(
        instance,
        first_err,
        allow_fallback,
        policy,
        allow_software_gl,
        make_surface,
        is_direct_driver,
        widen,
        can_switch_gl,
        probe_gl,
        gl_surface_supports_hardware,
    )
}

#[cfg_attr(not(any(target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
fn recover_initial_surface_with_fallback<I, S, G>(
    mut instance: I,
    first_err: String,
    allow_fallback: bool,
    policy: crate::gpu::fallback::Policy,
    allow_software_gl: bool,
    make_surface: &mut impl FnMut(&I) -> Result<S, String>,
    is_direct_driver: impl Fn(&I) -> bool,
    widen: impl FnOnce(&str) -> I,
    can_switch_gl: impl Fn(&I) -> bool,
    probe_gl: impl FnOnce() -> GlProbe<I, G>,
    gl_surface_supports_hardware: impl FnOnce(&G, &S) -> bool,
) -> Result<(I, S), SurfaceSetupError> {
    use crate::gpu::fallback::{Failure, Policy};

    if allow_fallback && policy == Policy::Automatic && is_direct_driver(&instance) {
        instance = widen(&first_err);
        if let Ok(surface) = make_surface(&instance) {
            return Ok((instance, surface));
        }
    }

    if allow_fallback && can_switch_gl(&instance) {
        let probe = probe_gl();
        let eligible = if allow_software_gl { probe.has_any } else { probe.has_hardware };
        if eligible && let Ok(gl_surface) = make_surface(&probe.instance) {
            if allow_software_gl || gl_surface_supports_hardware(&probe.state, &gl_surface) {
                return Ok((probe.instance, gl_surface));
            }
            drop(gl_surface);
        }
    }

    Err(SurfaceSetupError {
        kind: Failure::SurfaceCreate,
        message: first_err,
    })
}
