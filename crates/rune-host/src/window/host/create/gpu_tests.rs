//! Unit tests for `Host::create_gpu` pure fallback decisions.

use std::cell::Cell;

use super::{should_fallback_x11_software_vulkan_to_cpu, x11_software_vulkan_fallback_kind};
use crate::gpu::fallback::{Failure, Policy};
use crate::window::CpuFirst;

fn adapter(
    backend: rune_gpu::Backend,
    device_type: rune_gpu::DeviceType,
    name: &str,
    driver: &str,
) -> rune_gpu::AdapterInfo {
    rune_gpu::AdapterInfo {
        name: name.into(),
        driver: driver.into(),
        ..rune_gpu::AdapterInfo::new(device_type, backend)
    }
}

#[test]
fn x11_software_vulkan_without_dri3_falls_back_to_cpu() {
    let llvmpipe = adapter(
        rune_gpu::Backend::Vulkan,
        rune_gpu::DeviceType::Cpu,
        "llvmpipe (LLVM 15.0.6, 256 bits)",
        "llvmpipe",
    );
    let other_typed_lavapipe = adapter(
        rune_gpu::Backend::Vulkan,
        rune_gpu::DeviceType::Other,
        "lavapipe",
        "Mesa",
    );

    for visible in [true, false] {
        let can_open_cpu = CpuFirst::linux_can_open_on_cpu(visible, false);
        for mode in [CpuFirst::Auto, CpuFirst::Gpu, CpuFirst::Only] {
            for info in [&llvmpipe, &other_typed_lavapipe] {
                assert!(
                    should_fallback_x11_software_vulkan_to_cpu(
                        true,
                        false,
                        mode,
                        can_open_cpu,
                        false,
                        true,
                        Policy::Automatic,
                        info,
                        || Some(false),
                    ),
                    "expected fallback for visible={visible} mode={mode:?} adapter={}",
                    info.name,
                );
            }
            // DRI3 present and unknown/unprobed DRI3 keep the Vulkan adapter.
            for dri3 in [Some(true), None] {
                assert!(
                    !should_fallback_x11_software_vulkan_to_cpu(
                        true,
                        false,
                        mode,
                        can_open_cpu,
                        false,
                        true,
                        Policy::Automatic,
                        &llvmpipe,
                        || dri3,
                    ),
                    "unexpected fallback for visible={visible} mode={mode:?} dri3={dri3:?}",
                );
            }
        }
    }
}

#[test]
fn x11_software_vulkan_fallback_excludes_other_cases_without_probing_dri3() {
    let llvmpipe = adapter(
        rune_gpu::Backend::Vulkan,
        rune_gpu::DeviceType::Cpu,
        "llvmpipe (LLVM 15.0.6, 256 bits)",
        "llvmpipe",
    );
    let nvidia_hw = adapter(
        rune_gpu::Backend::Vulkan,
        rune_gpu::DeviceType::DiscreteGpu,
        "NVIDIA GeForce RTX 4070",
        "NVIDIA",
    );
    let radv_igpu = adapter(
        rune_gpu::Backend::Vulkan,
        rune_gpu::DeviceType::IntegratedGpu,
        "AMD Radeon Graphics (RADV)",
        "radv",
    );
    let virt_gpu = adapter(
        rune_gpu::Backend::Vulkan,
        rune_gpu::DeviceType::VirtualGpu,
        "Virtio-GPU Venus",
        "venus",
    );
    let sw_gl = adapter(
        rune_gpu::Backend::Gl,
        rune_gpu::DeviceType::Cpu,
        "llvmpipe",
        "llvmpipe",
    );
    let sw_dx12 = adapter(
        rune_gpu::Backend::Dx12,
        rune_gpu::DeviceType::Cpu,
        "Microsoft Basic Render Driver",
        "",
    );

    let probes = Cell::new(0usize);
    let probe = || {
        probes.set(probes.get() + 1);
        Some(false)
    };

    // Hardware Vulkan adapters (including NVIDIA, which presents without DRI3) stay on Vulkan.
    for hw in [&nvidia_hw, &radv_igpu, &virt_gpu] {
        assert!(!should_fallback_x11_software_vulkan_to_cpu(
            true, false, CpuFirst::Auto, true, false, true, Policy::Automatic, hw, probe,
        ));
    }
    // Non-Vulkan software adapters are unaffected.
    for other in [&sw_gl, &sw_dx12] {
        assert!(!should_fallback_x11_software_vulkan_to_cpu(
            true, false, CpuFirst::Auto, true, false, true, Policy::Automatic, other, probe,
        ));
    }
    // `CpuFirst::Off` and pinned `WGPU_ADAPTER_NAME` never fall back.
    assert!(!should_fallback_x11_software_vulkan_to_cpu(
        true, false, CpuFirst::Off, true, false, true, Policy::Automatic, &llvmpipe, probe,
    ));
    assert!(!should_fallback_x11_software_vulkan_to_cpu(
        true, false, CpuFirst::Auto, true, false, true, Policy::Pinned, &llvmpipe, probe,
    ));
    // Opaque windows, Wayland, ineligible CPU open, disabled `cpu-boot`, and terminal policy stay.
    assert!(!should_fallback_x11_software_vulkan_to_cpu(
        true, false, CpuFirst::Auto, true, false, false, Policy::Automatic, &llvmpipe, probe,
    ));
    assert!(!should_fallback_x11_software_vulkan_to_cpu(
        true, false, CpuFirst::Auto, true, true, true, Policy::Automatic, &llvmpipe, probe,
    ));
    assert!(!should_fallback_x11_software_vulkan_to_cpu(
        true, false, CpuFirst::Auto, false, false, true, Policy::Automatic, &llvmpipe, probe,
    ));
    assert!(!should_fallback_x11_software_vulkan_to_cpu(
        false, false, CpuFirst::Auto, true, false, true, Policy::Automatic, &llvmpipe, probe,
    ));
    assert!(!should_fallback_x11_software_vulkan_to_cpu(
        true, true, CpuFirst::Auto, true, false, true, Policy::Automatic, &llvmpipe, probe,
    ));

    assert_eq!(probes.get(), 0, "DRI3 must not be queried when an earlier guard rejects fallback");
}

#[test]
fn x11_software_vulkan_fallback_kind_promotes_only_non_stop_errors() {
    assert_eq!(
        x11_software_vulkan_fallback_kind(Failure::SurfaceRefused, true),
        Failure::SurfaceUnsupported,
    );
    assert_eq!(
        x11_software_vulkan_fallback_kind(Failure::ShaderRejected, true),
        Failure::SurfaceUnsupported,
    );
    assert_eq!(
        x11_software_vulkan_fallback_kind(Failure::SurfaceRefused, false),
        Failure::SurfaceRefused,
    );
    assert_eq!(
        x11_software_vulkan_fallback_kind(Failure::OutOfMemory, true),
        Failure::OutOfMemory,
    );
    assert_eq!(
        x11_software_vulkan_fallback_kind(Failure::DeviceLost, true),
        Failure::DeviceLost,
    );
}
