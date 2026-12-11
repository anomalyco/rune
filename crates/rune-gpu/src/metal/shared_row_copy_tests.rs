//! Tests for direct `MTLStorageMode::Shared` texture row copy on Apple Silicon (#3806, #6107).

use wgpu::TextureUsages as U;

use super::bench::gpu;
use super::resource::MetalTexture;
use super::shared_lazy_tests::{
    LoadHarness, enable_shared_textures, fill_rgba, make_2d, pollute_subresource,
    read_rgba_texture, shared_of,
};

/// Growing an Apple Silicon `MTLStorageMode::Shared` image shelf texture (no `COPY_SRC`) copies
/// rows `0..old_h` directly via `getBytes` + `replaceRegion` and zeroes grown tail rows
/// `old_h..new_h` with 0 `MTLBlitCommandEncoder`s (#3806, #6107).
#[test]
fn shared_texture_row_copy_grows_without_blit_encoder_or_copy_src() {
    let (device, queue) = gpu();
    if !enable_shared_textures(&device) { return; }
    let shared = shared_of(&device);
    let staging = rune_staging::Staging::new(&device, &queue);
    let harness = LoadHarness::new(&device);

    let old = make_2d(&device, (64, 64), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    let grown = make_2d(&device, (64, 128), 1, wgpu::TextureFormat::Rgba8Unorm, U::TEXTURE_BINDING | U::COPY_DST);
    assert!(old.as_custom::<MetalTexture>().unwrap().raw.is_shared());
    assert!(grown.as_custom::<MetalTexture>().unwrap().raw.is_shared());
    assert!(!old.usage().contains(U::COPY_SRC));

    let fill = fill_rgba(64, 64, [210, 60, 90, 255]);
    staging.write_texture_rect(&old, 0, 0, 64, 64, &fill);
    pollute_subresource(&grown, 0, 0, 0xEE);

    let blits_before = shared.blit_encoders();
    assert!(
        staging.try_copy_texture_rows(&old, &grown, 64),
        "Shared-to-Shared row copy must succeed without COPY_SRC"
    );
    assert_eq!(
        shared.blit_encoders(),
        blits_before,
        "Shared shelf growth copy must open 0 MTLBlitCommandEncoders (#3806)"
    );
    assert!(
        !grown.as_custom::<MetalTexture>().unwrap().raw.lazy_init.as_ref().unwrap().has_uninit(),
        "grown mip 0 must be marked initialized"
    );

    let target = make_2d(&device, (64, 128), 1, wgpu::TextureFormat::Rgba8Unorm, U::RENDER_ATTACHMENT | U::COPY_SRC);
    let target_view = target.create_view(&Default::default());
    let group = harness.bind_mip(&device, &grown, 0);
    let mut enc = device.create_command_encoder(&Default::default());
    harness.draw(&mut enc, &target_view, &group);
    queue.submit([enc.finish()]);

    let px = read_rgba_texture(&device, &queue, &target);
    assert_eq!(&px[0..4], &[210, 60, 90, 255], "copied top row must preserve pixels");
    let row63 = 63 * 64 * 4;
    assert_eq!(&px[row63..row63 + 4], &[210, 60, 90, 255], "copied last old row must preserve pixels");
    let row64 = 64 * 64 * 4;
    assert_eq!(&px[row64..row64 + 4], &[0, 0, 0, 0], "newly grown tail rows must be zeroed");
    let last = 127 * 64 * 4;
    assert_eq!(&px[last..last + 4], &[0, 0, 0, 0], "final grown row must be zeroed");
}
