//! Backend-switch fallback tests for `Gpu::try_setup_on_with_fallback` and `Gpu::try_picked_with_fallback`.

use std::cell::Cell;

use crate::gpu::fallback::{Failure, Policy};

use super::{InstanceFallback, SurfaceSetupError};
use crate::render::Gpu;

fn empty_instance() -> wgpu::Instance {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::empty();
    wgpu::Instance::new(desc)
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
        wgpu::Features::empty(),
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
        wgpu::Features::empty(),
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
        wgpu::Features::empty(),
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
        wgpu::Features::empty(),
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
        wgpu::Features::empty(),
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
    let first = wgpu::AdapterInfo {
        name: "Discrete GPU".into(),
        ..wgpu::AdapterInfo::new(wgpu::DeviceType::DiscreteGpu, wgpu::Backend::Dx12)
    };
    let chosen = wgpu::AdapterInfo {
        name: "Microsoft Basic Render Driver".into(),
        ..wgpu::AdapterInfo::new(wgpu::DeviceType::Cpu, wgpu::Backend::Dx12)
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

#[test]
fn vendored_vulkan_wayland_surface_returns_instance_error_without_panic() {
    // Regression guard for #4523: a failing vkCreateWaylandSurfaceKHR must return
    // Err(InstanceError::with_source(...)) so window/overlay callers run their failed-open
    // paths instead of aborting the process via .expect("WaylandSurface failed").
    let instance_rs =
        include_str!("../../../../vendor/wgpu-hal/src/vulkan/instance.rs").replace("\r\n", "\n");
    let fn_start = instance_rs
        .find("fn create_surface_from_wayland(")
        .expect("create_surface_from_wayland present in vendored vulkan/instance.rs");
    let next_fn_start = instance_rs[fn_start..]
        .find("fn create_surface_android(")
        .expect("create_surface_android follows create_surface_from_wayland");
    let fn_body = &instance_rs[fn_start..fn_start + next_fn_start];
    assert!(
        !fn_body.contains(".expect(") && !fn_body.contains(".unwrap("),
        "create_surface_from_wayland must not panic on Vulkan surface creation errors:\n{fn_body}"
    );
    assert!(
        fn_body.contains("w_loader.create_wayland_surface(&info, None)")
            && fn_body.contains(".map_err(")
            && fn_body.contains("crate::InstanceError::with_source(")
            && fn_body.contains("vkCreateWaylandSurfaceKHR failed")
            && fn_body.contains("})?"),
        "create_surface_from_wayland must map vk::Result into InstanceError::with_source:\n{fn_body}"
    );

    let patch = include_str!("../../../../vendor/wgpu-hal.patch").replace("\r\n", "\n");
    assert!(
        patch.contains(
            "-            unsafe { w_loader.create_wayland_surface(&info, None) }.expect(\"WaylandSurface failed\")"
        ),
        "vendor/wgpu-hal.patch must remove the panicking .expect in create_surface_from_wayland"
    );
    assert!(
        patch.contains(
            "+            unsafe { w_loader.create_wayland_surface(&info, None) }.map_err(|e| {"
        ) && patch.contains("+                    String::from(\"vkCreateWaylandSurfaceKHR failed\"),"),
        "vendor/wgpu-hal.patch must map vkCreateWaylandSurfaceKHR failure to InstanceError::with_source"
    );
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

#[cfg(target_os = "windows")]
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
