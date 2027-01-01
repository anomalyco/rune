use std::ffi::OsStr;
use std::sync::Mutex;

use crate::{AdapterInfo, Backend, DeviceType};

use super::{
    MAX_CACHED_BYTES, MAX_CACHED_PROBES, MAX_ERROR_BYTES, ProbeCache, ProbeOutcome, cache_key,
    classify_probe_result, needs_probe, probe_with_cache, truncate_utf8,
};

fn adapter(name: &str, backend: Backend, ty: DeviceType, pci: &str) -> AdapterInfo {
    let mut info = AdapterInfo::new(ty, backend);
    info.name = name.to_owned();
    info.device_pci_bus_id = pci.to_owned();
    info
}

#[test]
fn needs_probe_only_for_cross_gpu_hardware_vulkan_on_wayland() {
    let wl = Some(OsStr::new("wayland-0"));
    let empty = Some(OsStr::new(""));
    let sock = Some(OsStr::new("3"));
    let amd = adapter("AMD Radeon Graphics", Backend::Vulkan, DeviceType::IntegratedGpu, "0000:79:00.0");
    let amd_upper = adapter("AMD Radeon Graphics", Backend::Vulkan, DeviceType::IntegratedGpu, "0000:7A:00.0");
    let nv_pci = Some("0000:01:00.0");

    // Cross-GPU hardware Vulkan on Wayland probes.
    assert!(needs_probe(&amd, nv_pci, wl, None, None));
    assert!(needs_probe(&amd, nv_pci, wl, empty, Some("wayland")));
    assert!(needs_probe(&amd, nv_pci, wl, None, Some("auto")));

    // Same PCI device (including case-insensitive) never probes.
    assert!(!needs_probe(&amd, Some("0000:79:00.0"), wl, None, None));
    assert!(!needs_probe(&amd_upper, Some("0000:7a:00.0"), wl, None, None));

    // Missing PCI addresses skip probing.
    assert!(!needs_probe(&amd, None, wl, None, None));
    assert!(!needs_probe(&amd, Some(""), wl, None, None));
    let no_pci = adapter("SoC GPU", Backend::Vulkan, DeviceType::IntegratedGpu, "");
    assert!(!needs_probe(&no_pci, nv_pci, wl, None, None));

    // Software rasterizers present over wl_shm and never probe.
    let sw = adapter("llvmpipe", Backend::Vulkan, DeviceType::Cpu, "0000:79:00.0");
    assert!(!needs_probe(&sw, nv_pci, wl, None, None));
    let sw_named = adapter("lavapipe", Backend::Vulkan, DeviceType::Other, "0000:79:00.0");
    assert!(!needs_probe(&sw_named, nv_pci, wl, None, None));

    // Non-Vulkan backends skip probing.
    let gl = adapter("AMD Radeon Graphics", Backend::Gl, DeviceType::IntegratedGpu, "0000:79:00.0");
    assert!(!needs_probe(&gl, nv_pci, wl, None, None));

    // Off Wayland, inherited WAYLAND_SOCKET, or forced X11 backend skip probing.
    assert!(!needs_probe(&amd, nv_pci, None, None, None));
    assert!(!needs_probe(&amd, nv_pci, empty, None, None));
    assert!(!needs_probe(&amd, nv_pci, wl, sock, None));
    assert!(!needs_probe(&amd, nv_pci, wl, None, Some("x11")));
    assert!(!needs_probe(&amd, nv_pci, wl, None, Some(" X11 ")));
}

#[test]
fn classify_probe_result_rejects_only_protocol_errors() {
    let amd = adapter("AMD Radeon Graphics", Backend::Vulkan, DeviceType::IntegratedGpu, "0000:79:00.0");
    let detail = "Protocol error 7 on object @0: importing the supplied dmabufs failed";

    for create_ok in [true, false] {
        let out = classify_probe_result(&amd, "0000:01:00.0", create_ok, false, Some(detail));
        let ProbeOutcome::Rejected(msg) = out else {
            panic!("expected Rejected, got {out:?}");
        };
        assert!(msg.contains("0000:01:00.0"), "{msg}");
        assert!(msg.contains("0000:79:00.0"), "{msg}");
        assert!(msg.contains("AMD Radeon Graphics"), "{msg}");
        assert!(msg.contains(detail), "{msg}");
    }

    assert_eq!(
        classify_probe_result(&amd, "0000:01:00.0", true, true, None),
        ProbeOutcome::Accepted,
    );
    // Non-protocol failures stay Skipped so normal setup runs without false positives.
    assert_eq!(
        classify_probe_result(&amd, "0000:01:00.0", false, true, None),
        ProbeOutcome::Skipped,
    );
    assert_eq!(
        classify_probe_result(&amd, "0000:01:00.0", true, false, None),
        ProbeOutcome::Skipped,
    );
}

#[test]
fn probe_with_cache_caches_definitive_outcomes_and_retries_skipped() {
    let cache = Mutex::new(ProbeCache::default());
    let wl = Some(OsStr::new("wayland-0"));
    let amd = adapter("AMD Radeon Graphics", Backend::Vulkan, DeviceType::IntegratedGpu, "0000:7A:00.0");
    let amd_lower = adapter("AMD Radeon Graphics", Backend::Vulkan, DeviceType::IntegratedGpu, "0000:7a:00.0");
    let mut calls = 0;

    // Skipped is not cached and returns Ok(()).
    let res = probe_with_cache(&cache, &amd, Some("0000:01:00.0"), wl, None, None, |_| {
        calls += 1;
        ProbeOutcome::Skipped
    });
    assert_eq!((res, calls), (Ok(()), 1));
    assert_eq!(cache.lock().unwrap().len(), 0);

    // Rejected is cached case-insensitively.
    let res = probe_with_cache(&cache, &amd, Some("0000:01:00.0"), wl, None, None, |_| {
        calls += 1;
        ProbeOutcome::Rejected("dmabuf rejected".to_owned())
    });
    assert_eq!((res, calls), (Err("dmabuf rejected".to_owned()), 2));

    let res = probe_with_cache(&cache, &amd_lower, Some("0000:01:00.0"), wl, None, None, |_| {
        calls += 1;
        ProbeOutcome::Accepted
    });
    assert_eq!((res, calls), (Err("dmabuf rejected".to_owned()), 2));

    // Accepted on a different pair is also cached.
    let res = probe_with_cache(&cache, &amd, Some("0000:02:00.0"), wl, None, None, |_| {
        calls += 1;
        ProbeOutcome::Accepted
    });
    assert_eq!((res, calls), (Ok(()), 3));
    let res = probe_with_cache(&cache, &amd, Some("0000:02:00.0"), wl, None, None, |_| {
        calls += 1;
        ProbeOutcome::Rejected("should not run".to_owned())
    });
    assert_eq!((res, calls), (Ok(()), 3));

    // Same-GPU skips without invoking the probe.
    let res = probe_with_cache(&cache, &amd, Some("0000:7a:00.0"), wl, None, None, |_| {
        calls += 1;
        ProbeOutcome::Rejected("should not run".to_owned())
    });
    assert_eq!((res, calls), (Ok(()), 3));
}

#[test]
fn probe_cache_enforces_entry_and_byte_bounds_and_utf8_truncation() {
    let mut cache = ProbeCache::default();
    let long_err = "é".repeat(MAX_ERROR_BYTES);
    for i in 0..(MAX_CACHED_PROBES + 8) {
        let key = cache_key(&format!("0000:{i:02x}:00.0"), "0000:01:00.0");
        cache.insert(key, Err(long_err.clone()));
        assert!(cache.len() <= MAX_CACHED_PROBES);
        assert!(cache.bytes() <= MAX_CACHED_BYTES);
    }
    assert!(cache.get("0000:00:00.0->0000:01:00.0").is_none());
    let latest_key = cache_key(&format!("0000:{:02x}:00.0", MAX_CACHED_PROBES + 7), "0000:01:00.0");
    let latest = cache.get(&latest_key).unwrap().unwrap_err();
    assert!(latest.len() <= MAX_ERROR_BYTES);
    assert_eq!(truncate_utf8("aé".to_owned(), 2), "a");
}

#[cfg(all(target_os = "linux", not(feature = "test-gpu-noop")))]
#[test]
fn plan_probe_swapchain_picks_valid_minimal_config() {
    use crate::vulkan::vk_ffi as vk;
    use super::linux::plan_probe_swapchain;

    let mut caps = vk::SurfaceCapabilitiesKHR {
        min_image_count: 2,
        max_image_count: 4,
        current_extent: vk::Extent2D { width: u32::MAX, height: u32::MAX },
        min_image_extent: vk::Extent2D { width: 1, height: 1 },
        max_image_extent: vk::Extent2D { width: 4096, height: 4096 },
        max_image_array_layers: 1,
        supported_transforms: vk::SurfaceTransformFlagsKHR::IDENTITY,
        current_transform: vk::SurfaceTransformFlagsKHR::IDENTITY,
        supported_composite_alpha: vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
        supported_usage_flags: vk::ImageUsageFlags::COLOR_ATTACHMENT,
    };
    let formats = [
        vk::SurfaceFormatKHR {
            format: vk::Format::R16G16B16A16_SFLOAT,
            color_space: vk::ColorSpaceKHR::EXTENDED_SRGB_NONLINEAR_EXT,
        },
        vk::SurfaceFormatKHR {
            format: vk::Format::B8G8R8A8_SRGB,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        },
    ];
    let modes = [vk::PresentModeKHR::MAILBOX, vk::PresentModeKHR::FIFO];
    let info = plan_probe_swapchain(vk::SurfaceKHR::null(), &caps, &formats, &modes).unwrap();
    assert_eq!(info.image_format, vk::Format::B8G8R8A8_SRGB);
    assert_eq!(info.image_color_space, vk::ColorSpaceKHR::SRGB_NONLINEAR);
    assert_eq!(info.image_extent.width, 64);
    assert_eq!(info.image_extent.height, 64);
    assert_eq!(info.min_image_count, 2);
    assert_eq!(info.composite_alpha, vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED);
    assert_eq!(info.present_mode, vk::PresentModeKHR::FIFO);

    assert!(plan_probe_swapchain(vk::SurfaceKHR::null(), &caps, &[], &modes).is_none());
    caps.supported_usage_flags = vk::ImageUsageFlags::TRANSFER_DST;
    assert!(plan_probe_swapchain(vk::SurfaceKHR::null(), &caps, &formats, &modes).is_none());
}
