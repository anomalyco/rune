use std::path::PathBuf;

use super::{compositor_instance, compositor_instance_for_device, compositor_instance_with};
use crate::pick::CompositorDevice;
use crate::{AdapterInfo, Backend, Backends, DeviceType, InstanceDescriptor, InstanceFlags};

fn adapter_info(ty: DeviceType, pci: &str) -> AdapterInfo {
    let mut info = AdapterInfo::new(ty, Backend::Vulkan);
    info.device_pci_bus_id = pci.to_owned();
    info
}

fn amd_device() -> CompositorDevice {
    CompositorDevice {
        pci: Some("0000:C5:00.0".to_owned()),
        driver: Some("amdgpu".to_owned()),
    }
}

#[test]
fn compositor_instance_with_picks_matching_pci_adapter_case_insensitively() {
    let lib = PathBuf::from("/usr/lib/libvulkan_radeon.so");
    let mut built_with = Vec::new();
    let got = compositor_instance_with(
        Backends::VULKAN,
        InstanceFlags::empty(),
        false,
        false,
        true,
        || Some(amd_device()),
        |driver| {
            assert_eq!(driver, "amdgpu");
            Some(vec![lib.clone()])
        },
        |paths| {
            built_with = paths.to_vec();
            "direct-instance"
        },
        |_| true,
        |_| {
            vec![
                ("other-amd", adapter_info(DeviceType::DiscreteGpu, "0000:03:00.0")),
                ("igpu", adapter_info(DeviceType::IntegratedGpu, "0000:c5:00.0")),
            ]
        },
    );
    assert_eq!(built_with, vec![lib]);
    assert_eq!(got, Some(("direct-instance", "igpu", Some("0000:c5:00.0".to_owned()), 2)));
}

#[test]
fn compositor_instance_with_picks_non_cpu_adapter_on_non_pci_soc() {
    for pci in [None, Some(String::new())] {
        let got = compositor_instance_with(
            Backends::VULKAN,
            InstanceFlags::empty(),
            false,
            false,
            true,
            || Some(CompositorDevice { pci, driver: Some("panthor".to_owned()) }),
            |_| Some(vec![PathBuf::from("/usr/lib/libvulkan_panfrost.so")]),
            |_| "soc-instance",
            |_| true,
            |_| {
                vec![
                    ("cpu", adapter_info(DeviceType::Cpu, "")),
                    ("mali", adapter_info(DeviceType::IntegratedGpu, "")),
                ]
            },
        );
        assert_eq!(got, Some(("soc-instance", "mali", None, 2)));
    }
}

#[test]
fn compositor_instance_with_bails_before_probing_on_any_precondition_failure() {
    let cases = [
        (Backends::empty(), InstanceFlags::empty(), false, false, true),
        (Backends::VULKAN, InstanceFlags::DEBUG, false, false, true),
        (Backends::VULKAN, InstanceFlags::VALIDATION, false, false, true),
        (Backends::VULKAN, InstanceFlags::GPU_BASED_VALIDATION, false, false, true),
        (Backends::VULKAN, InstanceFlags::empty(), true, false, true),
        (Backends::VULKAN, InstanceFlags::empty(), false, true, true),
        (Backends::VULKAN, InstanceFlags::empty(), false, false, false),
    ];
    for (backends, flags, env_override, app_pref, hook) in cases {
        let got: Option<((), (), Option<String>, usize)> = compositor_instance_with(
            backends,
            flags,
            env_override,
            app_pref,
            hook,
            || panic!("probe_device must not run when preconditions fail"),
            |_| panic!("discover_libraries must not run when preconditions fail"),
            |_| panic!("build_direct must not run when preconditions fail"),
            |_| panic!("is_direct must not run when preconditions fail"),
            |_| panic!("enumerate must not run when preconditions fail"),
        );
        assert_eq!(got, None);
    }
}

#[test]
fn compositor_instance_with_bails_before_building_on_missing_or_unknown_driver_or_manifest() {
    let lib = vec![PathBuf::from("/usr/lib/libvulkan_radeon.so")];
    let cases: [(Option<CompositorDevice>, Option<Vec<PathBuf>>); 5] = [
        (None, Some(lib.clone())),
        (Some(CompositorDevice { pci: Some("0000:00:02.0".into()), driver: None }), Some(lib.clone())),
        (Some(CompositorDevice { pci: None, driver: Some("simpledrm".into()) }), Some(lib)),
        (Some(amd_device()), None),
        (Some(amd_device()), Some(Vec::new())),
    ];
    for (device, discovered) in cases {
        let got: Option<((), (), Option<String>, usize)> = compositor_instance_with(
            Backends::VULKAN,
            InstanceFlags::empty(),
            false,
            false,
            true,
            || device,
            |_| discovered,
            |_| panic!("build_direct must not run without a valid driver and library"),
            |_| false,
            |_| Vec::new(),
        );
        assert_eq!(got, None);
    }
}

#[test]
fn compositor_instance_with_rejects_non_direct_instance_and_unmatched_adapters() {
    let run = |device: CompositorDevice, is_direct: bool, adapters: Vec<(&'static str, AdapterInfo)>| {
        compositor_instance_with(
            Backends::VULKAN,
            InstanceFlags::empty(),
            false,
            false,
            true,
            || Some(device),
            |_| Some(vec![PathBuf::from("/usr/lib/libvulkan_radeon.so")]),
            |_| "inst",
            |_| is_direct,
            |_| adapters,
        )
    };

    assert_eq!(
        run(amd_device(), false, vec![("igpu", adapter_info(DeviceType::IntegratedGpu, "0000:c5:00.0"))]),
        None,
    );
    assert_eq!(
        run(amd_device(), true, vec![("other", adapter_info(DeviceType::DiscreteGpu, "0000:01:00.0"))]),
        None,
    );
    assert_eq!(
        run(amd_device(), true, vec![("no-pci", adapter_info(DeviceType::IntegratedGpu, ""))]),
        None,
    );
    assert_eq!(
        run(
            CompositorDevice { pci: None, driver: Some("amdgpu".into()) },
            true,
            vec![("cpu", adapter_info(DeviceType::Cpu, ""))],
        ),
        None,
    );
}

#[test]
fn public_compositor_instance_returns_none_for_non_vulkan_or_validation_flags() {
    let no_vk = InstanceDescriptor {
        backends: Backends::empty(),
        ..InstanceDescriptor::new_without_display_handle()
    };
    assert!(compositor_instance(no_vk).is_none());

    let validated = InstanceDescriptor {
        backends: Backends::VULKAN,
        flags: InstanceFlags::VALIDATION,
        ..InstanceDescriptor::new_without_display_handle()
    };
    assert!(compositor_instance_for_device(validated, &amd_device()).is_none());
}
