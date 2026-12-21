//! Select a surface adapter and retry setup on the remaining candidates.

use super::{
    InstanceFallback, SurfaceSetupError, SurfaceSetupFailure, report_surface_adapter_fallback,
    should_refresh_stale_instance,
};
use crate::render::{Gpu, Renderer, gpu_events};

#[derive(Clone, Copy)]
pub(super) struct SetupPolicy {
    pub(super) wanted: rune_gpu::Features,
    pub(super) translucent: bool,
    pub(super) allow_software_gl: bool,
    pub(super) hardware_only: bool,
}

pub(super) struct SurfaceCallbacks<'a, 'w> {
    pub(super) make: &'a mut dyn FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
    pub(super) setup: &'a mut dyn FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<(), SurfaceSetupError>,
}

struct TrySetupArgs {
    instance: rune_gpu::Instance,
    policy_override: Option<crate::gpu::fallback::Policy>,
    refreshed_stale: bool,
    policy: SetupPolicy,
}

struct FallbackChain {
    instance: rune_gpu::Instance,
    state: crate::gpu::fallback::State,
    first_kind: crate::gpu::fallback::Failure,
    first_device_create_failed: bool,
    tried: Vec<crate::gpu::fallback::Candidate>,
    first_info: rune_gpu::AdapterInfo,
    compositor: Option<String>,
    policy: SetupPolicy,
}

trait SetupOps {
    fn surface_ref(&self) -> Option<&rune_gpu::Surface<'_>>;
    fn ensure_surface(&mut self, instance: &rune_gpu::Instance) -> Result<(), String>;
    fn drop_surface(&mut self);
    fn pick_first_adapter(
        &mut self,
        instance: &mut rune_gpu::Instance,
        tried_linux_gl: &mut bool,
        policy_override: Option<crate::gpu::fallback::Policy>,
        policy: SetupPolicy,
    ) -> Result<(rune_gpu::Adapter, crate::gpu::fallback::Policy, Option<String>), SurfaceSetupFailure>;
    fn setup(&mut self, gpu: &Gpu) -> Result<(), SurfaceSetupError>;
}

struct SurfaceSetupSlot<S, T, M, R, U> {
    surface: Option<S>,
    out: Option<T>,
    make_surface: M,
    surface_ref: R,
    setup: U,
}

impl<S, T, M, R, U> SetupOps for SurfaceSetupSlot<S, T, M, R, U>
where
    M: FnMut(&rune_gpu::Instance) -> Result<S, String>,
    R: Fn(&S) -> Option<&rune_gpu::Surface<'_>>,
    U: FnMut(&Gpu, &S) -> Result<T, SurfaceSetupError>,
{
    fn surface_ref(&self) -> Option<&rune_gpu::Surface<'_>> {
        self.surface.as_ref().and_then(&self.surface_ref)
    }
    fn ensure_surface(&mut self, instance: &rune_gpu::Instance) -> Result<(), String> {
        if self.surface.is_none() { self.surface = Some((self.make_surface)(instance)?); }
        Ok(())
    }
    fn drop_surface(&mut self) { self.surface = None; }
    fn pick_first_adapter(
        &mut self,
        instance: &mut rune_gpu::Instance,
        tried_linux_gl: &mut bool,
        policy_override: Option<crate::gpu::fallback::Policy>,
        policy: SetupPolicy,
    ) -> Result<(rune_gpu::Adapter, crate::gpu::fallback::Policy, Option<String>), SurfaceSetupFailure> {
        let mut make: &mut dyn FnMut(&rune_gpu::Instance) -> Result<S, String> = &mut self.make_surface;
        let sref: &dyn Fn(&S) -> Option<&rune_gpu::Surface<'_>> = &self.surface_ref;
        let picked = Gpu::pick_first_adapter_for_setup(
            instance, &mut self.surface, tried_linux_gl, policy_override,
            policy.translucent, policy.allow_software_gl, policy.hardware_only, &mut make, sref,
        )?;
        assert!(self.surface.is_some(), "surface present after adapter pick");
        Ok(picked)
    }
    fn setup(&mut self, gpu: &Gpu) -> Result<(), SurfaceSetupError> {
        let surface = self.surface.as_ref().expect("surface present during setup");
        self.out = Some((self.setup)(gpu, surface)?);
        Ok(())
    }
}

fn surface_some<'a>(s: &'a rune_gpu::Surface<'_>) -> Option<&'a rune_gpu::Surface<'a>> { Some(s) }

/// Classifies an exhausted `run_fallback_chain`: returns `NoHardwareAdapter` only when software
/// candidates were skipped and no genuine hardware setup error occurred (so hardware failures like
/// `ShaderRejected` or `SurfaceRefused` are never swallowed as `SoftwareDeferred`).
#[doc(hidden)] pub fn exhausted_fallback_failure(
    saw_software: bool, last_stopped: bool, had_hardware_error: bool,
    kind: crate::gpu::fallback::Failure, message: String,
) -> SurfaceSetupFailure {
    if saw_software && !last_stopped && !had_hardware_error {
        SurfaceSetupFailure::NoHardwareAdapter(message)
    } else {
        SurfaceSetupError { kind, message }.into()
    }
}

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
        let mut out = None;
        let mut cb = SurfaceCallbacks {
            make: &mut make_surface,
            setup: &mut |gpu, surface, _| { out = Some(setup(gpu, surface)?); Ok(()) },
        };
        let chain = FallbackChain {
            instance, state: crate::gpu::fallback::State::need_fallbacks(first_error),
            first_kind, first_device_create_failed: false, tried: vec![excluded],
            first_info, compositor: crate::gpu::pick::compositor_pci(),
            policy: SetupPolicy { wanted, translucent, allow_software_gl: true, hardware_only: false },
        };
        let (gpu, surface) = Self::for_surface_setup_excluding_dyn(chain, &mut cb).map_err(SurfaceSetupFailure::into_error)?;
        Ok((gpu, surface, out.expect("surface setup returned Ok without producing output")))
    }

    #[inline(never)]
    fn for_surface_setup_excluding_dyn<'w>(
        chain: FallbackChain,
        cb: &mut SurfaceCallbacks<'_, 'w>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>), SurfaceSetupFailure> {
        let mut fallback = Self::instance_fallback(&chain.instance);
        let setup = &mut *cb.setup;
        let mut slot = SurfaceSetupSlot {
            surface: None::<rune_gpu::Surface<'w>>, out: None::<()>, make_surface: &mut *cb.make, surface_ref: surface_some,
            setup: |gpu: &Gpu, surface: &rune_gpu::Surface<'w>| setup(gpu, surface, None),
        };
        let gpu = Self::run_fallback_chain(chain, &mut fallback, &mut slot)?;
        let surface = slot.surface.expect("surface present after fallback chain");
        Self::log_surface_gpu(&gpu);
        Ok((gpu, surface))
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
        let mut out = None;
        let mut cb = SurfaceCallbacks {
            make: &mut make_surface,
            setup: &mut |gpu, surface, early| { out = Some(setup(gpu, surface, early)?); Ok(()) },
        };
        let policy = SetupPolicy { wanted, translucent, allow_software_gl, hardware_only: false };
        let (gpu, surface) = Self::for_surface_setup_from_policy_dyn(early, allow_fallback, policy, &mut cb).map_err(SurfaceSetupFailure::into_error)?;
        Ok((gpu, surface, out.expect("surface setup returned Ok without producing output")))
    }

    #[inline(never)]
    pub(super) fn for_surface_setup_from_policy_dyn<'w>(
        early: Option<(Gpu, Renderer)>,
        allow_fallback: bool,
        policy: SetupPolicy,
        cb: &mut SurfaceCallbacks<'_, 'w>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>), SurfaceSetupFailure> {
        use crate::gpu::fallback::{self, Decision, Failure};
        let early = early.filter(|(gpu, _)| !gpu.is_lost() && crate::gpu::backend::serves(&gpu.device, policy.wanted));
        let (instance, initial_surface) = match early {
            Some((early, renderer)) => match (cb.make)(&early.instance) {
                Ok(surface) => {
                    if crate::render::translucency::serves(&early, &surface, policy.wanted, policy.translucent) {
                        early.install_surface_error_policy();
                        match (cb.setup)(&early, &surface, Some(renderer)) {
                            Ok(()) => { Self::log_surface_gpu(&early); return Ok((early, surface)); }
                            Err(err) => match if allow_fallback { fallback::decide(crate::gpu::pick::env_policy(), err.kind) } else { Decision::Stop } {
                                Decision::Stop => { drop((surface, early)); return Err(err.into()); }
                                Decision::MoveOn => {
                                    let first_info = early.adapter.get_info();
                                    let first_candidate = Self::candidate_info(0, &early.adapter, Some(&surface));
                                    let instance = Self::current_instance_or(early.instance.clone(), policy.wanted);
                                    drop((surface, early));
                                    gpu_events::starting();
                                    let chain = FallbackChain {
                                        instance, state: fallback::State::need_fallbacks(err.message),
                                        first_kind: err.kind, first_device_create_failed: false,
                                        tried: vec![first_candidate], first_info,
                                        compositor: crate::gpu::pick::compositor_pci(),
                                        policy: SetupPolicy { allow_software_gl: true, ..policy },
                                    };
                                    return Self::for_surface_setup_excluding_dyn(chain, cb);
                                }
                            },
                        }
                    } else if crate::gpu::health::instance_is_current(&early.instance) {
                        let instance = early.instance.clone();
                        drop((renderer, early));
                        (instance, surface)
                    } else {
                        drop((surface, renderer, early));
                        let instance = Self::instance_for(policy.wanted);
                        Self::make_initial_surface_for_setup(instance, allow_fallback, policy.allow_software_gl, cb.make)?
                    }
                }
                Err(first_err) => {
                    if !allow_fallback {
                        drop((renderer, early));
                        return Err(SurfaceSetupError { kind: Failure::SurfaceCreate, message: first_err }.into());
                    }
                    if crate::gpu::health::instance_is_current(&early.instance) {
                        let instance = early.instance.clone();
                        drop((renderer, early));
                        Self::recover_initial_surface_for_setup(instance, first_err, allow_fallback, policy.allow_software_gl, cb.make)?
                    } else {
                        drop((renderer, early));
                        let instance = Self::instance_for(policy.wanted);
                        Self::make_initial_surface_for_setup(instance, allow_fallback, policy.allow_software_gl, cb.make)?
                    }
                }
            },
            None => {
                let instance = Self::instance_for(policy.wanted);
                Self::make_initial_surface_for_setup(instance, allow_fallback, policy.allow_software_gl, cb.make)?
            }
        };
        Self::finish_surface_setup_on_dyn(instance, initial_surface, allow_fallback, true, policy, cb)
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
        mut make_surface: impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        mut setup: impl FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>, T), SurfaceSetupError> {
        let mut out = None;
        let mut cb = SurfaceCallbacks {
            make: &mut make_surface,
            setup: &mut |gpu, surface, early| { out = Some(setup(gpu, surface, early)?); Ok(()) },
        };
        let policy = SetupPolicy { wanted, translucent, allow_software_gl, hardware_only: false };
        let (gpu, surface) = Self::finish_surface_setup_on_dyn(instance, initial_surface, allow_fallback, allow_stale_refresh, policy, &mut cb).map_err(SurfaceSetupFailure::into_error)?;
        Ok((gpu, surface, out.expect("surface setup returned Ok without producing output")))
    }

    #[inline(never)]
    pub(super) fn finish_surface_setup_on_dyn<'w>(
        instance: rune_gpu::Instance,
        initial_surface: rune_gpu::Surface<'w>,
        allow_fallback: bool,
        allow_stale_refresh: bool,
        policy: SetupPolicy,
        cb: &mut SurfaceCallbacks<'_, 'w>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>), SurfaceSetupFailure> {
        gpu_events::starting();
        let mut fallback = Self::instance_fallback_with_policy(&instance, policy.allow_software_gl);
        let policy_override = (!allow_fallback).then_some(crate::gpu::fallback::Policy::Pinned);
        let setup = &mut *cb.setup;
        let mut slot = SurfaceSetupSlot {
            surface: Some(initial_surface), out: None::<()>, make_surface: &mut *cb.make, surface_ref: surface_some,
            setup: |gpu: &Gpu, surface: &rune_gpu::Surface<'w>| setup(gpu, surface, None),
        };
        let args = TrySetupArgs { instance, policy_override, refreshed_stale: !allow_stale_refresh, policy };
        let gpu = Self::try_setup_on_with_fallback_dyn(args, &mut fallback, &mut slot)?;
        let surface = slot.surface.expect("surface present after setup");
        Self::log_surface_gpu(&gpu);
        Ok((gpu, surface))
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
        instance: rune_gpu::Instance,
        surface: S,
        policy_override: Option<crate::gpu::fallback::Policy>,
        refreshed_stale: bool,
        wanted: rune_gpu::Features,
        translucent: bool,
        allow_software_gl: bool,
        make_surface: impl FnMut(&rune_gpu::Instance) -> Result<S, String>,
        mut fallback_instance: impl FnMut(crate::gpu::fallback::Failure, bool, &str) -> Option<InstanceFallback>,
        surface_ref: impl Fn(&S) -> Option<&rune_gpu::Surface<'_>>,
        setup: impl FnMut(&Gpu, &S) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, S, T), SurfaceSetupError> {
        let mut slot = SurfaceSetupSlot { surface: Some(surface), out: None, make_surface, surface_ref, setup };
        let args = TrySetupArgs {
            instance, policy_override, refreshed_stale,
            policy: SetupPolicy { wanted, translucent, allow_software_gl, hardware_only: false },
        };
        let gpu = Self::try_setup_on_with_fallback_dyn(args, &mut fallback_instance, &mut slot).map_err(SurfaceSetupFailure::into_error)?;
        Ok((gpu, slot.surface.expect("surface present after setup"), slot.out.expect("output present after setup")))
    }

    #[inline(never)]
    fn try_setup_on_with_fallback_dyn(
        mut args: TrySetupArgs,
        fallback_instance: &mut dyn FnMut(crate::gpu::fallback::Failure, bool, &str) -> Option<InstanceFallback>,
        ops: &mut dyn SetupOps,
    ) -> Result<Gpu, SurfaceSetupFailure> {
        use crate::gpu::fallback::{self, Effect, Event, Failure, Policy, State};
        let mut widened = false;
        let mut tried_linux_gl = false;
        loop {
            let (adapter, policy, compositor) = match ops.pick_first_adapter(
                &mut args.instance, &mut tried_linux_gl, args.policy_override, args.policy,
            ) {
                Ok(picked) => picked,
                Err(err @ SurfaceSetupFailure::NoHardwareAdapter(_)) => {
                    ops.drop_surface();
                    return Err(err);
                }
                Err(SurfaceSetupFailure::Error(err)) => {
                    ops.drop_surface();
                    if should_refresh_stale_instance(
                        args.refreshed_stale, args.policy_override == Some(Policy::Pinned),
                        err.kind, crate::gpu::health::instance_is_current(&args.instance),
                    ) {
                        args.refreshed_stale = true;
                        args.instance = Self::instance_for(args.policy.wanted);
                        ops.ensure_surface(&args.instance).map_err(|message| SurfaceSetupError { kind: Failure::SurfaceCreate, message })?;
                        continue;
                    }
                    let allow_widen = args.policy_override != Some(Policy::Pinned)
                        && Self::env_fallback_policy() == Policy::Automatic;
                    if !widened && !tried_linux_gl && let Some(next) = fallback_instance(err.kind, allow_widen, &err.message) {
                        widened = true;
                        args.instance = match next {
                            InstanceFallback::Widen(inst) | InstanceFallback::SwitchBackend(inst) => inst,
                        };
                        ops.ensure_surface(&args.instance).map_err(|message| SurfaceSetupError { kind: Failure::SurfaceCreate, message })?;
                        continue;
                    }
                    return Err(err.into());
                }
            };
            let first_info = adapter.get_info();
            let first_candidate = Self::candidate_info(0, &adapter, ops.surface_ref());
            let mut state = State::first(policy);
            let (fail_kind, fail_msg, first_device_create_failed) = match Self::create_device_serialized(&adapter, args.policy.wanted) {
                Ok((device, queue)) => {
                    crate::marks::mark("gpu.device");
                    let draws_surfaces = ops.surface_ref().is_some();
                    let gpu = Gpu::made(args.instance.clone(), adapter, device, queue, draws_surfaces);
                    match ops.setup(&gpu) {
                        Ok(()) => {
                            let _ = fallback::step(&mut state, Event::Succeeded);
                            #[cfg(feature = "native-surface")] crate::native_surface::note_device(&gpu.device, draws_surfaces);
                            return Ok(gpu);
                        }
                        Err(err) => {
                            // Drop the failed surface and device before trying the next adapter
                            // so any partial DirectComposition target or swap chain is released first.
                            ops.drop_surface();
                            drop(gpu);
                            (err.kind, err.message, false)
                        }
                    }
                }
                Err(error) => (Failure::DeviceCreate, error, true),
            };
            if should_refresh_stale_instance(
                args.refreshed_stale, args.policy_override == Some(Policy::Pinned),
                fail_kind, crate::gpu::health::instance_is_current(&args.instance),
            ) {
                args.refreshed_stale = true;
                ops.drop_surface();
                args.instance = Self::instance_for(args.policy.wanted);
                ops.ensure_surface(&args.instance).map_err(|message| SurfaceSetupError { kind: Failure::SurfaceCreate, message })?;
                continue;
            }
            match fallback::step(&mut state, Event::Failed { kind: fail_kind, error: fail_msg }).into_iter().next() {
                Some(Effect::EnumerateFallbacks) => {
                    let mut chain_fallback = |kind: Failure, allow_widen: bool, reason: &str| {
                        if widened { return None; }
                        let next = fallback_instance(kind, allow_widen, reason);
                        if next.is_some() { widened = true; }
                        next
                    };
                    let chain = FallbackChain {
                        instance: args.instance, state, first_kind: fail_kind, first_device_create_failed,
                        tried: vec![first_candidate], first_info, compositor, policy: args.policy,
                    };
                    return Self::run_fallback_chain(chain, &mut chain_fallback, ops);
                }
                Some(Effect::FinishErr(message)) => {
                    if !widened
                        && let Some(InstanceFallback::SwitchBackend(next)) = fallback_instance(fail_kind, false, &message)
                    {
                        widened = true;
                        ops.drop_surface();
                        args.instance = next;
                        ops.ensure_surface(&args.instance).map_err(|message| SurfaceSetupError { kind: Failure::SurfaceCreate, message })?;
                        continue;
                    }
                    return Err(SurfaceSetupError { kind: fail_kind, message }.into());
                }
                other => unreachable!("unexpected fallback effect after first failure: {other:?}"),
            }
        }
    }

    #[inline(never)]
    fn run_fallback_chain(
        mut chain: FallbackChain,
        fallback_instance: &mut dyn FnMut(crate::gpu::fallback::Failure, bool, &str) -> Option<InstanceFallback>,
        ops: &mut dyn SetupOps,
    ) -> Result<Gpu, SurfaceSetupFailure> {
        use crate::gpu::fallback::{self, Candidate, Decision, Effect, Event, Failure, Policy, State};
        ops.ensure_surface(&chain.instance).map_err(|message| SurfaceSetupError { kind: Failure::SurfaceCreate, message })?;
        let mut adapters = Self::enumerate_adapters_serialized(&chain.instance);
        let mut candidates: Vec<Candidate> = adapters
            .iter().enumerate().map(|(i, adapter)| Self::candidate_info(i, adapter, ops.surface_ref())).collect();
        let mut ordered = fallback::order_fallbacks(
            &chain.tried, &candidates, &crate::gpu::pick::display_devices(),
            chain.compositor.as_deref(), chain.policy.translucent,
        );
        let mut saw_software = Self::filter_hardware_only_fallbacks(&mut ordered, chain.policy.hardware_only, Policy::Automatic, &adapters, |a| a.get_info());
        let mut event = Event::Candidates(ordered);
        let mut last_kind = chain.first_kind;
        let mut last_stopped = false;
        let mut had_hardware_error = !crate::gpu::pick::is_auto_deferred_info(&chain.first_info);
        let mut widened = false;
        let mut switched_backend = false;
        #[cfg(target_vendor = "apple")]
        let mut all_device_create_failed = chain.first_device_create_failed;
        #[cfg(not(target_vendor = "apple"))]
        let _ = chain.first_device_create_failed;
        loop {
            let mut next_event = None;
            for effect in fallback::step(&mut chain.state, event) {
                match effect {
                    Effect::TryCandidate(index) => {
                        if let Err(message) = ops.ensure_surface(&chain.instance) {
                            last_kind = Failure::SurfaceCreate;
                            last_stopped = true;
                            #[cfg(target_vendor = "apple")]
                            { all_device_create_failed = false; }
                            next_event = Some(Event::Failed { kind: Failure::SurfaceCreate, error: message });
                            continue;
                        }
                        let candidate = &adapters[index];
                        match Self::create_device_serialized(candidate, chain.policy.wanted) {
                            Ok((device, queue)) => {
                                #[cfg(target_vendor = "apple")]
                                { all_device_create_failed = false; }
                                let draws_surfaces = ops.surface_ref().is_some();
                                let gpu = Gpu::made(chain.instance.clone(), candidate.clone(), device, queue, draws_surfaces);
                                match ops.setup(&gpu) {
                                    Ok(()) => {
                                        let first_error = chain.state.first_error().unwrap_or("").to_owned();
                                        let _ = fallback::step(&mut chain.state, Event::Succeeded);
                                        if !switched_backend {
                                            let info = gpu.adapter.get_info();
                                            let what = if draws_surfaces { "this surface" } else { "offscreen" };
                                            report_surface_adapter_fallback(&chain.first_info, what, &first_error, &info);
                                        }
                                        #[cfg(feature = "native-surface")] crate::native_surface::note_device(&gpu.device, draws_surfaces);
                                        return Ok(gpu);
                                    }
                                    Err(err) => {
                                        last_kind = err.kind;
                                        last_stopped = fallback::decide(Policy::Automatic, err.kind) == Decision::Stop;
                                        had_hardware_error |= !crate::gpu::pick::is_auto_deferred_info(&candidate.get_info());
                                        chain.tried.push(candidates[index].clone());
                                        ops.drop_surface();
                                        drop(gpu);
                                        next_event = Some(Event::Failed { kind: err.kind, error: err.message });
                                    }
                                }
                            }
                            Err(error) => {
                                last_kind = Failure::DeviceCreate;
                                last_stopped = false;
                                had_hardware_error |= !crate::gpu::pick::is_auto_deferred_info(&candidate.get_info());
                                chain.tried.push(candidates[index].clone());
                                next_event = Some(Event::Failed { kind: Failure::DeviceCreate, error });
                            }
                        }
                    }
                    Effect::FinishErr(message) => {
                        let kind = if last_stopped { last_kind } else { chain.first_kind };
                        if !last_stopped && !widened && let Some(next) = fallback_instance(kind, true, &message) {
                            widened = true;
                            ops.drop_surface();
                            chain.instance = match next {
                                InstanceFallback::Widen(inst) => inst,
                                InstanceFallback::SwitchBackend(inst) => {
                                    switched_backend = true;
                                    chain.tried.clear();
                                    inst
                                }
                            };
                            ops.ensure_surface(&chain.instance).map_err(|message| SurfaceSetupError { kind: Failure::SurfaceCreate, message })?;
                            adapters = Self::enumerate_adapters_serialized(&chain.instance);
                            candidates = adapters
                                .iter().enumerate().map(|(i, adapter)| Self::candidate_info(i, adapter, ops.surface_ref())).collect();
                            let mut ordered = fallback::order_fallbacks(
                                &chain.tried, &candidates, &crate::gpu::pick::display_devices(),
                                chain.compositor.as_deref(), chain.policy.translucent,
                            );
                            saw_software |= Self::filter_hardware_only_fallbacks(&mut ordered, chain.policy.hardware_only, Policy::Automatic, &adapters, |a| a.get_info());
                            #[cfg(target_os = "linux")]
                            let ordered: Vec<usize> = if !chain.policy.allow_software_gl {
                                ordered.into_iter().filter(|&i| !(candidates[i].backend == rune_gpu::Backend::Gl && candidates[i].is_software())).collect()
                            } else {
                                ordered
                            };
                            chain.state = State::need_fallbacks(message);
                            next_event = Some(Event::Candidates(ordered));
                            continue;
                        }
                        #[cfg(target_vendor = "apple")]
                        if Self::should_latch_metal_unavailable(
                            true, crate::gpu::backend::native_instance(&chain.instance), Policy::Automatic,
                            !last_stopped && !widened && Self::all_distinct_candidates_tried(&candidates, &chain.tried),
                            all_device_create_failed, kind,
                        ) {
                            crate::gpu::backend::mark_metal_unavailable(message.as_str());
                        }
                        return Err(exhausted_fallback_failure(saw_software, last_stopped, had_hardware_error, kind, message));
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
        make_surface: &mut dyn FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
    ) -> Result<(rune_gpu::Instance, rune_gpu::Surface<'w>), SurfaceSetupError> {
        #[cfg(target_os = "linux")]
        {
            let mut make_surface = make_surface;
            create_initial_surface_with_fallback(
                instance,
                allow_fallback,
                Self::env_fallback_policy(),
                allow_software_gl,
                &mut make_surface,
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
        make_surface: &mut dyn FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
    ) -> Result<(rune_gpu::Instance, rune_gpu::Surface<'w>), SurfaceSetupError> {
        #[cfg(target_os = "linux")]
        {
            let mut make_surface = make_surface;
            recover_initial_surface_with_fallback(
                instance,
                first_err,
                allow_fallback,
                Self::env_fallback_policy(),
                allow_software_gl,
                &mut make_surface,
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
