use super::*;

fn rect(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance { rect, fill, clip: NO_CLIP, ..bytemuck::Zeroable::zeroed() }
}

#[test]
fn backdrop_pool_is_lazy_reused_resized_and_follows_live_formats() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let mut slot = rect([0.0, 0.0, 16.0, 16.0], [0.0, 0.0, 0.0, 1.0]);
    slot.params = [0.0, KIND_EFFECT, 0.0, 1.0];
    for instances in [&[][..], &[slot][..]] {
        renderer.prepare(device, queue, &mut text.atlas, instances, (32, 32));
        assert!(renderer.backdrops.is_empty(), "ordinary slots allocate no backdrops");
    }
    slot.params[0] = 1.0;
    renderer.prepare(device, queue, &mut text.atlas, &[slot], (32, 32));
    let original = renderer.backdrops[0].view.clone();
    renderer.prepare(device, queue, &mut text.atlas, &[slot], (32, 32));
    assert_eq!(renderer.backdrops[0].view, original);

    // Switching after prepare is legal: the next draw must already have the new format's pool.
    let format = OFFSCREEN_FORMAT_LINEAR;
    renderer.set_format(device, format);
    assert!(renderer.backdrops.iter().any(|b| b.format == format));
    for (format, size) in [(format, (48, 24)), (OFFSCREEN_FORMAT, (24, 48)), (format, (32, 32))] {
        renderer.set_format(device, format);
        renderer.prepare(device, queue, &mut text.atlas, &[slot, slot], size);
        let target = Offscreen::with_format(device, size.0, size.1, format);
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut backdrops = Vec::new();
        renderer.draw_with_backdrop(&mut encoder, &target.view, [0.0; 4], &mut |phase, site| {
            if let EffectPhase::Backdrop(_) = phase {
                let view = site.backdrop.unwrap();
                assert_eq!((view.texture().width(), view.texture().height()), size);
                assert_eq!(view.texture().format(), format);
                backdrops.push(view.clone());
            }
        });
        queue.submit([encoder.finish()]);
        assert_eq!(backdrops.len(), 2);
        assert_eq!(backdrops[0], backdrops[1], "same-format slots share a texture");
        assert_eq!(renderer.backdrops.len(), 2);
    }
}

#[test]
fn split_resets_the_hook_viewport_and_scissor_for_later_primitives() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let mut slot = rect([0.0, 0.0, 16.0, 16.0], [0.0, 0.0, 0.0, 1.0]);
    slot.params = [1.0, KIND_EFFECT, 0.0, 1.0];
    slot.clip = [0.0, 0.0, 16.0, 16.0];
    let instances = [rect([0.0, 0.0, 32.0, 32.0], [1.0, 0.0, 0.0, 1.0]), slot,
        rect([16.0, 0.0, 16.0, 32.0], [0.0, 1.0, 0.0, 1.0])];
    renderer.prepare(device, queue, &mut text.atlas, &instances, (32, 32));
    let target = Offscreen::new(device, 32, 32);
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer.draw_with(&mut encoder, &target.view, [0.0; 4], &mut |pass, site| {
        assert!(site.backdrop.is_some());
        pass.set_viewport(0.0, 0.0, 1.0, 1.0, 0.0, 1.0);
        pass.set_scissor_rect(0, 0, 1, 1);
    });
    target.copy(&mut encoder);
    queue.submit([encoder.finish()]);
    let pixels = target.read(device);
    for (x, color) in [(8, [255, 0, 0, 255]), (24, [0, 255, 0, 255])] {
        let at = (24 * 32 + x) * 4;
        assert_eq!(&pixels[at..at + 4], &color);
    }
}

#[test]
fn backdrop_slot_degrades_when_the_target_cannot_be_copied() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let mut slot = rect([0.0, 0.0, 16.0, 16.0], [0.0, 0.0, 0.0, 1.0]);
    slot.params = [1.0, KIND_EFFECT, 0.0, 1.0];
    slot.clip = [0.0, 0.0, 16.0, 16.0];
    renderer.prepare(device, queue, &mut text.atlas, &[slot], (32, 32));
    let texture = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("no copy src"),
        size: rune_gpu::Extent3d { width: 32, height: 32, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let scope = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut draws = 0;
    renderer.draw_with(&mut encoder, &view, [0.0; 4], &mut |_, site| {
        assert!(site.backdrop.is_none());
        draws += 1;
    });
    queue.submit([encoder.finish()]);
    let error = rune_core::task::block_on(scope.pop());
    assert!(error.is_none(), "{error:?}");
    assert_eq!(draws, 1);
}

fn blur(rect: [f32; 4], sigma: f32) -> Instance {
    Instance { rect, fill: [0.0, 0.0, 0.0, 1.0], clip: NO_CLIP, params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0], ..bytemuck::Zeroable::zeroed() }
}

/// A frosted pill in a large window: the pooled copy holds the pill's region, not the window,
/// follows the pill without a new texture, and the pill still blurs what is under it.
#[test]
fn a_blur_alone_pools_a_copy_of_its_region_not_of_the_window() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let size = (1024, 768);
    let target = Offscreen::new(device, size.0, size.1);
    // Red on the left, blue on the right, the seam at x = 512 under the pill.
    let ground = [rect([0.0, 0.0, 512.0, 768.0], [1.0, 0.0, 0.0, 1.0]), rect([512.0, 0.0, 512.0, 768.0], [0.0, 0.0, 1.0, 1.0])];
    let mut frame = |renderer: &mut Renderer, pill: [f32; 4]| {
        renderer.prepare(device, queue, &mut text.atlas, &[ground[0], ground[1], blur(pill, 8.0)], size);
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, [0.0; 4]);
        target.copy(&mut encoder);
        renderer.submit(queue, encoder);
        target.read(device)
    };
    let pixels = frame(&mut renderer, [480.0, 600.0, 64.0, 32.0]);
    assert_eq!(renderer.backdrops.len(), 1);
    let (w, h) = (renderer.backdrops[0].texture.width(), renderer.backdrops[0].texture.height());
    assert!(w * h * 4 <= size.0 * size.1, "a copy of the pill's region, not of the 1024x768 window: {w}x{h}");
    let seam = ((616 * 1024 + 512) * 4) as usize;
    assert!(pixels[seam] > 20 && pixels[seam + 2] > 20, "the pill blends red and blue across the seam: {:?}", &pixels[seam..seam + 4]);
    let away = ((100 * 1024 + 512) * 4) as usize;
    assert!(pixels[away] == 0 || pixels[away + 2] == 0, "outside the pill the seam stays sharp: {:?}", &pixels[away..away + 4]);

    // The pill moves: the same texture, at its new place.
    let kept = renderer.backdrops[0].view.clone();
    let pixels = frame(&mut renderer, [470.0, 300.0, 64.0, 32.0]);
    assert_eq!(renderer.backdrops[0].view, kept, "a moved region of the same size makes no texture");
    let seam = ((316 * 1024 + 512) * 4) as usize;
    assert!(pixels[seam] > 20 && pixels[seam + 2] > 20, "the moved pill blends across the seam: {:?}", &pixels[seam..seam + 4]);

    // An effect that reads what is below it still gets a copy of the whole target.
    let mut slot = rect([0.0, 0.0, 16.0, 16.0], [0.0, 0.0, 0.0, 1.0]);
    slot.params = [1.0, KIND_EFFECT, 0.0, 1.0];
    renderer.prepare(device, queue, &mut text.atlas, &[ground[0], slot, blur([480.0, 600.0, 64.0, 32.0], 8.0)], size);
    assert_eq!((renderer.backdrops[0].texture.width(), renderer.backdrops[0].texture.height()), size);
    assert_eq!(renderer.backdrops[0].origin, [0, 0]);
}

#[test]
fn effect_sites_match_draw_with_for_main_and_isolated_layer_slots() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut rt = crate::runtime::Runtime::new(
        (),
        |_: &(), _: &mut crate::Cx<()>| {
            crate::el()
                .w(200.0)
                .h(200.0)
                .child(
                    crate::el()
                        .absolute(10.0, 12.0)
                        .w(40.0)
                        .h(30.0)
                        .effect(11)
                        .effect_data([1.0, 2.0, 3.0, 4.0]),
                )
                .child(
                    crate::el()
                        .absolute(40.0, 60.0)
                        .w(80.0)
                        .h(70.0)
                        .opacity(0.5)
                        .child(
                            crate::el()
                                .w(80.0)
                                .h(70.0)
                                .effect(22)
                                .effect_data([5.0, 6.0, 7.0, 8.0]),
                        ),
                )
                .child(
                    crate::el()
                        .absolute(0.0, 0.0)
                        .w(10.0)
                        .h(10.0)
                        .clip_rounded(0.0)
                        .child(
                            crate::el()
                                .absolute(50.0, 50.0)
                                .w(20.0)
                                .h(20.0)
                                .effect(33),
                        ),
                )
        },
        (200.0, 200.0),
        crate::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    renderer.prepare(device, queue, &mut rt.text.atlas, &rt.instances, (200, 200));

    let pre: Vec<_> = renderer
        .effect_sites()
        .into_iter()
        .map(|s| (s.index, s.mark, s.data, s.scale, s.opacity, s.format, s.origin, s.size, s.in_layer, s.srgb_blend, s.fade_stops))
        .collect();
    assert_eq!(pre.len(), 2, "clipped-out slot 33 must be omitted: {pre:?}");
    assert_eq!(pre[0].1, 11);
    assert_eq!(pre[0].4, 1.0);
    assert!(!pre[0].8, "slot 11 is in the main frame pass");
    assert_eq!(pre[0].6, [0.0, 0.0]);
    assert_eq!(pre[0].7, [200, 200]);
    assert_eq!(pre[0].5, OFFSCREEN_FORMAT);

    assert_eq!(pre[1].1, 22);
    assert_eq!(pre[1].4, 1.0);
    assert!(pre[1].8, "slot 22 is inside an isolated opacity layer");
    assert!(pre[1].6[0] > 0.0 && pre[1].6[1] > 0.0, "isolated layer has non-zero window origin: {:?}", pre[1].6);
    assert_eq!(pre[1].5, renderer.layer_format());

    let target = Offscreen::with_format(device, 200, 200, OFFSCREEN_FORMAT);
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut drawn = Vec::new();
    renderer.draw_with(&mut encoder, &target.view, [0.0; 4], &mut |_pass, s| {
        drawn.push((s.index, s.mark, s.data, s.scale, s.opacity, s.format, s.origin, s.size, s.in_layer, s.srgb_blend, s.fade_stops));
    });
    queue.submit([encoder.finish()]);

    // encode_layers_with visits layer passes before the main pass; compare by slot index.
    let mut pre_sorted = pre;
    pre_sorted.sort_by_key(|s| s.0);
    drawn.sort_by_key(|s| s.0);
    assert_eq!(pre_sorted, drawn, "pre-pass effect_sites() must match EffectSite delivered by draw_with");
}

#[test]
fn effect_backdrop_has_copy_src_and_allows_copy_texture_to_texture() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut rt = crate::runtime::Runtime::new(
        (),
        |_: &(), _: &mut crate::Cx<()>| {
            crate::el()
                .w(64.0)
                .h(64.0)
                .fill(crate::Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })
                .child(
                    crate::el()
                        .absolute(16.0, 16.0)
                        .w(16.0)
                        .h(16.0)
                        .fill(crate::Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }),
                )
                .child(
                    crate::el()
                        .absolute(16.0, 16.0)
                        .w(16.0)
                        .h(16.0)
                        .effect(1)
                        .effect_backdrop(true),
                )
                .child(
                    crate::el()
                        .absolute(32.0, 32.0)
                        .w(24.0)
                        .h(24.0)
                        .opacity(0.5)
                        .child(
                            crate::el()
                                .w(16.0)
                                .h(16.0)
                                .fill(crate::Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }),
                        )
                        .child(
                            crate::el()
                                .absolute(0.0, 0.0)
                                .w(16.0)
                                .h(16.0)
                                .effect(2)
                                .effect_backdrop(true),
                        ),
                )
        },
        (64.0, 64.0),
        crate::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    renderer.prepare(device, queue, &mut rt.text.atlas, &rt.instances, (64, 64));

    let target = Offscreen::with_format(device, 64, 64, OFFSCREEN_FORMAT);
    let main_cache = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("main backdrop cache"),
        size: rune_gpu::Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let layer_cache = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("layer backdrop cache"),
        size: rune_gpu::Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: renderer.layer_format(),
        usage: rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });

    let scope = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut seen = Vec::new();
    renderer.draw_with_backdrop(&mut encoder, &target.view, [0.0; 4], &mut |phase, site| {
        if let EffectPhase::Backdrop(encoder) = phase {
            let backdrop = site.backdrop.expect("effect_backdrop(true) must supply a backdrop view");
            let tex = backdrop.texture();
            assert!(
                tex.usage().contains(rune_gpu::TextureUsages::COPY_SRC),
                "backdrop texture for format {:?} (in_layer={}) must include COPY_SRC",
                site.format,
                site.in_layer,
            );
            let (src_origin, dst_tex) = if site.in_layer {
                (rune_gpu::Origin3d { x: site.origin[0].max(0.0) as u32, y: site.origin[1].max(0.0) as u32, z: 0 }, &layer_cache)
            } else {
                (rune_gpu::Origin3d { x: 16, y: 16, z: 0 }, &main_cache)
            };
            encoder.copy_texture_to_texture(
                rune_gpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: src_origin,
                    aspect: rune_gpu::TextureAspect::All,
                },
                dst_tex.as_image_copy(),
                rune_gpu::Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
            );
            seen.push((site.mark, site.in_layer));
        }
    });
    queue.submit([encoder.finish()]);
    let error = rune_core::task::block_on(scope.pop());
    assert!(error.is_none(), "copy_texture_to_texture from EffectSite::backdrop failed validation: {error:?}");
    assert_eq!(seen, vec![(2, true), (1, false)]);
}

#[test]
fn effect_backdrop_copy_texture_to_texture_reads_exact_pixels() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let mut slot = rect([16.0, 8.0, 32.0, 16.0], [0.0, 0.0, 0.0, 1.0]);
    slot.params = [1.0, KIND_EFFECT, 0.0, 1.0];
    slot.clip = [16.0, 8.0, 48.0, 24.0];
    let instances = [
        rect([0.0, 0.0, 32.0, 32.0], [1.0, 0.0, 0.0, 1.0]),
        rect([32.0, 0.0, 32.0, 32.0], [0.0, 0.0, 1.0, 1.0]),
        slot,
    ];
    renderer.prepare(device, queue, &mut text.atlas, &instances, (64, 32));

    let target = Offscreen::new(device, 64, 32);
    let cache = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("backdrop subrect cache"),
        size: rune_gpu::Extent3d { width: 32, height: 16, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let readback = rune_staging::Readback::new(device, "backdrop cache readback", 32, 16, 4);

    let scope = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut copied = false;
    renderer.draw_with_backdrop(&mut encoder, &target.view, [0.0; 4], &mut |phase, site| {
        if let EffectPhase::Backdrop(encoder) = phase {
            let tex = site.backdrop.expect("backdrop view").texture();
            encoder.copy_texture_to_texture(
                rune_gpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: rune_gpu::Origin3d { x: 16, y: 8, z: 0 },
                    aspect: rune_gpu::TextureAspect::All,
                },
                cache.as_image_copy(),
                rune_gpu::Extent3d { width: 32, height: 16, depth_or_array_layers: 1 },
            );
            readback.copy_from(encoder, &cache);
            copied = true;
        }
    });
    queue.submit([encoder.finish()]);
    let error = rune_core::task::block_on(scope.pop());
    assert!(error.is_none(), "wgpu validation error: {error:?}");
    assert!(copied);

    readback.buffer().slice(..).map_async(rune_gpu::MapMode::Read, |_| {});
    rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
    let pixels = readback.take_mapped();
    let px = |x: usize, y: usize| {
        let i = (y * 32 + x) * 4;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    };
    assert_eq!(px(8, 8), [255, 0, 0, 255], "left half of copied sub-rect must hold red backdrop");
    assert_eq!(px(24, 8), [0, 0, 255, 255], "right half of copied sub-rect must hold blue backdrop");
}
/// A slot inside an inline scope (a rectangular cut kept on its own scope under a rounded clip,
/// `paint/build/layers.rs`) gets the scope's clip too: a compositor painting the whole target
/// there paints only where the scope shows.
#[test]
fn an_effect_slot_inside_an_inline_scope_is_scissored_by_the_scope_too() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut slot = rect([0.0, 0.0, 32.0, 32.0], [0.0, 0.0, 0.0, 1.0]);
    slot.params = [0.0, KIND_EFFECT, 0.0, 1.0];
    let scope = Instance::begin_layer([0.0, 0.0, 32.0, 32.0], [0.0, 16.0, 32.0, 32.0], LayerSpec::default());
    renderer.prepare(device, queue, &mut text.atlas, &[scope, slot, Instance::end_layer()], (32, 32));
    // What the compositor paints at the slot: red over the whole target.
    let mut paint = Renderer::new(device, OFFSCREEN_FORMAT);
    paint.prepare(device, queue, &mut text.atlas, &[rect([0.0, 0.0, 32.0, 32.0], [1.0, 0.0, 0.0, 1.0])], (32, 32));
    let target = Offscreen::new(device, 32, 32);
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut hooks = 0;
    renderer.draw_with(&mut encoder, &target.view, [0.0; 4], &mut |pass, _| {
        hooks += 1;
        paint.draw_range_with(pass, OFFSCREEN_FORMAT, 0..1, &mut |_, _| {});
    });
    target.copy(&mut encoder);
    queue.submit([encoder.finish()]);
    assert_eq!(hooks, 1);
    let pixels = target.read(device);
    let at = |y: usize| &pixels[(y * 32 + 16) * 4..(y * 32 + 16) * 4 + 4];
    assert_eq!(at(8), &[0, 0, 0, 0], "outside the scope's clip: untouched");
    assert_eq!(at(24), &[255, 0, 0, 255], "inside it: painted");
}

#[test]
fn main_pass_backdrop_skips_rgba16float_after_isolated_layer_runs() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let main_fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let size = (256, 128);

    // Default aligned Bgra8Unorm (srgb_blend = true) reuses main_fmt for layers with zero extra
    // uber pipeline and shares a single pooled backdrop copy across root and layer blurs.
    let mut aligned = Renderer::new(device, main_fmt);
    assert_eq!(aligned.layer_format(), main_fmt);
    let aligned_mixed = [
        Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        rect([0.0, 0.0, 64.0, 64.0], [1.0, 0.0, 0.0, 1.0]),
        blur([8.0, 8.0, 32.0, 32.0], 8.0),
        Instance::end_layer(),
        blur([100.0, 20.0, 64.0, 32.0], 8.0),
    ];
    aligned.prepare(device, queue, &mut text.atlas, &aligned_mixed, size);
    assert!(aligned.extra.is_empty(), "aligned Bgra8Unorm must not add an extra uber pipeline");
    assert_eq!(aligned.backdrops.len(), 1, "root and layer blurs share one Bgra8Unorm backdrop copy");
    assert_eq!(aligned.backdrops[0].format, main_fmt);

    // Distinct layer format (mismatched linear override: Bgra8Unorm -> Rgba8UnormSrgb).
    let mut renderer = Renderer::new(device, main_fmt);
    renderer.set_srgb_blend(false);
    let layer_fmt = renderer.layer_format();
    assert_eq!(layer_fmt, rune_gpu::TextureFormat::Rgba8UnormSrgb);

    // Frame 1: an isolated opacity layer populates `renderer.extra` with `layer_fmt` (`Rgba8UnormSrgb`).
    let iso = [
        Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        rect([0.0, 0.0, 64.0, 64.0], [1.0, 0.0, 0.0, 1.0]),
        Instance::end_layer(),
    ];
    renderer.prepare(device, queue, &mut text.atlas, &iso, size);
    assert!(renderer.extra.iter().any(|(f, _)| *f == layer_fmt));
    assert!(renderer.backdrops.is_empty());

    // Frame 2: root-pass backdrop blur alongside a sibling isolated layer (no blur inside the layer).
    // Must allocate only `main_fmt`, never an unused layer-format backdrop copy.
    let mut mixed = iso.to_vec();
    mixed.push(blur([100.0, 20.0, 64.0, 32.0], 8.0));
    renderer.prepare(device, queue, &mut text.atlas, &mixed, size);
    assert_eq!(renderer.backdrops.len(), 1);
    assert_eq!(renderer.backdrops[0].format, main_fmt);

    // Frame 3: root-pass `effect_backdrop(true)` with zero active layers (but `layer_fmt` still in `extra`).
    let mut slot = rect([0.0, 0.0, 32.0, 32.0], [0.0, 0.0, 0.0, 1.0]);
    slot.params = [1.0, KIND_EFFECT, 0.0, 1.0];
    renderer.prepare(device, queue, &mut text.atlas, &[slot], size);
    assert_eq!(renderer.backdrops.len(), 1);
    assert_eq!(renderer.backdrops[0].format, main_fmt);

    // Frame 4: a backdrop blur inside a hidden (`opacity == 0`) layer allocates nothing on a fresh renderer.
    let mut fresh = Renderer::new(device, OFFSCREEN_FORMAT);
    let hidden = [
        Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec { opacity: 0.0, ..Default::default() }),
        blur([8.0, 8.0, 48.0, 48.0], 8.0),
        Instance::end_layer(),
    ];
    fresh.prepare(device, queue, &mut text.atlas, &hidden, size);
    assert!(fresh.backdrops.is_empty(), "hidden layer blur must not allocate a backdrop copy");
    assert!(fresh.backdrop_blur_fx().is_none(), "hidden layer blur must not allocate a blur pyramid");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn layer_backdrop_and_pyramid_shrink_and_release_when_unused() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let main_fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut renderer = Renderer::new(device, main_fmt);
    // Mismatched linear override keeps layer_format (Rgba8UnormSrgb) distinct from Bgra8Unorm.
    renderer.set_srgb_blend(false);
    let layer_fmt = renderer.layer_format();
    assert_eq!(layer_fmt, rune_gpu::TextureFormat::Rgba8UnormSrgb);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let images = crate::pixels::ImageAtlas::default();
    let size = (1024, 768);

    // Full-window backdrop blur inside an isolated layer (e.g. a faded dropzone):
    // only `layer_fmt` is pooled (no unused root-format copy).
    let layer_blur = [
        Instance::begin_layer([0.0, 0.0, 1024.0, 768.0], NO_CLIP, LayerSpec { opacity: 0.8, ..Default::default() }),
        rect([0.0, 0.0, 1024.0, 768.0], [0.2, 0.3, 0.4, 1.0]),
        blur([0.0, 0.0, 1024.0, 768.0], 16.0),
        Instance::end_layer(),
    ];
    renderer.prepare(device, queue, &mut text.atlas, &layer_blur, size);
    assert_eq!(renderer.backdrops.len(), 1);
    assert_eq!(renderer.backdrops[0].format, layer_fmt);
    let large_pyr = renderer.backdrop_blur_fx().unwrap().pyramid_size().unwrap();
    assert!(large_pyr[0] >= 512 && large_pyr[1] >= 384, "expected large pyramid, got {large_pyr:?}");

    // Dropzone closes; only a tiny root-pass frosted pill remains.
    // The pyramid must shrink immediately instead of staying pinned at full-window size.
    let small_pill = [
        rect([0.0, 0.0, 1024.0, 768.0], [0.2, 0.3, 0.4, 1.0]),
        blur([480.0, 700.0, 64.0, 32.0], 2.0),
    ];
    renderer.prepare(device, queue, &mut text.atlas, &small_pill, size);
    let small_pyr = renderer.backdrop_blur_fx().unwrap().pyramid_size().unwrap();
    assert_eq!(small_pyr, [backdrop_blur::STEP, backdrop_blur::STEP], "pyramid shrinks to pill size");

    // `trim_unused()` drops the now-inactive layer-format backdrop and unbinds it from `BackdropBlur`.
    renderer.trim_unused(&mut text.atlas.resident_caches, &images);
    assert_eq!(renderer.backdrops.len(), 1);
    assert_eq!(renderer.backdrops[0].format, main_fmt);
    assert!(!renderer.backdrop_blur_fx().unwrap().has_backdrop_binding(layer_fmt));

    // After `BACKDROP_IDLE_FRAMES` blur-free frames, both the remaining backdrop and pyramid release.
    let plain = [rect([0.0, 0.0, 1024.0, 768.0], [0.2, 0.3, 0.4, 1.0])];
    for _ in 0..pass::BACKDROP_IDLE_FRAMES {
        renderer.prepare(device, queue, &mut text.atlas, &plain, size);
    }
    assert!(renderer.backdrops.is_empty(), "idle backdrop copies release automatically");
    assert!(renderer.backdrop_blur_fx().unwrap().pyramid_size().is_none(), "idle pyramid releases automatically");
}

#[test]
fn explicit_add_format_rgba16float_keeps_main_pass_backdrop() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let size = (256, 128);

    // Caller explicitly registers `Rgba16Float` as a compositor target format.
    let hdr_fmt = rune_gpu::TextureFormat::Rgba16Float;
    renderer.add_format(device, hdr_fmt);
    let mut slot = rect([0.0, 0.0, 32.0, 32.0], [0.0, 0.0, 0.0, 1.0]);
    slot.params = [1.0, KIND_EFFECT, 0.0, 1.0];
    renderer.prepare(device, queue, &mut text.atlas, &[slot], size);
    assert_eq!(renderer.layer_format(), hdr_fmt, "secondary HDR format promotes layer_format");
    assert!(
        renderer.backdrops.iter().any(|b| b.format == hdr_fmt),
        "explicit add_format(Rgba16Float) must keep an Rgba16Float backdrop for main-pass effects",
    );
    assert!(renderer.backdrops.iter().any(|b| b.format == OFFSCREEN_FORMAT));

    // Also exercise explicit add_format matching a distinct SDR layer_format
    // (mismatched linear override: Bgra8Unorm -> Rgba8UnormSrgb).
    let mut sdr = Renderer::new(device, rune_gpu::TextureFormat::Bgra8Unorm);
    sdr.set_srgb_blend(false);
    let sdr_layer = sdr.layer_format();
    assert_eq!(sdr_layer, rune_gpu::TextureFormat::Rgba8UnormSrgb);
    sdr.add_format(device, sdr_layer);
    sdr.prepare(device, queue, &mut text.atlas, &[slot], size);
    assert!(
        sdr.backdrops.iter().any(|b| b.format == sdr_layer),
        "explicit add_format(layer_format) must keep a main-pass backdrop copy on SDR",
    );
    assert!(sdr.backdrops.iter().any(|b| b.format == rune_gpu::TextureFormat::Bgra8Unorm));
}

#[test]
fn format_change_seeds_active_backdrop_and_ignores_idle_cooldown() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    // Keep main_fmt (Bgra8UnormSrgb), layer_fmt (Rgba8Unorm via srgb_blend override),
    // seeded OFFSCREEN_FORMAT_LINEAR (Rgba8UnormSrgb), and idle-ignored Bgra8Unorm all distinct.
    let main_fmt = rune_gpu::TextureFormat::Bgra8UnormSrgb;
    let mut renderer = Renderer::new(device, main_fmt);
    renderer.set_srgb_blend(true);
    let layer_fmt = renderer.layer_format();
    assert_eq!(layer_fmt, rune_gpu::TextureFormat::Rgba8Unorm);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let size = (1024, 768);

    // Frame 1: full-window root-pass `effect_backdrop` -> main_fmt copy is 1024x768.
    let mut slot = rect([0.0, 0.0, 32.0, 32.0], [0.0, 0.0, 0.0, 1.0]);
    slot.params = [1.0, KIND_EFFECT, 0.0, 1.0];
    renderer.prepare(device, queue, &mut text.atlas, &[slot], size);
    assert_eq!(renderer.backdrops.len(), 1);
    assert_eq!((renderer.backdrops[0].texture.width(), renderer.backdrops[0].texture.height()), size);

    // Frame 2: only a tiny layer-scoped blur -> main_fmt enters IdleCounting at 1024x768,
    // while `layer_fmt` (`Rgba8Unorm`) is Active at a small region around (480, 700).
    let tiny_layer_blur = [
        Instance::begin_layer([460.0, 680.0, 100.0, 60.0], NO_CLIP, LayerSpec { opacity: 0.8, ..Default::default() }),
        blur([480.0, 700.0, 32.0, 16.0], 2.0),
        Instance::end_layer(),
    ];
    renderer.prepare(device, queue, &mut text.atlas, &tiny_layer_blur, size);
    let active_layer = renderer.backdrops.iter().find(|b| b.format == layer_fmt).unwrap();
    let expected = (active_layer.origin, active_layer.texture.width(), active_layer.texture.height());
    assert!(expected.1 < size.0 && expected.2 < size.1, "layer backdrop is region-sized: {expected:?}");

    // Adding a new format must seed from the Active layer backdrop, NOT the stale IdleCounting root copy.
    renderer.add_format(device, OFFSCREEN_FORMAT_LINEAR);
    let seeded = renderer.backdrops.iter().find(|b| b.format == OFFSCREEN_FORMAT_LINEAR).unwrap();
    assert_eq!((seeded.origin, seeded.texture.width(), seeded.texture.height()), expected);

    // Frame 3: no backdrop effects (`backdrop_used == false`, all copies now in IdleCounting cooldown).
    // Registering another format must NOT allocate a fresh Active backdrop during idle cooldown.
    let plain = [rect([0.0, 0.0, 64.0, 64.0], [1.0; 4])];
    renderer.prepare(device, queue, &mut text.atlas, &plain, size);
    let count_before = renderer.backdrops.len();
    renderer.add_format(device, rune_gpu::TextureFormat::Bgra8Unorm);
    assert_eq!(renderer.backdrops.len(), count_before, "idle cooldown must not seed new backdrop formats");
    assert!(!renderer.backdrops.iter().any(|b| b.format == rune_gpu::TextureFormat::Bgra8Unorm));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn give_back_releases_idle_backdrop_blur_handles_and_recreates_lazily() {
    use crate::render::residency::ResourceOwner;

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let images = crate::pixels::ImageAtlas::default();
    let size = (256, 256);

    let blurred = [
        rect([0.0, 0.0, 256.0, 256.0], [0.2, 0.3, 0.4, 1.0]),
        blur([32.0, 32.0, 96.0, 48.0], 8.0),
    ];
    renderer.prepare(device, queue, &mut text.atlas, &blurred, size);
    assert!(renderer.backdrop_blur_fx().is_some());
    assert!(renderer.residency().owner(ResourceOwner::BlurSurfaces).allocations >= 3);

    // Visible idle rest while blur is still on screen must keep active BackdropBlur live.
    renderer.give_back(false, &mut text.atlas.resident_caches, &images);
    assert!(renderer.backdrop_blur_fx().is_some(), "active visible blur must stay live across give_back(false)");

    // Blur disappears -> after idle cooldown, persistent handles are classified as evictable.
    let plain = [rect([0.0, 0.0, 256.0, 256.0], [0.2, 0.3, 0.4, 1.0])];
    for _ in 0..pass::BACKDROP_IDLE_FRAMES {
        renderer.prepare(device, queue, &mut text.atlas, &plain, size);
    }
    let idle_res = renderer.residency().owner(ResourceOwner::BlurSurfaces);
    assert_eq!(idle_res.pinned_bytes, 0, "idle BackdropBlur persistent handles must be evictable: {idle_res:?}");
    assert!(idle_res.evictable_bytes > 0);

    // Idle rest drops BackdropBlur completely (0 blur_surfaces allocations).
    renderer.give_back(false, &mut text.atlas.resident_caches, &images);
    assert!(renderer.backdrop_blur_fx().is_none(), "idle give_back(false) must drop BackdropBlur persistent handles");
    let blur_res = renderer.residency().owner(ResourceOwner::BlurSurfaces);
    assert_eq!(blur_res.allocated_bytes, 0, "idle rest must drop blur_surfaces bytes to 0: {blur_res:?}");
    assert_eq!(blur_res.allocations, 0, "idle rest must drop blur_surfaces allocations to 0: {blur_res:?}");

    // Next blurred frame recreates BackdropBlur lazily; hidden give_back(true) drops even active blur.
    renderer.prepare(device, queue, &mut text.atlas, &blurred, size);
    assert!(renderer.backdrop_blur_fx().is_some());
    assert!(renderer.has_backdrop_blur());
    renderer.give_back(true, &mut text.atlas.resident_caches, &images);
    assert!(renderer.backdrop_blur_fx().is_none(), "give_back(true) must release hidden BackdropBlur handles");
    assert_eq!(renderer.residency().owner(ResourceOwner::BlurSurfaces).allocations, 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn visible_idle_give_back_releases_backdrop_and_pyramid_textures_and_tracks_6mip_up_and_cpu_gauge() {
    use crate::render::backdrop_blur::{BACKDROP_BLUR_CPU_GAUGE, MIPS};
    use crate::render::{GpuResourceKind, mip_chain_bytes};

    assert_eq!(BACKDROP_BLUR_CPU_GAUGE.kind(), procwatch::GaugeKind::Heap);
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let images = crate::pixels::ImageAtlas::default();
    let size = (256, 256);

    let blurred = [
        rect([0.0, 0.0, 256.0, 256.0], [0.2, 0.3, 0.4, 1.0]),
        blur([32.0, 32.0, 96.0, 48.0], 8.0),
    ];
    renderer.prepare(device, queue, &mut text.atlas, &blurred, size);
    {
        let bb = renderer.backdrop_blur_fx().expect("backdrop blur allocated");
        let pyr = bb.pyramid.as_ref().expect("pyramid allocated");
        assert_eq!(pyr.down.len(), MIPS as usize);
        assert_eq!(pyr.up.len(), (MIPS - 1).max(1) as usize);
        assert_eq!(pyr._down_texture.mip_level_count(), MIPS);
        assert_eq!(pyr._up_texture.mip_level_count(), (MIPS - 1).max(1));
        let bpp = u64::from(bb.warmed.format.block_copy_size(None).unwrap_or(4));
        let expected_pyr = mip_chain_bytes(pyr.size[0], pyr.size[1], MIPS, 1, bpp)
            + mip_chain_bytes(pyr.size[0], pyr.size[1], (MIPS - 1).max(1), 1, bpp);
        let (pyr_bytes, pyr_allocs, _, _, _) = bb.residency_bytes();
        assert_eq!((pyr_bytes, pyr_allocs), (expected_pyr, 2));
        if procwatch::gauges_enabled() {
            assert_eq!(bb.cpu_gauge.bytes(), bb.cpu_heap_bytes());
            assert!(bb.cpu_gauge.bytes() > 0);
        }
    }

    // Visible idle rest (`give_back(false)`) must drop backdrop copies and pyramid textures to 0 B
    // immediately while keeping the lightweight `BackdropBlur` shell for the two-step contract.
    let before = renderer.gpu_resource_usage();
    assert!(before.bytes(GpuResourceKind::BackdropCopies) > 0);
    assert!(before.bytes(GpuResourceKind::BackdropBlurPyramid) > 1024);

    renderer.give_back(false, &mut text.atlas.resident_caches, &images);
    assert!(renderer.backdrops.is_empty(), "visible idle rest must drop pooled backdrop copies");
    let bb = renderer.backdrop_blur_fx().expect("active blur shell stays live on first idle rest");
    assert!(bb.pyramid.is_none(), "visible idle rest must drop blur pyramid textures");
    assert!(bb.first.is_empty(), "visible idle rest must unbind dropped backdrop textures");
    if procwatch::gauges_enabled() {
        assert_eq!(bb.cpu_gauge.bytes(), bb.cpu_heap_bytes());
    }
    let after = renderer.gpu_resource_usage();
    assert_eq!(after.bytes(GpuResourceKind::BackdropCopies), 0);
    assert!(after.bytes(GpuResourceKind::BackdropBlurPyramid) < before.bytes(GpuResourceKind::BackdropBlurPyramid));

    // Next draw recreates backdrops and pyramid cleanly.
    renderer.prepare(device, queue, &mut text.atlas, &blurred, size);
    assert!(!renderer.backdrops.is_empty());
    assert!(renderer.backdrop_blur_fx().is_some_and(|b| b.pyramid.is_some()));
    let target = Offscreen::new(device, size.0, size.1);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
    renderer.submit(queue, enc);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn fully_occluded_root_backdrop_blur_skips_allocation_and_recreates_when_uncovered() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    rune_render_fx::backdrop_blur::register_backdrop_blur();
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let size = (256, 256);
    let target = Offscreen::new(device, size.0, size.1);

    // Root-pass blur panel completely covered by a larger opaque rect on top.
    let occluded = [
        rect([0.0, 0.0, 256.0, 256.0], [0.1, 0.2, 0.3, 1.0]),
        blur([40.0, 40.0, 120.0, 80.0], 8.0),
        rect([0.0, 0.0, 256.0, 256.0], [0.8, 0.2, 0.1, 1.0]),
    ];
    let scope = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    renderer.prepare_ui(device, queue, &mut text.atlas, &occluded, size);
    assert!(renderer.backdrops.is_empty(), "occluded root blur must allocate zero backdrop copies");
    assert!(renderer.backdrop_blur_fx().is_none(), "occluded root blur must allocate zero BackdropBlur state");
    assert!(!renderer.has_backdrop_blur());
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
    renderer.submit(queue, enc);
    assert!(rune_core::task::block_on(scope.pop()).is_none(), "drawing occluded blur must emit zero validation errors");

    // Removing the covering rect uncovers the blur and allocates/draws normally.
    let visible = [
        rect([0.0, 0.0, 256.0, 256.0], [0.1, 0.2, 0.3, 1.0]),
        blur([40.0, 40.0, 120.0, 80.0], 8.0),
    ];
    renderer.prepare_ui(device, queue, &mut text.atlas, &visible, size);
    assert!(!renderer.backdrops.is_empty());
    assert!(renderer.has_backdrop_blur());
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
    renderer.submit(queue, enc);
}
