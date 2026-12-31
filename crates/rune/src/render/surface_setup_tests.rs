//! Backend-switch fallback tests for `Gpu::try_setup_on_with_fallback` and `Gpu::try_picked_with_fallback`.

use std::cell::Cell;

use crate::gpu::fallback::{Failure, Policy};

use super::{InstanceFallback, SurfaceSetupError};
use crate::render::Gpu;

fn empty_instance() -> rune_gpu::Instance {
    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = rune_gpu::Backends::empty();
    rune_gpu::Instance::new(desc)
}

/// Switching backends (as Apple native Metal does when a driver lacks `MTLSharedEvent`) clears
/// `tried` so the same physical GPU adapter can be selected on the wgpu backend, calls the
/// fallback once, and recreates the surface on the new instance.
#[test]
fn switch_backend_recovers_same_adapter_after_device_create_failure() {
    if !Gpu::test_adapter_available() {
        return;
    }
    let switches = Cell::new(0usize);
    let mut surfaces = 0usize;
    let mut first_adapter_name = String::new();
    let res = Gpu::try_setup_on_with_fallback(
        Gpu::instance(),
        (),
        Some(Policy::Automatic),
        rune_gpu::Features::empty(),
        false,
        |_| {
            surfaces += 1;
            Ok(())
        },
        |kind, _allow_widen, reason| {
            assert_eq!(kind, Failure::DeviceCreate);
            assert!(reason.contains("MTLSharedEvent"), "got reason={reason}");
            switches.set(switches.get() + 1);
            Some(InstanceFallback::SwitchBackend(Gpu::instance()))
        },
        |_| None,
        |gpu, _| {
            let name = gpu.adapter.get_info().name;
            if switches.get() == 0 {
                if first_adapter_name.is_empty() {
                    first_adapter_name = name;
                }
                Err(SurfaceSetupError {
                    kind: Failure::DeviceCreate,
                    message: "no GPU device: Metal device does not support MTLSharedEvent".into(),
                })
            } else {
                Ok(name)
            }
        },
    );
    let (_gpu, (), recovered_name) = res.expect("SwitchBackend must recover on the same GPU");
    assert_eq!(switches.get(), 1, "backend switch runs once");
    assert!(surfaces >= 2, "surface is recreated for the switched backend");
    assert_eq!(recovered_name, first_adapter_name, "same physical GPU must not be excluded by tried");
}

/// `SwitchBackend` recovers even under `Policy::Pinned` (e.g. `WGPU_ADAPTER_NAME` or
/// `GpuLossPolicy::Terminal` before any device loss), while transient failures (`OutOfMemory`,
/// `DeviceLost`) never switch backends.
#[test]
fn switch_backend_recovers_when_pinned_and_never_switches_on_transient_errors() {
    if !Gpu::test_adapter_available() {
        return;
    }
    let switches = Cell::new(0usize);
    let mut surfaces = 0usize;
    let ok = Gpu::try_setup_on_with_fallback(
        Gpu::instance(),
        (),
        Some(Policy::Pinned),
        rune_gpu::Features::empty(),
        false,
        |_| {
            surfaces += 1;
            Ok(())
        },
        |kind, allow_widen, _| {
            assert!(!allow_widen, "Pinned policy must disallow Linux driver widening");
            if matches!(kind, Failure::DeviceCreate) {
                switches.set(switches.get() + 1);
                Some(InstanceFallback::SwitchBackend(Gpu::instance()))
            } else {
                None
            }
        },
        |_| None,
        |_, _| {
            if switches.get() == 0 {
                Err(SurfaceSetupError {
                    kind: Failure::DeviceCreate,
                    message: "Metal device does not support MTLSharedEvent".into(),
                })
            } else {
                Ok(42u32)
            }
        },
    );
    let (_gpu, (), value) = ok.expect("SwitchBackend must recover under Policy::Pinned");
    assert_eq!(value, 42);
    assert_eq!(switches.get(), 1);
    assert_eq!(surfaces, 1);

    for transient in [Failure::OutOfMemory, Failure::DeviceLost] {
        assert!(
            Gpu::next_instance_fallback(true, false, transient, "transient").is_none(),
            "transient failure {transient:?} must not trigger backend switch",
        );
    }
}

#[test]
fn apple_never_requests_retired_wgpu_backend_switch() {
    for kind in [
        Failure::DeviceCreate,
        Failure::SurfaceUnsupported,
        Failure::SurfaceRefused,
        Failure::ShaderRejected,
        Failure::OutOfMemory,
        Failure::DeviceLost,
    ] {
        assert!(!Gpu::allows_native_metal_backend_switch(true, true, kind), "{kind:?}");
        assert!(!Gpu::allows_native_metal_backend_switch(false, false, kind), "{kind:?}");
    }
    assert!(Gpu::allows_native_metal_backend_switch(false, true, Failure::DeviceCreate));
    assert!(!Gpu::allows_native_metal_backend_switch(false, true, Failure::OutOfMemory));
    #[cfg(target_vendor = "apple")]
    for kind in [
        Failure::DeviceCreate,
        Failure::SurfaceUnsupported,
        Failure::SurfaceRefused,
        Failure::ShaderRejected,
        Failure::OutOfMemory,
        Failure::DeviceLost,
        Failure::RepeatedDeviceLost,
        Failure::SurfaceCreate,
    ] {
        assert!(Gpu::next_instance_fallback(true, false, kind, "unsupported").is_none(), "{kind:?}");
    }
}

#[test]
fn apple_latches_metal_unavailable_only_after_all_adapters_fail_device_create() {
    assert!(Gpu::should_latch_metal_unavailable(
        true,
        true,
        Policy::Automatic,
        true,
        true,
        Failure::DeviceCreate,
    ));
    // Non-Apple or non-native-Metal instances never latch Metal unavailable.
    assert!(!Gpu::should_latch_metal_unavailable(false, true, Policy::Automatic, true, true, Failure::DeviceCreate));
    assert!(!Gpu::should_latch_metal_unavailable(true, false, Policy::Automatic, true, true, Failure::DeviceCreate));
    // Pinned adapter (WGPU_ADAPTER_NAME) or terminal GPU policy must never latch globally.
    assert!(!Gpu::should_latch_metal_unavailable(true, true, Policy::Pinned, true, true, Failure::DeviceCreate));
    // Adapter-selection failures, skipped surface-unsupported adapters, or early stops must not latch.
    assert!(!Gpu::should_latch_metal_unavailable(true, true, Policy::Automatic, false, true, Failure::DeviceCreate));
    // Partial failure where at least one adapter succeeded request_device must not latch.
    assert!(!Gpu::should_latch_metal_unavailable(true, true, Policy::Automatic, true, false, Failure::DeviceCreate));
    // Surface/shader/transient failure kinds must not latch Metal unavailable globally.
    for kind in [
        Failure::SurfaceUnsupported,
        Failure::SurfaceRefused,
        Failure::ShaderRejected,
        Failure::OutOfMemory,
        Failure::DeviceLost,
        Failure::RepeatedDeviceLost,
        Failure::SurfaceCreate,
    ] {
        assert!(
            !Gpu::should_latch_metal_unavailable(true, true, Policy::Automatic, true, true, kind),
            "{kind:?} must not latch Metal unavailable",
        );
    }
}

#[test]
fn apple_distinct_candidates_check_fails_closed_on_duplicate_adapters() {
    let cand = |index, name: &str, device| crate::gpu::fallback::Candidate {
        index,
        name: name.into(),
        backend: rune_gpu::Backend::Metal,
        device_type: rune_gpu::DeviceType::DiscreteGpu,
        vendor: 0x1002,
        device,
        pci: String::new(),
        surface_supported: true,
        translucent: false,
    };
    let first = cand(0, "AMD FirePro D700", 0x6798);
    let duplicate = cand(1, "AMD FirePro D700", 0x6798);
    let distinct = cand(1, "Intel Iris Pro", 0x0d26);

    assert!(!Gpu::all_distinct_candidates_tried(&[], &[]));
    assert!(Gpu::all_distinct_candidates_tried(std::slice::from_ref(&first), std::slice::from_ref(&first)));
    assert!(Gpu::all_distinct_candidates_tried(&[first.clone(), distinct.clone()], &[first.clone(), distinct.clone()]));
    assert!(!Gpu::all_distinct_candidates_tried(&[first.clone(), distinct], std::slice::from_ref(&first)));
    // Identical-model GPUs sharing `same_adapter` identity must fail closed.
    assert!(!Gpu::all_distinct_candidates_tried(&[first.clone(), duplicate.clone()], std::slice::from_ref(&first)));
    assert!(!Gpu::all_distinct_candidates_tried(&[first.clone(), duplicate.clone()], &[first, duplicate]));
}

/// When the initial instance exposes no adapters (e.g. empty Metal device list), `SwitchBackend`
/// recovers even under `Policy::Pinned`.
#[test]
fn switch_backend_recovers_from_missing_adapter_even_when_pinned() {
    if !Gpu::test_adapter_available() {
        return;
    }
    let mut switches = 0usize;
    let mut surfaces = 0usize;
    let res = Gpu::try_setup_on_with_fallback(
        empty_instance(),
        (),
        Some(Policy::Pinned),
        rune_gpu::Features::empty(),
        false,
        |_| {
            surfaces += 1;
            Ok(())
        },
        |kind, allow_widen, _| {
            assert_eq!(kind, Failure::DeviceCreate);
            assert!(!allow_widen);
            switches += 1;
            Some(InstanceFallback::SwitchBackend(Gpu::instance()))
        },
        |_| None,
        |_, _| Ok(9u32),
    );
    let (_gpu, (), value) = res.expect("SwitchBackend must recover from empty initial instance");
    assert_eq!(value, 9);
    assert_eq!(switches, 1);
    assert_eq!(surfaces, 1);
}

/// `Gpu::try_picked_with_fallback` (used by `prewarm_gpu`, `Gpu::try_for_display`, and
/// `Gpu::try_new`) switches cleanly to the fallback instance once when the initial instance
/// fails, and preserves the error when backend switching is disabled.
#[test]
fn try_picked_switches_backend_once_when_initial_instance_fails() {
    if !Gpu::test_adapter_available() {
        return;
    }
    let mut switches = 0usize;
    let gpu = Gpu::try_picked_with_fallback(
        empty_instance(),
        None,
        rune_gpu::Features::empty(),
        false,
        true,
        true,
        |reason| {
            assert!(reason.contains("no GPU adapter"), "got reason={reason}");
            switches += 1;
            Gpu::instance()
        },
    )
    .expect("try_picked_with_fallback must recover on fallback instance");
    assert_eq!(switches, 1);
    drop(gpu);

    let mut disabled_switches = 0usize;
    let err = Gpu::try_picked_with_fallback(
        empty_instance(),
        None,
        rune_gpu::Features::empty(),
        false,
        true,
        false,
        |_| {
            disabled_switches += 1;
            Gpu::instance()
        },
    )
    .err()
    .expect("disabled switch must return the initial error");
    assert!(err.contains("no GPU adapter"), "got err={err}");
    assert_eq!(disabled_switches, 0);
}

#[test]
fn device_and_surface_setup_fallbacks_emit_structured_diagnostics() {
    use std::sync::{Arc, Mutex};

    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = crate::tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push(diag.clone());
        }
    });

    // Site 6 & 7: device.rs fallback flush helper (runs after dropping GPU_INIT).
    super::super::device::emit_device_fallbacks(vec![
        (
            crate::DiagnosticCode::GpuDirectVulkanFallback,
            "direct Vulkan driver made no device (vkCreateDevice failed); retrying with all installed Vulkan drivers".into(),
        ),
        (
            crate::DiagnosticCode::GpuAdapterFallback,
            "Primary (Vulkan) made no device (OOM); falling back to llvmpipe (Vulkan, Cpu)".into(),
        ),
    ]);

    // Site 8: surface_setup::widen_to_unlimited_instance.
    drop(Gpu::widen_to_unlimited_instance("surface unsupported"));

    // Site 9: surface_setup::report_surface_adapter_fallback.
    let first = rune_gpu::AdapterInfo {
        name: "Discrete GPU".into(),
        ..rune_gpu::AdapterInfo::new(rune_gpu::DeviceType::DiscreteGpu, rune_gpu::Backend::Dx12)
    };
    let chosen = rune_gpu::AdapterInfo {
        name: "Microsoft Basic Render Driver".into(),
        ..rune_gpu::AdapterInfo::new(rune_gpu::DeviceType::Cpu, rune_gpu::Backend::Dx12)
    };
    super::report_surface_adapter_fallback(&first, "this surface", "configure refused", &chosen);

    let list = seen.lock().unwrap();
    assert_eq!(list.len(), 4);
    assert_eq!(list[0].code(), crate::DiagnosticCode::GpuDirectVulkanFallback);
    assert!(list[0].message().contains("vkCreateDevice failed"));
    assert_eq!(list[1].code(), crate::DiagnosticCode::GpuAdapterFallback);
    assert!(list[1].message().contains("llvmpipe"));
    assert_eq!(list[2].code(), crate::DiagnosticCode::GpuDirectVulkanFallback);
    assert!(list[2].message().contains("surface unsupported"));
    assert_eq!(list[3].code(), crate::DiagnosticCode::GpuAdapterFallback);
    assert!(list[3].message().contains("Microsoft Basic Render Driver"));
    for d in list.iter() {
        assert_eq!(d.subsystem(), crate::DiagnosticSubsystem::Gpu);
        assert_eq!(d.severity(), crate::DiagnosticSeverity::Degraded);
        assert_eq!(d.window(), None);
    }
}

#[test]
fn should_refresh_stale_instance_retries_once_when_unpinned_and_not_oom() {
    use super::should_refresh_stale_instance;

    for kind in [
        Failure::DeviceCreate,
        Failure::DeviceLost,
        Failure::SurfaceCreate,
        Failure::SurfaceUnsupported,
        Failure::SurfaceRefused,
        Failure::ShaderRejected,
    ] {
        assert!(
            should_refresh_stale_instance(false, false, kind, false),
            "stale unpinned instance should refresh once for {kind:?}"
        );
    }
    assert!(!should_refresh_stale_instance(false, false, Failure::OutOfMemory, false));
    assert!(!should_refresh_stale_instance(true, false, Failure::DeviceCreate, false));
    assert!(!should_refresh_stale_instance(false, true, Failure::DeviceCreate, false));
    assert!(!should_refresh_stale_instance(false, false, Failure::DeviceCreate, true));
}


fn gpu_init_unlocked_for_current_thread() -> bool {
    for _ in 0..200 {
        match super::super::device::GPU_INIT.try_lock() {
            Ok(guard) => {
                drop(guard);
                return true;
            }
            Err(std::sync::TryLockError::Poisoned(err)) => {
                drop(err.into_inner());
                return true;
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
    false
}

#[test]
fn failed_adapter_picks_invoke_diagnostic_hook_outside_gpu_init_lock() {
    use std::sync::{Arc, Mutex};

    let run_case = |label: &str, f: fn() -> bool| {
        let tid = std::thread::current().id();
        let observed = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&observed);
        let _guard = crate::tap_diagnostics(move |diag| {
            if std::thread::current().id() == tid {
                let unlocked = gpu_init_unlocked_for_current_thread();
                sink.lock().unwrap().push((diag.code(), diag.severity(), unlocked));
            }
        });
        assert!(f(), "{label}: empty-backend pick must fail");
        let list = observed.lock().unwrap();
        assert_eq!(list.len(), 1, "{label}: expected one GpuNoAdapter diagnostic");
        assert_eq!(list[0].0, crate::DiagnosticCode::GpuNoAdapter, "{label}: code");
        assert_eq!(list[0].1, crate::DiagnosticSeverity::Error, "{label}: severity");
        assert!(list[0].2, "{label}: diagnostic hook ran while GPU_INIT was still locked");
    };

    run_case("Gpu::try_new", || Gpu::try_new(empty_instance(), None).is_err());
    run_case("Gpu::pick_first_adapter", || {
        Gpu::pick_first_adapter(&empty_instance(), None, None, false).is_err()
    });
    run_case("Gpu::pick_software_adapter", || {
        Gpu::pick_software_adapter(&empty_instance(), None).is_err()
    });
}

#[cfg(all(target_os = "windows", feature = "dx12-backend"))]
#[test]
fn windows_dx12_instances_do_not_require_gpu_init_lock() {
    // Holding `GPU_INIT` on the current thread proves neither `Gpu::wgpu_instance` nor
    // `Gpu::wgpu_dx12_hwnd_instance` acquires `GPU_INIT` on Windows, so a re-entrant `log`
    // subscriber or diagnostic hook invoked during DX12 init cannot deadlock on `GPU_INIT`.
    let _serial = super::super::device::GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
    let main = Gpu::wgpu_instance();
    let hwnd = Gpu::wgpu_dx12_hwnd_instance();
    assert!(crate::gpu::dx12_compiler::instance_has_dx12(&main));
    assert!(crate::gpu::dx12_compiler::instance_has_dx12(&hwnd));
}

#[test]
fn initial_surface_setup_fallback_state_matrix() {
    use super::fallback::{GlProbe, create_initial_surface_with_fallback};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum FakeInst {
        DirectVulkan,
        UnlimitedVulkan,
        Gl,
    }

    struct TrackedSurface {
        tag: &'static str,
        dropped: Option<std::rc::Rc<Cell<usize>>>,
    }

    impl Drop for TrackedSurface {
        fn drop(&mut self) {
            if let Some(d) = &self.dropped {
                d.set(d.get() + 1);
            }
        }
    }

    // 1. Healthy primary fast path: 1 make_surface call, 0 widening, 0 GL probes.
    let mut calls = 0usize;
    let mut widen_calls = 0usize;
    let mut gl_probes = 0usize;
    let (inst, surf) = create_initial_surface_with_fallback(
        FakeInst::DirectVulkan,
        true,
        Policy::Automatic,
        false,
        &mut |_| {
            calls += 1;
            Ok(TrackedSurface { tag: "vk", dropped: None })
        },
        |_| true,
        |_| {
            widen_calls += 1;
            FakeInst::UnlimitedVulkan
        },
        |_| true,
        || {
            gl_probes += 1;
            GlProbe { instance: FakeInst::Gl, state: (), has_any: true, has_hardware: true }
        },
        |_, _| true,
    )
    .expect("healthy primary must succeed immediately");
    assert_eq!((inst, surf.tag, calls, widen_calls, gl_probes), (FakeInst::DirectVulkan, "vk", 1, 0, 0));

    // 2. Empty Vulkan + allow_software_gl == true: software-only GL rescues surface creation.
    let mut calls = 0usize;
    let mut hw_checks = 0usize;
    let (inst, surf) = create_initial_surface_with_fallback(
        FakeInst::UnlimitedVulkan,
        true,
        Policy::Automatic,
        true,
        &mut |i| {
            calls += 1;
            match i {
                FakeInst::Gl => Ok(TrackedSurface { tag: "gl-sw", dropped: None }),
                _ => Err("vulkan surface unsupported".into()),
            }
        },
        |_| false,
        |_| unreachable!("not direct-driver"),
        |i| matches!(i, FakeInst::UnlimitedVulkan),
        || GlProbe { instance: FakeInst::Gl, state: (), has_any: true, has_hardware: false },
        |_, _| {
            hw_checks += 1;
            false
        },
    )
    .expect("allow_software_gl must allow software GL rescue");
    assert_eq!((inst, surf.tag, calls, hw_checks), (FakeInst::Gl, "gl-sw", 2, 0));

    // 3a. Empty Vulkan + allow_software_gl == false: hardware GL with supported surface succeeds.
    let (inst, surf) = create_initial_surface_with_fallback(
        FakeInst::UnlimitedVulkan,
        true,
        Policy::Automatic,
        false,
        &mut |i| match i {
            FakeInst::Gl => Ok(TrackedSurface { tag: "gl-hw", dropped: None }),
            _ => Err("no vulkan".into()),
        },
        |_| false,
        |_| unreachable!(),
        |_| true,
        || GlProbe { instance: FakeInst::Gl, state: true, has_any: true, has_hardware: true },
        |&supported, _| supported,
    )
    .expect("hardware GL with surface support must succeed when !allow_software_gl");
    assert_eq!((inst, surf.tag), (FakeInst::Gl, "gl-hw"));

    // 3b. Empty Vulkan + allow_software_gl == false: software-only GL rejects cleanly without creating GL surface.
    let mut calls = 0usize;
    let err = create_initial_surface_with_fallback(
        FakeInst::UnlimitedVulkan,
        true,
        Policy::Automatic,
        false,
        &mut |_| {
            calls += 1;
            Err::<TrackedSurface, _>("no vulkan".into())
        },
        |_| false,
        |_| unreachable!(),
        |_| true,
        || GlProbe { instance: FakeInst::Gl, state: (), has_any: true, has_hardware: false },
        |_, _| unreachable!("must not check surface support when no hardware GL adapter exists"),
    )
    .err()
    .expect("software-only GL must be rejected when !allow_software_gl");
    assert_eq!((calls, err.kind, err.message.as_str()), (1, Failure::SurfaceCreate, "no vulkan"));

    // 3c. Empty Vulkan + allow_software_gl == false: hardware GL adapter cannot present -> drops GL surface and preserves first_err.
    let dropped = std::rc::Rc::new(Cell::new(0usize));
    let drop_ref = std::rc::Rc::clone(&dropped);
    let err = create_initial_surface_with_fallback(
        FakeInst::UnlimitedVulkan,
        true,
        Policy::Automatic,
        false,
        &mut |i| match i {
            FakeInst::Gl => Ok(TrackedSurface { tag: "gl-unsupported", dropped: Some(std::rc::Rc::clone(&drop_ref)) }),
            _ => Err("vulkan create failed".into()),
        },
        |_| false,
        |_| unreachable!(),
        |_| true,
        || GlProbe { instance: FakeInst::Gl, state: false, has_any: true, has_hardware: true },
        |&supported, _| supported,
    )
    .err()
    .expect("unsupported hardware GL surface must reject cleanly");
    assert_eq!((dropped.get(), err.kind, err.message.as_str()), (1, Failure::SurfaceCreate, "vulkan create failed"));

    // 4a. Direct-driver Vulkan widening under Automatic recovers without probing GL.
    let mut widen_calls = 0usize;
    let mut gl_probes = 0usize;
    let (inst, surf) = create_initial_surface_with_fallback(
        FakeInst::DirectVulkan,
        true,
        Policy::Automatic,
        false,
        &mut |i| match i {
            FakeInst::UnlimitedVulkan => Ok(TrackedSurface { tag: "vk-wide", dropped: None }),
            _ => Err("direct driver failed".into()),
        },
        |i| matches!(i, FakeInst::DirectVulkan),
        |reason| {
            assert_eq!(reason, "direct driver failed");
            widen_calls += 1;
            FakeInst::UnlimitedVulkan
        },
        |_| true,
        || {
            gl_probes += 1;
            GlProbe { instance: FakeInst::Gl, state: (), has_any: true, has_hardware: true }
        },
        |_, _| true,
    )
    .expect("direct-driver widening must recover on unlimited Vulkan");
    assert_eq!((inst, surf.tag, widen_calls, gl_probes), (FakeInst::UnlimitedVulkan, "vk-wide", 1, 0));

    // 4b. Direct-driver Vulkan widening fails, then falls through to Step B lazy GL.
    let mut widen_calls = 0usize;
    let (inst, surf) = create_initial_surface_with_fallback(
        FakeInst::DirectVulkan,
        true,
        Policy::Automatic,
        true,
        &mut |i| match i {
            FakeInst::Gl => Ok(TrackedSurface { tag: "gl-after-widen", dropped: None }),
            _ => Err("vulkan failed".into()),
        },
        |i| matches!(i, FakeInst::DirectVulkan),
        |_| {
            widen_calls += 1;
            FakeInst::UnlimitedVulkan
        },
        |i| matches!(i, FakeInst::UnlimitedVulkan),
        || GlProbe { instance: FakeInst::Gl, state: (), has_any: true, has_hardware: false },
        |_, _| false,
    )
    .expect("failed widening must fall through to lazy GL");
    assert_eq!((inst, surf.tag, widen_calls), (FakeInst::Gl, "gl-after-widen", 1));

    // 4c. Policy::Pinned skips direct-driver widening, and !allow_fallback skips both widening and lazy GL.
    let mut widen_calls = 0usize;
    let mut gl_probes = 0usize;
    let err = create_initial_surface_with_fallback::<_, _, ()>(
        FakeInst::DirectVulkan,
        true,
        Policy::Pinned,
        false,
        &mut |_| Err::<TrackedSurface, _>("pinned direct failed".into()),
        |i| matches!(i, FakeInst::DirectVulkan),
        |_| {
            widen_calls += 1;
            FakeInst::UnlimitedVulkan
        },
        |_| false,
        || {
            gl_probes += 1;
            GlProbe { instance: FakeInst::Gl, state: (), has_any: true, has_hardware: true }
        },
        |_, _| true,
    )
    .err()
    .expect("Policy::Pinned must skip widening and return first_err when GL is disabled");
    assert_eq!(
        (widen_calls, gl_probes, err.kind, err.message.as_str()),
        (0, 0, Failure::SurfaceCreate, "pinned direct failed")
    );

    let mut widen_calls = 0usize;
    let mut gl_probes = 0usize;
    let err = create_initial_surface_with_fallback::<_, _, ()>(
        FakeInst::DirectVulkan,
        false,
        Policy::Automatic,
        true,
        &mut |_| Err::<TrackedSurface, _>("terminal direct failed".into()),
        |i| matches!(i, FakeInst::DirectVulkan),
        |_| {
            widen_calls += 1;
            FakeInst::UnlimitedVulkan
        },
        |_| true,
        || {
            gl_probes += 1;
            GlProbe { instance: FakeInst::Gl, state: (), has_any: true, has_hardware: true }
        },
        |_, _| true,
    )
    .err()
    .expect("!allow_fallback must skip both widening and lazy GL fallback");
    assert_eq!(
        (widen_calls, gl_probes, err.kind, err.message.as_str()),
        (0, 0, Failure::SurfaceCreate, "terminal direct failed")
    );
}

#[test]
fn apple_unavailable_backend_error_covers_feature_and_selection_matrix() {
    assert_eq!(super::apple_unavailable_backend_error_for(false, false, false, false), None);
    assert_eq!(super::apple_unavailable_backend_error_for(false, false, true, false), None);

    let no_backend = super::apple_unavailable_backend_error_for(true, false, false, false)
        .expect("Apple without metal-backend must return an error");
    assert_eq!(no_backend.kind, Failure::DeviceCreate);
    assert_eq!(no_backend.message, super::APPLE_NO_BACKEND_ERROR);
    assert!(no_backend.message.contains("metal-backend"), "got {}", no_backend.message);
    assert!(!no_backend.message.contains("wgpu-metal-fallback"), "got {}", no_backend.message);

    assert_eq!(super::apple_unavailable_backend_error_for(true, true, false, true), None);
    let wgpu_missing = super::apple_unavailable_backend_error_for(true, true, false, false)
        .expect("Apple with metal-backend and GpuBackend::Wgpu must return an error");
    assert_eq!(wgpu_missing.kind, Failure::DeviceCreate);
    assert_eq!(wgpu_missing.message, super::APPLE_WGPU_UNAVAILABLE_ERROR);
    assert!(wgpu_missing.message.contains("GpuBackend::Wgpu"), "got {}", wgpu_missing.message);
    assert!(wgpu_missing.message.contains("no longer ships"), "got {}", wgpu_missing.message);
    assert!(!wgpu_missing.message.contains("wgpu-metal-fallback"), "got {}", wgpu_missing.message);

    // The deprecated no-op `wgpu-metal-fallback` alias must not change backend availability.
    assert_eq!(super::apple_unavailable_backend_error_for(true, false, true, false), Some(no_backend.clone()));
    assert_eq!(super::apple_unavailable_backend_error_for(true, false, true, true), Some(no_backend.clone()));
    assert_eq!(super::apple_unavailable_backend_error_for(true, true, true, false), Some(wgpu_missing));
    assert_eq!(super::apple_unavailable_backend_error_for(true, true, true, true), None);

    #[cfg(all(target_vendor = "apple", not(feature = "metal-backend")))]
    assert_eq!(super::apple_unavailable_backend_error(), Some(no_backend));
    #[cfg(not(target_vendor = "apple"))]
    assert_eq!(super::apple_unavailable_backend_error(), None);
}

#[test]
fn windows_unavailable_backend_error_covers_feature_and_overlay_matrix() {
    assert_eq!(super::windows_unavailable_backend_error_for(false, false, false), None);
    assert_eq!(super::windows_unavailable_backend_error_for(true, true, false), None);
    assert_eq!(super::windows_unavailable_backend_error_for(true, true, true), None);

    let cpu_only = super::windows_unavailable_backend_error_for(true, false, true)
        .expect("Windows without dx12-backend must return an error");
    assert_eq!(cpu_only.kind, Failure::DeviceCreate);
    assert!(cpu_only.message.contains("dx12-backend"), "got {}", cpu_only.message);
    assert!(!cpu_only.message.contains("cpu-boot"), "got {}", cpu_only.message);

    let neither = super::windows_unavailable_backend_error_for(true, false, false)
        .expect("Windows without dx12-backend or cpu-boot must return an error");
    assert_eq!(neither.kind, Failure::DeviceCreate);
    assert!(neither.message.contains("dx12-backend"), "got {}", neither.message);
    assert!(neither.message.contains("cpu-boot"), "got {}", neither.message);

    let overlay_cpu = super::windows_overlay_unavailable_backend_error_for(true, false, true, false)
        .expect("non-compositor overlay without dx12-backend must return an error");
    assert!(overlay_cpu.message.contains("dx12-backend"), "got {}", overlay_cpu.message);
    assert!(overlay_cpu.message.contains(".renderer(RendererKind::Cpu)"), "got {}", overlay_cpu.message);

    let overlay_comp = super::windows_overlay_unavailable_backend_error_for(true, false, true, true)
        .expect("compositor overlay without dx12-backend must return an error");
    assert_eq!(overlay_comp, cpu_only);

    let overlay_no_cpu = super::windows_overlay_unavailable_backend_error_for(true, false, false, false)
        .expect("overlay without dx12-backend or cpu-boot must return an error");
    assert_eq!(overlay_no_cpu, neither);

    assert_eq!(super::windows_overlay_unavailable_backend_error_for(true, true, true, false), None);

    #[cfg(all(target_os = "windows", not(feature = "dx12-backend")))]
    assert_eq!(
        super::windows_unavailable_backend_error(),
        Some(if cfg!(feature = "cpu-boot") { cpu_only } else { neither }),
    );
    #[cfg(any(not(target_os = "windows"), feature = "dx12-backend"))]
    assert_eq!(super::windows_unavailable_backend_error(), None);
}

#[cfg(not(target_os = "macos"))]
#[test]
fn warm_make_owned_records_apple_unavailable_backend_error_without_panicking() {
    use std::sync::Arc;
    use crate::render::{
        loss_latch::{GpuFailureKind, GpuLossLatch},
        warm_machine::BuildOutcome,
    };

    let _prewarm = crate::render::lock_prewarm_for_test();
    crate::render::reopen_prewarm();

    let expected = super::apple_unavailable_backend_error_for(true, false, false, false)
        .expect("unavailable Apple backend error");
    let latch = GpuLossLatch::new();
    let outcome = crate::render::prewarm::make_owned_with_backend_error(
        rune_gpu::Features::empty(),
        Some(Arc::clone(&latch)),
        false,
        || super::apple_unavailable_backend_error_for(true, false, false, false),
    );
    assert!(
        matches!(outcome, BuildOutcome::Failed),
        "make_owned must return BuildOutcome::Failed when no Apple GPU backend is enabled"
    );
    assert!(latch.is_failed());
    assert_eq!(latch.kind(), Some(GpuFailureKind::InitFailed));
    assert_eq!(latch.reason().as_deref(), Some(expected.message.as_str()));

    let unowned = crate::render::prewarm::make_owned_with_backend_error(
        rune_gpu::Features::empty(),
        None,
        false,
        || super::apple_unavailable_backend_error_for(true, false, false, false),
    );
    assert!(
        matches!(unowned, BuildOutcome::Failed),
        "make_owned without an owner latch must fail cleanly without panicking"
    );

    let expected_wgpu = super::apple_unavailable_backend_error_for(true, true, true, false)
        .expect("unavailable GpuBackend::Wgpu error");
    let wgpu_latch = GpuLossLatch::new();
    let wgpu_outcome = crate::render::prewarm::make_owned_with_backend_error(
        rune_gpu::Features::empty(),
        Some(Arc::clone(&wgpu_latch)),
        false,
        || super::apple_unavailable_backend_error_for(true, true, true, false),
    );
    assert!(
        matches!(wgpu_outcome, BuildOutcome::Failed),
        "make_owned must fail cleanly when GpuBackend::Wgpu is selected on Apple"
    );
    assert_eq!(wgpu_latch.kind(), Some(GpuFailureKind::InitFailed));
    assert_eq!(wgpu_latch.reason().as_deref(), Some(expected_wgpu.message.as_str()));
}
