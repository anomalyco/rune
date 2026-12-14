use super::{MetalCapabilities, metal_features, supports_pipeline_cache};

const NON_CACHE_BASELINE: wgpu::Features = wgpu::Features::IMMEDIATES
    .union(wgpu::Features::DEPTH32FLOAT_STENCIL8)
    .union(wgpu::Features::DEPTH_CLIP_CONTROL)
    .union(wgpu::Features::CLEAR_TEXTURE)
    .union(wgpu::Features::EXTERNAL_TEXTURE);

#[test]
fn pipeline_cache_gates_on_binary_archive_and_architecture_probe() {
    use wgpu::Features as F;

    // Default / unprobed (pre-macOS 13 or proxy without `architecture` selector): fallback true.
    let unprobed = MetalCapabilities::default();
    assert_eq!(unprobed.binary_archive, None);
    assert!(supports_pipeline_cache(unprobed));
    assert!(metal_features(unprobed).contains(F::PIPELINE_CACHE));

    // Explicitly supported (selector present and non-nil `architecture`).
    let supported = MetalCapabilities {
        mac2: true,
        metal3: true,
        binary_archive: Some(true),
        ..MetalCapabilities::default()
    };
    assert!(supports_pipeline_cache(supported));
    assert!(metal_features(supported).contains(F::PIPELINE_CACHE));

    // Explicitly unsupported (`-[MTLDevice architecture]` returned nil on Intel / paravirtualized
    // macOS GPU, or `newBinaryArchiveWithDescriptor:error:` selector unavailable): must NOT
    // advertise `PIPELINE_CACHE` even on a `Mac2` / `Metal3` device.
    let nil_architecture = MetalCapabilities {
        apple1: true,
        mac2: true,
        metal3: true,
        binary_archive: Some(false),
        ..MetalCapabilities::default()
    };
    assert!(!supports_pipeline_cache(nil_architecture));
    assert!(!metal_features(nil_architecture).contains(F::PIPELINE_CACHE));
    // Other baseline features remain unaffected.
    assert!(metal_features(nil_architecture).contains(NON_CACHE_BASELINE));
}
