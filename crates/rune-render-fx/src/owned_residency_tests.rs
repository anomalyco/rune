//! Regression tests for sole-owned GPU texture/buffer lifecycle across renderer resizes,
//! idle trims, glyph atlas growth, multi-mip vs shelf image unbinds, backdrop blur pyramids,
//! and `Offscreen::into_texture` ownership transfer (#6560).

#![forbid(unsafe_code)]

#[allow(unused_imports)]
use crate::RendererFxAccessExt as _;
use std::collections::HashMap;
use std::sync::Arc;

use bytemuck::Zeroable;
use rune_text::Atlas;

use crate::upload::ImageSlotTexture;
use crate::{
    ATLAS_PAGE0_START_ROWS, ImageAtlas, Instance, KIND_BACKDROP_BLUR, KIND_LAYER_END, KIND_RECT,
    LayerSpec, NO_CLIP, OFFSCREEN_FORMAT, Offscreen, Renderer,
};

fn test_gpu() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    #[cfg(target_os = "windows")]
    {
        desc.backends = rune_gpu::Backends::DX12;
    }
    desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
    let instance = rune_gpu::Instance::new(desc);
    let pick = match rune_gpu::pick::pick(&instance, None, false) {
        Ok(pick) => pick,
        Err(err) => {
            rune_gpu::skip_test_without_gpu(&err);
            return None;
        }
    };
    let limits = rune_gpu::Limits::downlevel_defaults()
        .using_resolution(pick.adapter.limits())
        .using_alignment(pick.adapter.limits());
    let (device, queue) =
        rune_core::task::block_on(pick.adapter.request_device(&rune_gpu::DeviceDescriptor {
            label: Some("rune-render-owned-residency-test"),
            required_features: rune_gpu::backend::free_features(&pick.adapter),
            required_limits: limits,
            memory_hints: rune_gpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .ok()?;
    Some((device, queue))
}

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn layer_end() -> Instance {
    Instance {
        params: [0.0, KIND_LAYER_END, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn backdrop_blur_inst(rect: [f32; 4], sigma: f32) -> Instance {
    Instance {
        rect,
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[test]
fn renderer_resize_trim_pyramid_atlas_and_offscreen_into_texture() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_gpu() else { return };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let images = ImageAtlas::default();
    let mut resident = HashMap::new();

    // 1. Isolated layer target + backdrop blur pyramid allocation, resize, and idle release.
    let frame1 = [
        rect_inst([0.0, 0.0, 128.0, 128.0], [0.2, 0.4, 0.8, 1.0]),
        Instance::begin_layer(
            [8.0, 8.0, 64.0, 64.0],
            [8.0, 8.0, 72.0, 72.0],
            LayerSpec { opacity: 0.75, ..LayerSpec::default() },
        ),
        rect_inst([12.0, 12.0, 48.0, 48.0], [0.9, 0.3, 0.2, 1.0]),
        layer_end(),
        backdrop_blur_inst([16.0, 16.0, 80.0, 64.0], 8.0),
    ];
    let target1 = Offscreen::new(&device, 128, 128);
    renderer.prepare(&device, &queue, &mut atlas, &frame1, (128, 128));
    assert!(renderer.layers_fx().targets.iter().any(Option::is_some));
    let blur = renderer.backdrop_blur_fx().expect("backdrop blur allocated");
    let pyr1 = blur.pyramid.as_ref().expect("backdrop blur pyramid allocated");
    assert!(pyr1._down_texture.width() > 0 && pyr1._up_texture.width() > 0);
    assert_eq!(blur._dummy_texture.width(), 1);
    let pyr1_gen = pyr1.generation;

    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target1.view, [0.0, 0.0, 0.0, 1.0]);
    renderer.submit(&queue, enc);

    // Resize both the isolated layer and backdrop blur region so old targets & pyramid textures replace.
    let frame2 = [
        rect_inst([0.0, 0.0, 256.0, 256.0], [0.2, 0.4, 0.8, 1.0]),
        Instance::begin_layer(
            [8.0, 8.0, 180.0, 180.0],
            [8.0, 8.0, 188.0, 188.0],
            LayerSpec { opacity: 0.75, ..LayerSpec::default() },
        ),
        rect_inst([16.0, 16.0, 140.0, 140.0], [0.9, 0.3, 0.2, 1.0]),
        layer_end(),
        backdrop_blur_inst([16.0, 16.0, 200.0, 192.0], 12.0),
    ];
    let target2 = Offscreen::new(&device, 256, 256);
    renderer.prepare(&device, &queue, &mut atlas, &frame2, (256, 256));
    let pyr2_gen = renderer
        .backdrop_blur_fx()
        .and_then(|b| b.pyramid.as_ref())
        .expect("resized pyramid allocated")
        .generation;
    assert_ne!(pyr1_gen, pyr2_gen, "resized blur should replace pyramid textures");

    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target2.view, [0.0, 0.0, 0.0, 1.0]);
    renderer.submit(&queue, enc);

    // 2. Grow glyph atlas page 0 past `ATLAS_PAGE0_START_ROWS` and verify replacement + idle give_back.
    assert_eq!(renderer.atlas.height(), ATLAS_PAGE0_START_ROWS);
    let target_rows = ATLAS_PAGE0_START_ROWS * 2;
    atlas.ensure_page_rows(0, target_rows);
    let mask = vec![255u8; 8 * 8];
    atlas.write_cpu_fill(0, [1, ATLAS_PAGE0_START_ROWS, 8, 8], &mask);
    renderer.prepare(&device, &queue, &mut atlas, &frame2[..1], (256, 256));
    assert!(renderer.atlas.height() >= target_rows, "glyph atlas should grow");

    // Trim & full give_back drop layer targets, backdrop copies, and blur pyramid cleanly.
    renderer.give_back_evicting_active(&mut resident, &images);
    assert!(renderer.layers_fx().targets.iter().all(Option::is_none));
    assert!(renderer.backdrops.is_empty());
    assert!(
        renderer
            .backdrop_blur_fx()
            .is_none_or(|b| b.pyramid.is_none()),
        "give_back should drop backdrop blur pyramid",
    );

    // 3. `Offscreen::into_texture()` must return a live texture without destroying it.
    let off = Offscreen::new(&device, 32, 32);
    let live_tex = off.into_texture();
    let live_view = live_tex.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let _pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("live into_texture check"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &live_view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::GREEN),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }
    queue.submit([enc.finish()]);
    rune_gpu::health::poll(&device, rune_gpu::PollType::wait_indefinitely()).expect("poll device");
}

#[test]
fn image_slot_ownership_distinguishes_shelf_owned_from_shared_multimip_siblings() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_gpu() else { return };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let mut images = ImageAtlas::default();

    // Shelf RGBA8 page (`Pixels::from_rgba`) -> `ImageSlotTexture::Owned`.
    let shelf_px = rune_image::Pixels::from_rgba(32, 32, vec![180u8; 32 * 32 * 4]);
    let shelf_placed = images.place(&shelf_px, [32.0, 32.0]).expect("shelf place");

    // Multi-mip standalone image (`ImageCache::rgba`) placed at two mip levels -> two
    // `ImageSlotTexture::Shared` sibling pages sharing one `BlockGpuTexture` (`OwnedTexture`).
    let cache = rune_image::ImageCache::new(Arc::new(|| {}));
    let large = cache.rgba(512, 512, vec![220u8; 512 * 512 * 4]);
    assert!(large.wait().is_ok());
    let mip_hi = images
        .place(large.pixels(), [512.0, 512.0])
        .expect("standalone mip 0");
    let mip_lo = images
        .place(large.pixels(), [128.0, 128.0])
        .expect("standalone lower mip");

    renderer.upload_images(&device, &queue, &mut images);

    assert!(
        matches!(
            renderer.images.get(shelf_placed.page).and_then(Option::as_ref),
            Some((ImageSlotTexture::Owned(_), _))
        ),
        "unshared shelf RGBA8 page should be ImageSlotTexture::Owned",
    );

    if mip_hi.page != mip_lo.page
        && images.pages[mip_hi.page].standalone_meta().is_some()
        && images.pages[mip_lo.page].standalone_meta().is_some()
    {
        assert!(matches!(
            renderer.images[mip_hi.page].as_ref(),
            Some((ImageSlotTexture::Shared(_), _))
        ));
        assert!(matches!(
            renderer.images[mip_lo.page].as_ref(),
            Some((ImageSlotTexture::Shared(_), _))
        ));
        let source_id = images.pages[mip_hi.page].standalone_meta().unwrap().source_id;
        assert_eq!(
            renderer
                .uploads
                .block_images
                .standalone_textures
                .get(&source_id)
                .map(|st| st.ref_count),
            Some(2),
        );

        // Unbinding the first sibling keeps the shared `OwnedTexture` alive (`ref_count == 1`).
        assert!(renderer.unbind_image_page(mip_hi.page, &images));
        assert_eq!(
            renderer
                .uploads
                .block_images
                .standalone_textures
                .get(&source_id)
                .map(|st| st.ref_count),
            Some(1),
        );

        // Unbinding the final sibling drops the `BlockGpuTexture` and its sole `OwnedTexture`.
        assert!(renderer.unbind_image_page(mip_lo.page, &images));
        assert!(
            !renderer
                .uploads
                .block_images
                .standalone_textures
                .contains_key(&source_id),
        );
    }

    assert!(renderer.unbind_image_page(shelf_placed.page, &images));
    assert!(renderer.images[shelf_placed.page].is_none());
}

#[test]
fn renderer_asymmetric_clipped_rect_orientation_and_readback() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_gpu() else { return };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let target = Offscreen::new(&device, 128, 128);
    let inst = [Instance {
        rect: [24.0, 32.0, 56.0, 40.0],
        fill: [1.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: [28.0, 36.0, 72.0, 64.0],
        ..Zeroable::zeroed()
    }];
    renderer.prepare(&device, &queue, &mut atlas, &inst, (128, 128));
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [1.0, 1.0, 1.0, 1.0]);
    target.copy(&mut enc);
    renderer.submit(&queue, enc);

    let pixels = target.read(&device);
    assert_eq!(pixels.len(), 128 * 128 * 4);
    let mut red_count = 0usize;
    for y in 0..128usize {
        for x in 0..128usize {
            let off = (y * 128 + x) * 4;
            let px = &pixels[off..off + 4];
            if (36..64).contains(&y) && (28..72).contains(&x) {
                assert_eq!(px, &[255, 0, 0, 255], "expected red at ({x}, {y}), got {px:?}");
                red_count += 1;
            } else if (64..96).contains(&y) {
                assert_eq!(
                    px,
                    &[255, 255, 255, 255],
                    "expected white in vertically mirrored band at ({x}, {y}), got {px:?}",
                );
            } else {
                assert_eq!(
                    px,
                    &[255, 255, 255, 255],
                    "expected white outside clipped rect at ({x}, {y}), got {px:?}",
                );
            }
        }
    }
    assert_eq!(red_count, 1_232, "expected exact 44x28 = 1,232 red pixels");
}