use super::{allow_linux_lazy_gl_for_display, defer_linux_gl_warmup};

#[test]
fn linux_gl_warmup_and_lazy_probe_defer_until_display_handle_is_registered() {
    assert!(defer_linux_gl_warmup(rune_gpu::Backends::GL, 0));
    assert!(!defer_linux_gl_warmup(rune_gpu::Backends::GL, 1));
    assert!(!defer_linux_gl_warmup(rune_gpu::Backends::VULKAN, 0));
    assert!(!defer_linux_gl_warmup(rune_gpu::Backends::VULKAN, 1));

    // Pre-display warm-up (presented = true, display_gen = 0) skips lazy GL fallback;
    // once run_app registers the display handle (display_gen > 0) or for headless work
    // (presented = false), lazy GL fallback is allowed.
    assert!(!allow_linux_lazy_gl_for_display(true, 0));
    assert!(allow_linux_lazy_gl_for_display(true, 1));
    assert!(allow_linux_lazy_gl_for_display(false, 0));
    assert!(allow_linux_lazy_gl_for_display(false, 1));
}

#[test]
fn instance_cache_keys_separate_vulkan_and_gl_across_display_generations() {
    let mut cache: Vec<((rune_gpu::Backends, u64), bool, &'static str)> = Vec::new();
    let vk = crate::gpu::health::cached_instance(&mut cache, (rune_gpu::Backends::VULKAN, 0), false, |_| true, || ("vk", false));
    let gl_headless = crate::gpu::health::cached_instance(&mut cache, (rune_gpu::Backends::GL, 0), false, |_| true, || ("gl-headless", false));
    let gl_window = crate::gpu::health::cached_instance(&mut cache, (rune_gpu::Backends::GL, 1), false, |_| true, || ("gl-window", false));
    assert_eq!(vk, "vk");
    assert_eq!(gl_headless, "gl-headless");
    assert_eq!(gl_window, "gl-window");
    assert_eq!(cache.len(), 3);
    // Re-querying returns the exact matching entry without colliding.
    assert_eq!(crate::gpu::health::cached_instance(&mut cache, (rune_gpu::Backends::VULKAN, 0), false, |_| true, || panic!("cache hit")), "vk");
    assert_eq!(crate::gpu::health::cached_instance(&mut cache, (rune_gpu::Backends::GL, 1), false, |_| true, || panic!("cache hit")), "gl-window");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn allow_lazy_software_gl_blocks_automatic_cpu_eligible_and_honors_explicit_overrides() {
    use crate::gpu::fallback::Policy;
    use crate::render::Gpu;

    // Automatic selection with CpuPainter fallback eligible: reject software GL.
    assert!(!Gpu::allow_lazy_software_gl_for(true, Policy::Automatic, None, None));
    assert!(!Gpu::allow_lazy_software_gl_for(true, Policy::Automatic, Some("wgpu"), Some("vulkan")));

    // No CpuPainter fallback eligible (CpuFirst::Off or hard GPU host feature): allow software GL.
    assert!(Gpu::allow_lazy_software_gl_for(false, Policy::Automatic, None, None));

    // Pinned adapter (WGPU_ADAPTER_NAME=llvmpipe): allow software GL.
    assert!(Gpu::allow_lazy_software_gl_for(true, Policy::Pinned, None, None));

    // Explicit RUNE_GPU_BACKEND=gl|gles: allow software GL.
    assert!(Gpu::allow_lazy_software_gl_for(true, Policy::Automatic, Some("gl"), None));
    assert!(Gpu::allow_lazy_software_gl_for(true, Policy::Automatic, Some("GLES"), None));

    // Explicit WGPU_BACKEND=gl|gles|opengl (standalone or comma-separated): allow software GL.
    assert!(Gpu::allow_lazy_software_gl_for(true, Policy::Automatic, None, Some("gl")));
    assert!(Gpu::allow_lazy_software_gl_for(true, Policy::Automatic, None, Some("GLES")));
    assert!(Gpu::allow_lazy_software_gl_for(true, Policy::Automatic, None, Some("opengl")));
    assert!(Gpu::allow_lazy_software_gl_for(true, Policy::Automatic, None, Some("vulkan, gl")));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn hardware_only_fallback_skips_kepler_nvk_under_automatic_policy() {
    use crate::gpu::fallback::Policy;
    use crate::gpu::present_policy::NVIDIA_VENDOR_ID;
    use crate::gpu::{AdapterInfo, Backend, DeviceType};
    use crate::render::Gpu;

    let kepler = AdapterInfo {
        name: "NVIDIA GeForce GTX 650 (NVK GK107)".into(),
        vendor: NVIDIA_VENDOR_ID,
        device: 0x0FC6,
        driver: "Vulkan".into(),
        ..AdapterInfo::new(DeviceType::DiscreteGpu, Backend::Vulkan)
    };
    let kepler_prop = AdapterInfo {
        name: "NVIDIA GeForce GTX 650".into(),
        vendor: NVIDIA_VENDOR_ID,
        device: 0x0FC6,
        driver: "NVIDIA".into(),
        ..AdapterInfo::new(DeviceType::DiscreteGpu, Backend::Vulkan)
    };
    let amd = AdapterInfo {
        name: "AMD Radeon RX 7600".into(),
        vendor: 0x1002,
        device: 0x7480,
        driver: "Vulkan".into(),
        ..AdapterInfo::new(DeviceType::DiscreteGpu, Backend::Vulkan)
    };
    let sw = AdapterInfo { name: "llvmpipe".into(), ..AdapterInfo::new(DeviceType::Cpu, Backend::Vulkan) };
    let list = [kepler, amd, kepler_prop, sw];

    // Automatic hardware-only fallback drops Kepler NVK and software, keeping AMD and proprietary Kepler.
    let mut ordered = vec![0, 1, 2, 3];
    assert!(Gpu::filter_hardware_only_fallbacks(&mut ordered, true, Policy::Automatic, &list, Clone::clone));
    assert_eq!(ordered, vec![1, 2]);

    // When Kepler NVK is the sole fallback, list empties and returns true so caller reports NoHardwareAdapter.
    let mut only_kepler = vec![0];
    assert!(Gpu::filter_hardware_only_fallbacks(&mut only_kepler, true, Policy::Automatic, &list, Clone::clone));
    assert!(only_kepler.is_empty());

    // Pinned policy or non-hardware-only (CpuFirst::Off / hard NeedsGpu) retains Kepler NVK.
    let mut pinned = vec![0, 1];
    assert!(!Gpu::filter_hardware_only_fallbacks(&mut pinned, true, Policy::Pinned, &list, Clone::clone));
    assert_eq!(pinned, vec![0, 1]);
    let mut forced = vec![0, 1];
    assert!(!Gpu::filter_hardware_only_fallbacks(&mut forced, false, Policy::Automatic, &list, Clone::clone));
    assert_eq!(forced, vec![0, 1]);
}
