use super::{
    MetalCapabilities, is_paravirtual_metal_device_name, metal_features, supports_pipeline_cache,
};

const NON_CACHE_BASELINE: crate::types::Features = crate::types::Features::IMMEDIATES
    .union(crate::types::Features::DEPTH32FLOAT_STENCIL8)
    .union(crate::types::Features::DEPTH_CLIP_CONTROL)
    .union(crate::types::Features::CLEAR_TEXTURE)
    .union(crate::types::Features::EXTERNAL_TEXTURE);

#[test]
fn pipeline_cache_requires_apple1_and_explicit_binary_archive_probe() {
    use crate::types::Features as F;

    // Physical Apple Silicon / Apple A-series GPU with successful probe: ON.
    let apple_supported = MetalCapabilities {
        apple1: true,
        mac2: true,
        metal3: true,
        binary_archive: Some(true),
        ..MetalCapabilities::default()
    };
    assert!(supports_pipeline_cache(apple_supported));
    assert!(metal_features(apple_supported).contains(F::PIPELINE_CACHE));

    // Intel/AMD Mac or Intel macOS VM (`apple1 = false`) even if probe says `Some(true)`: OFF.
    let intel_mac2 = MetalCapabilities {
        apple1: false,
        mac2: true,
        binary_archive: Some(true),
        ..MetalCapabilities::default()
    };
    assert!(!supports_pipeline_cache(intel_mac2));
    assert!(!metal_features(intel_mac2).contains(F::PIPELINE_CACHE));
    assert!(metal_features(intel_mac2).contains(NON_CACHE_BASELINE));

    // Paravirtualized GPU or nil/empty `architecture.name` (`binary_archive = Some(false)`): OFF.
    let paravirtual_or_nil_arch = MetalCapabilities {
        apple1: true,
        mac2: true,
        metal3: true,
        binary_archive: Some(false),
        ..MetalCapabilities::default()
    };
    assert!(!supports_pipeline_cache(paravirtual_or_nil_arch));
    assert!(!metal_features(paravirtual_or_nil_arch).contains(F::PIPELINE_CACHE));
    assert!(metal_features(paravirtual_or_nil_arch).contains(NON_CACHE_BASELINE));

    // Unknown / unprobed (`binary_archive = None`) even with `apple1 = true`: fail CLOSED -> OFF.
    let unprobed_apple = MetalCapabilities {
        apple1: true,
        mac2: true,
        metal3: true,
        binary_archive: None,
        ..MetalCapabilities::default()
    };
    assert!(!supports_pipeline_cache(unprobed_apple));
    assert!(!metal_features(unprobed_apple).contains(F::PIPELINE_CACHE));

    // Default / unprobed capabilities: fail CLOSED -> OFF.
    let default_caps = MetalCapabilities::default();
    assert_eq!(default_caps.binary_archive, None);
    assert!(!supports_pipeline_cache(default_caps));
    assert!(!metal_features(default_caps).contains(F::PIPELINE_CACHE));
}

#[test]
fn paravirtual_metal_device_name_detection() {
    assert!(is_paravirtual_metal_device_name("Apple Paravirtual device"));
    assert!(is_paravirtual_metal_device_name("Apple Paravirtual device GPU"));
    assert!(is_paravirtual_metal_device_name("APPLE PARAVIRTUAL DEVICE"));
    assert!(is_paravirtual_metal_device_name("paravirtual"));

    assert!(!is_paravirtual_metal_device_name("Apple M4 Pro"));
    assert!(!is_paravirtual_metal_device_name("Apple M1"));
    assert!(!is_paravirtual_metal_device_name("Intel(R) Iris(TM) Plus Graphics"));
    assert!(!is_paravirtual_metal_device_name(""));
}
