//! Adapter selection, device limits, and serialized wgpu device requests.
use super::Gpu;
#[cfg(not(target_arch = "wasm32"))]
use super::{DisplayDeviceError, GPU_INIT, MAX_VIEWS, emit_device_fallbacks};
#[cfg(not(target_arch = "wasm32"))]
use crate::render::SurfaceSetupError;

impl Gpu {
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn try_picked(instance: rune_gpu::Instance, surface: Option<&rune_gpu::Surface<'_>>, wanted: rune_gpu::Features, translucent: bool, presented: bool) -> Result<Gpu, String> {
        Self::try_picked_with_requirement(instance, surface, wanted, translucent, presented, false)
            .map_err(DisplayDeviceError::into_message)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn try_picked_with_requirement(
        instance: rune_gpu::Instance,
        surface: Option<&rune_gpu::Surface<'_>>,
        wanted: rune_gpu::Features,
        translucent: bool,
        presented: bool,
        hardware_only: bool,
    ) -> Result<Gpu, DisplayDeviceError> {
        #[cfg(target_vendor = "apple")]
        let fallback = false;
        #[cfg(not(target_vendor = "apple"))]
        let fallback = surface.is_none() && crate::gpu::backend::native_instance(&instance);
        Self::try_picked_with_fallback_for(
            instance,
            surface,
            wanted,
            translucent,
            presented,
            hardware_only,
            fallback,
            Self::fallback_from_native_metal,
        )
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn try_picked_with_fallback(
        instance: rune_gpu::Instance,
        surface: Option<&rune_gpu::Surface<'_>>,
        wanted: rune_gpu::Features,
        translucent: bool,
        presented: bool,
        can_switch_backend: bool,
        switch_backend: impl FnOnce(&str) -> rune_gpu::Instance,
    ) -> Result<Gpu, String> {
        Self::try_picked_with_fallback_for(
            instance,
            surface,
            wanted,
            translucent,
            presented,
            false,
            can_switch_backend,
            switch_backend,
        )
        .map_err(DisplayDeviceError::into_message)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    fn try_picked_with_fallback_for(
        instance: rune_gpu::Instance,
        surface: Option<&rune_gpu::Surface<'_>>,
        wanted: rune_gpu::Features,
        translucent: bool,
        presented: bool,
        hardware_only: bool,
        can_switch_backend: bool,
        switch_backend: impl FnOnce(&str) -> rune_gpu::Instance,
    ) -> Result<Gpu, DisplayDeviceError> {
        match Self::try_picked_once(instance, surface, wanted, translucent, presented, hardware_only) {
            Ok(gpu) => Ok(gpu),
            Err(DisplayDeviceError::NoHardwareAdapter(msg)) => {
                Err(DisplayDeviceError::NoHardwareAdapter(msg))
            }
            Err(DisplayDeviceError::NoAdapter(error) | DisplayDeviceError::Failed(error)) if can_switch_backend => {
                Self::try_picked_once(
                    switch_backend(&error),
                    None,
                    wanted,
                    translucent,
                    presented,
                    hardware_only,
                )
            }
            Err(err) => Err(err),
        }
    }

    /// Evaluates any installed app-level adapter selector strictly OUTSIDE `GPU_INIT` so a user
    /// callback that calls [`crate::gpu_adapters`] re-entrantly can never deadlock.
    ///
    /// Returns `Some(choice)` unconditionally (including `Some(None)` when no selector is
    /// installed or `WGPU_ADAPTER_NAME` overrides it) so a selector installed concurrently on
    /// another thread can never execute while `GPU_INIT` is held.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn evaluate_app_selector_unlocked(instance: &rune_gpu::Instance) -> Option<Option<usize>> {
        if rune_core::env::var("WGPU_ADAPTER_NAME").is_some() {
            return Some(None);
        }
        let Some(selector) = crate::gpu::selector::current() else {
            return Some(None);
        };
        let infos = {
            let _serial = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
            crate::gpu::pick::enumerate_adapter_infos(instance)
        };
        Some(selector(&infos))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn try_picked_once(
        instance: rune_gpu::Instance,
        surface: Option<&rune_gpu::Surface<'_>>,
        wanted: rune_gpu::Features,
        translucent: bool,
        presented: bool,
        hardware_only: bool,
    ) -> Result<Gpu, DisplayDeviceError> {
        let app_choice = Self::evaluate_app_selector_unlocked(&instance);
        let mut pending = Vec::new();
        #[cfg(feature = "native-surface")]
        let mut pending_notify = None;
        let mut report_pick_failure = false;
        let result = {
            let _serial = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
            Self::try_picked_once_locked(
                instance,
                surface,
                wanted,
                translucent,
                presented,
                hardware_only,
                app_choice,
                &mut pending,
                #[cfg(feature = "native-surface")]
                &mut pending_notify,
                &mut report_pick_failure,
            )
        };
        if report_pick_failure
            && let Err(DisplayDeviceError::NoAdapter(error) | DisplayDeviceError::Failed(error)) = &result
        {
            crate::gpu::pick::report_failure(error);
        }
        emit_device_fallbacks(pending);
        #[cfg(feature = "native-surface")]
        if let Some(notify) = pending_notify {
            notify.dispatch();
        }
        result
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    fn try_picked_once_locked(
        mut instance: rune_gpu::Instance,
        surface: Option<&rune_gpu::Surface<'_>>,
        wanted: rune_gpu::Features,
        translucent: bool,
        presented: bool,
        hardware_only: bool,
        app_choice: Option<Option<usize>>,
        pending: &mut Vec<(rune_core::diagnostic::DiagnosticCode, String)>,
        #[cfg(feature = "native-surface")]
        pending_notify: &mut Option<crate::native_surface::PendingDeviceNotify>,
        report_pick_failure: &mut bool,
    ) -> Result<Gpu, DisplayDeviceError> {
        use crate::gpu::fallback::{self, Candidate, Effect, Event, Failure, Policy, State};
        // D3D12 keeps one device per adapter in a process: while a removed one is still held, a
        // new device on that adapter is the removed one again.
        #[cfg(feature = "native-surface")] crate::native_surface::release_removed_device();
        let pick = match Self::pick_quiet_with_linux_gl_locked(&mut instance, surface, presented, hardware_only, app_choice) {
            Ok(pick) => pick,
            Err(err) => {
                if !matches!(err, crate::gpu::pick::PickError::NoHardwareAdapter(_)) {
                    *report_pick_failure = true;
                }
                // On Windows, `dxgi::pick` also reports transient hardware probe errors
                // (such as `E_OUTOFMEMORY` and `DXGI_ERROR_DEVICE_REMOVED`) as `Unavailable`.
                return Err(Self::classify_pick_error(err, cfg!(target_os = "windows")));
            }
        };
        if let Some(msg) = pick.selector_rejection_message() {
            rune_core::eprintln_lossy!("rune: {msg}");
            pending.push((rune_core::diagnostic::DiagnosticCode::GpuAdapterFallback, msg));
        }
        let policy = pick.policy();
        let effective_hardware_only = hardware_only && policy == Policy::Automatic;
        let compositor = pick.compositor().map(str::to_owned);
        let adapter = match surface {
            Some(s) if translucent && !pick.from_env() => crate::render::translucency::prefer(&instance, s, &pick),
            _ => pick.adapter,
        };
        let first_info = adapter.get_info();
        if effective_hardware_only && crate::gpu::pick::is_auto_deferred_info(&first_info) {
            let msg = if crate::gpu::pick::is_software_info(&first_info) {
                format!("only software GPU adapter available ({})", first_info.name)
            } else {
                format!("deferred NVIDIA Kepler NVK adapter ({})", first_info.name)
            };
            return Err(DisplayDeviceError::NoHardwareAdapter(msg));
        }
        crate::marks::mark("gpu.adapter");
        if !crate::marks::noted("adapter") {
            crate::marks::note("adapter", Box::leak(first_info.name.clone().into_boxed_str()));
        }
        let draws_surfaces = surface.is_some() || presented;
        let mut tried = vec![Self::candidate_info(0, &adapter, surface)];
        let mut state = State::first(policy);
        let (mut saw_wayland_dmabuf_rejection, mut saw_other_failure) = (false, false);
        let mut event = match Self::device_for_display(&adapter, wanted, draws_surfaces, compositor.as_deref()) {
            Ok((device, queue)) => {
                crate::marks::mark("gpu.device");
                #[cfg(feature = "native-surface")]
                {
                    *pending_notify = Some(crate::native_surface::note_device_deferred(&device, draws_surfaces));
                }
                return Ok(Gpu::made(instance, adapter, device, queue, draws_surfaces));
            }
            Err((kind, error)) => {
                if kind == Failure::SurfaceUnsupported {
                    saw_wayland_dmabuf_rejection = true;
                } else {
                    saw_other_failure = true;
                }
                Event::Failed { kind, error }
            }
        };
        let mut adapters: Vec<rune_gpu::Adapter> = Vec::new();
        let mut candidates: Vec<Candidate> = Vec::new();
        let (mut widened, mut tried_gl, mut saw_software_fallback) = (false, false, false);
        let enumerate = |inst: &rune_gpu::Instance, tried: &[Candidate], saw_sw: &mut bool| {
            let list = rune_core::task::block_on(inst.enumerate_adapters(Self::default_backends()));
            let cands: Vec<_> = list.iter().enumerate().map(|(i, o)| Self::candidate_info(i, o, surface)).collect();
            let mut ordered = fallback::order_fallbacks(tried, &cands, &crate::gpu::pick::display_devices(), compositor.as_deref(), translucent);
            if Self::filter_hardware_only_fallbacks(&mut ordered, hardware_only, policy, &list, |a| a.get_info()) {
                *saw_sw = true;
            }
            (list, cands, ordered)
        };
        loop {
            let mut next_event = None;
            for effect in fallback::step(&mut state, event) {
                match effect {
                    Effect::EnumerateFallbacks => {
                        let ordered;
                        (adapters, candidates, ordered) = enumerate(&instance, &tried, &mut saw_software_fallback);
                        next_event = Some(Event::Candidates(ordered));
                    }
                    Effect::TryCandidate(index) => match Self::device_for_display(&adapters[index], wanted, draws_surfaces, compositor.as_deref()) {
                        Ok((device, queue)) => {
                            let info = adapters[index].get_info();
                            let first_error = state.first_error().unwrap_or("");
                            let msg = format!(
                                "{} ({:?}) made no device ({first_error}); falling back to {} ({:?}, {:?})",
                                first_info.name, first_info.backend, info.name, info.backend, info.device_type
                            );
                            eprintln!("rune: {msg}");
                            pending.push((rune_core::diagnostic::DiagnosticCode::GpuAdapterFallback, msg));
                            #[cfg(feature = "native-surface")]
                            {
                                *pending_notify = Some(crate::native_surface::note_device_deferred(&device, draws_surfaces));
                            }
                            return Ok(Gpu::made(instance, adapters[index].clone(), device, queue, draws_surfaces));
                        }
                        Err((kind, error)) => {
                            if kind == Failure::SurfaceUnsupported {
                                saw_wayland_dmabuf_rejection = true;
                            } else {
                                saw_other_failure = true;
                            }
                            tried.push(candidates[index].clone());
                            next_event = Some(Event::Failed { kind, error });
                        }
                    },
                    Effect::FinishOk { .. } => unreachable!("unexpected fallback effect in try_picked"),
                    Effect::FinishErr(error) => {
                        let switched = if surface.is_none() && !widened && policy == Policy::Automatic && Self::is_direct_driver_instance(&instance) {
                            widened = true;
                            Self::mark_direct_vulkan_bypassed();
                            let msg = format!("direct Vulkan driver made no device ({error}); retrying with all installed Vulkan drivers");
                            eprintln!("rune: {msg}");
                            pending.push((rune_core::diagnostic::DiagnosticCode::GpuDirectVulkanFallback, msg));
                            // Already holding `GPU_INIT`; build/fetch the unlimited instance directly.
                            instance = Self::wgpu_instance_on(Self::active_backends(), true);
                            true
                        } else {
                            Self::try_linux_gl_fallback_locked(&mut instance, &mut tried_gl, &mut tried, surface.is_none() && policy == Policy::Automatic, presented)
                        };
                        if switched {
                            let ordered;
                            (adapters, candidates, ordered) = enumerate(&instance, &tried, &mut saw_software_fallback);
                            state = State::need_fallbacks(error);
                            next_event = Some(Event::Candidates(ordered));
                            continue;
                        }
                        if effective_hardware_only && saw_software_fallback {
                            if saw_wayland_dmabuf_rejection {
                                let msg = format!("{error}; staying on the CPU renderer");
                                rune_core::eprintln_lossy!("rune: {msg}");
                                pending.push((rune_core::diagnostic::DiagnosticCode::GpuAdapterFallback, msg));
                            }
                            return Err(DisplayDeviceError::NoHardwareAdapter(format!(
                                "all hardware GPU adapters failed ({error}); software fallback deferred"
                            )));
                        }
                        if saw_wayland_dmabuf_rejection && !saw_other_failure {
                            let msg = format!("{error}; no compatible GPU adapter remains");
                            rune_core::eprintln_lossy!("rune: {msg}");
                            pending.push((rune_core::diagnostic::DiagnosticCode::GpuAdapterFallback, msg));
                            return Err(DisplayDeviceError::NoAdapter(error));
                        }
                        return Err(DisplayDeviceError::Failed(error));
                    }
                }
            }
            event = next_event.expect("fallback state machine must emit an effect");
        }
    }

    /// Drops software and NVIDIA Kepler `NVK` fallback candidates during hardware-only automatic
    /// selection (`hardware_only && policy == Policy::Automatic`), returning `true` if any were
    /// removed so callers can report `NoHardwareAdapter` instead of `Failed`.
    /// Maps a [`crate::gpu::pick::PickError`] into [`DisplayDeviceError`], keeping transient probe
    /// failures (and Windows DXGI `Unavailable` when `treat_unavailable_as_failed` is true) on
    /// `Failed` so handover continues retrying instead of settling permanently.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn classify_pick_error(
        err: crate::gpu::pick::PickError,
        treat_unavailable_as_failed: bool,
    ) -> DisplayDeviceError {
        match err {
            crate::gpu::pick::PickError::NoHardwareAdapter(msg) => {
                DisplayDeviceError::NoHardwareAdapter(msg)
            }
            crate::gpu::pick::PickError::ProbeFailed(error) => DisplayDeviceError::Failed(error),
            crate::gpu::pick::PickError::Unavailable(error) => {
                if treat_unavailable_as_failed {
                    DisplayDeviceError::Failed(error)
                } else {
                    DisplayDeviceError::NoAdapter(error)
                }
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn filter_hardware_only_fallbacks<T>(
        ordered: &mut Vec<usize>,
        hardware_only: bool,
        policy: crate::gpu::fallback::Policy,
        list: &[T],
        mut info_of: impl FnMut(&T) -> crate::gpu::AdapterInfo,
    ) -> bool {
        if !(hardware_only && policy == crate::gpu::fallback::Policy::Automatic) {
            return false;
        }
        let before = ordered.len();
        ordered.retain(|&idx| !crate::gpu::pick::is_auto_deferred_info(&info_of(&list[idx])));
        ordered.len() < before
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn candidate_info(index: usize, adapter: &rune_gpu::Adapter, surface: Option<&rune_gpu::Surface<'_>>) -> crate::gpu::fallback::Candidate {
        let info = adapter.get_info();
        let supported = surface.is_none_or(|s| adapter.is_surface_supported(s));
        let translucent = surface.is_none_or(|s| crate::render::translucency::mode(s, adapter).is_some());
        crate::gpu::fallback::Candidate::from_info(index, &info, supported, translucent)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn env_fallback_policy() -> crate::gpu::fallback::Policy {
        crate::gpu::pick::env_policy()
    }

    /// Rune's baseline `wgpu::Limits` for a native adapter: desktop defaults (or downlevel when
    /// the adapter falls short on inter-stage variables, color attachments, workgroup storage, or
    /// 16 KiB Android GLES UBOs), taking adapter resolution, alignment, and buffer sizes, clamping
    /// remaining fields to `adapter_limits` via `or_worse_values_from` (so compute-less GLES ES
    /// 3.0 adapters with zero compute/storage limits succeed for Rune's fragment renderer), and
    /// capping `max_non_sampler_bindings` at `MAX_VIEWS` (32,768) to limit D3D12 heap commit.
    #[cfg(not(target_arch = "wasm32"))]
    fn required_device_limits_baseline(adapter_limits: &rune_gpu::Limits, max_immediate_size: u32) -> rune_gpu::Limits {
        let defaults = rune_gpu::Limits::default();
        let views = MAX_VIEWS.min(adapter_limits.max_non_sampler_bindings);
        let base = if adapter_limits.max_inter_stage_shader_variables < defaults.max_inter_stage_shader_variables
            || adapter_limits.max_color_attachments < defaults.max_color_attachments
            || adapter_limits.max_compute_workgroup_storage_size < defaults.max_compute_workgroup_storage_size
            || adapter_limits.max_uniform_buffer_binding_size < defaults.max_uniform_buffer_binding_size
        {
            rune_gpu::Limits::downlevel_defaults()
        } else {
            defaults
        };
        rune_gpu::Limits {
            max_immediate_size,
            max_non_sampler_bindings: views,
            max_buffer_size: adapter_limits.max_buffer_size,
            max_storage_buffer_binding_size: adapter_limits.max_storage_buffer_binding_size,
            ..base
                .using_resolution(adapter_limits.clone())
                .using_alignment(adapter_limits.clone())
                .or_worse_values_from(adapter_limits)
        }
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn required_device_limits(adapter_limits: &rune_gpu::Limits, max_immediate_size: u32) -> rune_gpu::Limits {
        let features = if max_immediate_size > 0 { rune_gpu::Features::IMMEDIATES } else { rune_gpu::Features::empty() };
        crate::gpu::limits::apply(Self::required_device_limits_baseline(adapter_limits, max_immediate_size), adapter_limits, features)
    }

    /// Chooses `wgpu::Limits` for a native adapter, applying any `set_gpu_limits` modifier.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn required_device_limits_for(adapter_limits: &rune_gpu::Limits, required_features: rune_gpu::Features) -> rune_gpu::Limits {
        let max_immediate_size = if required_features.contains(rune_gpu::Features::IMMEDIATES) { adapter_limits.max_immediate_size } else { 0 };
        crate::gpu::limits::apply(Self::required_device_limits_baseline(adapter_limits, max_immediate_size), adapter_limits, required_features)
    }

    /// Baseline `max_buffer_size` cap for browser WebGPU (256 MiB, the WebGPU core default):
    /// prevents mobile Safari / Android WebGPU `requestDevice` rejections on large adapter buffer
    /// caps while letting apps raise it via `App::gpu_limits` / `set_gpu_limits`.
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    const WEBGPU_BASELINE_MAX_BUFFER_SIZE: u64 = 256 * 1024 * 1024;

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn webgpu_required_limits(adapter_limits: &rune_gpu::Limits) -> rune_gpu::Limits {
        Self::webgpu_required_limits_for(adapter_limits, rune_gpu::Features::empty())
    }

    /// Chooses `wgpu::Limits` for a browser WebGPU adapter: adopts adapter resolution and
    /// alignment, clamps remaining limits with `or_worse_values_from(adapter_limits)` (matching
    /// native `required_device_limits_baseline`), caps baseline `max_buffer_size` to 256 MiB
    /// (keeping `max_storage_buffer_binding_size <= max_buffer_size`) so mobile Safari and
    /// Android WebGPU adapters never fail `requestDevice`, and applies any `set_gpu_limits`
    /// modifier.
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn webgpu_required_limits_for(adapter_limits: &rune_gpu::Limits, required_features: rune_gpu::Features) -> rune_gpu::Limits {
        let max_buffer_size = adapter_limits.max_buffer_size.min(Self::WEBGPU_BASELINE_MAX_BUFFER_SIZE);
        let max_storage_buffer_binding_size = adapter_limits.max_storage_buffer_binding_size.min(max_buffer_size);
        let base = rune_gpu::Limits {
            max_buffer_size,
            max_storage_buffer_binding_size,
            ..rune_gpu::Limits::default()
                .using_resolution(adapter_limits.clone())
                .using_alignment(adapter_limits.clone())
                .or_worse_values_from(adapter_limits)
        };
        crate::gpu::limits::apply(base, adapter_limits, required_features)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn webgl2_required_limits(adapter_limits: &rune_gpu::Limits) -> rune_gpu::Limits {
        Self::webgl2_required_limits_for(adapter_limits, rune_gpu::Features::empty())
    }

    /// Chooses `wgpu::Limits` for a browser WebGL2 adapter, applying any `set_gpu_limits` modifier.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn webgl2_required_limits_for(adapter_limits: &rune_gpu::Limits, required_features: rune_gpu::Features) -> rune_gpu::Limits {
        let base = rune_gpu::Limits {
            max_buffer_size: adapter_limits.max_buffer_size,
            max_storage_buffer_binding_size: adapter_limits.max_storage_buffer_binding_size,
            ..rune_gpu::Limits::downlevel_webgl2_defaults()
                .using_resolution(adapter_limits.clone())
                .using_alignment(adapter_limits.clone())
        };
        crate::gpu::limits::apply(base, adapter_limits, required_features)
    }

    /// Optional wgpu device features Rune asks for whenever the adapter advertises them.
    ///
    /// Intersected with `adapter.features()` via [`crate::gpu::experimental::resolve`] so downlevel
    /// adapters without optional formats (for example GLES without 16-bit normalized textures) still
    /// create devices cleanly.
    #[cfg(not(target_arch = "wasm32"))]
    fn default_optional_features(wanted: rune_gpu::Features) -> rune_gpu::Features {
        // Dual-source blending is for subpixel text (`FontSmoothing::WindfoilRgb`, `ClearType`).
        let features = rune_gpu::Features::TIMESTAMP_QUERY
            | rune_gpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS
            | rune_gpu::Features::DUAL_SOURCE_BLENDING
            | rune_gpu::Features::TEXTURE_COMPRESSION_BC
            | rune_gpu::Features::TEXTURE_COMPRESSION_ASTC
            | wanted;
        // 10-bit P010 video planes (`R16Unorm` / `Rg16Unorm`) for `NativeSurface::push_bytes` and
        // hardware decoders on wgpu devices.
        #[cfg(feature = "native-surface")]
        let features = features | rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM;
        // Linux Vulkan 1.1+ dmabuf imports for biplanar `NV12` / `P010` video surfaces.
        #[cfg(all(feature = "native-surface", target_os = "linux"))]
        let features = features | rune_gpu::Features::TEXTURE_FORMAT_NV12 | rune_gpu::Features::TEXTURE_FORMAT_P010;
        #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
        let features = features | rune_gpu::Features::PIPELINE_CACHE;
        features
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn device_on(adapter: &rune_gpu::Adapter, wanted: rune_gpu::Features) -> Result<(rune_gpu::Device, rune_gpu::Queue), String> {
        let optional_features = Self::default_optional_features(wanted)
            | crate::gpu::backend::free_features(adapter);
        let (required_features, experimental_features) = crate::gpu::experimental::resolve(adapter.features(), optional_features);
        let adapter_limits = adapter.limits();
        let required_limits = Self::required_device_limits_for(&adapter_limits, required_features);
        let made = rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor {
            label: Some("rune"),
            required_features,
            required_limits,
            experimental_features,
            // Forwarded from `App::gpu_memory_policy` / `set_gpu_memory_policy` for descriptor
            // compatibility; Rune's first-party DX12 and Vulkan backends currently ignore
            // `memory_hints` and use fixed 4 MiB heaps/slabs (see `GpuMemoryPolicy`).
            memory_hints: crate::gpu::memory::wgpu_hints(),
            trace: Default::default(),
        }))
        .map_err(|error| format!("no GPU device: {error}"));
        #[cfg(feature = "alloc-sites")]
        if let Ok((device, _)) = &made {
            super::policy::report_gpu_allocations(device.clone());
        }
        made
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn pick_first_adapter_quiet_with_requirement(
        instance: &rune_gpu::Instance, surface: Option<&rune_gpu::Surface<'_>>,
        policy_override: Option<crate::gpu::fallback::Policy>, translucent: bool,
        hardware_only: bool,
    ) -> Result<(rune_gpu::Adapter, crate::gpu::fallback::Policy, Option<String>), crate::render::surface_setup::SurfaceSetupFailure> {
        use crate::gpu::fallback::Policy;
        use crate::gpu::pick::PickError;
        use crate::render::surface_setup::SurfaceSetupFailure;
        let app_choice = Self::evaluate_app_selector_unlocked(instance);
        let (adapter, policy, compositor, rejection) = {
            let _serial = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "native-surface")] crate::native_surface::release_removed_device();
            let effective_hardware_only = hardware_only && policy_override != Some(Policy::Pinned);
            let pick = crate::gpu::pick::pick_quiet_with_requirement_and_choice(
                instance, surface, false, effective_hardware_only, app_choice,
            )
            .map_err(|err| match err {
                PickError::NoHardwareAdapter(msg) => SurfaceSetupFailure::NoHardwareAdapter(msg),
                PickError::Unavailable(message) | PickError::ProbeFailed(message) => {
                    SurfaceSetupError { kind: crate::gpu::fallback::Failure::DeviceCreate, message }.into()
                }
            })?;
            let rejection = pick.selector_rejection_message();
            let policy = policy_override.unwrap_or_else(|| pick.policy());
            let compositor = pick.compositor().map(str::to_owned);
            let adapter = match surface {
                Some(s) if translucent && !pick.from_env() => crate::render::translucency::prefer(instance, s, &pick),
                _ => pick.adapter,
            };
            if effective_hardware_only && policy == Policy::Automatic {
                let info = adapter.get_info();
                if crate::gpu::pick::is_auto_deferred_info(&info) {
                    let label = if info.name.is_empty() { format!("{:?}", info.device_type) } else { info.name };
                    return Err(SurfaceSetupFailure::NoHardwareAdapter(format!("only software GPU adapter available ({label})")));
                }
            }
            crate::marks::mark("gpu.adapter");
            if !crate::marks::noted("adapter") {
                crate::marks::note("adapter", Box::leak(adapter.get_info().name.into_boxed_str()));
            }
            (adapter, policy, compositor, rejection)
        };
        if let Some(msg) = rejection {
            crate::gpu::pick::report_selector_rejection(&msg);
        }
        Ok((adapter, policy, compositor))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn pick_first_adapter_quiet(
        instance: &rune_gpu::Instance, surface: Option<&rune_gpu::Surface<'_>>,
        policy_override: Option<crate::gpu::fallback::Policy>, translucent: bool,
    ) -> Result<(rune_gpu::Adapter, crate::gpu::fallback::Policy, Option<String>), SurfaceSetupError> {
        Self::pick_first_adapter_quiet_with_requirement(instance, surface, policy_override, translucent, false)
            .map_err(crate::render::surface_setup::SurfaceSetupFailure::into_error)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn pick_first_adapter_with_requirement(
        instance: &rune_gpu::Instance, surface: Option<&rune_gpu::Surface<'_>>,
        policy_override: Option<crate::gpu::fallback::Policy>, translucent: bool,
        hardware_only: bool,
    ) -> Result<(rune_gpu::Adapter, crate::gpu::fallback::Policy, Option<String>), crate::render::surface_setup::SurfaceSetupFailure> {
        Self::pick_first_adapter_quiet_with_requirement(instance, surface, policy_override, translucent, hardware_only)
            .inspect_err(|err| if let crate::render::surface_setup::SurfaceSetupFailure::Error(err) = err {
                crate::gpu::pick::report_failure(&err.message);
            })
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn pick_first_adapter(
        instance: &rune_gpu::Instance, surface: Option<&rune_gpu::Surface<'_>>,
        policy_override: Option<crate::gpu::fallback::Policy>, translucent: bool,
    ) -> Result<(rune_gpu::Adapter, crate::gpu::fallback::Policy, Option<String>), SurfaceSetupError> {
        Self::pick_first_adapter_with_requirement(instance, surface, policy_override, translucent, false)
            .map_err(crate::render::surface_setup::SurfaceSetupFailure::into_error)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn pick_software_adapter(
        instance: &rune_gpu::Instance,
        surface: Option<&rune_gpu::Surface<'_>>,
    ) -> Result<rune_gpu::Adapter, SurfaceSetupError> {
        let pick = {
            let _serial = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "native-surface")] crate::native_surface::release_removed_device();
            crate::gpu::pick::pick_software_quiet(instance, surface)
        };
        let pick = pick
            .inspect_err(|error| crate::gpu::pick::report_failure(error))
            .map_err(SurfaceSetupError::unsupported)?;
        Ok(pick.adapter)
    }

    /// Opens a device on `adapter` and, on Linux Wayland when `draws_surfaces` is true, verifies
    /// cross-GPU swapchain dmabuf import on a disposable connection before returning it so a
    /// rejected adapter cannot poison the window's main `wl_display` or retire `CpuPainter`.
    #[cfg(not(target_arch = "wasm32"))]
    fn device_for_display(
        adapter: &rune_gpu::Adapter,
        wanted: rune_gpu::Features,
        draws_surfaces: bool,
        compositor_pci: Option<&str>,
    ) -> Result<(rune_gpu::Device, rune_gpu::Queue), (crate::gpu::fallback::Failure, String)> {
        let (device, queue) = Self::device_on(adapter, wanted)
            .map_err(|error| (crate::gpu::fallback::Failure::DeviceCreate, error))?;
        #[cfg(target_os = "linux")]
        if draws_surfaces {
            let info = adapter.get_info();
            if let Err(error) = crate::gpu::pick::probe_wayland_cross_gpu_present(&info, &device, compositor_pci) {
                drop((queue, device));
                return Err((crate::gpu::fallback::Failure::SurfaceUnsupported, error));
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (draws_surfaces, compositor_pci);
        Ok((device, queue))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn create_device_serialized(adapter: &rune_gpu::Adapter, wanted: rune_gpu::Features) -> Result<(rune_gpu::Device, rune_gpu::Queue), String> {
        let _serial = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
        Self::device_on(adapter, wanted)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn enumerate_adapters_serialized(instance: &rune_gpu::Instance) -> Vec<rune_gpu::Adapter> {
        let _serial = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
        rune_core::task::block_on(instance.enumerate_adapters(Self::default_backends()))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::Gpu;

    #[test]
    fn default_optional_features_requests_media_formats_and_intersects_with_adapter() {
        let optional = Gpu::default_optional_features(rune_gpu::Features::empty());
        assert_eq!(
            optional.contains(rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM),
            cfg!(feature = "native-surface"),
        );
        assert_eq!(
            optional.contains(rune_gpu::Features::TEXTURE_FORMAT_NV12),
            cfg!(all(feature = "native-surface", target_os = "linux")),
        );
        assert_eq!(
            optional.contains(rune_gpu::Features::TEXTURE_FORMAT_P010),
            cfg!(all(feature = "native-surface", target_os = "linux")),
        );
        assert_eq!(
            optional.contains(rune_gpu::Features::PIPELINE_CACHE),
            cfg!(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows")),
        );

        // Explicit compositor features pass through alongside Rune's optional defaults.
        let with_wanted = Gpu::default_optional_features(rune_gpu::Features::POLYGON_MODE_LINE);
        assert!(with_wanted.contains(rune_gpu::Features::POLYGON_MODE_LINE));
        assert_eq!(
            with_wanted.contains(rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM),
            cfg!(feature = "native-surface"),
        );

        // Supported adapters retain 16-bit norm (and Linux NV12/P010) without experimental opt-in.
        let supported_adapter = rune_gpu::Features::TIMESTAMP_QUERY
            | rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM
            | rune_gpu::Features::TEXTURE_FORMAT_NV12
            | rune_gpu::Features::TEXTURE_FORMAT_P010;
        let (required_supported, exp_supported) = crate::gpu::experimental::resolve_with(
            supported_adapter,
            optional,
            rune_gpu::ExperimentalFeatures::disabled(),
        );
        assert!(!exp_supported.is_enabled());
        assert!(required_supported.contains(rune_gpu::Features::TIMESTAMP_QUERY));
        assert_eq!(
            required_supported.contains(rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM),
            cfg!(feature = "native-surface"),
        );
        assert_eq!(
            required_supported.contains(rune_gpu::Features::TEXTURE_FORMAT_NV12),
            cfg!(all(feature = "native-surface", target_os = "linux")),
        );
        assert_eq!(
            required_supported.contains(rune_gpu::Features::TEXTURE_FORMAT_P010),
            cfg!(all(feature = "native-surface", target_os = "linux")),
        );

        // Downlevel adapters (such as GLES without 16-bit normalized formats) drop unsupported
        // optional bits cleanly instead of failing `request_device`.
        let downlevel_adapter = rune_gpu::Features::TIMESTAMP_QUERY;
        let (required_downlevel, exp_downlevel) = crate::gpu::experimental::resolve_with(
            downlevel_adapter,
            optional,
            rune_gpu::ExperimentalFeatures::disabled(),
        );
        assert!(!exp_downlevel.is_enabled());
        assert!(required_downlevel.contains(rune_gpu::Features::TIMESTAMP_QUERY));
        assert!(!required_downlevel.contains(rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM));
        assert!(!required_downlevel.contains(rune_gpu::Features::TEXTURE_FORMAT_NV12));
        assert!(!required_downlevel.contains(rune_gpu::Features::TEXTURE_FORMAT_P010));
    }
}
