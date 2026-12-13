//! Select a surface adapter and retry setup on the remaining candidates.

use super::{
    InstanceFallback, SurfaceSetupError, report_surface_adapter_fallback, should_refresh_stale_instance,
};
use crate::render::{Gpu, Renderer, gpu_events};

impl Gpu {
    /// Enters the fallback chain directly after an already-open or pooled GPU failed `setup` with
    /// `Decision::MoveOn`, excluding `excluded` so the failed adapter is not tried again.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_surface_setup_excluding<'w, T>(
        instance: wgpu::Instance,
        excluded: crate::gpu::fallback::Candidate,
        first_info: wgpu::AdapterInfo,
        first_kind: crate::gpu::fallback::Failure,
        first_error: String,
        wanted: wgpu::Features,
        translucent: bool,
        mut make_surface: impl FnMut(&wgpu::Instance) -> Result<wgpu::Surface<'w>, String>,
        mut setup: impl FnMut(&Gpu, &wgpu::Surface<'w>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, wgpu::Surface<'w>, T), SurfaceSetupError> {
        use crate::gpu::fallback::State;
        let state = State::need_fallbacks(first_error);
        let mut fallback = Self::instance_fallback(&instance);
        let (gpu, surface, value) = Self::run_fallback_chain(
            instance,
            state,
            first_kind,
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

    #[cfg(all(test, target_os = "macos"))]
    pub(in crate::render) fn for_surface_setup_from<'w, T>(
        early: Option<(Gpu, Renderer)>,
        wanted: wgpu::Features,
        translucent: bool,
        make_surface: impl FnMut(&wgpu::Instance) -> Result<wgpu::Surface<'w>, String>,
        setup: impl FnMut(&Gpu, &wgpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, wgpu::Surface<'w>, T), SurfaceSetupError> {
        Self::for_surface_setup_from_policy(early, true, wanted, translucent, true, make_surface, setup)
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::render) fn for_surface_setup_from_policy<'w, T>(
        early: Option<(Gpu, Renderer)>,
        allow_fallback: bool,
        wanted: wgpu::Features,
        translucent: bool,
        allow_software_gl: bool,
        mut make_surface: impl FnMut(&wgpu::Instance) -> Result<wgpu::Surface<'w>, String>,
        mut setup: impl FnMut(&Gpu, &wgpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, wgpu::Surface<'w>, T), SurfaceSetupError> {
        use crate::gpu::fallback::{self, Decision, Failure};
        let early = early.filter(|(gpu, _)| {
            !gpu.is_lost() && crate::gpu::backend::serves(&gpu.device, wanted)
        });
        let (instance, initial_surface) = match early {
            Some((early, renderer)) => {
                let surface = make_surface(&early.instance).map_err(|m| SurfaceSetupError { kind: Failure::SurfaceCreate, message: m })?;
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
                    (instance.clone(), make_surface(&instance).map_err(|m| SurfaceSetupError { kind: Failure::SurfaceCreate, message: m })?)
                }
            }
            None => {
                let instance = Self::instance_for(wanted);
                let surface = make_surface(&instance).map_err(|m| SurfaceSetupError { kind: Failure::SurfaceCreate, message: m })?;
                (instance, surface)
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
    pub(super) fn finish_surface_setup_on<'w, T>(
        instance: wgpu::Instance,
        initial_surface: wgpu::Surface<'w>,
        allow_fallback: bool,
        allow_stale_refresh: bool,
        wanted: wgpu::Features,
        translucent: bool,
        allow_software_gl: bool,
        make_surface: impl FnMut(&wgpu::Instance) -> Result<wgpu::Surface<'w>, String>,
        mut setup: impl FnMut(&Gpu, &wgpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, wgpu::Surface<'w>, T), SurfaceSetupError> {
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
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::render) fn try_setup_on_with_fallback<S, T>(
        instance: wgpu::Instance,
        surface: S,
        policy_override: Option<crate::gpu::fallback::Policy>,
        wanted: wgpu::Features,
        translucent: bool,
        make_surface: impl FnMut(&wgpu::Instance) -> Result<S, String>,
        fallback_instance: impl FnMut(crate::gpu::fallback::Failure, bool, &str) -> Option<InstanceFallback>,
        surface_ref: impl Fn(&S) -> Option<&wgpu::Surface<'_>>,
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
    pub(super) fn try_setup_on_with_fallback_inner<S, T>(
        mut instance: wgpu::Instance,
        mut surface: S,
        policy_override: Option<crate::gpu::fallback::Policy>,
        mut refreshed_stale: bool,
        wanted: wgpu::Features,
        translucent: bool,
        allow_software_gl: bool,
        mut make_surface: impl FnMut(&wgpu::Instance) -> Result<S, String>,
        mut fallback_instance: impl FnMut(crate::gpu::fallback::Failure, bool, &str) -> Option<InstanceFallback>,
        surface_ref: impl Fn(&S) -> Option<&wgpu::Surface<'_>>,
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
            let (fail_kind, fail_msg, kept_surface) = match made {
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
                            (err.kind, err.message, None)
                        }
                    }
                }
                Err(error) => (Failure::DeviceCreate, error, Some(surface)),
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
        mut instance: wgpu::Instance,
        mut state: crate::gpu::fallback::State,
        first_kind: crate::gpu::fallback::Failure,
        mut pending_surface: Option<S>,
        mut tried: Vec<crate::gpu::fallback::Candidate>,
        first_info: wgpu::AdapterInfo,
        compositor: Option<String>,
        wanted: wgpu::Features,
        translucent: bool,
        allow_software_gl: bool,
        make_surface: &mut impl FnMut(&wgpu::Instance) -> Result<S, String>,
        fallback_instance: &mut impl FnMut(crate::gpu::fallback::Failure, bool, &str) -> Option<InstanceFallback>,
        surface_ref: impl Fn(&S) -> Option<&wgpu::Surface<'_>>,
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
                                    next_event = Some(Event::Failed { kind: Failure::SurfaceCreate, error: message });
                                    continue;
                                }
                            },
                        };
                        let candidate = &adapters[index];
                        match Self::create_device_serialized(candidate, wanted) {
                            Ok((device, queue)) => {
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
                                    .filter(|&i| !(candidates[i].backend == wgpu::Backend::Gl && candidates[i].is_software()))
                                    .collect()
                            } else {
                                ordered
                            };
                            pending_surface = Some(surface);
                            state = State::need_fallbacks(message);
                            next_event = Some(Event::Candidates(ordered));
                            continue;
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
}
