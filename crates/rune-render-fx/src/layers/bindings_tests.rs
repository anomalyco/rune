use crate::layers_core::LayersCore;

#[test]
fn uv_preserving_version_bump_keeps_structural_gen_while_replacement_clear_and_loss_bump_it() {
    let mut layers = LayersCore::default();
    layers.resize_image_versions(3);

    let gen0 = layers.image_structural_gen;
    let content0 = layers.image_content_gen;

    // Proven UV-preserving refreshes (newly appended page, append-only shelf height growth,
    // same-allocation PageTextureRing rotation) advance `image_versions[index]` for bind-group
    // refreshes without invalidating `UploadPrefix`.
    layers.bump_image_version_preserving_uvs(0);
    let v0_a = layers.page_bindings.image_version(0).unwrap();
    assert!(v0_a > 0);
    assert_eq!(layers.image_structural_gen, gen0);
    assert_eq!(layers.image_content_gen, content0);

    layers.bump_image_version_preserving_uvs(1);
    let v1_a = layers.page_bindings.image_version(1).unwrap();
    assert!(v1_a > v0_a);
    assert_eq!(layers.image_structural_gen, gen0);

    layers.bump_image_version_preserving_uvs(0);
    let v0_b = layers.page_bindings.image_version(0).unwrap();
    assert!(v0_b > v1_a);
    assert_eq!(layers.image_structural_gen, gen0);

    // Replacing an existing page slot (`bump_image_version`) bumps both `image_versions[index]`
    // and `image_structural_gen` so `UploadPrefix` fails closed on replaced allocations/dims.
    layers.bump_image_version(1);
    let v1_b = layers.page_bindings.image_version(1).unwrap();
    assert!(v1_b > v0_b);
    assert_eq!(layers.image_structural_gen, gen0 + 1);
    assert_eq!(layers.image_content_gen, content0);

    // Clearing / unbinding a page slot resets its version to 0 and bumps `image_structural_gen`
    // so `UploadPrefix` rejects stale image epochs (`RejectReason::ImageEpochChanged`).
    layers.clear_image_version(1);
    assert_eq!(layers.page_bindings.image_version(1), Some(0));
    assert_eq!(layers.image_structural_gen, gen0 + 2);
    assert_eq!(layers.image_content_gen, content0);

    // Explicit structural invalidations (`bump_image_structural_gen_only`, `on_upload_loss`)
    // continue to advance `image_structural_gen`.
    layers.bump_image_structural_gen_only();
    assert_eq!(layers.image_structural_gen, gen0 + 3);

    layers.on_upload_loss();
    assert_eq!(layers.image_structural_gen, gen0 + 4);
    assert!(layers.image_content_gen > content0);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
std::thread_local! {
    static BASE_BIND_LOG: std::cell::RefCell<Option<Vec<(usize, usize, rune_gpu::TextureFormat)>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn record_base_bind(atlas: &rune_gpu::Texture, images: &rune_gpu::Texture) {
    BASE_BIND_LOG.with(|cell| {
        if let Some(log) = cell.borrow_mut().as_mut() {
            log.push((
                std::ptr::from_ref(atlas).addr(),
                std::ptr::from_ref(images).addr(),
                images.format(),
            ));
        }
    });
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn capture_base_binds<R>(
    f: impl FnOnce() -> R,
) -> (R, Vec<(usize, usize, rune_gpu::TextureFormat)>) {
    struct ClearOnDrop;
    impl Drop for ClearOnDrop {
        fn drop(&mut self) {
            BASE_BIND_LOG.with(|cell| {
                *cell.borrow_mut() = None;
            });
        }
    }
    BASE_BIND_LOG.with(|cell| {
        *cell.borrow_mut() = Some(Vec::new());
    });
    let _guard = ClearOnDrop;
    let out = f();
    let log = BASE_BIND_LOG
        .with(|cell| cell.borrow_mut().take())
        .unwrap_or_default();
    (out, log)
}

#[cfg(not(target_arch = "wasm32"))]
fn test_device() -> Option<rune_gpu::Device> {
    let (opts, desc) = (
        rune_gpu::RequestAdapterOptions::default(),
        rune_gpu::DeviceDescriptor::default(),
    );
    let inst = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(a) = rune_core::task::block_on(inst.request_adapter(&opts))
        && let Ok((d, _)) = rune_core::task::block_on(a.request_device(&desc))
    {
        return Some(d);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut id = rune_gpu::InstanceDescriptor::new_without_display_handle();
        (id.backends, id.backend_options.noop.enable) = (rune_gpu::Backends::NOOP, true);
        let a =
            rune_core::task::block_on(rune_gpu::Instance::new(id).request_adapter(&opts)).ok()?;
        rune_core::task::block_on(a.request_device(&desc))
            .ok()
            .map(|(d, _)| d)
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn layer_and_blur_atlas_base_bind_groups_bind_stand_in_not_glyph_atlas() {
    use super::super::LayersPrivFxExt as _;
    use super::super::blur_atlas::rebind::LayersBlurAtlasRebindSuperFxExt as _;
    use super::rebind::LayersBindingsRebindFxExt as _;
    use crate::RendererFxAccessExt as _;
    use crate::{OFFSCREEN_FORMAT, Renderer, breaker::Feature};

    let Some(device) = test_device() else { return };
    crate::install_fx_bootstrap();
    let mut r = Renderer::new(&device, OFFSCREEN_FORMAT);
    r.check_features(&device, |f| {
        matches!(f, Feature::Isolation | Feature::LayerBlur)
    });
    assert!(r.layers_fx().blur.is_some() && r.breakers.blur_atlas.working());

    let atlas_addr = std::ptr::from_ref(&*r.atlas).addr();
    let stand_in_addr = std::ptr::from_ref(&*r.stand_in).addr();
    let stand_in_fmt = r.stand_in.format();
    assert_ne!(atlas_addr, stand_in_addr);
    assert_eq!(stand_in_fmt, rune_gpu::TextureFormat::Rgba8UnormSrgb);

    let assert_stand_in =
        |log: &[(usize, usize, rune_gpu::TextureFormat)], expected: usize, label: &str| {
            assert_eq!(
                log.len(),
                expected,
                "{label}: unexpected base bind-group count"
            );
            for &(a, img, fmt) in log {
                assert_eq!(a, atlas_addr, "{label}: atlas slot mismatch");
                assert_eq!(
                    img, stand_in_addr,
                    "{label}: image slot bound glyph atlas instead of stand_in"
                );
                assert_eq!(fmt, stand_in_fmt, "{label}: image slot format mismatch");
            }
        };

    let (t_live, log) = capture_base_binds(|| r.make_target(&device, [16, 16]));
    assert_stand_in(&log, 1, "make_target");

    let (t_spare, log) = capture_base_binds(|| r.make_target(&device, [16, 16]));
    assert_stand_in(&log, 1, "make_target (spare)");

    let (ts, log) = capture_base_binds(|| r.make_tile_capture_slot(&device));
    assert_stand_in(&log, 1, "make_tile_capture_slot");

    let fmt = r.layer_format();
    let (mut page, log) =
        capture_base_binds(|| r.make_atlas_page(&device, 0, [32, 32], [32, 32], fmt, 1));
    assert_stand_in(&log, 1, "make_atlas_page");
    page.tile_slots.push(Some(ts));

    {
        let fx = r.layers_fx_mut();
        fx.targets.push(Some(t_live));
        fx.spare.push(t_spare);
        fx.blur_atlas.pages.push(page);
    }

    let ((), log) = capture_base_binds(|| r.rebind_layers(&device));
    assert_stand_in(&log, 3, "rebind_layers (target + capture + tile)");

    let mut t_stale = r.layers_fx_mut().spare.pop().unwrap();
    let ((), log) = capture_base_binds(|| r.rebind_if_stale(&device, &mut t_stale));
    assert_stand_in(&log, 1, "rebind_if_stale -> rebind_target");
    r.layers_fx_mut().spare.push(t_stale);

    let ((), log) = capture_base_binds(|| r.rebind_spare_targets_for_shrink(&device));
    assert_stand_in(&log, 1, "rebind_spare_targets_for_shrink");

    {
        let fx = r.layers_fx_mut();
        fx.targets[0].as_mut().unwrap().slab_gen = u64::MAX;
        let pg = &mut fx.blur_atlas.pages[0];
        pg.capture.slab_gen = u64::MAX;
        pg.tile_slots[0].as_mut().unwrap().slab_gen = u64::MAX;
    }
    let ((), log) = capture_base_binds(|| r.rebind_stale_slab_targets(&device));
    assert_stand_in(
        &log,
        3,
        "rebind_stale_slab_targets (target + capture + tile)",
    );
}
#[test]
fn instance_image_texel_rect_fails_closed_on_negative_or_non_finite_spans() {
    assert_eq!(super::instance_image_texel_rect([0.0, 0.0, 16.0, 16.0]), Some([0, 0, 16, 16]));
    assert_eq!(super::instance_image_texel_rect([10.0, 2.0, 0.0, 0.25]), Some([10, 2, 11, 3]));
    assert_eq!(super::instance_image_texel_rect([10.0, 0.0, -4.0, 4.0]), None);
    assert_eq!(super::instance_image_texel_rect([0.0, 10.0, 4.0, -0.5]), None);
    assert_eq!(super::instance_image_texel_rect([f32::NAN, 0.0, 4.0, 4.0]), None);
    assert_eq!(super::instance_image_texel_rect([0.0, 0.0, f32::INFINITY, 4.0]), None);
}
