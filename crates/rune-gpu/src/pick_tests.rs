use super::{by_display, by_name, by_pci, dev_numbers, driver_name, pci_address, pci_ids, power_rank, shows};
use std::path::Path;

fn adapter(name: &str, backend: crate::Backend, pci: &str) -> crate::AdapterInfo {
    crate::AdapterInfo { name: name.into(), backend, device_pci_bus_id: pci.into(), ..crate::AdapterInfo::new(crate::DeviceType::Other, backend) }
}

/// glibc's `makedev`.
fn makedev(major: u64, minor: u64) -> u64 {
    ((major & 0xffff_f000) << 32) | ((major & 0x0fff) << 8) | ((minor & 0xffff_ff00) << 12) | (minor & 0xff)
}

#[test]
fn dev_t_bytes_split_into_major_and_minor() {
    assert_eq!(dev_numbers(&makedev(226, 128).to_ne_bytes()), Some((226, 128)));
    assert_eq!(dev_numbers(&makedev(226, 1).to_ne_bytes()), Some((226, 1)));
    assert_eq!(dev_numbers(&makedev(0x12345, 0x6789a).to_ne_bytes()), Some((0x12345, 0x6789a)));
    assert_eq!(dev_numbers(&((226u32 << 8) | 128).to_ne_bytes()), Some((226, 128)));
    assert_eq!(dev_numbers(&[1, 2, 3]), None);
}

#[test]
fn drm_device_links_give_their_pci_address() {
    assert_eq!(pci_address(Path::new("../../../0000:01:00.0")).as_deref(), Some("0000:01:00.0"));
    assert_eq!(pci_address(Path::new("../../../0000:C5:00.0")).as_deref(), Some("0000:c5:00.0"));
    assert_eq!(pci_address(Path::new("../../../simple-framebuffer.0")), None);
    assert_eq!(pci_address(Path::new("../../../fd4ab000.gpu")), None);
}

#[test]
fn drm_driver_links_give_their_kernel_driver_name() {
    assert_eq!(driver_name(Path::new("../../../../bus/pci/drivers/i915")).as_deref(), Some("i915"));
    assert_eq!(driver_name(Path::new("../../../../bus/pci/drivers/xe")).as_deref(), Some("xe"));
    assert_eq!(driver_name(Path::new("../../../../bus/pci/drivers/amdgpu")).as_deref(), Some("amdgpu"));
    assert_eq!(driver_name(Path::new("../../../../bus/platform/drivers/panthor")).as_deref(), Some("panthor"));
    assert_eq!(driver_name(Path::new("../../../../bus/platform/drivers/v3d")).as_deref(), Some("v3d"));
    assert_eq!(driver_name(Path::new("../../../../bus/virtio/drivers/virtio_gpu")).as_deref(), Some("virtio_gpu"));
    assert_eq!(driver_name(Path::new("")), None);
    assert_eq!(driver_name(Path::new("/")), None);
}

#[test]
fn compositor_device_from_links_handles_pci_soc_and_missing_targets() {
    use super::{CompositorDevice, compositor_device_from_links};

    // Standard PCI GPU (both links resolve).
    assert_eq!(
        compositor_device_from_links(
            Some(Path::new("../../../0000:01:00.0")),
            Some(Path::new("../../../../bus/pci/drivers/amdgpu")),
        ),
        Some(CompositorDevice {
            pci: Some("0000:01:00.0".to_owned()),
            driver: Some("amdgpu".to_owned()),
        })
    );

    // Non-PCI SoC (e.g. Raspberry Pi 5 X11 DRI3 renderD128 -> v3d): pci is None, driver is kept.
    assert_eq!(
        compositor_device_from_links(
            Some(Path::new("../../../1002000000.v3d")),
            Some(Path::new("../../../../bus/platform/drivers/v3d")),
        ),
        Some(CompositorDevice {
            pci: None,
            driver: Some("v3d".to_owned()),
        })
    );

    // PCI-only without a driver symlink still yields a device record.
    assert_eq!(
        compositor_device_from_links(Some(Path::new("../../../0000:00:02.0")), None),
        Some(CompositorDevice {
            pci: Some("0000:00:02.0".to_owned()),
            driver: None,
        })
    );

    // Neither link resolves -> None (triggers graceful fallback).
    assert_eq!(compositor_device_from_links(None, None), None);
    assert_eq!(
        compositor_device_from_links(Some(Path::new("../../../simple-framebuffer.0")), Some(Path::new("/"))),
        None
    );
}

#[test]
fn the_compositor_device_picks_the_adapter_on_it() {
    let adapters = [
        (adapter("AMD Radeon Graphics (RADV RAPHAEL_MENDOCINO)", crate::Backend::Vulkan, "0000:0f:00.0"), true),
        (adapter("NVIDIA GeForce RTX 5070", crate::Backend::Gl, "0000:01:00.0"), true),
        (adapter("NVIDIA GeForce RTX 5070", crate::Backend::Vulkan, "0000:01:00.0"), true),
        (adapter("llvmpipe", crate::Backend::Vulkan, ""), true),
    ];
    assert_eq!(by_pci("0000:01:00.0", &adapters), Some(2), "Vulkan before GL");
    assert_eq!(by_pci("0000:0F:00.0", &adapters), Some(0));
    assert_eq!(by_pci("0000:02:00.0", &adapters), None);
    assert_eq!(by_pci("", &adapters), None, "no address matches llvmpipe's empty one");
}

#[test]
fn an_adapter_that_cant_present_is_skipped() {
    let adapters = [
        (adapter("NVIDIA GeForce RTX 5070", crate::Backend::Vulkan, "0000:01:00.0"), false),
        (adapter("AMD Radeon Graphics", crate::Backend::Vulkan, "0000:0f:00.0"), true),
    ];
    assert_eq!(by_pci("0000:01:00.0", &adapters), None);
    assert_eq!(by_name("nvidia", &adapters), None);
    assert_eq!(by_name("RADEON", &adapters), Some(1));
}

/// Once the compositor names its GPU, only that GPU's buffers can be shown: an integrated GPU
/// or lavapipe (no PCI device) never takes an overlay on GNOME + NVIDIA (hex#979, #982).
#[test]
fn only_the_compositors_gpu_shows_once_it_named_one() {
    assert!(shows(Some("0000:01:00.0"), "0000:01:00.0"));
    assert!(!shows(Some("0000:01:00.0"), "0000:7c:00.0"));
    assert!(!shows(Some("0000:01:00.0"), ""));
    assert!(shows(None, "0000:7c:00.0"));
    assert!(shows(None, ""));
}

#[test]
fn low_power_order_puts_integrated_first_and_software_last() {
    use crate::DeviceType::*;
    let mut devices = [Cpu, DiscreteGpu, Other, IntegratedGpu, VirtualGpu];
    devices.sort_unstable_by_key(|d| power_rank(*d));
    assert_eq!(devices, [IntegratedGpu, DiscreteGpu, VirtualGpu, Other, Cpu]);
}

#[test]
fn a_pci_hardware_id_gives_its_vendor_and_device() {
    assert_eq!(pci_ids("PCI\\VEN_10DE&DEV_2C05&SUBSYS_205E1458&REV_A1"), Some((0x10de, 0x2c05)));
    assert_eq!(pci_ids("pci\\ven_1002&dev_13c0&subsys_d0001458&rev_c9"), Some((0x1002, 0x13c0)));
    assert_eq!(pci_ids("SWD\\RemoteDisplayEnum"), None, "a remote display");
    assert_eq!(pci_ids("PCI\\VEN_10DE"), None);
    assert_eq!(pci_ids(""), None);
}

fn gpu(name: &str, device_type: crate::DeviceType, vendor: u32, device: u32) -> crate::AdapterInfo {
    crate::AdapterInfo { name: name.into(), vendor, device, ..crate::AdapterInfo::new(device_type, crate::Backend::Dx12) }
}

/// A desktop or laptop whose primary monitor is on its discrete card draws there, not on the
/// integrated GPU (hex#1268); a laptop whose primary display is its panel on the integrated GPU
/// keeps it.
#[test]
fn the_gpu_driving_the_primary_display_is_picked() {
    use crate::DeviceType::*;
    let adapters = [
        (gpu("NVIDIA GeForce RTX 5070 Ti", DiscreteGpu, 0x10de, 0x2c05), true),
        (gpu("AMD Radeon(TM) Graphics", IntegratedGpu, 0x1002, 0x13c0), true),
        (gpu("Microsoft Basic Render Driver", Cpu, 0x1414, 0x8c), true),
    ];
    assert_eq!(by_display(&[(0x10de, 0x2c05)], &adapters), Some(0), "only the discrete card drives a display");
    assert_eq!(by_display(&[(0x10de, 0x2c05), (0x1002, 0x13c0)], &adapters), Some(0), "both do: the primary display's");
    assert_eq!(by_display(&[(0x1002, 0x13c0), (0x10de, 0x2c05)], &adapters), Some(1), "the laptop panel is primary");
    assert_eq!(by_display(&[(0x8086, 0x56a0), (0x10de, 0x2c05)], &adapters), Some(0), "the primary display's GPU has no adapter: the next display's");
    assert_eq!(by_display(&[(0x1002, 0x13c0)], &adapters), Some(1), "a laptop panel");
    assert_eq!(by_display(&[(0x1414, 0x8c)], &adapters), None, "never the software adapter");
    assert_eq!(by_display(&[(0x8086, 0x56a0)], &adapters), None, "no adapter drives it");
    let cant_present = [(adapters[0].0.clone(), false), adapters[1].clone()];
    assert_eq!(by_display(&[(0x10de, 0x2c05)], &cant_present), None);
}

#[test]
fn dxgi_hardware_classifier_excludes_flagged_software_and_headless_warp() {
    use super::{WARP_DEVICE_ID, WARP_VENDOR_ID, has_hardware_dxgi_in, is_hardware_dxgi_adapter};

    // Real discrete, integrated, and non-WARP virtual GPUs are hardware candidates.
    assert!(is_hardware_dxgi_adapter(0x10DE, 0x2C05, false));
    assert!(is_hardware_dxgi_adapter(0x1002, 0x13C0, false));
    assert!(is_hardware_dxgi_adapter(0x8086, 0x56A0, false));
    assert!(is_hardware_dxgi_adapter(0x1AB8, 0x4005, false));

    // Flagged WARP, headless non-software WARP (0x1414:0x008C), any software-flagged adapter, and
    // Intel Haswell (Gen7.5) iGPUs rejected by wgpu-hal DXGI enumeration are excluded.
    assert!(!is_hardware_dxgi_adapter(WARP_VENDOR_ID, WARP_DEVICE_ID, true));
    assert!(!is_hardware_dxgi_adapter(WARP_VENDOR_ID, WARP_DEVICE_ID, false));
    assert!(!is_hardware_dxgi_adapter(0x1234, 0x5678, true));
    for hsw in [0x0412, 0x0416, 0x0A16, 0x0D26] {
        assert!(!is_hardware_dxgi_adapter(crate::present_policy::INTEL_VENDOR_ID, hsw, false));
    }
    // Newer Intel GPUs (Skylake+, Iris Xe, Arc) and non-Intel GPUs sharing a Haswell device ID
    // remain hardware candidates.
    assert!(is_hardware_dxgi_adapter(crate::present_policy::INTEL_VENDOR_ID, 0x1912, false));
    assert!(is_hardware_dxgi_adapter(crate::present_policy::INTEL_VENDOR_ID, 0x9A49, false));
    assert!(is_hardware_dxgi_adapter(0x10DE, 0x0412, false));

    // Adapter list classification:
    assert!(!has_hardware_dxgi_in(&[]));
    assert!(!has_hardware_dxgi_in(&[(WARP_VENDOR_ID, WARP_DEVICE_ID, true)]));
    assert!(!has_hardware_dxgi_in(&[
        (WARP_VENDOR_ID, WARP_DEVICE_ID, false),
        (WARP_VENDOR_ID, WARP_DEVICE_ID, true),
    ]));
    // Haswell-only + WARP host reports no usable DX12 hardware adapter; dual-GPU Haswell Optimus
    // laptop with a discrete NVIDIA/AMD GPU reports hardware so DXGI selects the discrete GPU.
    assert!(!has_hardware_dxgi_in(&[
        (crate::present_policy::INTEL_VENDOR_ID, 0x0412, false),
        (WARP_VENDOR_ID, WARP_DEVICE_ID, true),
    ]));
    assert!(!has_hardware_dxgi_in(&[
        (crate::present_policy::INTEL_VENDOR_ID, 0x0416, false),
        (WARP_VENDOR_ID, WARP_DEVICE_ID, true),
    ]));
    assert!(has_hardware_dxgi_in(&[
        (crate::present_policy::INTEL_VENDOR_ID, 0x0416, false),
        (0x10DE, 0x2C05, false),
        (WARP_VENDOR_ID, WARP_DEVICE_ID, true),
    ]));
    assert!(has_hardware_dxgi_in(&[
        (0x10DE, 0x2C05, false),
        (WARP_VENDOR_ID, WARP_DEVICE_ID, true),
    ]));
    assert!(has_hardware_dxgi_in(&[
        (0x1AB8, 0x4005, false),
        (WARP_VENDOR_ID, WARP_DEVICE_ID, true),
    ]));
}

#[test]
fn adapter_name_pins_fallback_policy() {
    use crate::fallback::Policy;
    assert_eq!(super::policy_for_adapter_name(None), Policy::Automatic);
    assert_eq!(super::policy_for_adapter_name(Some("AMD Radeon(TM) Graphics")), Policy::Pinned);
    assert_eq!(super::policy_for_adapter_name(Some("Microsoft Basic Render Driver")), Policy::Pinned);
}

#[test]
fn skip_test_without_gpu_skips_only_missing_adapter_when_opted_in() {
    assert!(crate::is_missing_adapter_error("no GPU adapter: No suitable graphics adapter found"));
    assert!(!crate::is_missing_adapter_error(r#"no GPU adapter matches WGPU_ADAPTER_NAME="foo""#));
    assert!(!crate::is_missing_adapter_error("no GPU device: OutOfMemory"));
    assert!(!crate::is_missing_adapter_error("GPU rejected Rune's shader"));

    assert!(crate::skip_test_without_gpu_with(true, "no GPU adapter: No suitable graphics adapter found"));

    let panicked = std::panic::catch_unwind(|| {
        crate::skip_test_without_gpu_with(false, "no GPU adapter: No suitable graphics adapter found")
    });
    assert!(panicked.is_err(), "missing adapter must fail when RUNE_ALLOW_NO_GPU is unset");

    for error in [
        r#"no GPU adapter matches WGPU_ADAPTER_NAME="foo""#,
        "no GPU device: OutOfMemory",
        "GPU rejected Rune's shader",
    ] {
        let panicked = std::panic::catch_unwind(|| crate::skip_test_without_gpu_with(true, error));
        assert!(panicked.is_err(), "real GPU error must not be skipped even with opt-in: {error}");
    }
}

#[test]
fn pick_with_enumerates_at_most_once_across_compositor_miss_and_display_probe() {
    use super::{Reason, pick_with};
    use crate::DeviceType::*;

    let make_list = || {
        let mut dgpu = gpu("NVIDIA RTX", DiscreteGpu, 0x10de, 0x2c05);
        dgpu.backend = crate::Backend::Vulkan;
        dgpu.device_pci_bus_id = "0000:01:00.0".into();
        let mut igpu = gpu("AMD iGPU", IntegratedGpu, 0x1002, 0x13c0);
        igpu.backend = crate::Backend::Vulkan;
        igpu.device_pci_bus_id = "0000:0f:00.0".into();
        let cpu = gpu("llvmpipe", Cpu, 0, 0);
        (vec!["dgpu", "igpu", "cpu"], vec![(dgpu, true), (igpu, true), (cpu, true)])
    };

    // 1. Compositor PCI misses (`0000:99:00.0`) and `displays` hits `0x1002:0x13c0`:
    //    adapter enumeration must run ONCE (reusing cached infos), never twice.
    let mut enum_calls = 0usize;
    let (picked, reason, count) = pick_with(
        None,
        None,
        None,
        Some("0000:99:00.0"),
        || vec![(0x1002, 0x13c0)],
        true,
        false,
        || {
            enum_calls += 1;
            make_list()
        },
        |_| unreachable!("display matched"),
    )
    .unwrap();
    assert_eq!(enum_calls, 1, "compositor miss + display probe must enumerate once");
    assert_eq!((picked, reason, count), ("igpu", Reason::Display, Some(2)));

    // 2. Compositor PCI matches (`0000:01:00.0`): `displays` closure is never invoked.
    let mut enum_calls = 0usize;
    let mut display_calls = 0usize;
    let (picked, reason, count) = pick_with(
        None,
        None,
        None,
        Some("0000:01:00.0"),
        || {
            display_calls += 1;
            vec![(0x1002, 0x13c0)]
        },
        true,
        false,
        || {
            enum_calls += 1;
            make_list()
        },
        |_| unreachable!("compositor matched"),
    )
    .unwrap();
    assert_eq!((enum_calls, display_calls), (1, 0));
    assert_eq!((picked, reason, count), ("dgpu", Reason::Compositor, Some(2)));

    // 3. Explicit `WGPU_POWER_PREF` skips enumeration completely.
    let mut enum_calls = 0usize;
    let (picked, reason, count) = pick_with(
        None,
        Some(crate::PowerPreference::HighPerformance),
        None,
        Some("0000:01:00.0"),
        || unreachable!("env_power returns early"),
        false,
        false,
        || {
            enum_calls += 1;
            make_list()
        },
        |p| {
            assert_eq!(p, crate::PowerPreference::HighPerformance);
            Ok("perf")
        },
    )
    .unwrap();
    assert_eq!((enum_calls, picked, reason, count), (0, "perf", Reason::EnvPower, None));
}

#[test]
fn app_power_preference_sits_between_env_and_compositor_or_display() {
    use super::{Reason, explicit_power, pick_with};
    use crate::DeviceType::*;
    use crate::PowerPreference::{HighPerformance, LowPower, None as NoPref};

    assert_eq!(explicit_power(None, None), None);
    assert_eq!(explicit_power(None, Some(NoPref)), None);
    assert_eq!(
        explicit_power(None, Some(HighPerformance)),
        Some((HighPerformance, Reason::AppPower(HighPerformance))),
    );
    assert_eq!(
        explicit_power(None, Some(LowPower)),
        Some((LowPower, Reason::AppPower(LowPower))),
    );
    assert_eq!(
        explicit_power(Some(LowPower), Some(HighPerformance)),
        Some((LowPower, Reason::EnvPower)),
    );
    assert_eq!(
        explicit_power(Some(NoPref), Some(HighPerformance)),
        Some((NoPref, Reason::EnvPower)),
    );

    let make_list = || {
        let mut dgpu = gpu("NVIDIA RTX", DiscreteGpu, 0x10de, 0x2c05);
        dgpu.backend = crate::Backend::Vulkan;
        dgpu.device_pci_bus_id = "0000:01:00.0".into();
        let mut igpu = gpu("AMD iGPU", IntegratedGpu, 0x1002, 0x13c0);
        igpu.backend = crate::Backend::Vulkan;
        igpu.device_pci_bus_id = "0000:0f:00.0".into();
        (vec!["dgpu", "igpu"], vec![(dgpu, true), (igpu, true)])
    };

    // 1. `WGPU_ADAPTER_NAME` beats `WGPU_POWER_PREF` and app preference.
    let (picked, reason, count) = pick_with(
        Some("igpu"),
        Some(HighPerformance),
        Some(HighPerformance),
        Some("0000:01:00.0"),
        || vec![(0x10de, 0x2c05)],
        true,
        false,
        make_list,
        |_| unreachable!("WGPU_ADAPTER_NAME wins"),
    )
    .unwrap();
    assert_eq!((picked, reason, count), ("igpu", Reason::EnvName, Some(2)));

    // 2. `WGPU_POWER_PREF` beats app preference.
    let (picked, reason, count) = pick_with(
        None,
        Some(LowPower),
        Some(HighPerformance),
        Some("0000:01:00.0"),
        || unreachable!("env_power wins before display"),
        true,
        false,
        || unreachable!("env_power skips enumeration"),
        |p| {
            assert_eq!(p, LowPower);
            Ok("env-low")
        },
    )
    .unwrap();
    assert_eq!((picked, reason, count), ("env-low", Reason::EnvPower, None));

    // 3. App preference beats compositor, display, and default `LowPower`, skipping enumeration.
    for pref in [HighPerformance, LowPower] {
        let mut enum_calls = 0usize;
        let (picked, reason, count) = pick_with(
            None,
            None,
            Some(pref),
            Some("0000:0f:00.0"),
            || unreachable!("app_power wins before display"),
            true,
            false,
            || {
                enum_calls += 1;
                make_list()
            },
            |p| {
                assert_eq!(p, pref);
                Ok("app-pref")
            },
        )
        .unwrap();
        assert_eq!(
            (enum_calls, picked, reason, count),
            (0, "app-pref", Reason::AppPower(pref), None),
        );
    }

    // 4. `Some(PowerPreference::None)` behaves like no app preference and falls through to
    //    compositor / display / default `LowPower`.
    let (picked, reason, _) = pick_with(
        None,
        None,
        Some(NoPref),
        Some("0000:0f:00.0"),
        || vec![(0x10de, 0x2c05)],
        true,
        false,
        make_list,
        |_| unreachable!("compositor matched when app_power is None"),
    )
    .unwrap();
    assert_eq!((picked, reason), ("igpu", Reason::Compositor));

    // 5. Without env, app preference, compositor, or displays, default remains `LowPower`.
    let (picked, reason, count) = pick_with(
        None,
        None,
        None,
        None,
        Vec::new,
        false,
        false,
        || unreachable!("default LowPower skips enumeration"),
        |p| {
            assert_eq!(p, LowPower);
            Ok("default-low")
        },
    )
    .unwrap();
    assert_eq!((picked, reason, count), ("default-low", Reason::LowPower, None));
}

#[test]
fn app_power_reason_is_not_from_env_keeps_automatic_policy_and_describes_preference() {
    use super::Reason;
    use crate::fallback::Policy;
    use crate::PowerPreference::{HighPerformance, LowPower, None as NoPref};

    assert!(Reason::EnvName.is_from_env());
    assert_eq!(Reason::EnvName.policy(), Policy::Pinned);
    assert!(Reason::EnvPower.is_from_env());
    assert_eq!(Reason::EnvPower.policy(), Policy::Automatic);

    for pref in [HighPerformance, LowPower, NoPref] {
        let reason = Reason::AppPower(pref);
        assert!(!reason.is_from_env(), "AppPower must not count as from_env so translucency can move");
        assert_eq!(reason.policy(), Policy::Automatic, "AppPower must keep Automatic fallback policy");
    }
    assert_eq!(
        Reason::AppPower(HighPerformance).describe(),
        "app power preference (HighPerformance)",
    );
    assert_eq!(
        Reason::AppPower(LowPower).describe(),
        "app power preference (LowPower)",
    );
}

#[test]
fn log_failure_emits_gpu_no_adapter_diagnostic() {
    use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};
    use std::sync::{Arc, Mutex};

    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push(diag.clone());
        }
    });

    super::report_failure(r#"no GPU adapter matches WGPU_ADAPTER_NAME="Missing""#);

    let list = seen.lock().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].subsystem(), DiagnosticSubsystem::Gpu);
    assert_eq!(list[0].severity(), DiagnosticSeverity::Error);
    assert_eq!(list[0].code(), DiagnosticCode::GpuNoAdapter);
    assert_eq!(list[0].window(), None);
    assert!(list[0].message().contains("no GPU: no GPU adapter matches"));
}

#[test]
fn pick_and_pick_software_emit_gpu_no_adapter_on_ordinary_request_adapter_failure() {
    use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};
    use std::sync::{Arc, Mutex};

    let mut desc = crate::InstanceDescriptor::new_without_display_handle();
    desc.backends = crate::Backends::empty();
    let instance = crate::Instance::new(desc);

    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push(diag.clone());
        }
    });

    assert!(super::pick(&instance, None, false).is_err());
    assert!(super::pick_software(&instance, None).is_err());

    let list = seen.lock().unwrap();
    assert_eq!(list.len(), 2, "hardware and software pick failures must each emit GpuNoAdapter");
    for diag in list.iter() {
        assert_eq!(diag.subsystem(), DiagnosticSubsystem::Gpu);
        assert_eq!(diag.severity(), DiagnosticSeverity::Error);
        assert_eq!(diag.code(), DiagnosticCode::GpuNoAdapter);
        assert_eq!(diag.window(), None);
    }
    if rune_core::env::var("WGPU_ADAPTER_NAME").is_none() {
        assert!(list[0].message().contains("no GPU: no GPU adapter:"), "got {:?}", list[0].message());
        assert!(list[1].message().contains("no GPU: no software GPU adapter:"), "got {:?}", list[1].message());
    }
}

#[test]
fn pick_quiet_defers_diagnostic_and_pick_with_propagates_ordinary_request_errors() {
    use rune_core::diagnostic::tap_diagnostics;
    use std::sync::{Arc, Mutex};

    let mut desc = crate::InstanceDescriptor::new_without_display_handle();
    desc.backends = crate::Backends::empty();
    let instance = crate::Instance::new(desc);

    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push(diag.clone());
        }
    });

    assert!(super::pick_quiet(&instance, None, false).is_err());
    assert!(super::pick_software_quiet(&instance, None).is_err());
    assert!(
        super::pick_with::<&str, _, _, _>(
            Some("Missing"),
            None,
            None,
            None,
            Vec::new,
            false,
            false,
            || (Vec::new(), Vec::new()),
            |_| Err("unexpected".into()),
        )
        .is_err()
    );
    assert!(
        super::pick_with::<&str, _, _, _>(
            None,
            Some(crate::PowerPreference::HighPerformance),
            None,
            None,
            Vec::new,
            false,
            false,
            || (Vec::new(), Vec::new()),
            |_| Err("no GPU adapter: none".into()),
        )
        .is_err()
    );
    assert!(
        super::pick_with::<&str, _, _, _>(
            None,
            None,
            None,
            None,
            Vec::new,
            false,
            false,
            || (Vec::new(), Vec::new()),
            |_| Err("no GPU adapter: none".into()),
        )
        .is_err()
    );
    assert!(super::check_software_device_type(crate::DeviceType::DiscreteGpu).is_err());
    assert!(super::check_software_device_type(crate::DeviceType::Cpu).is_ok());

    assert!(seen.lock().unwrap().is_empty(), "quiet helpers must not invoke diagnostic hooks");
}

#[cfg(all(target_os = "windows", feature = "dx12-backend", not(feature = "test-gpu-noop")))]
#[test]
#[allow(unsafe_code)]
fn dxgi_pick_uses_instance_factory_snapshot_and_rejects_unknown_luid() {
    use rune_win32::Win32::Foundation::LUID;
    use crate::win_com::{DXGI_ERROR_NOT_FOUND, IDXGIAdapter};

    let mut desc = crate::InstanceDescriptor::new_without_display_handle();
    desc.backends = crate::Backends::DX12;
    let instance = crate::Instance::new(desc);
    let factory = instance
        .raw_factory()
        .expect("Windows DX12 instance exposes IDXGIFactory4");

    let bogus = LUID { LowPart: 0xFFFF_FFFE, HighPart: 0x7FFF_FFFF };
    // SAFETY: plain read-only LUID lookup on a live IDXGIFactory4.
    let err = unsafe { factory.EnumAdapterByLuid::<IDXGIAdapter>(bogus) }
        .expect_err("synthetic LUID must not exist in DXGI factory");
    assert_eq!(err, DXGI_ERROR_NOT_FOUND);
    assert!(
        crate::dx12::ensure_factory_has_adapter_luid(factory, bogus).is_err(),
        "ensure_factory_has_adapter_luid must refuse unknown LUIDs before CreateSwapChain"
    );

    let picked = super::pick(&instance, None, false).expect("DX12 pick succeeds on Windows");
    // SAFETY: verifies the picked adapter's LUID exists in the exact instance factory.
    unsafe { factory.EnumAdapterByLuid::<IDXGIAdapter>(picked.adapter.luid()) }
        .expect("picked adapter LUID must exist in the instance's own IDXGIFactory4");

    let sw = super::pick_software(&instance, None).expect("WARP software pick succeeds on Windows");
    // SAFETY: verifies the picked WARP adapter's LUID exists in the exact instance factory.
    unsafe { factory.EnumAdapterByLuid::<IDXGIAdapter>(sw.adapter.luid()) }
        .expect("software adapter LUID must exist in the instance's own IDXGIFactory4");
}

fn info(name: &str, backend: crate::Backend, device_type: crate::DeviceType) -> crate::AdapterInfo {
    crate::AdapterInfo { name: name.into(), ..crate::AdapterInfo::new(device_type, backend) }
}

#[test]
fn linux_adapter_ranking_prefers_hardware_vulkan_then_hardware_gl_then_software() {
    use crate::fallback::pick_best_adapter;
    use crate::Backend::{Gl, Vulkan};
    use crate::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, Other, VirtualGpu};
    use crate::PowerPreference::{HighPerformance, LowPower, None as NoPref};

    // 1. Hardware Vulkan strictly beats hardware GL even when GL reports IntegratedGpu/Other
    //    and appears first in enumeration.
    let mixed = [
        (info("Mesa Intel(R) HD Graphics 4000", Gl, IntegratedGpu), true),
        (info("NVIDIA GeForce RTX 5070", Vulkan, DiscreteGpu), true),
        (info("llvmpipe", Vulkan, Cpu), true),
        (info("llvmpipe", Gl, Cpu), true),
    ];
    assert_eq!(pick_best_adapter(LowPower, &mixed), Some(1), "hardware Vulkan beats hardware GL on LowPower");
    assert_eq!(pick_best_adapter(HighPerformance, &mixed), Some(1), "hardware Vulkan beats hardware GL on HighPerformance");
    assert_eq!(pick_best_adapter(NoPref, &mixed), Some(1), "hardware Vulkan beats hardware GL on None");

    // Virtual Vulkan (Venus) also strictly beats GL (virgl/Other).
    let vm_vulkan = [
        (info("virgl", Gl, Other), true),
        (info("Virtio-GPU Venus", Vulkan, VirtualGpu), true),
        (info("llvmpipe", Vulkan, Cpu), true),
    ];
    assert_eq!(pick_best_adapter(LowPower, &vm_vulkan), Some(1));

    // 2. Vulkan unavailable (only lavapipe CPU on Vulkan, or no Vulkan at all):
    //    hardware GL/GLES (Fermi GPU or VM virgl/SVGA3D) strictly beats software Vulkan & GL.
    let fermi_with_lavapipe = [
        (info("llvmpipe (LLVM 19.1.0, 256 bits)", Vulkan, Cpu), true),
        (info("llvmpipe (LLVM 19.1.0, 256 bits)", Gl, Cpu), true),
        (info("NVIDIA GeForce GT 520", Gl, Other), true),
    ];
    assert_eq!(pick_best_adapter(LowPower, &fermi_with_lavapipe), Some(2), "hardware GL beats lavapipe");
    assert_eq!(pick_best_adapter(HighPerformance, &fermi_with_lavapipe), Some(2));

    let vm_gl_only = [
        (info("llvmpipe", Vulkan, Cpu), true),
        (info("SVGA3D; build: RELEASE; LLVM;", Gl, Other), true),
    ];
    assert_eq!(pick_best_adapter(LowPower, &vm_gl_only), Some(1), "VM hardware GL beats lavapipe");

    // Unusable hardware Vulkan adapter falls back to usable hardware GL over software Vulkan.
    let unusable_vk = [
        (info("Broken Vulkan", Vulkan, DiscreteGpu), false),
        (info("llvmpipe", Vulkan, Cpu), true),
        (info("virgl", Gl, Other), true),
    ];
    assert_eq!(pick_best_adapter(LowPower, &unusable_vk), Some(2));

    // 3. Software-only host: software Vulkan (lavapipe) beats software GL (llvmpipe/softpipe/swrast).
    let sw_only = [
        (info("softpipe", Gl, Other), true),
        (info("Gallium 0.4 on swrast", Gl, Other), true),
        (info("llvmpipe", Gl, Cpu), true),
        (info("llvmpipe", Vulkan, Cpu), true),
    ];
    assert_eq!(pick_best_adapter(LowPower, &sw_only), Some(3), "software Vulkan beats software GL");

    // 4. GL-only software host (no Vulkan at all): picks software GL cleanly.
    let gl_sw_only = [(info("llvmpipe", Gl, Cpu), true)];
    assert_eq!(pick_best_adapter(LowPower, &gl_sw_only), Some(0));

    // 5. PowerPreference chooses integrated vs discrete within hardware Vulkan.
    let dual_vk = [
        (info("NVIDIA RTX", Vulkan, DiscreteGpu), true),
        (info("AMD iGPU", Vulkan, IntegratedGpu), true),
    ];
    assert_eq!(pick_best_adapter(LowPower, &dual_vk), Some(1));
    assert_eq!(pick_best_adapter(HighPerformance, &dual_vk), Some(0));
}

#[test]
fn by_name_prefers_vulkan_over_gl_for_matching_adapter() {
    let adapters = [
        (adapter("NVIDIA GeForce RTX 5070", crate::Backend::Gl, ""), true),
        (adapter("NVIDIA GeForce RTX 5070", crate::Backend::Vulkan, "0000:01:00.0"), true),
    ];
    assert_eq!(by_name("nvidia", &adapters), Some(1));
}

#[test]
fn hardware_only_pick_rejects_software_and_preserves_hardware_and_pinned_overrides() {
    use super::{PickError, Reason, WARP_DEVICE_ID, WARP_VENDOR_ID, is_software_info, pick_with_requirement};
    use crate::Backend::{Dx12, Gl, Vulkan};
    use crate::DeviceType::{Cpu, DiscreteGpu, Other, VirtualGpu};

    // Known software adapters classify as software; accelerated virtual GPUs stay hardware.
    let lavapipe = info("llvmpipe (LLVM 19.1.0, 256 bits)", Vulkan, Cpu);
    let misclassified_lava = crate::AdapterInfo { driver: "lavapipe".into(), ..info("Mesa CPU", Vulkan, Other) };
    let warp_id = crate::AdapterInfo { vendor: WARP_VENDOR_ID, device: WARP_DEVICE_ID, ..info("Basic", Dx12, Other) };
    let venus = info("Virtio-GPU Venus", Vulkan, VirtualGpu);
    let svga = info("SVGA3D; build: RELEASE; LLVM;", Gl, Other);
    let radeon = info("AMD Radeon RX 7900", Vulkan, DiscreteGpu);
    assert!(is_software_info(&lavapipe) && is_software_info(&misclassified_lava) && is_software_info(&warp_id));
    assert!(!is_software_info(&venus) && !is_software_info(&svga) && !is_software_info(&radeon));

    let sw_label = |a: &crate::AdapterInfo| is_software_info(a).then(|| a.name.clone());

    // hardware_only == true rejects software-only adapters with distinct NoHardwareAdapter.
    let err = pick_with_requirement(
        None, None, None, None, Vec::new, false, true, true,
        || (vec![lavapipe.clone()], vec![(lavapipe.clone(), true)]),
        |_| Ok(lavapipe.clone()),
        sw_label,
    ).unwrap_err();
    assert!(matches!(err, PickError::NoHardwareAdapter(_)), "got {err:?}");

    // Distinct from missing/unavailable driver errors.
    let err = pick_with_requirement::<crate::AdapterInfo, _, _, _, _>(
        None, None, None, None, Vec::new, false, true, true,
        || (Vec::new(), Vec::new()),
        |_| Err("no GPU adapter: none".into()),
        sw_label,
    ).unwrap_err();
    assert!(matches!(err, PickError::Unavailable(_)), "got {err:?}");

    // Hardware adapter still succeeds under hardware_only == true.
    let (picked, reason, _) = pick_with_requirement(
        None, None, None, None, Vec::new, false, true, true,
        || (vec![radeon.clone()], vec![(radeon.clone(), true)]),
        |_| Ok(radeon.clone()),
        sw_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), ("AMD Radeon RX 7900", Reason::LowPower));

    // Explicit WGPU_ADAPTER_NAME still permits software even when hardware_only == true.
    let (picked, reason, _) = pick_with_requirement(
        Some("llvmpipe"), None, None, None, Vec::new, false, true, true,
        || (vec![lavapipe.clone()], vec![(lavapipe.clone(), true)]),
        |_| Err("must not call request".into()),
        sw_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), (lavapipe.name.as_str(), Reason::EnvName));

    // hardware_only == false still permits software when requested.
    let (picked, reason, _) = pick_with_requirement(
        None, None, None, None, Vec::new, false, true, false,
        || (vec![lavapipe.clone()], vec![(lavapipe.clone(), true)]),
        |_| Ok(lavapipe.clone()),
        sw_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), (lavapipe.name.as_str(), Reason::LowPower));
}

#[test]
fn app_adapter_selector_priority_policy_and_automatic_fallback() {
    use std::sync::Arc;
    use super::{AppSelector, PickError, Reason, is_software_info, pick_with_selector_and_requirement as pick_sel};
    use crate::fallback::Policy;
    use crate::selector::AdapterSelector;
    use crate::Backend::Vulkan;
    use crate::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu};
    use crate::PowerPreference::{HighPerformance, LowPower};

    let igpu = crate::AdapterInfo {
        device_pci_bus_id: "0000:00:02.0".into(), vendor: 0x8086, device: 0x9a49,
        ..info("Intel Iris Xe", Vulkan, IntegratedGpu)
    };
    let dgpu = crate::AdapterInfo {
        device_pci_bus_id: "0000:01:00.0".into(), vendor: 0x10de, device: 0x2c05,
        ..info("NVIDIA GeForce RTX 5070", Vulkan, DiscreteGpu)
    };
    let sw = info("llvmpipe", Vulkan, Cpu);
    let sw_label = |a: &crate::AdapterInfo| is_software_info(a).then(|| a.name.clone());
    let mk_enum = |u0: bool, u1: bool| {
        let (a0, a1, a2) = (igpu.clone(), dgpu.clone(), sw.clone());
        move || (vec![a0.clone(), a1.clone(), a2.clone()], vec![(a0.clone(), u0), (a1.clone(), u1), (a2.clone(), true)])
    };
    let pick_dgpu: AdapterSelector = Arc::new(|a| a.iter().position(|i| i.device_type == DiscreteGpu));
    let pick_none: AdapterSelector = Arc::new(|_| None);
    let pick_oob: AdapterSelector = Arc::new(|_| Some(99));
    let pick_sw: AdapterSelector = Arc::new(|a| a.iter().position(|i| i.device_type == Cpu));

    // 1. WGPU_ADAPTER_NAME overrides app selector and pins Policy::Pinned.
    let (picked, reason, _) = pick_sel(
        Some("Intel"), None, AppSelector::Callback(&pick_dgpu), Some(HighPerformance), Some(HighPerformance),
        None, Vec::new, true, true, false, mk_enum(true, true), |_| Err("no request".into()), sw_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason, reason.policy()), ("Intel Iris Xe", Reason::EnvName, Policy::Pinned));

    // 2. App selector overrides WGPU_POWER_PREF, app power preference, display, and LowPower,
    //    with Reason::AppAdapter, Policy::Automatic, and !is_from_env.
    let (picked, reason, _) = pick_sel(
        None, None, AppSelector::Callback(&pick_dgpu), Some(LowPower), Some(LowPower),
        None, || vec![(0x8086, 0x9a49)], true, true, true, mk_enum(true, true), |_| Err("selector wins".into()), sw_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason, reason.policy()), ("NVIDIA GeForce RTX 5070", Reason::AppAdapter, Policy::Automatic));
    assert!(!reason.is_from_env());

    // 3. Returning None falls back cleanly to power preference / automatic selection.
    let (picked, reason, _) = pick_sel(
        None, None, AppSelector::Callback(&pick_none), None, Some(HighPerformance),
        None, Vec::new, true, true, false, mk_enum(true, true),
        |pref| { assert_eq!(pref, HighPerformance); Ok(dgpu.clone()) }, sw_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), ("NVIDIA GeForce RTX 5070", Reason::AppPower(HighPerformance)));

    // 4. Out-of-bounds index (e.g. unplugged GPU) falls back automatically without failing.
    let (picked, reason, _) = pick_sel(
        None, None, AppSelector::Callback(&pick_oob), None, None,
        None, || vec![(0x8086, 0x9a49)], true, true, false, mk_enum(true, true), |_| Err("display wins".into()), sw_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), ("Intel Iris Xe", Reason::Display));

    // 5. Surface-incompatible index (usable == false) falls back automatically.
    let (picked, reason, _) = pick_sel(
        None, None, AppSelector::Callback(&pick_dgpu), None, None,
        None, || vec![(0x8086, 0x9a49)], true, true, false, mk_enum(true, false), |_| Err("display wins".into()), sw_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), ("Intel Iris Xe", Reason::Display));

    // 6. Compositor-incompatible index (wrong Wayland PCI device) falls back to compositor GPU.
    let (picked, reason, _) = pick_sel(
        None, None, AppSelector::Callback(&pick_dgpu), None, None,
        Some("0000:00:02.0"), Vec::new, true, true, false, mk_enum(true, true), |_| Err("compositor wins".into()), sw_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), ("Intel Iris Xe", Reason::Compositor));

    // 7. Under hardware_only, a software selector pick falls back to compatible hardware when
    //    available, returns NoHardwareAdapter when only software exists, and succeeds when !hardware_only.
    let (picked, reason, _) = pick_sel(
        None, None, AppSelector::Callback(&pick_sw), None, None,
        None, || vec![(0x8086, 0x9a49)], true, true, true, mk_enum(true, true), |_| Err("display wins".into()), sw_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), ("Intel Iris Xe", Reason::Display));
    let err = pick_sel(
        None, None, AppSelector::Preselected(Some(0)), None, None,
        None, Vec::new, false, true, true, || (vec![sw.clone()], vec![(sw.clone(), true)]), |_| Ok(sw.clone()), sw_label,
    ).unwrap_err();
    assert!(matches!(err, PickError::NoHardwareAdapter(_)), "got {err:?}");
    let (picked, reason, _) = pick_sel(
        None, None, AppSelector::Callback(&pick_sw), None, None,
        None, Vec::new, false, false, false, mk_enum(true, true), |_| Err("no request".into()), sw_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), ("llvmpipe", Reason::AppAdapter));

    // Invalid (OOB) or software selector fallback with explicit or default power preference must
    // return NoHardwareAdapter without calling request() when only software adapters exist.
    for power in [Some(HighPerformance), Some(LowPower), None] {
        for sel in [AppSelector::Preselected(Some(99)), AppSelector::Preselected(Some(0)), AppSelector::Callback(&pick_oob), AppSelector::Callback(&pick_sw)] {
            let err = pick_sel(
                None, None, sel, power, None, None, Vec::new, false, true, true,
                || (vec![sw.clone()], vec![(sw.clone(), true)]),
                |_| panic!("request() must not run for software-only fallback under hardware_only"),
                sw_label,
            ).unwrap_err();
            assert!(matches!(err, PickError::NoHardwareAdapter(_)), "power={power:?} got {err:?}");
        }
    }
}

#[test]
fn hybrid_kepler_nvk_prefers_healthy_igpu_and_honors_pin_and_forced_gpu() {
    use super::{PickError, Reason, is_auto_deferred_info, pick_with_requirement};
    use crate::Backend::Vulkan;
    use crate::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu};
    use crate::PowerPreference::{HighPerformance, None as NoPref};
    use crate::fallback::pick_best_adapter;

    let kepler = crate::AdapterInfo {
        vendor: 0x10DE, device: 0x0FC6, device_pci_bus_id: "0000:01:00.0".into(), driver: "Vulkan".into(),
        ..info("NVIDIA GeForce GTX 650 (NVK GK107)", Vulkan, DiscreteGpu)
    };
    let intel = crate::AdapterInfo {
        vendor: 0x8086, device: 0x9A49, device_pci_bus_id: "0000:00:02.0".into(), driver: "Vulkan".into(),
        ..info("Intel Iris Xe", Vulkan, IntegratedGpu)
    };
    let sw = info("llvmpipe", Vulkan, Cpu);
    let defer_label = |a: &crate::AdapterInfo| is_auto_deferred_info(a).then(|| a.name.clone());

    // Ranking puts healthy Intel ahead of Kepler NVK even when Kepler is first or HighPerformance;
    // when paired only with software, Kepler NVK still ranks ahead of llvmpipe.
    let hybrid = [(kepler.clone(), true), (intel.clone(), true)];
    assert_eq!(pick_best_adapter(HighPerformance, &hybrid), Some(1));
    assert_eq!(pick_best_adapter(NoPref, &hybrid), Some(1));
    assert_eq!(pick_best_adapter(NoPref, &[(sw.clone(), true), (kepler.clone(), true)]), Some(1));

    let mk_hybrid = || (vec![kepler.clone(), intel.clone()], vec![(kepler.clone(), true), (intel.clone(), true)]);
    // Compositor on Kepler, HighPerformance, or primary display on Kepler all select Intel under hardware_only.
    let (picked, reason, _) = pick_with_requirement(
        None, None, None, Some("0000:01:00.0"), Vec::new, true, true, true, mk_hybrid, |_| Ok(kepler.clone()), defer_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), ("Intel Iris Xe", Reason::LowPower));
    let (picked, reason, _) = pick_with_requirement(
        None, Some(HighPerformance), None, None, Vec::new, false, true, true, mk_hybrid, |_| Ok(kepler.clone()), defer_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), ("Intel Iris Xe", Reason::EnvPower));
    let (picked, reason, _) = pick_with_requirement(
        None, None, None, None, || vec![(0x10DE, 0x0FC6), (0x8086, 0x9A49)], true, true, true, mk_hybrid, |_| Err("display".into()), defer_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), ("Intel Iris Xe", Reason::Display));

    // Only Kepler NVK + software -> NoHardwareAdapter under hardware_only; allowed when !hardware_only or pinned.
    let mk_kepler_only = || (vec![kepler.clone(), sw.clone()], vec![(kepler.clone(), true), (sw.clone(), true)]);
    let err = pick_with_requirement(None, None, None, None, Vec::new, false, true, true, mk_kepler_only, |_| Ok(kepler.clone()), defer_label).unwrap_err();
    assert!(matches!(err, PickError::NoHardwareAdapter(_)), "got {err:?}");
    let (picked, reason, _) = pick_with_requirement(None, None, None, None, Vec::new, false, true, false, mk_kepler_only, |_| Ok(kepler.clone()), defer_label).unwrap();
    assert_eq!((picked.name.as_str(), reason), (kepler.name.as_str(), Reason::LowPower));
    let (picked, reason, _) = pick_with_requirement(Some("GTX 650"), None, None, None, Vec::new, false, true, true, mk_hybrid, |_| Err("pinned".into()), defer_label).unwrap();
    assert_eq!((picked.name.as_str(), reason), (kepler.name.as_str(), Reason::EnvName));

    // WGPU_POWER_PREF=none with a DeviceType::Other software adapter (e.g. misclassified lavapipe)
    // listed first still selects healthy Intel hardware under hardware_only.
    let other_sw = crate::AdapterInfo { driver: "lavapipe".into(), ..info("Mesa CPU", Vulkan, crate::DeviceType::Other) };
    let mk_sw_intel = || (vec![other_sw.clone(), intel.clone()], vec![(other_sw.clone(), true), (intel.clone(), true)]);
    assert_eq!(pick_best_adapter(NoPref, &[(other_sw.clone(), true), (intel.clone(), true)]), Some(1));
    assert_eq!(pick_best_adapter(NoPref, &[(other_sw.clone(), true), (kepler.clone(), true)]), Some(1));
    let (picked, reason, _) = pick_with_requirement(
        None, Some(NoPref), None, None, Vec::new, false, true, true, mk_sw_intel, |_| Ok(other_sw.clone()), defer_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), ("Intel Iris Xe", Reason::EnvPower));
}

#[test]
fn pick_error_from_request_separates_probe_failure_from_not_found() {
    use super::PickError;
    let probe = crate::RequestAdapterError::ProbeFailed { backend: crate::Backend::Vulkan, message: "oom".into() };
    assert!(matches!(PickError::from_request(probe), PickError::ProbeFailed(ref m) if m.contains("oom")));
    let nf = crate::RequestAdapterError::NotFound {
        active_backends: crate::Backends::empty(), requested_backends: crate::Backends::VULKAN,
        supported_backends: crate::Backends::VULKAN, no_fallback_backends: crate::Backends::empty(),
        no_adapter_backends: crate::Backends::VULKAN, incompatible_surface_backends: crate::Backends::empty(),
    };
    assert!(matches!(PickError::from_request(nf), PickError::Unavailable(_)));
    assert!(matches!(PickError::from_request(crate::RequestAdapterError::EnvNotSet), PickError::Unavailable(_)));
}
