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
