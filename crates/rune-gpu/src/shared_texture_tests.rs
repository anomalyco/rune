use crate::TextureDescriptor;
use crate::types::{Extent3d, TextureDimension, TextureFormat, TextureUsages};

use super::{
    device_supports_shared_textures, device_supports_shared_textures_for, is_paravirtual_device,
    is_simulator_device, use_shared_texture,
};

fn desc(
    format: TextureFormat,
    usage: TextureUsages,
    sample_count: u32,
) -> TextureDescriptor<'static> {
    TextureDescriptor {
        label: None,
        size: Extent3d { width: 2048, height: 128, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count,
        dimension: TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    }
}

#[test]
fn paravirtual_device_names_are_detected() {
    assert!(is_paravirtual_device("Apple Paravirtual device"));
    assert!(is_paravirtual_device("Apple Paravirtual device GPU"));
    assert!(is_paravirtual_device("APPLE PARAVIRTUAL DEVICE"));
    assert!(is_paravirtual_device("paravirtual"));

    assert!(!is_paravirtual_device("Apple M1"));
    assert!(!is_paravirtual_device("Apple M4 Max"));
    assert!(!is_paravirtual_device("AMD Radeon Pro 5500M"));
    assert!(!is_paravirtual_device("Intel(R) Iris(TM) Plus Graphics"));
    assert!(!is_paravirtual_device("Apple"));
    assert!(!is_paravirtual_device(""));
}

#[test]
fn simulator_device_names_are_detected() {
    assert!(is_simulator_device("Apple iOS simulator GPU"));
    assert!(is_simulator_device("Apple tvOS simulator GPU"));
    assert!(is_simulator_device("Apple visionOS simulator GPU"));
    assert!(is_simulator_device("APPLE IOS SIMULATOR GPU"));
    assert!(is_simulator_device("simulator"));

    assert!(!is_simulator_device("Apple M1"));
    assert!(!is_simulator_device("Apple M4 Max"));
    assert!(!is_simulator_device("Apple A18 Pro GPU"));
    assert!(!is_simulator_device("Apple GPU"));
    assert!(!is_simulator_device("Apple Paravirtual device"));
    assert!(!is_simulator_device("Apple"));
    assert!(!is_simulator_device(""));
}

#[test]
fn paravirtual_devices_do_not_use_shared_textures_even_with_apple_family() {
    assert!(
        !device_supports_shared_textures(true, "Apple Paravirtual device"),
        "paravirtual Metal GPU must keep Private textures even though it reports Apple1..Apple5"
    );
    assert!(
        !device_supports_shared_textures(true, "Apple Paravirtual device GPU"),
        "paravirtual GPU variant must keep Private textures"
    );
    assert!(
        !device_supports_shared_textures(false, "Apple Paravirtual device"),
        "non-Apple-family paravirtual GPU must keep Private textures"
    );
    assert_eq!(
        device_supports_shared_textures(true, "Apple M1"),
        !cfg!(target_abi = "sim"),
        "physical Apple Silicon keeps Shared textures outside simulator targets"
    );
    assert_eq!(
        device_supports_shared_textures(true, "Apple M4 Max"),
        !cfg!(target_abi = "sim"),
        "physical Apple Silicon keeps Shared textures outside simulator targets"
    );
    assert!(
        !device_supports_shared_textures(false, "Intel(R) Iris(TM) Plus Graphics"),
        "Intel integrated GPU stays Private"
    );
    assert!(
        !device_supports_shared_textures(false, "AMD Radeon Pro 5500M"),
        "discrete AMD GPU stays Private"
    );
}

#[test]
fn simulator_targets_and_devices_do_not_use_shared_textures_even_with_apple_family() {
    assert!(
        !device_supports_shared_textures(true, "Apple iOS simulator GPU"),
        "iOS Simulator Metal GPU must keep Private textures even though it reports Apple1+"
    );
    assert!(
        !device_supports_shared_textures(true, "Apple tvOS simulator GPU"),
        "tvOS Simulator Metal GPU must keep Private textures"
    );
    assert!(
        !device_supports_shared_textures(true, "Apple visionOS simulator GPU"),
        "visionOS Simulator Metal GPU must keep Private textures"
    );
    assert!(
        !device_supports_shared_textures(false, "Apple iOS simulator GPU"),
        "non-Apple-family simulator GPU must keep Private textures"
    );
    assert!(
        !device_supports_shared_textures_for(true, "Apple M4", true),
        "simulator targets (`target_abi = \"sim\"`) must keep Private textures regardless of device name"
    );
    assert!(
        !device_supports_shared_textures_for(true, "Apple GPU", true),
        "simulator targets must keep Private textures even with generic Apple GPU names"
    );
    assert!(
        !device_supports_shared_textures_for(true, "Apple iOS simulator GPU", false),
        "simulator device names must keep Private textures even on non-simulator targets"
    );
    assert!(
        device_supports_shared_textures_for(true, "Apple A18 Pro GPU", false),
        "physical iOS Apple Silicon GPUs keep Shared textures"
    );
    assert!(
        device_supports_shared_textures_for(true, "Apple M4", false),
        "physical macOS Apple Silicon GPUs keep Shared textures"
    );
}

#[test]
fn sampled_atlases_follow_device_shared_texture_support() {
    use TextureUsages as U;

    let glyph_atlas = desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST, 1);
    let windfoil_atlas = desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT, 1);
    let image_atlas = desc(TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST, 1);
    let outline_store = desc(TextureFormat::Rgba32Uint, U::TEXTURE_BINDING | U::COPY_DST, 1);
    let stand_in = desc(TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING, 1);
    let astc_srgb = desc(
        TextureFormat::Astc {
            block: crate::types::AstcBlock::B4x4,
            channel: crate::types::AstcChannel::UnormSrgb,
        },
        U::TEXTURE_BINDING | U::COPY_DST,
        1,
    );
    let bc7_srgb = desc(TextureFormat::Bc7RgbaUnormSrgb, U::TEXTURE_BINDING | U::COPY_DST, 1);

    let apple_silicon = device_supports_shared_textures_for(true, "Apple M4", false);
    let paravirtual = device_supports_shared_textures_for(true, "Apple Paravirtual device", false);
    let ios_simulator_name =
        device_supports_shared_textures_for(true, "Apple iOS simulator GPU", false);
    let ios_simulator_target = device_supports_shared_textures_for(true, "Apple GPU", true);

    for sampled in [&glyph_atlas, &windfoil_atlas, &image_atlas, &outline_store, &stand_in, &astc_srgb, &bc7_srgb] {
        assert!(use_shared_texture(apple_silicon, sampled));
        assert!(!use_shared_texture(paravirtual, sampled));
        assert!(!use_shared_texture(ios_simulator_name, sampled));
        assert!(!use_shared_texture(ios_simulator_target, sampled));
    }

    // Colour render targets, pure GPU R8 render targets, storage, copy-source, multisampled,
    // non-2D renderable R8, and depth-stencil textures always stay Private.
    let r8_3d_render = TextureDescriptor {
        dimension: TextureDimension::D3,
        ..desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT, 1)
    };
    let always_private = [
        desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::RENDER_ATTACHMENT, 1),
        desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT | U::COPY_SRC, 1),
        desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT | U::STORAGE_BINDING, 1),
        desc(TextureFormat::R8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT, 4),
        r8_3d_render,
        desc(TextureFormat::Rgba8Unorm, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_DST, 1),
        desc(TextureFormat::Bgra8Unorm, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_DST, 1),
        desc(TextureFormat::Bgra8Unorm, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_SRC, 1),
        desc(TextureFormat::Rgba16Float, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_DST, 1),
        desc(TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::STORAGE_BINDING, 1),
        desc(TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST | U::COPY_SRC, 1),
        desc(
            TextureFormat::Astc {
                block: crate::types::AstcBlock::B4x4,
                channel: crate::types::AstcChannel::UnormSrgb,
            },
            U::TEXTURE_BINDING | U::COPY_DST | U::COPY_SRC,
            1,
        ),
        desc(TextureFormat::Bc7RgbaUnormSrgb, U::TEXTURE_BINDING | U::COPY_DST | U::COPY_SRC, 1),
        desc(TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST, 4),
        desc(TextureFormat::Depth32Float, U::TEXTURE_BINDING | U::COPY_DST, 1),
        desc(TextureFormat::Depth24PlusStencil8, U::TEXTURE_BINDING | U::COPY_DST, 1),
        desc(TextureFormat::Stencil8, U::TEXTURE_BINDING | U::COPY_DST, 1),
    ];
    for private in &always_private {
        assert!(!use_shared_texture(apple_silicon, private));
        assert!(!use_shared_texture(paravirtual, private));
        assert!(!use_shared_texture(ios_simulator_name, private));
        assert!(!use_shared_texture(ios_simulator_target, private));
    }
}
