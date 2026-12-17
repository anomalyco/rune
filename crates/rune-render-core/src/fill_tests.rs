//! Unit tests for `FillPass` packed projection uniform alignment, cached per-page `TextureView`
//! invalidation, `FillPass::shrink_if_oversized`, and idle residency reporting (`0` used bytes).

#[cfg(not(target_arch = "wasm32"))]
use rune_text::Atlas;

use super::*;

#[test]
fn fill_projection_alignment_packs_four_heights_at_exact_stride() {
    assert_eq!(fill_projection_slot_count(), 4);
    assert_eq!(FILL_PROJECTION_BYTES, 16);
    assert_eq!(FILL_INSTANCE_FLOOR, 64);
    assert_eq!(FILL_INSTANCE_MIN_BYTES, 64 * std::mem::size_of::<Instance>() as u64);

    for min_align in [0u32, 4, 16, 32, 64, 128, 256, 512] {
        let stride = fill_projection_stride(min_align);
        assert!(stride.is_power_of_two(), "stride {stride} must be power of two for align {min_align}");
        assert!(stride >= FILL_PROJECTION_BYTES);
        assert!(stride >= u64::from(min_align));
        assert_eq!(stride % rune_gpu::COPY_BUFFER_ALIGNMENT, 0);

        let total = fill_projection_buffer_size(min_align);
        assert_eq!(total, 4 * stride);
        for slot in 0..fill_projection_slot_count() {
            let offset = fill_projection_offset(slot, stride);
            if min_align > 0 {
                assert_eq!(offset % u64::from(min_align), 0);
            }
            assert_eq!(offset % stride, 0);
            assert!(offset + FILL_PROJECTION_BYTES <= total);
            if slot + 1 < fill_projection_slot_count() {
                assert!(offset + FILL_PROJECTION_BYTES <= fill_projection_offset(slot + 1, stride));
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn test_adapter_device_and_queue() -> Option<(rune_gpu::Adapter, rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok((device, queue)) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some((adapter, device, queue));
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter =
            rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
                .ok()?;
        let (device, queue) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
                .ok()?;
        Some((adapter, device, queue))
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    test_adapter_device_and_queue().map(|(_, device, queue)| (device, queue))
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn fill_pass_packs_projections_caches_views_shrinks_and_reports_zero_used_when_idle() {
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let _ = renderer.select(&device, variant::Event::OutlinesWanted);
    if !matches!(renderer.uber, variant::Uber::Windfoil { .. }) {
        return;
    }
    let _staging = renderer.uploads.staging(&device, &queue);
    let min_align = device.limits().min_uniform_buffer_offset_alignment;
    let page0 = renderer.atlas.clone_handle();

    // 0. Newly adopted Windfoil starts with a lazy FillPass: zero GPU buffers until first fill.
    {
        let variant::Uber::Windfoil { fill, .. } = &renderer.uber else {
            panic!("expected Windfoil uber variant after OutlinesWanted");
        };
        assert!(!fill.is_ready(), "FillPass must remain lazy before first pending outline fill");
        assert_eq!(fill.buffer_breakdown(), (0, 0, 0, 0));
        assert_eq!(fill.buffer_residency_usage(), (0, 0, 0));
    }

    // Materialize FillPass lazily (as `fill_atlas` does on first pending outline fill).
    renderer.ensure_fill_pass(&device);

    let (expected_proj_bytes, grown_tex) = {
        let variant::Uber::Windfoil { fill, .. } = &mut renderer.uber else {
            panic!("expected Windfoil uber variant after OutlinesWanted");
        };
        assert!(fill.is_ready(), "ensure_fill_pass must materialize FillPass");

        // 1. Packed single projection uniform buffer (4 -> 1 GPU allocation).
        let (pb, pc, ib, ic) = fill.buffer_breakdown();
        assert_eq!(pc, 1, "all 4 page-height projections must pack into 1 uniform buffer");
        assert_eq!(pb, fill_projection_buffer_size(min_align));
        assert_eq!(ic, 1);
        assert_eq!(ib, FILL_INSTANCE_MIN_BYTES);

        // 2. Idle FillPass reports 0 used bytes instead of 100% allocated bytes.
        let (alloc, used, allocs) = fill.buffer_residency_usage();
        assert_eq!(alloc, pb + ib);
        assert_eq!(used, 0, "idle FillPass must report 0 used bytes");
        assert_eq!(allocs, 2);

        // 3. Per-page R8Unorm fill TextureView cache hits on steady page and invalidates on resize.
        assert!(fill.cache_page_view(0, &page0), "first fill populates page-0 view cache");
        assert!(!fill.cache_page_view(0, &page0), "steady fill reuses cached page-0 view");
        assert!(fill.cached_page_view(0, &page0).is_some());

        let grown = Renderer::atlas_texture(&device, true, ATLAS_SIZE);
        assert!(
            fill.cached_page_view(0, &grown).is_none(),
            "resized page texture must never hit stale TextureView",
        );
        fill.invalidate_stale_page_views(&grown, &[]);
        assert!(fill.cached_page_view(0, &page0).is_none());
        assert!(fill.cache_page_view(0, &grown));
        assert!(!fill.cache_page_view(0, &grown));

        // 4. Growing FillPass::instances for a 512-fill burst reports exact logical payload
        //    bytes (64 B projection payload + 512 x 128 B instances), excluding uniform padding.
        {
            let (instances, last_fill) = fill.instances_mut_for_test();
            assert!(instances.ensure(&device, 512));
            *last_fill = 512;
        }
        assert!(fill.instances_capacity_for_test() >= 512);
        let (alloc_active, used_active, _) = fill.buffer_residency_usage();
        let expected_proj_payload = (fill_projection_slot_count() as u64) * FILL_PROJECTION_BYTES;
        assert_eq!(expected_proj_payload, 64);
        assert_eq!(
            used_active,
            expected_proj_payload + 512 * std::mem::size_of::<Instance>() as u64,
        );
        assert!(used_active <= alloc_active);

        // 5. FillPass::shrink_if_oversized shrinks >= 4x burst back to the 64-instance (8 KiB) floor.
        assert!(fill.shrink_if_oversized(&device));
        assert_eq!(fill.instances_capacity_for_test(), FILL_INSTANCE_FLOOR);
        assert_eq!(fill.buffer_breakdown().2, FILL_INSTANCE_MIN_BYTES);
        assert_eq!(fill.buffer_residency_usage().1, 0);
        assert!(!fill.shrink_if_oversized(&device), "already at 64-instance floor");

        // Grow again so we also verify Renderer::reset_drawn_frame_buffers_for_give_back shrinks it.
        {
            let (instances, last_fill) = fill.instances_mut_for_test();
            assert!(instances.ensure(&device, 512));
            *last_fill = 512;
        }
        assert!(fill.instances_capacity_for_test() >= 512);
        (pb, grown)
    };
    drop(grown_tex);

    let snap_active = renderer.residency();
    assert!(snap_active.check_invariants());
    let ib_active = snap_active.owner(residency::ResourceOwner::InstanceBuffers);

    assert!(renderer.reset_drawn_frame_buffers_for_give_back());
    let snap_idle = renderer.residency();
    assert!(snap_idle.check_invariants());
    let ib_idle = snap_idle.owner(residency::ResourceOwner::InstanceBuffers);
    assert!(ib_idle.used_bytes < ib_active.used_bytes);

    let variant::Uber::Windfoil { fill, .. } = &renderer.uber else {
        panic!("expected Windfoil uber variant");
    };
    assert_eq!(fill.instances_capacity_for_test(), FILL_INSTANCE_FLOOR);
    assert_eq!(fill.buffer_breakdown(), (expected_proj_bytes, 1, FILL_INSTANCE_MIN_BYTES, 1));
    assert_eq!(fill.buffer_residency_usage(), (expected_proj_bytes + FILL_INSTANCE_MIN_BYTES, 0, 2));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cpu_atlas_fills_without_t2t_copy_survives_handover_and_page_growth_bit_for_bit() {
    const ICON: rune_text::Icon = rune_text::Icon {
        name: "box",
        view: 16.0,
        body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
    };

    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let Ok(mut renderer) = Renderer::try_create(&device, OFFSCREEN_FORMAT, false) else {
        return;
    };
    if !matches!(renderer.uber, variant::Uber::Windfoil { .. }) {
        return;
    }

    // Simulate a legacy hardware Intel DX12 adapter (not a software device) with CPU Windfoil
    // atlas fills and sub-4-byte R8Unorm T2T copies disabled.
    renderer.is_software_adapter = false;
    renderer.cpu_atlas_fills = true;
    renderer.allow_atlas_t2t_copy = false;
    renderer.atlas = renderer.new_atlas_texture(&device, ATLAS_PAGE0_START_ROWS).into();
    renderer.rebind_all(&device);
    let initial_usage = renderer.atlas.usage();
    assert!(!initial_usage.contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT));
    assert!(!initial_usage.contains(rune_gpu::TextureUsages::COPY_SRC));

    let assert_no_gpu_fill_pass = |r: &Renderer, phase: &str| {
        assert!(
            r.fills.lock().unwrap_or_else(|e| e.into_inner()).is_none(),
            "{phase}: no GPU FillPass may be staged when cpu_atlas_fills is enabled",
        );
        if let variant::Uber::Windfoil { fill, .. } = &r.uber {
            assert!(!fill.is_ready(), "{phase}: FillPass must stay unmaterialized");
        }
    };

    // 1. CPU-first boot with handover retention active.
    let mut text = rune_text::TextSystem::default();
    let _respect = text.set_respect_user_font_smoothing(false);
    text.set_font_smoothing(rune_text::FontSmoothing::WindfoilChromium);
    renderer.set_retain_cpu_for_handover(true);
    renderer.attach_text(&mut text.atlas);
    assert_eq!(text.atlas.outlines.support(), rune_text::outline::Support::MasksOnly);

    text.begin_frame();
    let boot = text.layout_rich("Boot HD 520 01234", &[], rune_core::TextStyle::new(15.0, 400.0), 1.0, None);
    let mut quads = Vec::new();
    text.glyphs_in_lines_cached(&boot, 0..boot.len(), [4.0, 20.0], 1.0, false, &mut quads);
    quads.push(text.icon_quad(&ICON, 48, [4.0, 80.0]).expect("boot icon quad"));
    assert!(text.atlas.has_pending_fills());

    let viewport = (512, 160);
    renderer.prepare(&device, &queue, &mut text.atlas, &[], viewport);
    assert!(!text.atlas.has_pending_fills());
    assert_eq!(text.atlas.backing(), rune_text::AtlasBacking::Cpu);
    assert_eq!(text.atlas.outlines.backing(), rune_text::OutlineBacking::Cpu);
    assert!(text.atlas.outlines.has_records());
    assert_no_gpu_fill_pass(&renderer, "handover boot");

    // 2. Handover commits: flat CPU pages release, while OutlineStore stays CPU-backed.
    renderer.set_retain_cpu_for_handover(false);
    renderer.attach_text(&mut text.atlas);
    assert_eq!(text.atlas.outlines.support(), rune_text::outline::Support::Drawn);
    renderer.prepare(&device, &queue, &mut text.atlas, &[], viewport);
    assert_eq!(text.atlas.backing(), rune_text::AtlasBacking::Gpu);
    assert_eq!(text.atlas.outlines.backing(), rune_text::OutlineBacking::Cpu);

    // 3. Post-handover glyphs must still fill on CPU without dropping records or encoding FillPass.
    text.begin_frame();
    let post = text.layout_rich("Post-handover XYZ!", &[], rune_core::TextStyle::new(18.0, 400.0), 1.0, None);
    text.glyphs_in_lines_cached(&post, 0..post.len(), [4.0, 48.0], 1.0, false, &mut quads);
    assert!(text.atlas.has_pending_fills());
    renderer.prepare(&device, &queue, &mut text.atlas, &[], viewport);
    assert!(!text.atlas.has_pending_fills());
    assert_eq!(text.atlas.outlines.backing(), rune_text::OutlineBacking::Cpu);
    assert!(!text.atlas.has_gpu_masks_on_page(0));
    assert_eq!(renderer.atlas.height(), ATLAS_PAGE0_START_ROWS);
    assert_no_gpu_fill_pass(&renderer, "post-handover");

    // Even a texture with COPY_SRC must be refused for T2T growth and oversized T2T shrink.
    let copy_src_probe = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("copy-src probe"),
        size: rune_gpu::Extent3d { width: ATLAS_SIZE, height: ATLAS_PAGE0_START_ROWS, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::R8Unorm,
        usage: rune_gpu::TextureUsages::COPY_SRC | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    assert!(!renderer.can_copy_grown_atlas_page(&text.atlas, 0, &copy_src_probe, false));
    if !rune_gpu::uses_shared_textures(&device) {
        let oversized = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("oversized probe"),
            size: rune_gpu::Extent3d { width: ATLAS_SIZE, height: ATLAS_START_ROWS * 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: rune_gpu::TextureFormat::R8Unorm,
            usage: rune_gpu::TextureUsages::COPY_SRC | rune_gpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let saved = std::mem::replace(&mut renderer.atlas, oversized.into());
        assert!(!renderer.shrink_oversized_glyph_atlas());
        renderer.atlas = saved;
    }

    let instances: Vec<Instance> = quads
        .iter()
        .filter(|q| q.color == 0 && q.outline.is_none() && q.atlas_page() == 0)
        .map(|q| {
            let [ux, uy] = q.atlas_uv();
            Instance {
                rect: q.rect,
                radii: [q.lcd as u8 as f32, 0.0, 0.0, 0.0],
                fill: [1.0, 1.0, 1.0, 1.0],
                border: [0.0; 4],
                params: [0.0, KIND_GLYPH, 0.0, 1.0],
                uv: [ux, uy, 0.0, 0.0],
                clip: NO_CLIP,
                fade: [0; 4],
            }
        })
        .collect();
    let is_noop = device.adapter_info().backend == rune_gpu::Backend::Noop;
    let target = (!is_noop).then(|| Offscreen::new(&device, viewport.0, viewport.1));
    let render_snapshot = |r: &mut Renderer, atlas: &mut Atlas, tgt: &Option<Offscreen>| -> Option<Vec<u8>> {
        let tgt = tgt.as_ref()?;
        r.prepare(&device, &queue, atlas, &instances, viewport);
        let mut enc = device.create_command_encoder(&Default::default());
        r.draw(&mut enc, &tgt.view, [0.0; 4]);
        tgt.copy(&mut enc);
        r.submit(&queue, enc);
        Some(tgt.read(&device))
    };
    let before_gpu = render_snapshot(&mut renderer, &mut text.atlas, &target);
    let before_alpha = text.atlas.read_page_alpha(0);

    // 4. Grow page 0 (256 -> 512): resend_page(0) uploads all live sparse masks via B2T.
    let stats_before = renderer.uploads.stats();
    let clock_before = text.atlas.global_clock();
    let grow_icon = if ATLAS_PAGE0_START_ROWS >= 1024 { 1030 } else { 300 };
    text.begin_frame();
    assert!(text.icon_quad(&ICON, grow_icon, [0.0, 0.0]).is_some());
    assert!(text.atlas.page_rows(0) > ATLAS_PAGE0_START_ROWS);
    renderer.prepare(&device, &queue, &mut text.atlas, &[], viewport);
    let stats_after = renderer.uploads.stats();
    renderer.submit_uploads();

    assert_eq!(renderer.atlas.height(), ATLAS_PAGE0_START_ROWS * 2);
    let grown_usage = renderer.atlas.usage();
    assert!(!grown_usage.contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT));
    assert!(!grown_usage.contains(rune_gpu::TextureUsages::COPY_SRC));
    assert_eq!(text.atlas.outlines.backing(), rune_text::OutlineBacking::Cpu);
    assert_eq!(text.atlas.global_clock(), clock_before);
    assert_no_gpu_fill_pass(&renderer, "post-growth");

    let direct = stats_after.direct > stats_before.direct;
    let side = u64::from(grow_icon) + 4;
    let row = if direct {
        side
    } else {
        side.next_multiple_of(u64::from(rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT))
    };
    assert!(
        stats_after.bytes - stats_before.bytes > row * side,
        "page-0 growth must resend prior glyph and icon masks via resend_page(0)",
    );

    let after_alpha = text.atlas.read_page_alpha(0);
    let mut non_zero = false;
    for q in &quads {
        if q.color != 0 || q.outline.is_some() || q.atlas_page() != 0 {
            continue;
        }
        let [uxf, uyf] = q.atlas_uv();
        let (ux, uy) = (uxf as usize, uyf as usize);
        let (w, h) = (q.rect[2].round() as usize, q.rect[3].round() as usize);
        for r in 0..h {
            let off = (uy + r) * ATLAS_SIZE as usize + ux;
            assert_eq!(&after_alpha[off..off + w], &before_alpha[off..off + w]);
            non_zero |= after_alpha[off..off + w].iter().any(|&b| b > 0);
        }
    }
    assert!(non_zero, "expected non-zero glyph and icon coverage on page 0");

    if let Some(before) = before_gpu {
        let after = render_snapshot(&mut renderer, &mut text.atlas, &target).expect("after snapshot");
        assert!(before.iter().any(|&b| b > 0), "expected visible rendered glyphs before growth");
        assert_eq!(after, before, "rendered glyphs and icon must match bit-for-bit after growth");
        assert_no_gpu_fill_pass(&renderer, "post-growth draw");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_fills_without_t2t_copy_preserve_settled_glyphs_across_rest_and_page_growth() {
    const ICON: rune_text::Icon = rune_text::Icon {
        name: "box",
        view: 16.0,
        body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
    };

    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let Ok(mut renderer) = Renderer::try_create(&device, OFFSCREEN_FORMAT, false) else {
        return;
    };
    if !matches!(renderer.uber, variant::Uber::Windfoil { .. }) {
        return;
    }

    // Simulate Skylake on 31.0.101.2125: GPU FillPass enabled, R8Unorm T2T copy disabled.
    renderer.is_software_adapter = false;
    renderer.cpu_atlas_fills = false;
    renderer.allow_atlas_t2t_copy = false;
    renderer.atlas = renderer.new_atlas_texture(&device, ATLAS_PAGE0_START_ROWS).into();
    renderer.rebind_all(&device);
    assert!(renderer.atlas.usage().contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT));
    assert!(!renderer.uses_cpu_atlas_fills());
    assert!(!renderer.allows_atlas_t2t_copy());

    let mut text = rune_text::TextSystem::default();
    let _respect = text.set_respect_user_font_smoothing(false);
    text.set_font_smoothing(rune_text::FontSmoothing::WindfoilChromium);
    renderer.attach_text(&mut text.atlas);

    let sample = "Skylake 31.0.101.2125 GPU fill survives rest() + 256->512 growth!";
    let layout = text.layout_rich(sample, &[], rune_core::TextStyle::new(16.0, 400.0), 1.0, None);
    let mut quads = Vec::new();
    text.begin_frame();
    text.glyphs_in_lines_cached(&layout, 0..layout.len(), [4.0, 24.0], 1.0, false, &mut quads);
    assert!(!quads.is_empty());
    assert!(text.atlas.has_pending_fills());

    let viewport = (512, 96);
    renderer.prepare(&device, &queue, &mut text.atlas, &[], viewport);
    renderer.submit_uploads();
    assert!(!text.atlas.has_pending_fills());
    assert_eq!(text.atlas.backing(), rune_text::AtlasBacking::Gpu);
    assert_eq!(text.atlas.outlines.backing(), rune_text::OutlineBacking::Cpu);
    if let variant::Uber::Windfoil { fill, .. } = &renderer.uber {
        assert!(fill.is_ready(), "GPU FillPass must materialize when cpu_atlas_fills is false");
    }

    let instances: Vec<Instance> = quads
        .iter()
        .filter(|q| q.color == 0 && q.outline.is_none() && q.atlas_page() == 0)
        .map(|q| {
            let [ux, uy] = q.atlas_uv();
            Instance {
                rect: q.rect,
                radii: [q.lcd as u8 as f32, 0.0, 0.0, 0.0],
                fill: [1.0, 1.0, 1.0, 1.0],
                border: [0.0; 4],
                params: [0.0, KIND_GLYPH, 0.0, 1.0],
                uv: [ux, uy, 0.0, 0.0],
                clip: NO_CLIP,
                fade: [0; 4],
            }
        })
        .collect();
    let is_noop = device.adapter_info().backend == rune_gpu::Backend::Noop;
    let target = (!is_noop).then(|| Offscreen::new(&device, viewport.0, viewport.1));
    let render_snapshot = |r: &mut Renderer, atlas: &mut Atlas, tgt: &Option<Offscreen>| -> Option<Vec<u8>> {
        let tgt = tgt.as_ref()?;
        r.prepare(&device, &queue, atlas, &instances, viewport);
        let mut enc = device.create_command_encoder(&Default::default());
        r.draw(&mut enc, &tgt.view, [0.0; 4]);
        tgt.copy(&mut enc);
        r.submit(&queue, enc);
        Some(tgt.read(&device))
    };
    let before_gpu = render_snapshot(&mut renderer, &mut text.atlas, &target);

    // Idle rest() must NOT promote Filled -> unrecoverable GpuMask when T2T copy is disabled.
    text.rest();
    renderer.sync_outline_used_rows(text.atlas.outlines.rows());
    renderer.shrink_idle_text_textures();
    assert!(!text.atlas.has_gpu_masks_on_page(0));
    assert!(text.atlas.outlines.has_records());
    assert_eq!(text.atlas.outlines.backing(), rune_text::OutlineBacking::Cpu);

    // Grow page 0 (256 -> 512): resend_page(0) re-queues GPU fills with zero glyph eviction.
    let clock_before = text.atlas.global_clock();
    let grow_icon = if ATLAS_PAGE0_START_ROWS >= 1024 { 1030 } else { 300 };
    text.begin_frame();
    assert!(text.icon_quad(&ICON, grow_icon, [0.0, 0.0]).is_some());
    assert!(text.atlas.page_rows(0) > ATLAS_PAGE0_START_ROWS);
    renderer.prepare(&device, &queue, &mut text.atlas, &[], viewport);
    assert!(
        renderer.fills.lock().unwrap_or_else(|e| e.into_inner()).is_some(),
        "page-0 growth via resend_page(0) must re-queue and stage GPU FillPass for retained glyphs",
    );
    renderer.submit_uploads();

    assert_eq!(renderer.atlas.height(), ATLAS_PAGE0_START_ROWS * 2);
    assert!(renderer.atlas.usage().contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT));
    assert_eq!(text.atlas.global_clock(), clock_before, "growth must not evict settled Windfoil glyphs");
    assert_eq!(text.atlas.outlines.backing(), rune_text::OutlineBacking::Cpu);

    if let Some(before) = before_gpu {
        let after = render_snapshot(&mut renderer, &mut text.atlas, &target).expect("after snapshot");
        assert!(before.iter().any(|&b| b > 0), "expected visible GPU-filled glyphs before rest()");
        assert_eq!(after, before, "GPU-filled glyphs must survive rest() + 256->512 growth bit-for-bit");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn fill_atlas_preserves_pending_fills_when_fill_pass_not_ready() {
    let Some((adapter, device, queue)) = test_adapter_device_and_queue() else {
        return;
    };
    let Ok(mut renderer) = Renderer::try_create(&device, OFFSCREEN_FORMAT, false) else {
        return;
    };
    if !matches!(renderer.uber, variant::Uber::Windfoil { .. }) {
        return;
    }
    renderer.is_software_adapter = false;
    renderer.cpu_atlas_fills = false;
    renderer.atlas = renderer.new_atlas_texture(&device, ATLAS_PAGE0_START_ROWS).into();
    renderer.rebind_all(&device);
    assert!(matches!(&renderer.uber, variant::Uber::Windfoil { fill, .. } if !fill.is_ready()));

    let guard = crate::pipelines::cache::DevicePipelineGuard::register(&adapter, &device);
    let Some(cache) = crate::pipelines::cache::for_device(&device) else {
        return;
    };
    cache.mark_fill_coordinator_shutdown_for_test();

    let mut text = rune_text::TextSystem::default();
    let _respect = text.set_respect_user_font_smoothing(false);
    text.set_font_smoothing(rune_text::FontSmoothing::WindfoilChromium);
    renderer.attach_text(&mut text.atlas);

    let layout = text.layout_rich("Hello", &[], rune_core::TextStyle::new(16.0, 400.0), 1.0, None);
    let mut quads = Vec::new();
    text.begin_frame();
    text.glyphs_in_lines_cached(&layout, 0..layout.len(), [4.0, 24.0], 1.0, false, &mut quads);
    assert!(!quads.is_empty());
    assert!(text.atlas.has_pending_fills());

    let staging = renderer.uploads.staging(&device, &queue);
    assert!(!renderer.fill_atlas(&device, &queue, &staging, &mut text.atlas));
    assert!(
        text.atlas.has_pending_fills(),
        "fill_atlas must keep pending fills queued when FillPass stays unready",
    );
    assert!(matches!(&renderer.uber, variant::Uber::Windfoil { fill, .. } if !fill.is_ready()));
    assert!(renderer.fills.lock().unwrap_or_else(|e| e.into_inner()).is_none());

    // Once the shut-down cache is gone, an empty atlas still keeps FillPass lazy, while the
    // preserved pending fills materialize and stage cleanly.
    drop(cache);
    drop(guard);
    let mut empty = Atlas::new();
    assert!(!renderer.fill_atlas(&device, &queue, &staging, &mut empty));
    assert!(
        matches!(&renderer.uber, variant::Uber::Windfoil { fill, .. } if !fill.is_ready()),
        "fill_atlas must not materialize FillPass when no fills are pending",
    );

    let _ = renderer.upload_outlines(&device, &staging, &mut text.atlas);
    assert!(renderer.fill_atlas(&device, &queue, &staging, &mut text.atlas));
    assert!(!text.atlas.has_pending_fills());
    assert!(matches!(&renderer.uber, variant::Uber::Windfoil { fill, .. } if fill.is_ready()));
    renderer.submit_uploads();
}

#[test]
fn lazy_fill_pass_reports_zero_resources_until_initialized() {
    let mut fill = FillPass::lazy();
    assert!(!fill.is_ready());
    assert_eq!(fill.buffer_breakdown(), (0, 0, 0, 0));
    assert_eq!(fill.buffer_residency(), (0, 0));
    assert_eq!(fill.buffer_residency_usage(), (0, 0, 0));
    assert_eq!(fill.instances_capacity_for_test(), 0);
    fill.clear_last_fill_instances();
    assert!(!fill.is_ready());
}

#[cfg(not(target_arch = "wasm32"))]
mod fill_coord_tests {
    use std::collections::HashMap;
    use std::sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };
    use std::thread::ThreadId;

    use crate::pipelines::cache::UberKey;
    use crate::pipelines::cache::fill_coord::{
        FillPipelineCoordinator, FillPublishOutcome, FillWork,
    };

    fn cache_get(
        cache: &Arc<Mutex<HashMap<UberKey, usize>>>,
        key: UberKey,
    ) -> Option<usize> {
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .copied()
    }

    #[test]
    fn fill_coordinator_deduplicates_concurrent_submits_for_same_key() {
        let coord = Arc::new(FillPipelineCoordinator::<usize>::new());
        let cache = Arc::new(Mutex::new(HashMap::<UberKey, usize>::new()));
        let key = UberKey::Windfoil { precompiled: false };

        let compile_calls = Arc::new(AtomicUsize::new(0));
        let flush_calls = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let cc = Arc::clone(&compile_calls);
        let fc = Arc::clone(&flush_calls);
        let c_pub = Arc::clone(&cache);
        let first = coord.submit(
            key,
            || cache_get(&cache, key),
            move || FillWork {
                build: Box::new(move |_cancel| {
                    cc.fetch_add(1, Ordering::AcqRel);
                    started_tx.send(()).ok();
                    release_rx.recv().ok();
                    Some(42)
                }),
                publish: Box::new(move |val| {
                    let prev = c_pub
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, val);
                    FillPublishOutcome::Published(prev)
                }),
                post_publish: Box::new(move || {
                    fc.fetch_add(1, Ordering::AcqRel);
                }),
            },
        );
        assert!(first, "first submit on empty cache must enqueue warmup");
        started_rx.recv().expect("worker must enter build");

        // Same-thread duplicate submit must deduplicate without invoking `make_work`.
        let second = coord.submit(
            key,
            || cache_get(&cache, key),
            || panic!("duplicate submit for the same UberKey must not create work"),
        );
        assert!(!second, "duplicate submit for in-flight key must return false");

        // Concurrent cross-thread duplicate submit must also deduplicate.
        let coord_t2 = Arc::clone(&coord);
        let cache_t2 = Arc::clone(&cache);
        let barrier = Arc::new(Barrier::new(2));
        let b2 = Arc::clone(&barrier);
        let t2 = std::thread::spawn(move || {
            b2.wait();
            coord_t2.submit(
                key,
                || cache_get(&cache_t2, key),
                || panic!("concurrent duplicate submit must not create work"),
            )
        });
        barrier.wait();
        assert!(!t2.join().expect("thread 2 must not panic"));

        release_tx.send(()).ok();
        assert_eq!(coord.join_or_take(key), Some(42));
        assert_eq!(compile_calls.load(Ordering::Acquire), 1);
        assert_eq!(flush_calls.load(Ordering::Acquire), 1);
        assert_eq!(cache_get(&cache, key), Some(42));
    }

    #[test]
    fn fill_coordinator_join_or_take_awaits_in_flight_and_publishes_into_cache() {
        let coord = Arc::new(FillPipelineCoordinator::<usize>::new());
        let cache = Arc::new(Mutex::new(HashMap::<UberKey, usize>::new()));
        let key = UberKey::Windfoil { precompiled: false };
        let missing_key = UberKey::Classic { precompiled: false };

        assert_eq!(
            coord.join_or_take(missing_key),
            None,
            "join_or_take on an unsubmitted key must return None immediately",
        );

        let compile_calls = Arc::new(AtomicUsize::new(0));
        let flush_calls = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let cc = Arc::clone(&compile_calls);
        let fc = Arc::clone(&flush_calls);
        let c_pub = Arc::clone(&cache);
        assert!(coord.submit(
            key,
            || cache_get(&cache, key),
            move || FillWork {
                build: Box::new(move |_cancel| {
                    cc.fetch_add(1, Ordering::AcqRel);
                    started_tx.send(()).ok();
                    release_rx.recv().ok();
                    Some(99)
                }),
                publish: Box::new(move |val| {
                    let prev = c_pub
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, val);
                    FillPublishOutcome::Published(prev)
                }),
                post_publish: Box::new(move || {
                    fc.fetch_add(1, Ordering::AcqRel);
                }),
            },
        ));
        started_rx.recv().expect("worker must enter build");

        let join_done = Arc::new(AtomicUsize::new(0));

        let coord1 = Arc::clone(&coord);
        let done1 = Arc::clone(&join_done);
        let waiter1 = std::thread::spawn(move || {
            let got = coord1.join_or_take(key);
            done1.fetch_add(1, Ordering::AcqRel);
            got
        });

        let coord2 = Arc::clone(&coord);
        let done2 = Arc::clone(&join_done);
        let waiter2 = std::thread::spawn(move || {
            let got = coord2.join_or_take(key);
            done2.fetch_add(1, Ordering::AcqRel);
            got
        });

        // Wait until both threads have registered on the in-flight slot inside join_or_take
        // before unblocking the worker, eliminating any scheduler race.
        coord.wait_for_waiters_for_test(key, 2);
        assert_eq!(
            join_done.load(Ordering::Acquire),
            0,
            "waiters must block until the in-flight worker finishes",
        );

        release_tx.send(()).ok();
        assert_eq!(waiter1.join().expect("waiter 1"), Some(99));
        assert_eq!(waiter2.join().expect("waiter 2"), Some(99));
        assert_eq!(cache_get(&cache, key), Some(99));
        assert_eq!(compile_calls.load(Ordering::Acquire), 1);
        assert_eq!(flush_calls.load(Ordering::Acquire), 1);

        // A build whose publish is rejected by concurrent eviction returns None and skips flush.
        let rejected_key = UberKey::Windfoil { precompiled: true };
        let rejected_flushes = Arc::new(AtomicUsize::new(0));
        let rf = Arc::clone(&rejected_flushes);
        assert!(coord.submit(
            rejected_key,
            || None,
            move || FillWork {
                build: Box::new(|_| Some(777)),
                publish: Box::new(FillPublishOutcome::Rejected),
                post_publish: Box::new(move || {
                    rf.fetch_add(1, Ordering::AcqRel);
                }),
            },
        ));
        assert_eq!(coord.join_or_take(rejected_key), None);
        assert_eq!(rejected_flushes.load(Ordering::Acquire), 0);

        // Once shut down/evicted, join_or_take must never return a previously completed warmup.
        let completed_key = UberKey::Classic { precompiled: true };
        let (done_tx, done_rx) = mpsc::channel();
        assert!(coord.submit(
            completed_key,
            || None,
            move || FillWork {
                build: Box::new(|_| Some(555)),
                publish: Box::new(|_| FillPublishOutcome::Published(None)),
                post_publish: Box::new(move || {
                    done_tx.send(()).ok();
                }),
            },
        ));
        done_rx.recv().expect("completed warmup published");
        coord.mark_shutdown();
        assert!(coord.is_shutdown());
        assert_eq!(
            coord.join_or_take(completed_key),
            None,
            "join_or_take must discard completed results after shutdown/eviction",
        );
    }

    #[test]
    fn fill_coordinator_handles_distinct_uber_keys_independently() {
        let coord = FillPipelineCoordinator::<usize>::new();
        let cache = Arc::new(Mutex::new(HashMap::<UberKey, usize>::new()));
        let key_a = UberKey::Windfoil { precompiled: false };
        let key_b = UberKey::Windfoil { precompiled: true };
        let key_c = UberKey::Classic { precompiled: false };

        let worker_ids = Arc::new(Mutex::new(Vec::<ThreadId>::new()));
        let (a_started_tx, a_started_rx) = mpsc::channel();
        let (a_release_tx, a_release_rx) = mpsc::channel();
        let (b_started_tx, b_started_rx) = mpsc::channel();
        let (b_release_tx, b_release_rx) = mpsc::channel();

        let make_job = |key: UberKey,
                        val: usize,
                        started: Option<mpsc::Sender<()>>,
                        release: Option<mpsc::Receiver<()>>| {
            let c_pub = Arc::clone(&cache);
            let wids = Arc::clone(&worker_ids);
            move || FillWork {
                build: Box::new(move |_cancel| {
                    wids.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(std::thread::current().id());
                    if let Some(tx) = started {
                        tx.send(()).ok();
                    }
                    if let Some(rx) = release {
                        rx.recv().ok();
                    }
                    Some(val)
                }),
                publish: Box::new(move |v| {
                    let prev = c_pub
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, v);
                    FillPublishOutcome::Published(prev)
                }),
                post_publish: Box::new(|| {}),
            }
        };

        assert!(coord.submit(
            key_a,
            || cache_get(&cache, key_a),
            make_job(key_a, 101, Some(a_started_tx), Some(a_release_rx)),
        ));
        a_started_rx.recv().expect("key_a entered build");

        assert!(coord.submit(
            key_b,
            || cache_get(&cache, key_b),
            make_job(key_b, 202, Some(b_started_tx), Some(b_release_rx)),
        ));
        assert!(coord.submit(
            key_c,
            || cache_get(&cache, key_c),
            make_job(key_c, 303, None, None),
        ));

        a_release_tx.send(()).ok();
        assert_eq!(coord.join_or_take(key_a), Some(101));
        assert_eq!(cache_get(&cache, key_a), Some(101));
        assert_eq!(cache_get(&cache, key_b), None);

        b_started_rx.recv().expect("key_b entered build");
        b_release_tx.send(()).ok();
        assert_eq!(coord.join_or_take(key_b), Some(202));
        assert_eq!(coord.join_or_take(key_c), Some(303));
        assert_eq!(cache_get(&cache, key_b), Some(202));
        assert_eq!(cache_get(&cache, key_c), Some(303));

        let ids = worker_ids.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(ids.len(), 3);
        assert!(
            ids.iter().all(|id| *id == ids[0]),
            "distinct keys must serialize on one background worker thread",
        );
    }

    #[test]
    fn fill_coordinator_drop_joins_in_flight_worker_before_device_teardown() {
        struct MockDevice {
            alive: Arc<AtomicBool>,
            worker_finished: Arc<AtomicBool>,
        }

        impl Drop for MockDevice {
            fn drop(&mut self) {
                assert!(
                    self.worker_finished.load(Ordering::Acquire),
                    "FillPipelineCoordinator::drop must join the in-flight worker before device teardown",
                );
                self.alive.store(false, Ordering::Release);
            }
        }

        struct DeviceWithCoord {
            coord: FillPipelineCoordinator<usize>,
            _device: MockDevice,
        }

        let device_alive = Arc::new(AtomicBool::new(true));
        let worker_finished = Arc::new(AtomicBool::new(false));
        let worker_saw_device_alive = Arc::new(AtomicBool::new(false));
        let queued_ran = Arc::new(AtomicBool::new(false));
        let publish_calls = Arc::new(AtomicUsize::new(0));
        let flush_calls = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = mpsc::channel();

        let owner = DeviceWithCoord {
            coord: FillPipelineCoordinator::new(),
            _device: MockDevice {
                alive: Arc::clone(&device_alive),
                worker_finished: Arc::clone(&worker_finished),
            },
        };

        let alive_w = Arc::clone(&device_alive);
        let finished_w = Arc::clone(&worker_finished);
        let saw_alive_w = Arc::clone(&worker_saw_device_alive);
        let pc = Arc::clone(&publish_calls);
        let fc = Arc::clone(&flush_calls);
        assert!(owner.coord.submit(
            UberKey::Windfoil { precompiled: false },
            || None,
            move || FillWork {
                build: Box::new(move |cancel| {
                    started_tx.send(()).ok();
                    while !cancel.load(Ordering::Acquire) {
                        std::thread::yield_now();
                    }
                    saw_alive_w.store(alive_w.load(Ordering::Acquire), Ordering::Release);
                    finished_w.store(true, Ordering::Release);
                    Some(1)
                }),
                publish: Box::new(move |val| {
                    pc.fetch_add(1, Ordering::AcqRel);
                    FillPublishOutcome::Published(Some(val))
                }),
                post_publish: Box::new(move || {
                    fc.fetch_add(1, Ordering::AcqRel);
                }),
            },
        ));
        started_rx.recv().expect("worker entered active build");

        let qr = Arc::clone(&queued_ran);
        assert!(owner.coord.submit(
            UberKey::Windfoil { precompiled: true },
            || None,
            move || FillWork {
                build: Box::new(move |_cancel| {
                    qr.store(true, Ordering::Release);
                    Some(2)
                }),
                publish: Box::new(|_| FillPublishOutcome::Published(None)),
                post_publish: Box::new(|| {}),
            },
        ));

        // Dropping `owner` drops `coord` before `_device`, joining the worker before `_device` drops.
        drop(owner);

        assert!(worker_saw_device_alive.load(Ordering::Acquire));
        assert!(worker_finished.load(Ordering::Acquire));
        assert!(!device_alive.load(Ordering::Acquire));
        assert!(
            !queued_ran.load(Ordering::Acquire),
            "queued warmup must be aborted on Drop without compiling",
        );
        assert_eq!(publish_calls.load(Ordering::Acquire), 0);
        assert_eq!(flush_calls.load(Ordering::Acquire), 0);
    }
}
