use super::*;

#[cfg(target_os = "linux")]
#[test]
fn direct_drivers_scope_restores_on_return_and_unwind() {
    assert_eq!(direct_drivers::active_paths(), None);
    let outer = vec![PathBuf::from("/usr/lib64/libvulkan_intel.so")];
    let inner = vec![PathBuf::from("/usr/lib64/libvulkan_radeon.so")];
    with_direct_drivers(outer.clone(), || {
        assert_eq!(direct_drivers::active_paths(), Some(outer.clone()));
        let panicked = std::panic::catch_unwind(|| {
            with_direct_drivers(inner.clone(), || {
                assert_eq!(direct_drivers::active_paths(), Some(inner.clone()));
                panic!("unwind check");
            });
        });
        assert!(panicked.is_err());
        assert_eq!(direct_drivers::active_paths(), Some(outer.clone()));
    });
    assert_eq!(direct_drivers::active_paths(), None);
}

/// Simulates a Vulkan driver walking `PhysicalDeviceProperties2::p_next` and populating
/// `VkPhysicalDevicePCIBusInfoPropertiesEXT`.
fn write_pci_bus_info(
    props2: &mut vk::PhysicalDeviceProperties2,
    domain: u32,
    bus: u32,
    device: u32,
    function: u32,
) {
    assert_eq!(props2.s_type, vk::StructureType::PHYSICAL_DEVICE_PROPERTIES_2);
    let mut next = props2.p_next.cast::<vk::BaseOutStructure>();
    let mut found = false;
    while !next.is_null() {
        // SAFETY: `props2.p_next` chains valid `#[repr(C)]` Vulkan output structs whose first
        // two fields match `vk::BaseOutStructure` (`s_type`, `p_next`).
        let s_type = unsafe { (*next).s_type };
        if s_type == vk::StructureType::PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT {
            // SAFETY: `s_type` identifies this chained node as `PhysicalDevicePCIBusInfoPropertiesEXT`,
            // which was mutably borrowed via `push_next` for the duration of this callback.
            let pci = unsafe { &mut *next.cast::<vk::PhysicalDevicePCIBusInfoPropertiesEXT>() };
            pci.pci_domain = domain;
            pci.pci_bus = bus;
            pci.pci_device = device;
            pci.pci_function = function;
            found = true;
            break;
        }
        // SAFETY: `next` is a valid non-null Vulkan output structure header.
        next = unsafe { (*next).p_next };
    }
    assert!(found, "PhysicalDevicePCIBusInfoPropertiesEXT missing from p_next chain");
}

#[test]
fn format_pci_bus_id_matches_sysfs_and_preserves_intel_igpu() {
    let make = |domain, bus, device, function| vk::PhysicalDevicePCIBusInfoPropertiesEXT {
        pci_domain: domain,
        pci_bus: bus,
        pci_device: device,
        pci_function: function,
        ..Default::default()
    };
    assert_eq!(format_pci_bus_id(&make(0, 1, 0, 0)), "0000:01:00.0");
    assert_eq!(format_pci_bus_id(&make(0, 0x0f, 0x1f, 7)), "0000:0f:1f.7");
    assert_eq!(format_pci_bus_id(&make(0, 0, 2, 0)), "0000:00:02.0");
    assert_eq!(format_pci_bus_id(&make(0, 0, 0, 0)), "");
    assert_eq!(format_pci_bus_id(&make(1, 0, 0, 3)), "");
}

#[test]
fn query_pci_bus_id_uses_core11_pnext_walk_when_device_is_1_1_or_newer() {
    let cases = [
        ((0, 1, 0, 0), "0000:01:00.0"),
        ((0, 0x0f, 0x1f, 7), "0000:0f:1f.7"),
        ((0, 0, 2, 0), "0000:00:02.0"),
        ((0, 0, 0, 0), ""),
        ((1, 0, 0, 3), ""),
    ];
    for ((domain, bus, device, function), expected) in cases {
        let mut core_called = false;
        let id = query_pci_bus_id_with(
            true,
            vk::API_VERSION_1_1,
            |props2| {
                core_called = true;
                write_pci_bus_info(props2, domain, bus, device, function);
            },
            Some(props2_query(|_| {
                panic!("KHR fallback must not run when device_api_version >= 1.1");
            })),
        );
        assert!(core_called);
        assert_eq!(id, expected);
    }
}

#[test]
fn query_pci_bus_id_uses_khr_loader_pre_1_1_and_handles_missing_loader_or_extension() {
    let mut khr_called = false;
    let id = query_pci_bus_id_with(
        true,
        vk::API_VERSION_1_0,
        |_| panic!("core 1.1 path must not run when device_api_version < 1.1"),
        Some(props2_query(|props2| {
            khr_called = true;
            write_pci_bus_info(props2, 0, 1, 0, 0);
        })),
    );
    assert!(khr_called);
    assert_eq!(id, "0000:01:00.0");

    // Pre-1.1 device without KHR loader (e.g. Vulkan 1.0 physical device on a 1.1+ instance).
    let no_loader = query_pci_bus_id_with(
        true,
        vk::API_VERSION_1_0,
        |_| panic!("core 1.1 path must not run when device_api_version < 1.1"),
        None::<fn(&mut vk::PhysicalDeviceProperties2)>,
    );
    assert_eq!(no_loader, "");

    // Missing `VK_EXT_pci_bus_info` skips both query paths.
    let no_ext = query_pci_bus_id_with(
        false,
        vk::API_VERSION_1_3,
        |_| panic!("core 1.1 path must not run without VK_EXT_pci_bus_info"),
        Some(props2_query(|_| {
            panic!("KHR path must not run without VK_EXT_pci_bus_info");
        })),
    );
    assert_eq!(no_ext, "");
}

#[test]
fn vulkan_1_3_instance_enables_khr_props2_and_queries_vulkan_1_0_device_via_khr() {
    let mut ext_prop = vk::ExtensionProperties::default();
    let name_bytes = vk::KHR_GET_PHYSICAL_DEVICE_PROPERTIES2_NAME.to_bytes_with_nul();
    for (dst, &src) in ext_prop.extension_name.iter_mut().zip(name_bytes) {
        *dst = src as c_char;
    }

    let enabled = filter_desired_instance_extensions(
        &[ext_prop],
        vk::API_VERSION_1_3,
        InstanceFlags::empty(),
    );
    assert!(
        enabled.contains(&vk::KHR_GET_PHYSICAL_DEVICE_PROPERTIES2_NAME),
        "Vulkan 1.3 instance must still enable VK_KHR_get_physical_device_properties2 when advertised",
    );

    let device_api_version = vk::API_VERSION_1_0.min(vk::API_VERSION_1_3);
    let mut khr_called = false;
    let id = query_pci_bus_id_with(
        true,
        device_api_version,
        |_| panic!("core 1.1 path must not run for a Vulkan 1.0 device on a 1.3 instance"),
        Some(props2_query(|props2| {
            khr_called = true;
            write_pci_bus_info(props2, 0, 1, 0, 0);
        })),
    );
    assert!(khr_called);
    assert_eq!(id, "0000:01:00.0");
}

#[test]
fn pick_selects_compositor_nvidia_dgpu_over_amd_igpu_using_queried_pci_bus_id() {
    let nvidia_pci = query_pci_bus_id_with(
        true,
        vk::API_VERSION_1_3,
        |props2| write_pci_bus_info(props2, 0, 1, 0, 0),
        None::<fn(&mut vk::PhysicalDeviceProperties2)>,
    );
    let amd_pci = query_pci_bus_id_with(
        true,
        vk::API_VERSION_1_3,
        |props2| write_pci_bus_info(props2, 0, 0x0f, 0, 0),
        None::<fn(&mut vk::PhysicalDeviceProperties2)>,
    );
    assert_eq!(nvidia_pci, "0000:01:00.0");
    assert_eq!(amd_pci, "0000:0f:00.0");

    let make_pair = |nvidia_id: &str, amd_id: &str| {
        let mut amd = crate::AdapterInfo::new(crate::DeviceType::IntegratedGpu, crate::Backend::Vulkan);
        amd.name = "AMD Radeon Graphics".into();
        amd.vendor = 0x1002;
        amd.device = 0x13c0;
        amd.device_pci_bus_id = amd_id.to_owned();

        let mut nvidia = crate::AdapterInfo::new(crate::DeviceType::DiscreteGpu, crate::Backend::Vulkan);
        nvidia.name = "NVIDIA GeForce RTX".into();
        nvidia.vendor = 0x10de;
        nvidia.device = 0x2c05;
        nvidia.device_pci_bus_id = nvidia_id.to_owned();

        (vec!["amd", "nvidia"], vec![(amd, true), (nvidia, true)])
    };

    let (picked, reason, count) = crate::pick::pick_with(
        None,
        None,
        None,
        Some("0000:01:00.0"),
        Vec::new,
        true,
        true,
        || make_pair(&nvidia_pci, &amd_pci),
        |_| Ok("amd"),
    )
    .expect("compositor pick succeeds");
    assert_eq!((picked, reason, count), ("nvidia", crate::pick::Reason::Compositor, Some(2)));

    // Without populated PCI bus IDs, pick misses the compositor GPU and falls back to LowPower iGPU.
    let (fallback, fallback_reason, fallback_count) = crate::pick::pick_with(
        None,
        None,
        None,
        Some("0000:01:00.0"),
        Vec::new,
        true,
        true,
        || make_pair("", ""),
        |_| Ok("amd"),
    )
    .expect("fallback pick succeeds");
    assert_eq!(
        (fallback, fallback_reason, fallback_count),
        ("amd", crate::pick::Reason::LowPower, Some(2)),
    );
}

#[test]
fn vulkan_supports_timestamp_query_requires_valid_bits_and_positive_finite_period() {
    assert!(vulkan_supports_timestamp_query(64, 1.0));
    assert!(vulkan_supports_timestamp_query(36, 52.083332));
    assert!(!vulkan_supports_timestamp_query(0, 1.0), "zero valid bits disables timestamps");
    assert!(!vulkan_supports_timestamp_query(64, 0.0), "zero period disables timestamps");
    assert!(!vulkan_supports_timestamp_query(64, -1.0), "negative period disables timestamps");
    assert!(!vulkan_supports_timestamp_query(64, f32::NAN), "NaN period disables timestamps");
    assert!(!vulkan_supports_timestamp_query(64, f32::INFINITY), "infinite period disables timestamps");
    assert!(!vulkan_supports_timestamp_query(64, f32::NEG_INFINITY), "neg-inf period disables timestamps");
}

#[test]
fn vulkan_adapter_probe_errors_stay_distinct_from_permanent_absence() {
    use crate::vulkan::exports::classify_vulkan_request_adapter;
    use crate::{Backend, RequestAdapterError};

    // Confirmed absence: missing loader, incompatible driver, or zero adapters -> NotFound.
    assert!(VulkanError::Loader("missing libvulkan".into()).is_permanent_absence());
    assert!(VulkanError::from_vk("vkCreateInstance", vk::Result::ERROR_INCOMPATIBLE_DRIVER).is_permanent_absence());
    assert!(matches!(
        classify_vulkan_request_adapter::<u32>(Ok(None), false),
        Err(RequestAdapterError::NotFound { no_adapter_backends, no_fallback_backends, .. })
            if no_adapter_backends == crate::Backends::VULKAN && no_fallback_backends.is_empty()
    ));
    assert!(matches!(
        classify_vulkan_request_adapter::<u32>(Ok(None), true),
        Err(RequestAdapterError::NotFound { no_adapter_backends, no_fallback_backends, .. })
            if no_adapter_backends.is_empty() && no_fallback_backends == crate::Backends::VULKAN
    ));
    assert!(matches!(
        classify_vulkan_request_adapter::<u32>(Err(VulkanError::Loader("none".into())), false),
        Err(RequestAdapterError::NotFound { .. })
    ));

    // Transient / enumeration errors -> ProbeFailed so callers keep retrying.
    for code in [
        vk::Result::ERROR_OUT_OF_HOST_MEMORY,
        vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
        vk::Result::ERROR_DEVICE_LOST,
        vk::Result::ERROR_INITIALIZATION_FAILED,
        vk::Result::ERROR_UNKNOWN,
        vk::Result(-10), // VK_ERROR_TOO_MANY_OBJECTS
    ] {
        let err = VulkanError::from_vk("vkEnumeratePhysicalDevices", code);
        assert!(!err.is_permanent_absence(), "expected transient for {code:?}");
        assert!(matches!(
            classify_vulkan_request_adapter::<u32>(Err(err), false),
            Err(RequestAdapterError::ProbeFailed { backend: Backend::Vulkan, .. })
        ), "expected ProbeFailed for {code:?}");
    }
    assert_eq!(classify_vulkan_request_adapter(Ok(Some(42u32)), false), Ok(42));
}

#[test]
fn select_adapter_honors_force_fallback_and_power_preference() {
    let mixed = [
        ("dgpu", DeviceType::DiscreteGpu),
        ("igpu", DeviceType::IntegratedGpu),
        ("cpu0", DeviceType::Cpu),
        ("cpu1", DeviceType::Cpu),
    ];
    assert_eq!(select_adapter(mixed, PowerPreference::LowPower, true, |a| a.1).map(|a| a.0), Some("cpu0"));
    assert_eq!(select_adapter(mixed, PowerPreference::HighPerformance, true, |a| a.1).map(|a| a.0), Some("cpu0"));
    assert_eq!(select_adapter(mixed, PowerPreference::LowPower, false, |a| a.1).map(|a| a.0), Some("igpu"));
    assert_eq!(select_adapter(mixed, PowerPreference::None, false, |a| a.1).map(|a| a.0), Some("igpu"));
    assert_eq!(select_adapter(mixed, PowerPreference::HighPerformance, false, |a| a.1).map(|a| a.0), Some("dgpu"));

    let hw_only = [("dgpu", DeviceType::DiscreteGpu), ("igpu", DeviceType::IntegratedGpu)];
    assert_eq!(select_adapter(hw_only, PowerPreference::LowPower, true, |a| a.1), None);
}

#[test]
fn collect_device_extensions_gates_external_fence_fd_on_vulkan_1_1_and_support() {
    let v11_supported = collect_device_extensions_with(vk::API_VERSION_1_1, |ext| {
        ext == vk::KHR_EXTERNAL_FENCE_FD_NAME || ext == vk::KHR_EXTERNAL_SEMAPHORE_FD_NAME
    });
    assert!(v11_supported.contains(&vk::KHR_EXTERNAL_FENCE_FD_NAME));
    assert!(v11_supported.contains(&vk::KHR_EXTERNAL_SEMAPHORE_FD_NAME));

    let v11_unsupported = collect_device_extensions_with(vk::API_VERSION_1_1, |ext| {
        ext == vk::KHR_EXTERNAL_SEMAPHORE_FD_NAME
    });
    assert!(!v11_unsupported.contains(&vk::KHR_EXTERNAL_FENCE_FD_NAME));
    assert!(v11_unsupported.contains(&vk::KHR_EXTERNAL_SEMAPHORE_FD_NAME));

    let v10_advertised = collect_device_extensions_with(vk::API_VERSION_1_0, |ext| {
        ext == vk::KHR_EXTERNAL_FENCE_FD_NAME || ext == vk::KHR_EXTERNAL_SEMAPHORE_FD_NAME
    });
    assert!(!v10_advertised.contains(&vk::KHR_EXTERNAL_FENCE_FD_NAME));
    assert!(!v10_advertised.contains(&vk::KHR_EXTERNAL_SEMAPHORE_FD_NAME));
}
