use super::{
    ARM_VENDOR_ID, CPU_FIRST_ENV, DX12_CPU_GLYPH_FILL_ENV, IMAGINATION_VENDOR_ID, INTEL_VENDOR_ID,
    MIN_INTEL_DX12_PARTIAL_PRESENT_MAJOR, MIN_MACOS_INTEL_CPU_FALLBACK_MAJOR,
    MIN_WINDOWS_DX12_PARTIAL_PRESENT_BUILD, NVIDIA_VENDOR_ID, OUTLINE_GLIDE_ENV, QUALCOMM_VENDOR_ID,
    defer_macos_intel_for, disables_compact_glyphs, disables_spatial_nodes,
    dx12_disables_compact_glyphs,
    dx12_disables_sub4byte_t2t_copy, dx12_driver_version, dx12_handover_swapchain_kind,
    dx12_uses_cpu_glyph_atlas_fills_with, forces_whole_frames, is_dx12_warp,
    is_intel_haswell_device_id, is_legacy_intel_dx12, is_legacy_intel_dx12_driver,
    is_low_fill_rate_intel_igpu, is_mobile_gpu, is_nvidia_kepler_device_id, is_nvidia_kepler_nvk,
    is_nvidia_kepler_proprietary_vulkan,
    outline_gliding_for_adapter_with,
    parse_dx12_driver_version, parse_macos_intel_defer_override, parse_outline_glide_override,
    pick_preferred_macos_metal_index, should_prefer_cpu_for_macos_gpu,
    vulkan_disables_compact_glyphs, vulkan_disables_compact_glyphs_for_target,
    warp_handover_prefers_hwnd,
    whole_frames_reason, whole_frames_reason_for_build,
};

fn adapter(
    backend: crate::Backend,
    device_type: crate::DeviceType,
    vendor: u32,
    device: u32,
    name: &str,
    driver: &str,
) -> crate::AdapterInfo {
    crate::AdapterInfo {
        name: name.into(),
        vendor,
        device,
        driver: driver.into(),
        ..crate::AdapterInfo::new(device_type, backend)
    }
}

#[test]
fn parse_dx12_driver_version_accepts_four_part_versions_and_rejects_malformed() {
    assert_eq!(parse_dx12_driver_version("20.19.15.5126"), Some([20, 19, 15, 5126]));
    assert_eq!(parse_dx12_driver_version("  32.0.101.6078\r\n"), Some([32, 0, 101, 6078]));
    assert_eq!(parse_dx12_driver_version("0.0.0.0"), Some([0, 0, 0, 0]));
    assert_eq!(parse_dx12_driver_version("65535.65535.65535.65535"), Some([u16::MAX; 4]));

    for bad in [
        "",
        "   ",
        "20",
        "20.19.15",
        "20.19.15.5126.1",
        "20.19..5126",
        "+20.19.15.5126",
        "-1.0.0.0",
        "65536.0.0.0",
        "20.19.15.5126-beta",
        "Mesa 20.3.4",
    ] {
        assert_eq!(parse_dx12_driver_version(bad), None, "expected None for {bad:?}");
    }
}

#[test]
fn legacy_intel_driver_classifier_targets_pre_31_only() {
    assert_eq!(MIN_INTEL_DX12_PARTIAL_PRESENT_MAJOR, 31);

    for legacy in [
        "1.0.0.0",
        "10.18.15.4248",
        "20.19.15.4531",
        "20.19.15.5126",
        "20.19.15.5171",
        "21.0.0.0",
        "21.20.16.4550",
        "25.20.100.6519",
        "25.99.99.9999",
        "26.0.0.0",
        "26.20.100.8141",
        "27.20.100.9664",
        "30.0.101.1660",
        "30.0.101.1934",
        "30.99.99.9999",
    ] {
        assert!(is_legacy_intel_dx12_driver(legacy), "expected legacy for {legacy:?}");
    }

    for safe in [
        "",
        "0.0.0.0",
        "Mesa 20.3.4",
        "31.0.0.0",
        "31.0.101.5590",
        "32.0.101.6078",
    ] {
        assert!(!is_legacy_intel_dx12_driver(safe), "expected modern/unknown for {safe:?}");
    }
}

#[test]
fn haswell_device_id_table_matches_gen7_5_and_excludes_newer_generations() {
    for hsw in [
        0x0402, 0x0412, 0x0416, 0x041A, 0x041E, 0x0426, // Desktop/mobile GT1-GT3 (HD 4600, 4400)
        0x0A06, 0x0A16, 0x0A1E, 0x0A26, 0x0A2E,         // ULT (HD 4400, 4200, 5000, Iris 5100)
        0x0C12, 0x0C26,                                 // SDV
        0x0D12, 0x0D22, 0x0D26,                         // Crystal Well (Iris Pro 5200)
    ] {
        assert!(is_intel_haswell_device_id(hsw), "expected Haswell for 0x{hsw:04X}");
    }

    for newer in [
        0x1616, // Broadwell HD 5500
        0x1912, // Skylake HD 530
        0x1916, // Skylake HD 520
        0x5912, // Kaby Lake HD 630
        0x3E92, // Coffee Lake UHD 630
        0x9BC5, // Comet Lake UHD 630
        0x8A52, // Ice Lake Iris Plus
        0x9A49, // Tiger Lake Iris Xe
        0x46A6, // Alder Lake Iris Xe
        0xA7A0, // Raptor Lake Iris Xe
        0x7D55, // Meteor Lake Arc Graphics
        0x56A0, // Arc A770
        0xE20B, // Arc B580 (Battlemage)
        0x64A0, // Lunar Lake Arc 140V
    ] {
        assert!(!is_intel_haswell_device_id(newer), "unexpected Haswell match for 0x{newer:04X}");
    }
}

#[test]
fn whole_frames_policy_catches_haswell_and_warp_while_leaving_modern_hardware_untouched() {
    use crate::{Backend, DeviceType};

    // Issue #2651: Intel HD Graphics 4600 on Windows 10 driver 20.19.15.5126.
    let hd4600 = adapter(
        Backend::Dx12,
        DeviceType::IntegratedGpu,
        INTEL_VENDOR_ID,
        0x0412,
        "Intel(R) HD Graphics 4600",
        "20.19.15.5126",
    );
    assert!(is_legacy_intel_dx12(&hd4600));
    assert!(!is_dx12_warp(&hd4600));
    assert_eq!(whole_frames_reason(&hd4600), Some("legacy intel dx12"));
    assert!(forces_whole_frames(&hd4600));

    // Haswell with missing CheckInterfaceSupport driver version ("0.0.0.0") is still guarded by ID.
    let hd4600_unknown_drv = adapter(
        Backend::Dx12,
        DeviceType::IntegratedGpu,
        INTEL_VENDOR_ID,
        0x0416,
        "Intel(R) HD Graphics 4600",
        "0.0.0.0",
    );
    assert_eq!(whole_frames_reason(&hd4600_unknown_drv), Some("legacy intel dx12"));

    // Broadwell stuck on EOL WDDM 2.0 20.19.15.x driver is also guarded by driver version.
    let broadwell_eol = adapter(
        Backend::Dx12,
        DeviceType::IntegratedGpu,
        INTEL_VENDOR_ID,
        0x1616,
        "Intel(R) HD Graphics 5500",
        "20.19.15.5171",
    );
    assert_eq!(whole_frames_reason(&broadwell_eol), Some("legacy intel dx12"));

    // Issue #1963: WARP software fallback on non-D3D12 hardware (e.g. GeForce 405 WDDM 1.2).
    let warp = adapter(
        Backend::Dx12,
        DeviceType::Cpu,
        0x1414,
        0x008C,
        "Microsoft Basic Render Driver",
        "10.0.19041.3636",
    );
    assert!(is_dx12_warp(&warp));
    assert!(!is_legacy_intel_dx12(&warp));
    assert_eq!(whole_frames_reason(&warp), Some("dx12 warp"));
    assert!(forces_whole_frames(&warp));

    // Headless DXGI WARP entry without DXGI_ADAPTER_FLAG_SOFTWARE (identified by 0x1414:0x008C).
    let warp_headless = adapter(
        Backend::Dx12,
        DeviceType::Other,
        0x1414,
        0x008C,
        "Microsoft Basic Render Driver",
        "10.0.22621.1",
    );
    assert_eq!(whole_frames_reason(&warp_headless), Some("dx12 warp"));

    // Pre-31 Intel DX12 drivers (including Skylake 21.x/26.x and Iris Xe 30.0.101.1934) are guarded.
    for (device, name, driver) in [
        (0x1916, "Intel(R) HD Graphics 520", "21.20.16.4550"),
        (0x1912, "Intel(R) HD Graphics 530", "26.20.100.8141"),
        (0x9A49, "Intel(R) Iris(R) Xe Graphics", "30.0.101.1934"),
    ] {
        let pre_31 = adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, device, name, driver);
        assert_eq!(whole_frames_reason(&pre_31), Some("legacy intel dx12"), "expected whole frames for {name} ({driver})");
    }

    // Modern Intel, NVIDIA, AMD on DX12 and all non-DX12 adapters stay on partial frames.
    let untouched = [
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x1912, "Intel(R) HD Graphics 530", "31.0.101.2125"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x9A49, "Intel(R) Iris(R) Xe Graphics", "31.0.101.5590"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x9A49, "Intel(R) Iris(R) Xe Graphics", "0.0.0.0"),
        adapter(Backend::Dx12, DeviceType::DiscreteGpu, INTEL_VENDOR_ID, 0x56A0, "Intel(R) Arc(TM) A770 Graphics", "32.0.101.6078"),
        adapter(Backend::Dx12, DeviceType::DiscreteGpu, 0x10DE, 0x2684, "NVIDIA GeForce RTX 4090", "32.0.15.6636"),
        adapter(Backend::Dx12, DeviceType::DiscreteGpu, 0x10DE, 0x1B80, "NVIDIA GeForce GTX 1080", "20.0.0.0"),
        adapter(Backend::Dx12, DeviceType::DiscreteGpu, 0x1002, 0x744C, "AMD Radeon RX 7900 XTX", "32.0.11037.4004"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, 0x1002, 0x13C0, "AMD Radeon(TM) Graphics", "31.0.24002.92"),
        adapter(Backend::Vulkan, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x0412, "Intel(R) HD Graphics 4600", "20.19.15.5126"),
        adapter(Backend::Vulkan, DeviceType::Cpu, 0x10005, 0x0000, "llvmpipe", "24.0.0"),
        adapter(Backend::Metal, DeviceType::IntegratedGpu, 0x106B, 0x0000, "Apple M4", ""),
    ];
    for info in &untouched {
        assert_eq!(whole_frames_reason(info), None, "must not force whole frames on {} ({:?}, {})", info.name, info.backend, info.driver);
        assert!(!forces_whole_frames(info));
    }
}

#[test]
fn warp_handover_prefers_hwnd_unless_visual_is_explicitly_requested() {
    use crate::{Backend, DeviceType, Dx12SwapchainKind};

    assert!(warp_handover_prefers_hwnd(None));
    assert!(warp_handover_prefers_hwnd(Some(Dx12SwapchainKind::DxgiFromHwnd)));
    assert!(!warp_handover_prefers_hwnd(Some(Dx12SwapchainKind::DxgiFromVisual)));

    let warp = adapter(Backend::Dx12, DeviceType::Cpu, 0x1414, 0x008C, "Microsoft Basic Render Driver", "10.0.19041.3636");
    assert_eq!(dx12_handover_swapchain_kind(&warp, None), Dx12SwapchainKind::DxgiFromHwnd);
    assert_eq!(dx12_handover_swapchain_kind(&warp, Some(Dx12SwapchainKind::DxgiFromHwnd)), Dx12SwapchainKind::DxgiFromHwnd);
    assert_eq!(dx12_handover_swapchain_kind(&warp, Some(Dx12SwapchainKind::DxgiFromVisual)), Dx12SwapchainKind::DxgiFromVisual);

    // Hardware GPUs (including modern Intel Xe/Arc, NVIDIA, AMD, and Haswell) keep DirectComposition by default.
    for hw in [
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x9A49, "Intel(R) Iris(R) Xe Graphics", "31.0.101.5590"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x0412, "Intel(R) HD Graphics 4600", "20.19.15.5126"),
        adapter(Backend::Dx12, DeviceType::DiscreteGpu, 0x10DE, 0x2684, "NVIDIA GeForce RTX 4090", "32.0.15.6636"),
        adapter(Backend::Dx12, DeviceType::DiscreteGpu, 0x1002, 0x744C, "AMD Radeon RX 7900 XTX", "32.0.11037.4004"),
        adapter(Backend::Vulkan, DeviceType::Cpu, 0x10005, 0x0000, "llvmpipe", "24.0.0"),
    ] {
        assert_eq!(dx12_handover_swapchain_kind(&hw, None), Dx12SwapchainKind::DxgiFromVisual, "hardware/non-DX12 {} keeps DComp", hw.name);
        assert_eq!(dx12_handover_swapchain_kind(&hw, Some(Dx12SwapchainKind::DxgiFromHwnd)), Dx12SwapchainKind::DxgiFromHwnd);
        assert_eq!(dx12_handover_swapchain_kind(&hw, Some(Dx12SwapchainKind::DxgiFromVisual)), Dx12SwapchainKind::DxgiFromVisual);
    }
}

#[test]
fn outline_gliding_disables_legacy_intel_igpus_and_software_adapters_while_preserving_fast_gpus() {
    use crate::{Backend, DeviceType};

    let low_fill_rate = [
        // Win10 Intel HD 630 (Kaby Lake Gen9.5) — with PCI ID and with unspecified device 0.
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x5912, "Intel(R) HD Graphics 630", "30.0.101.1660"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0, "Intel(R) HD Graphics 630", ""),
        // Intel UHD 620 / 630 (Coffee Lake / Whiskey Lake / Comet Lake) — by PCI ID and by name.
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x3EA0, "Intel(R) UHD Graphics 620", "30.0.101.1660"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x3E92, "Intel(R) UHD Graphics 630", "31.0.101.2111"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x9BC5, "Intel(R) UHD Graphics 630", "31.0.101.2111"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0, "Intel(R) UHD Graphics 630", ""),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0, "Intel(R) UHD Graphics P630", ""),
        // Gen12 Xe-LP Intel UHD 7xx, bare UHD, Iris Xe, and non-Arc Intel Graphics iGPUs.
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x4680, "Intel(R) UHD Graphics 770", "32.0.101.6078"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0, "Intel(R) UHD Graphics 770", ""),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x4C8A, "Intel(R) UHD Graphics 750", "32.0.101.6078"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x4682, "Intel(R) UHD Graphics 730", "32.0.101.6078"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x4693, "Intel(R) UHD Graphics 710", "32.0.101.6078"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0, "Intel(R) UHD Graphics", ""),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x9A49, "Intel(R) Iris(R) Xe Graphics", "31.0.101.5590"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x46A6, "Intel(R) Iris(R) Xe Graphics", "31.0.101.5590"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0, "Intel(R) Graphics", ""),
        // Legacy Haswell / Broadwell / Skylake / Ice Lake iGPUs.
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x0412, "Intel(R) HD Graphics 4600", "20.19.15.5126"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x1912, "Intel(R) HD Graphics 530", "27.20.100.9664"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x8A52, "Intel(R) Iris(R) Plus Graphics", "31.0.101.2111"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0, "Intel(R) Iris(R) Pro Graphics 580", ""),
        // Gen9.5 PCI ID with generic adapter name.
        adapter(Backend::Vulkan, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x591B, "Intel Graphics", "Mesa 24.0.0"),
        // Software/CPU rasterizers (including DeviceType::Other on wasm/WebGL/ANGLE).
        adapter(Backend::Dx12, DeviceType::Cpu, 0x1414, 0x008C, "Microsoft Basic Render Driver", "10.0.19041.3636"),
        adapter(Backend::Vulkan, DeviceType::Cpu, 0x10005, 0x0000, "llvmpipe (LLVM 17.0.6, 256 bits)", "24.0.0"),
        adapter(Backend::Gl, DeviceType::Other, 0, 0, "Google SwiftShader", ""),
        adapter(Backend::Gl, DeviceType::Other, 0, 0, "llvmpipe (LLVM 17.0.6, 256 bits)", ""),
        adapter(Backend::Vulkan, DeviceType::Other, 0, 0, "lavapipe", ""),
        adapter(Backend::Gl, DeviceType::Other, 0, 0, "softpipe", ""),
        adapter(Backend::Gl, DeviceType::Other, 0, 0, "ANGLE (Microsoft, Microsoft Basic Render, D3D11)", ""),
        adapter(Backend::Gl, DeviceType::Other, 0, 0, "ANGLE (Microsoft, Direct3D11 WARP, D3D11)", ""),
        adapter(Backend::Gl, DeviceType::Other, 0, 0, "Apple Software Renderer", ""),
    ];
    for info in &low_fill_rate {
        if info.vendor == INTEL_VENDOR_ID && info.device_type == DeviceType::IntegratedGpu {
            assert!(
                is_low_fill_rate_intel_igpu(info),
                "expected Intel iGPU {} to classify as low-fill-rate",
                info.name
            );
        }
        assert!(
            !outline_gliding_for_adapter_with(info, None),
            "expected outline_gliding=false for {} ({:?}, 0x{:04X}:0x{:04X})",
            info.name, info.device_type, info.vendor, info.device
        );
        assert!(
            outline_gliding_for_adapter_with(info, Some(true)),
            "RUNE_OUTLINE_GLIDE=1 must force outline_gliding=true on {}",
            info.name
        );
        assert!(
            !outline_gliding_for_adapter_with(info, Some(false)),
            "RUNE_OUTLINE_GLIDE=0 must keep outline_gliding=false on {}",
            info.name
        );
    }

    let fast_gpus = [
        // Apple Silicon (Metal).
        adapter(Backend::Metal, DeviceType::IntegratedGpu, 0x106B, 0x0000, "Apple M1 Max", ""),
        adapter(Backend::Metal, DeviceType::IntegratedGpu, 0x106B, 0x0000, "Apple M4", ""),
        // Discrete NVIDIA and AMD GPUs.
        adapter(Backend::Dx12, DeviceType::DiscreteGpu, 0x10DE, 0x2684, "NVIDIA GeForce RTX 4090", "32.0.15.6636"),
        adapter(Backend::Dx12, DeviceType::DiscreteGpu, 0x1002, 0x744C, "AMD Radeon RX 7900 XTX", "32.0.11037.4004"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, 0x1002, 0x13C0, "AMD Radeon(TM) Graphics", "31.0.24002.92"),
        // Discrete Intel Arc and high-tier Intel Arc / Xe2 / Xe3 integrated GPUs.
        adapter(Backend::Dx12, DeviceType::DiscreteGpu, INTEL_VENDOR_ID, 0x56A0, "Intel(R) Arc(TM) A770 Graphics", "32.0.101.6078"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x7D55, "Intel(R) Arc(TM) Graphics", "32.0.101.6078"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x64A0, "Intel(R) Arc(TM) 140V GPU", "32.0.101.6078"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x64A0, "Intel(R) Graphics (Xe2)", "32.0.101.6078"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x64A0, "Intel(R) Xe2 Graphics", "32.0.101.6078"),
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0xB080, "Intel(R) Xe3 Graphics", "32.0.101.6078"),
    ];
    for info in &fast_gpus {
        assert!(
            !is_low_fill_rate_intel_igpu(info),
            "fast GPU {} must not classify as legacy Intel iGPU",
            info.name
        );
        assert_eq!(
            outline_gliding_for_adapter_with(info, None),
            !cfg!(any(target_os = "android", target_os = "ios")),
            "unexpected outline_gliding default for {} ({:?}, 0x{:04X}:0x{:04X})",
            info.name, info.device_type, info.vendor, info.device
        );
        assert!(
            !outline_gliding_for_adapter_with(info, Some(false)),
            "RUNE_OUTLINE_GLIDE=0 must override fast GPU {} to false",
            info.name
        );
        assert!(
            outline_gliding_for_adapter_with(info, Some(true)),
            "RUNE_OUTLINE_GLIDE=1 must keep fast GPU {} true",
            info.name
        );
    }
}

#[test]
fn parse_outline_glide_override_handles_explicit_values_and_ignores_unknown() {
    assert_eq!(OUTLINE_GLIDE_ENV, "RUNE_OUTLINE_GLIDE");
    for truthy in ["1", "true", "TRUE", "on", "ON", "yes", "  1  "] {
        assert_eq!(parse_outline_glide_override(Some(truthy)), Some(true), "expected Some(true) for {truthy:?}");
    }
    for falsy in ["0", "false", "FALSE", "off", "OFF", "no", "  0  "] {
        assert_eq!(parse_outline_glide_override(Some(falsy)), Some(false), "expected Some(false) for {falsy:?}");
    }
    for ignored in [None, Some(""), Some("   "), Some("auto"), Some("2")] {
        assert_eq!(parse_outline_glide_override(ignored), None, "expected None for {ignored:?}");
    }
}

#[test]
fn outline_gliding_disables_mobile_gpus_by_default_and_honors_override() {
    use crate::{Backend, DeviceType};

    let mobile_gpus = [
        adapter(Backend::Vulkan, DeviceType::IntegratedGpu, QUALCOMM_VENDOR_ID, 0x0701_0000, "Adreno (TM) 710", "512.744.0"),
        adapter(Backend::Gl, DeviceType::IntegratedGpu, 0, 0, "Adreno (TM) 750", ""),
        adapter(Backend::Vulkan, DeviceType::IntegratedGpu, QUALCOMM_VENDOR_ID, 0, "Unknown Mobile GPU", ""),
        adapter(Backend::Vulkan, DeviceType::IntegratedGpu, ARM_VENDOR_ID, 0x9202_0010, "Mali-G78", "r38p1"),
        adapter(Backend::Gl, DeviceType::IntegratedGpu, 0, 0, "ARM Mali-G610 MC6", ""),
        adapter(Backend::Vulkan, DeviceType::IntegratedGpu, ARM_VENDOR_ID, 0, "Immortalis-G715", "r44p0"),
        adapter(Backend::Vulkan, DeviceType::IntegratedGpu, IMAGINATION_VENDOR_ID, 0, "PowerVR BXM-8-256", ""),
        adapter(Backend::Vulkan, DeviceType::IntegratedGpu, 0x144D, 0, "Samsung Xclipse 940", ""),
    ];
    for info in &mobile_gpus {
        assert!(is_mobile_gpu(info), "expected mobile GPU classification for {}", info.name);
        assert!(
            !outline_gliding_for_adapter_with(info, None),
            "mobile GPU {} must default outline_gliding to false",
            info.name
        );
        assert!(
            outline_gliding_for_adapter_with(info, Some(true)),
            "RUNE_OUTLINE_GLIDE=1 must force outline_gliding=true on {}",
            info.name
        );
        assert!(
            !outline_gliding_for_adapter_with(info, Some(false)),
            "RUNE_OUTLINE_GLIDE=0 must keep outline_gliding=false on {}",
            info.name
        );
    }

    // Desktop adapters must not false-positive as mobile GPUs.
    for desktop in [
        adapter(Backend::Metal, DeviceType::IntegratedGpu, 0x106B, 0x0000, "Apple M4", ""),
        adapter(Backend::Dx12, DeviceType::DiscreteGpu, 0x10DE, 0x2684, "NVIDIA GeForce RTX 4090", ""),
        adapter(Backend::Vulkan, DeviceType::DiscreteGpu, 0x1002, 0x744C, "AMD Radeon RX 7900 XTX", ""),
    ] {
        assert!(!is_mobile_gpu(&desktop), "desktop GPU {} must not classify as mobile", desktop.name);
    }
}

#[test]
fn legacy_intel_dx12_glyph_atlas_and_compact_policies_match_driver_and_device_matrix() {
    use crate::{Backend, DeviceType};

    assert_eq!(DX12_CPU_GLYPH_FILL_ENV, "RUNE_DX12_CPU_GLYPH_FILL");

    let flags = |info: &crate::AdapterInfo| {
        (
            forces_whole_frames(info),
            dx12_disables_sub4byte_t2t_copy(info),
            dx12_uses_cpu_glyph_atlas_fills_with(info, None),
            dx12_disables_compact_glyphs(info),
        )
    };

    // Intel HD 520 on pre-DCH 21.20.16.4550 triggers all four legacy predicates.
    let hd520_old = adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x1916, "Intel(R) HD Graphics 520", "21.20.16.4550");
    assert_eq!(flags(&hd520_old), (true, true, true, true));
    assert!(!dx12_uses_cpu_glyph_atlas_fills_with(&hd520_old, Some(false)));
    assert!(dx12_uses_cpu_glyph_atlas_fills_with(&hd520_old, Some(true)));

    // Haswell with unknown "0.0.0.0" driver still triggers all four via PCI device ID.
    let haswell_unknown = adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x0412, "Intel(R) HD Graphics 4600", "0.0.0.0");
    assert_eq!(flags(&haswell_unknown), (true, true, true, true));

    // Skylake on 26.20.100.x DCH is below the major-31 partial-present floor and triggers all four.
    let hd520_dch26 = adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x1916, "Intel(R) HD Graphics 520", "26.20.100.8141");
    assert_eq!(flags(&hd520_dch26), (true, true, true, true));

    // Iris Xe on 30.0.101.1934 forces whole frames and disables sub-4-byte T2T copy, keeping GPU fills and compact glyphs.
    let iris_xe_30 = adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x9A49, "Intel(R) Iris(R) Xe Graphics", "30.0.101.1934");
    assert_eq!(flags(&iris_xe_30), (true, true, false, false));

    // Skylake on modern 31.0.101.2125 triggers ONLY sub-4-byte T2T copy disablement.
    let hd520_31 = adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x1916, "Intel(R) HD Graphics 520", "31.0.101.2125");
    assert_eq!(flags(&hd520_31), (false, true, false, false));

    // Modern Intel Arc, Lunar Lake Xe2 (including "0.0.0.0" unknown driver), and AMD Radeon 780M stay off all four.
    let arc = adapter(Backend::Dx12, DeviceType::DiscreteGpu, INTEL_VENDOR_ID, 0x56A0, "Intel(R) Arc(TM) A770 Graphics", "32.0.101.6078");
    let xe2 = adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x64A0, "Intel(R) Arc(TM) 140V GPU", "32.0.101.6078");
    let xe2_unknown = adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x64A0, "Intel(R) Arc(TM) 140V GPU", "0.0.0.0");
    let radeon_780m = adapter(Backend::Dx12, DeviceType::IntegratedGpu, 0x1002, 0x15BF, "AMD Radeon(TM) 780M Graphics", "21.20.16.4550");
    for info in [&arc, &xe2, &xe2_unknown, &radeon_780m] {
        assert_eq!(flags(info), (false, false, false, false), "unexpected legacy flag on {} ({})", info.name, info.driver);
    }
    assert!(dx12_uses_cpu_glyph_atlas_fills_with(&arc, Some(true)));

    // Non-DX12 backends ignore DX12 predicates and RUNE_DX12_CPU_GLYPH_FILL overrides.
    let hd520_vk = adapter(Backend::Vulkan, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x1916, "Intel(R) HD Graphics 520", "21.20.16.4550");
    assert_eq!(flags(&hd520_vk), (false, false, false, false));
    assert!(!dx12_uses_cpu_glyph_atlas_fills_with(&hd520_vk, Some(true)));
}

#[test]
fn direct_dx12_driver_info_adapter_shape_matches_wgpu_driver_shape() {
    use crate::{Backend, DeviceType};

    let direct = |device_type: DeviceType, device: u32, name: &str, driver: &str, driver_info: &str| {
        crate::AdapterInfo {
            name: name.into(),
            vendor: INTEL_VENDOR_ID,
            device,
            driver: driver.into(),
            driver_info: driver_info.into(),
            ..crate::AdapterInfo::new(device_type, Backend::Dx12)
        }
    };
    let flags = |info: &crate::AdapterInfo| {
        (
            forces_whole_frames(info),
            dx12_disables_sub4byte_t2t_copy(info),
            dx12_uses_cpu_glyph_atlas_fills_with(info, None),
            dx12_disables_compact_glyphs(info),
        )
    };

    // Real direct_dx12 shape: driver == "", driver_info == "21.20.16.4550" on HD 520.
    let hd520_direct = direct(DeviceType::IntegratedGpu, 0x1916, "Intel(R) HD Graphics 520", "", "21.20.16.4550");
    let hd520_wgpu = adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x1916, "Intel(R) HD Graphics 520", "21.20.16.4550");
    assert_eq!(dx12_driver_version(&hd520_direct), Some([21, 20, 16, 4550]));
    assert_eq!(flags(&hd520_direct), (true, true, true, true));
    assert_eq!(flags(&hd520_direct), flags(&hd520_wgpu));
    assert_eq!(whole_frames_reason(&hd520_direct), Some("legacy intel dx12"));

    // Unknown "0.0.0.0" in driver_info on modern Xe2 must never false-positive.
    let xe2_zero = direct(DeviceType::IntegratedGpu, 0x64A0, "Intel(R) Arc(TM) 140V GPU", "", "0.0.0.0");
    assert_eq!(dx12_driver_version(&xe2_zero), Some([0, 0, 0, 0]));
    assert_eq!(flags(&xe2_zero), (false, false, false, false));

    // Skylake on direct_dx12 driver_info "31.0.101.2125" disables only sub-4-byte T2T copy.
    let hd520_31 = direct(DeviceType::IntegratedGpu, 0x1916, "Intel(R) HD Graphics 520", "", "31.0.101.2125");
    assert_eq!(dx12_driver_version(&hd520_31), Some([31, 0, 101, 2125]));
    assert_eq!(flags(&hd520_31), (false, true, false, false));

    // Skylake on direct_dx12 driver_info "26.20.100.8141" forces whole frames and keeps CPU fills/no T2T/no compact.
    let hd520_26 = direct(DeviceType::IntegratedGpu, 0x1916, "Intel(R) HD Graphics 520", "", "26.20.100.8141");
    assert_eq!(flags(&hd520_26), (true, true, true, true));

    // Non-zero driver_info wins over a placeholder "0.0.0.0" driver string.
    let zero_driver_real_info = direct(DeviceType::IntegratedGpu, 0x1916, "Intel(R) HD Graphics 520", "0.0.0.0", "21.20.16.4550");
    assert_eq!(dx12_driver_version(&zero_driver_real_info), Some([21, 20, 16, 4550]));
    assert_eq!(flags(&zero_driver_real_info), (true, true, true, true));

    // Modern Arc / Xe2 on direct_dx12 driver_info "32.0.101.6078" stay off all four.
    let arc_direct = direct(DeviceType::DiscreteGpu, 0x56A0, "Intel(R) Arc(TM) A770 Graphics", "", "32.0.101.6078");
    let xe2_direct = direct(DeviceType::IntegratedGpu, 0x64A0, "Intel(R) Arc(TM) 140V GPU", "", "32.0.101.6078");
    assert_eq!(flags(&arc_direct), (false, false, false, false));
    assert_eq!(flags(&xe2_direct), (false, false, false, false));
}

#[test]
fn whole_frames_reason_for_build_guards_win10_pre_2004_dx12() {
    use crate::{Backend, DeviceType};

    assert_eq!(MIN_WINDOWS_DX12_PARTIAL_PRESENT_BUILD, 19_041);

    let gtx1070 = adapter(
        Backend::Dx12,
        DeviceType::DiscreteGpu,
        0x10DE,
        0x1B81,
        "NVIDIA GeForce GTX 1070",
        "32.0.15.6636",
    );
    let iris_xe = adapter(
        Backend::Dx12,
        DeviceType::IntegratedGpu,
        INTEL_VENDOR_ID,
        0x9A49,
        "Intel(R) Iris(R) Xe Graphics",
        "31.0.101.5590",
    );
    for info in [&gtx1070, &iris_xe] {
        assert_eq!(whole_frames_reason_for_build(info, None), None);
        assert_eq!(
            whole_frames_reason_for_build(info, Some(18_362)),
            Some("win10 pre-2004 dx12")
        );
        assert_eq!(
            whole_frames_reason_for_build(info, Some(18_363)),
            Some("win10 pre-2004 dx12")
        );
        assert_eq!(
            whole_frames_reason_for_build(info, Some(19_040)),
            Some("win10 pre-2004 dx12")
        );
        assert_eq!(whole_frames_reason_for_build(info, Some(19_041)), None);
        assert_eq!(whole_frames_reason_for_build(info, Some(22_621)), None);
    }

    for backend in [
        Backend::Vulkan,
        Backend::Metal,
        Backend::Gl,
        Backend::BrowserWebGpu,
        Backend::Noop,
    ] {
        let non_dx12 = adapter(
            backend,
            DeviceType::DiscreteGpu,
            0x10DE,
            0x1B81,
            "NVIDIA GeForce GTX 1070",
            "32.0.15.6636",
        );
        assert_eq!(
            whole_frames_reason_for_build(&non_dx12, Some(18_363)),
            None,
            "must not gate non-DX12 backend {backend:?}"
        );
    }

    let warp = adapter(
        Backend::Dx12,
        DeviceType::Cpu,
        0x1414,
        0x008C,
        "Microsoft Basic Render Driver",
        "10.0.18362.1",
    );
    let legacy_intel = adapter(
        Backend::Dx12,
        DeviceType::IntegratedGpu,
        INTEL_VENDOR_ID,
        0x0412,
        "Intel(R) HD Graphics 4600",
        "20.19.15.5126",
    );
    assert_eq!(
        whole_frames_reason_for_build(&warp, Some(18_363)),
        Some("dx12 warp")
    );
    assert_eq!(
        whole_frames_reason_for_build(&legacy_intel, Some(18_363)),
        Some("legacy intel dx12")
    );
}

#[test]
fn nvidia_kepler_nvk_matches_only_kepler_on_mesa_nvk_vulkan() {
    use crate::{Backend, DeviceType};

    // Kepler boundary IDs and representative cards across all five PCI ranges.
    let kepler_ids = [
        (0x0FC0, "NVIDIA GeForce GT 640 (NVK GK107)"),
        (0x0FC6, "NVIDIA GeForce GTX 650 (NVK GK107)"),
        (0x0FFF, "NVIDIA Quadro 410 (NVK GK107)"),
        (0x1000, "NVIDIA GK110 (NVK GK110)"),
        (0x1004, "NVIDIA GeForce GTX 780 (NVK GK110)"),
        (0x102D, "NVIDIA Tesla K80 (NVK GK210)"),
        (0x103F, "NVIDIA GK110GL (NVK GK110)"),
        (0x1180, "NVIDIA GeForce GTX 680 (NVK GK104)"),
        (0x11BF, "NVIDIA GRID K2 (NVK GK104)"),
        (0x11C0, "NVIDIA GeForce GTX 660 (NVK GK106)"),
        (0x11FF, "NVIDIA GK106GL (NVK GK106)"),
        (0x1280, "NVIDIA GeForce GT 635 (NVK GK208)"),
        (0x128B, "NVIDIA GeForce GT 710 (NVK GK208B)"),
        (0x12BF, "NVIDIA GK208 (NVK GK208)"),
    ];
    for (device, name) in kepler_ids {
        assert!(is_nvidia_kepler_device_id(device), "expected Kepler for {device:#06x}");
        let native_vk = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, device, name, "Vulkan");
        assert!(is_nvidia_kepler_nvk(&native_vk), "expected Kepler NVK for {name} ({device:#06x})");
    }

    // Driver-property and driver_info variants (case-insensitive) plus whole-word guard.
    let by_driver = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, 0x0FC6, "NVIDIA GeForce GTX 650", "NVK");
    assert!(is_nvidia_kepler_nvk(&by_driver));
    let by_driver_lower = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, 0x0FC6, "NVIDIA GeForce GTX 650", "nvk");
    assert!(is_nvidia_kepler_nvk(&by_driver_lower));
    let mut by_driver_info = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, 0x0FC6, "NVIDIA GeForce GTX 650", "Vulkan");
    by_driver_info.driver_info = "Mesa 26.0.1 (NVK)".into();
    assert!(is_nvidia_kepler_nvk(&by_driver_info));
    let substring_only = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, 0x0FC6, "NVIDIA GeForce GTX 650 (NVK2)", "envk");
    assert!(!is_nvidia_kepler_nvk(&substring_only));

    // Proprietary NVIDIA driver (native or driver-properties) is never deferred.
    let mut prop_470 = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, 0x0FC6, "NVIDIA GeForce GTX 650", "NVIDIA");
    prop_470.driver_info = "470.256.02".into();
    assert!(!is_nvidia_kepler_nvk(&prop_470));
    let prop_native = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, 0x0FC6, "NVIDIA GeForce GTX 650", "Vulkan");
    assert!(!is_nvidia_kepler_nvk(&prop_native));

    // Non-Vulkan backends and non-NVIDIA vendors never match.
    for backend in [Backend::Dx12, Backend::Gl, Backend::Metal, Backend::BrowserWebGpu, Backend::Noop] {
        let other_backend = adapter(backend, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, 0x0FC6, "NVIDIA GeForce GTX 650 (NVK GK107)", "NVK");
        assert!(!is_nvidia_kepler_nvk(&other_backend), "must not match backend {backend:?}");
    }
    for vendor in [INTEL_VENDOR_ID, 0x1002, 0x10005] {
        let other_vendor = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, vendor, 0x0FC6, "GPU (NVK)", "NVK");
        assert!(!is_nvidia_kepler_nvk(&other_vendor), "must not match vendor {vendor:#06x}");
    }

    // Fermi neighbors and Maxwell+ generations must never match.
    for (device, name) in [
        (0x0FBF, "NVIDIA GF119 (NVK)"),
        (0x1040, "NVIDIA GeForce GT 520 (NVK)"),
        (0x117F, "NVIDIA GF117 (NVK)"),
        (0x1200, "NVIDIA GeForce GTX 560 Ti (NVK)"),
        (0x127F, "NVIDIA GF116 (NVK)"),
        (0x12C0, "NVIDIA Unassigned (NVK)"),
        (0x1340, "NVIDIA GeForce 830M (NVK GM108)"),
        (0x1380, "NVIDIA GeForce GTX 750 Ti (NVK GM107)"),
        (0x13C0, "NVIDIA GeForce GTX 980 (NVK GM204)"),
        (0x1B06, "NVIDIA GeForce GTX 1080 Ti (NVK GP102)"),
        (0x1E04, "NVIDIA GeForce RTX 2080 Ti (NVK TU102)"),
        (0x2206, "NVIDIA GeForce RTX 3080 (NVK GA102)"),
        (0x2684, "NVIDIA GeForce RTX 4090 (NVK AD102)"),
        (0x2C05, "NVIDIA GeForce RTX 5070 Ti (NVK GB203)"),
    ] {
        assert!(!is_nvidia_kepler_device_id(device), "must not treat {device:#06x} ({name}) as Kepler");
        let newer = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, device, name, "NVK");
        assert!(!is_nvidia_kepler_nvk(&newer), "must not defer {name} ({device:#06x})");
    }
}

#[test]
fn disables_spatial_nodes_matches_only_proprietary_nvidia_kepler_vulkan() {
    use crate::{Backend, DeviceType};

    for (device, name) in [
        (0x0FC0, "NVIDIA GK107"),
        (0x0FC6, "NVIDIA GeForce GTX 650"),
        (0x1004, "NVIDIA GeForce GTX 780"),
        (0x1007, "NVIDIA GeForce GTX 780"),
        (0x100A, "NVIDIA GeForce GTX 780 Ti"),
        (0x1180, "NVIDIA GeForce GTX 680"),
        (0x11C0, "NVIDIA GeForce GTX 660"),
        (0x128B, "NVIDIA GeForce GT 710"),
        (0x12BF, "NVIDIA GK208"),
    ] {
        let native = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, device, name, "Vulkan");
        assert!(is_nvidia_kepler_proprietary_vulkan(&native), "expected proprietary Kepler for {name} ({device:#06x})");
        assert!(disables_spatial_nodes(&native), "expected spatial nodes disabled for {name} ({device:#06x})");

        let mut prop = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, device, name, "NVIDIA");
        prop.driver_info = "470.256.02".into();
        assert!(disables_spatial_nodes(&prop));
    }

    // Mesa NVK is excluded (handled separately by `is_nvidia_kepler_nvk`).
    let nvk_name = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, 0x1004, "NVIDIA GeForce GTX 780 (NVK GK110)", "Vulkan");
    assert!(!is_nvidia_kepler_proprietary_vulkan(&nvk_name));
    assert!(!disables_spatial_nodes(&nvk_name));
    let nvk_driver = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, 0x1004, "NVIDIA GeForce GTX 780", "NVK");
    assert!(!disables_spatial_nodes(&nvk_driver));

    // Non-Vulkan backends, non-NVIDIA vendors, Fermi neighbors, and Maxwell+ stay enabled.
    for backend in [Backend::Dx12, Backend::Gl, Backend::Metal, Backend::BrowserWebGpu, Backend::Noop] {
        let other = adapter(backend, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, 0x1004, "NVIDIA GeForce GTX 780", "NVIDIA");
        assert!(!disables_spatial_nodes(&other), "must not match backend {backend:?}");
    }
    for vendor in [INTEL_VENDOR_ID, 0x1002, 0x10005] {
        let other = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, vendor, 0x1004, "GPU", "Vulkan");
        assert!(!disables_spatial_nodes(&other), "must not match vendor {vendor:#06x}");
    }
    for device in [0x0FBF, 0x1040, 0x117F, 0x1200, 0x127F, 0x12C0, 0x1380, 0x13C0, 0x1B06, 0x2684] {
        let other = adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, device, "NVIDIA GPU", "Vulkan");
        assert!(!disables_spatial_nodes(&other), "must not match device {device:#06x}");
    }
}

#[test]
fn macos_intel_cpu_fallback_matches_only_intel_on_macos_13_plus() {
    assert_eq!(MIN_MACOS_INTEL_CPU_FALLBACK_MAJOR, 13);

    // macOS < 13 (including Monterey 12 and unknown 0) stays on Metal for Intel GPUs.
    for major in [0, 10, 11, 12] {
        for has_metal3 in [false, true] {
            assert!(!should_prefer_cpu_for_macos_gpu(major, "Intel Iris Plus Graphics", false, has_metal3));
            assert!(!should_prefer_cpu_for_macos_gpu(major, "Intel(R) UHD Graphics 630", false, has_metal3));
        }
    }

    // macOS >= 13 Intel GPUs (Ice Lake Iris Plus, UHD 630, and legacy Intel HD/Iris) defer to CPU
    // regardless of Metal 3 support (Ice Lake and UHD 630 report MTLGPUFamily::Metal3).
    for major in [13, 14, 15, 26, 27] {
        for name in [
            "Intel Iris Plus Graphics",
            "Intel(R) Iris(TM) Plus Graphics",
            "Intel(R) UHD Graphics 630",
            "Intel UHD Graphics 630",
            "Intel(R) Iris(TM) Graphics 550",
            "Intel(R) HD Graphics 4000",
            "intel uhd graphics 617",
        ] {
            for has_metal3 in [false, true] {
                assert!(
                    should_prefer_cpu_for_macos_gpu(major, name, false, has_metal3),
                    "expected CPU preference on macOS {major} for {name:?} (metal3={has_metal3})",
                );
            }
        }
    }

    // AMD Radeon Pro (Metal 3 and legacy Polaris/Metal 2), Apple Silicon, paravirtual, and
    // non-Intel names remain on Metal on macOS >= 13.
    for major in [13, 14, 15, 26] {
        for has_metal3 in [false, true] {
            for name in [
                "AMD Radeon Pro 5300M",
                "AMD Radeon Pro 5500M",
                "AMD Radeon Pro 560X",
                "AMD Radeon RX 580",
                "Apple Paravirtual device",
                "Scintilla Graphics",
                "",
            ] {
                assert!(
                    !should_prefer_cpu_for_macos_gpu(major, name, false, has_metal3),
                    "must stay on Metal on macOS {major} for {name:?} (metal3={has_metal3})",
                );
            }
            assert!(!should_prefer_cpu_for_macos_gpu(major, "Apple M1", true, has_metal3));
            assert!(!should_prefer_cpu_for_macos_gpu(major, "Apple M4 Max", true, has_metal3));
            assert!(!should_prefer_cpu_for_macos_gpu(major, "Intel Iris Plus Graphics", true, has_metal3));
        }
    }
}

#[test]
fn pick_preferred_macos_metal_index_skips_deferred_intel_when_healthy_gpu_exists() {
    for defer_intel in [false, true] {
        assert_eq!(pick_preferred_macos_metal_index(&[], true, defer_intel), None);
        assert_eq!(pick_preferred_macos_metal_index(&[], false, defer_intel), None);

        // Single Apple Silicon GPU.
        assert_eq!(pick_preferred_macos_metal_index(&[(true, false)], true, defer_intel), Some(0));
        assert_eq!(pick_preferred_macos_metal_index(&[(true, false)], false, defer_intel), Some(0));

        // Dual-GPU MacBookPro16,1 on macOS 12 (< 13): both healthy, honors power preference.
        let healthy_dual = [(true, false), (false, false)];
        assert_eq!(pick_preferred_macos_metal_index(&healthy_dual, true, defer_intel), Some(0));
        assert_eq!(pick_preferred_macos_metal_index(&healthy_dual, false, defer_intel), Some(1));

        // Intel-only on macOS >= 13 (reached via CpuFirst::Off / prefer-gpu): falls back to the only GPU.
        assert_eq!(pick_preferred_macos_metal_index(&[(true, true)], true, defer_intel), Some(0));
        assert_eq!(pick_preferred_macos_metal_index(&[(true, true)], false, defer_intel), Some(0));

        // All-deferred GPUs still honor prefer_integrated regardless of defer_intel.
        assert_eq!(pick_preferred_macos_metal_index(&[(false, true), (true, true)], true, defer_intel), Some(1));
        assert_eq!(pick_preferred_macos_metal_index(&[(false, true), (true, true)], false, defer_intel), Some(0));
    }

    // Dual-GPU MacBookPro16,1 on macOS >= 13 (Intel UHD 630 + AMD Radeon Pro):
    // defer_intel = true (CpuFirst::Auto) picks AMD even for low-power requests;
    // defer_intel = false (explicit opt-out) honors low-power Intel regardless of device order.
    let deferred_dual = [(true, true), (false, false)];
    assert_eq!(pick_preferred_macos_metal_index(&deferred_dual, true, true), Some(1));
    assert_eq!(pick_preferred_macos_metal_index(&deferred_dual, false, true), Some(1));
    assert_eq!(pick_preferred_macos_metal_index(&deferred_dual, true, false), Some(0));
    assert_eq!(pick_preferred_macos_metal_index(&deferred_dual, false, false), Some(1));

    let amd_first = [(false, false), (true, true)];
    assert_eq!(pick_preferred_macos_metal_index(&amd_first, true, true), Some(0));
    assert_eq!(pick_preferred_macos_metal_index(&amd_first, false, true), Some(0));
    assert_eq!(pick_preferred_macos_metal_index(&amd_first, true, false), Some(1));
    assert_eq!(pick_preferred_macos_metal_index(&amd_first, false, false), Some(0));

    // Multiple GPUs honor prefer_integrated within the healthy tier when defer_intel = true,
    // and across the full list when defer_intel = false.
    let mixed = [(true, true), (false, false), (true, false)];
    assert_eq!(pick_preferred_macos_metal_index(&mixed, true, true), Some(2));
    assert_eq!(pick_preferred_macos_metal_index(&mixed, false, true), Some(1));
    assert_eq!(pick_preferred_macos_metal_index(&mixed, true, false), Some(0));
    assert_eq!(pick_preferred_macos_metal_index(&mixed, false, false), Some(1));
}

#[test]
fn macos_intel_defer_override_honors_cpu_first_opt_outs() {
    assert_eq!(CPU_FIRST_ENV, "RUNE_CPU_FIRST");
    assert_eq!(parse_macos_intel_defer_override(None), None);
    for unknown in ["", "   ", "1", "true", "bogus"] {
        assert_eq!(parse_macos_intel_defer_override(Some(unknown)), None, "env={unknown:?}");
        assert!(defer_macos_intel_for(true, Some(unknown)));
        assert!(!defer_macos_intel_for(false, Some(unknown)));
    }
    for auto in ["auto", "AUTO", " Auto "] {
        assert_eq!(parse_macos_intel_defer_override(Some(auto)), Some(true), "env={auto:?}");
        assert!(defer_macos_intel_for(true, Some(auto)));
        assert!(defer_macos_intel_for(false, Some(auto)));
    }
    for opt_out in ["gpu", "GPU", "prefer-gpu", " Prefer-GPU ", "off", "OFF", "0", " 0 ", "only"] {
        assert_eq!(parse_macos_intel_defer_override(Some(opt_out)), Some(false), "env={opt_out:?}");
        assert!(!defer_macos_intel_for(true, Some(opt_out)));
        assert!(!defer_macos_intel_for(false, Some(opt_out)));
    }
    assert!(defer_macos_intel_for(true, None));
    assert!(!defer_macos_intel_for(false, None));
}

#[test]
fn linux_vulkan_qualcomm_disables_compact_glyphs_only_on_linux_vulkan() {
    use crate::{Backend, DeviceType};

    // Real native Vulkan backend shape: driver == "Vulkan", driver_info == "".
    let turnip_x1 = adapter(
        Backend::Vulkan,
        DeviceType::IntegratedGpu,
        QUALCOMM_VENDOR_ID,
        0x0704_0001,
        "Turnip Adreno (TM) X1-85",
        "Vulkan",
    );
    let turnip_a740 = adapter(
        Backend::Vulkan,
        DeviceType::IntegratedGpu,
        QUALCOMM_VENDOR_ID,
        0x0703_0001,
        "Turnip Adreno (TM) 740",
        "Vulkan",
    );
    for info in [&turnip_x1, &turnip_a740] {
        assert!(vulkan_disables_compact_glyphs_for_target(info, true), "{}", info.name);
        assert!(!vulkan_disables_compact_glyphs_for_target(info, false), "{}", info.name);
        assert_eq!(vulkan_disables_compact_glyphs(info), cfg!(target_os = "linux"));
        assert_eq!(disables_compact_glyphs(info), cfg!(target_os = "linux"));
    }

    // Non-Qualcomm Linux Vulkan adapters keep compact glyphs enabled.
    let other_vk = [
        adapter(Backend::Vulkan, DeviceType::DiscreteGpu, 0x1002, 0x744C, "AMD Radeon RX 7900 XTX (RADV)", "Vulkan"),
        adapter(Backend::Vulkan, DeviceType::DiscreteGpu, NVIDIA_VENDOR_ID, 0x2684, "NVIDIA GeForce RTX 4090", "Vulkan"),
        adapter(Backend::Vulkan, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x9A49, "Intel(R) Xe Graphics (TGL GT2)", "Vulkan"),
        adapter(Backend::Vulkan, DeviceType::IntegratedGpu, ARM_VENDOR_ID, 0, "Mali-G610", "Vulkan"),
        adapter(Backend::Vulkan, DeviceType::Cpu, 0x10005, 0, "llvmpipe (LLVM 19.1.0)", "Vulkan"),
    ];
    for info in &other_vk {
        assert!(!vulkan_disables_compact_glyphs_for_target(info, true), "{}", info.name);
        assert!(!vulkan_disables_compact_glyphs_for_target(info, false), "{}", info.name);
        assert!(!disables_compact_glyphs(info), "{}", info.name);
    }

    // Non-Vulkan Qualcomm adapters (e.g. Windows DX12 Adreno X1, GLES) stay enabled.
    let other_backends = [
        adapter(Backend::Dx12, DeviceType::IntegratedGpu, QUALCOMM_VENDOR_ID, 0, "Qualcomm(R) Adreno(TM) X1-85 GPU", "31.0.96.0"),
        adapter(Backend::Gl, DeviceType::IntegratedGpu, QUALCOMM_VENDOR_ID, 0, "FD740", ""),
    ];
    for info in &other_backends {
        assert!(!vulkan_disables_compact_glyphs_for_target(info, true), "{}", info.name);
        assert!(!vulkan_disables_compact_glyphs_for_target(info, false), "{}", info.name);
        assert!(!disables_compact_glyphs(info), "{}", info.name);
    }

    // Combined predicate still disables legacy Intel DX12 adapters.
    let hd520_old = adapter(Backend::Dx12, DeviceType::IntegratedGpu, INTEL_VENDOR_ID, 0x1916, "Intel(R) HD Graphics 520", "21.20.16.4550");
    assert!(!vulkan_disables_compact_glyphs_for_target(&hd520_old, true));
    assert!(disables_compact_glyphs(&hd520_old));
}
