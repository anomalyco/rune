use super::{allow_linux_lazy_gl_for_display, defer_linux_gl_warmup};

#[test]
fn linux_gl_warmup_and_lazy_probe_defer_until_display_handle_is_registered() {
    assert!(defer_linux_gl_warmup(wgpu::Backends::GL, 0));
    assert!(!defer_linux_gl_warmup(wgpu::Backends::GL, 1));
    assert!(!defer_linux_gl_warmup(wgpu::Backends::VULKAN, 0));
    assert!(!defer_linux_gl_warmup(wgpu::Backends::VULKAN, 1));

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
    let mut cache: Vec<((wgpu::Backends, u64), bool, &'static str)> = Vec::new();
    let vk = crate::gpu::health::cached_instance(&mut cache, (wgpu::Backends::VULKAN, 0), false, |_| true, || ("vk", false));
    let gl_headless = crate::gpu::health::cached_instance(&mut cache, (wgpu::Backends::GL, 0), false, |_| true, || ("gl-headless", false));
    let gl_window = crate::gpu::health::cached_instance(&mut cache, (wgpu::Backends::GL, 1), false, |_| true, || ("gl-window", false));
    assert_eq!(vk, "vk");
    assert_eq!(gl_headless, "gl-headless");
    assert_eq!(gl_window, "gl-window");
    assert_eq!(cache.len(), 3);
    // Re-querying returns the exact matching entry without colliding.
    assert_eq!(crate::gpu::health::cached_instance(&mut cache, (wgpu::Backends::VULKAN, 0), false, |_| true, || panic!("cache hit")), "vk");
    assert_eq!(crate::gpu::health::cached_instance(&mut cache, (wgpu::Backends::GL, 1), false, |_| true, || panic!("cache hit")), "gl-window");
}
