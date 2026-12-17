//! Unit and GPU readback tests for `FillDrift`, `Renderer::fill_drift`, and
//! `Renderer::fill_drift_with_text`.

use super::FillDrift;

#[test]
fn zero_masks_and_unavailable_are_distinguishable_from_exact_agreement() {
    let empty = FillDrift::default();
    assert!(!empty.has_comparisons());
    assert!(empty.is_complete());
    assert!(!empty.is_exact());

    let exact = FillDrift {
        masks: 12,
        texels: 1024,
        off_by: [0; 3],
        max: 0,
        unavailable: 0,
    };
    assert!(exact.has_comparisons());
    assert!(exact.is_complete());
    assert!(exact.is_exact());

    let partial_unavailable = FillDrift {
        masks: 12,
        texels: 1024,
        off_by: [0; 3],
        max: 0,
        unavailable: 1,
    };
    assert!(partial_unavailable.has_comparisons());
    assert!(!partial_unavailable.is_complete());
    assert!(!partial_unavailable.is_exact());

    let all_unavailable = FillDrift {
        masks: 0,
        texels: 0,
        off_by: [0; 3],
        max: 0,
        unavailable: 7,
    };
    assert!(!all_unavailable.has_comparisons());
    assert!(!all_unavailable.is_complete());
    assert!(!all_unavailable.is_exact());

    let drifted = FillDrift {
        masks: 12,
        texels: 1024,
        off_by: [1, 0, 0],
        max: 1,
        unavailable: 0,
    };
    assert!(drifted.has_comparisons());
    assert!(drifted.is_complete());
    assert!(!drifted.is_exact());

    // `release_cpu_outlines` must gate on explicit `RUNE_FILL_DRIFT` (`fill_drift_enabled()`),
    // NOT `atlas_copy_src()` (which is unconditionally `true` under `#[cfg(test)]`).
    let mut atlas = rune_text::Atlas::new();
    atlas.outlines = rune_text::outline::OutlineStore::from_texels(vec![
        [1u32; 4];
        rune_text::outline::WIDTH as usize + 4
    ]);
    atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    crate::Renderer::release_cpu_outlines(&mut atlas, false);
    if cfg!(target_vendor = "apple")
        || super::fill_drift_enabled()
        || rune_text::fill_bench::is_recording()
    {
        assert_eq!(atlas.outlines.backing(), rune_text::OutlineBacking::Cpu);
    } else {
        assert_eq!(
            atlas.outlines.backing(),
            rune_text::OutlineBacking::Gpu,
            "release_cpu_outlines must still switch to OutlineBacking::Gpu in #[cfg(test)] when RUNE_FILL_DRIFT and RUNE_FILL_RECORD are unset",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn real_test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(
        instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
    )
    .ok()?;
    if adapter.get_info().backend == rune_gpu::Backend::Noop {
        return None;
    }
    rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn fill_drift_after_outline_release_reports_unavailable_regenerates_clean_and_catches_tampered_texels() {
    let Some((device, queue)) = real_test_device_and_queue() else {
        return;
    };
    // Explicitly request Windfoil (`classic = false`) so macOS does not start in `Uber::Classic`
    // (`Support::Untried`, which fills masks on CPU instead of queueing GPU fills), and check
    // Windfoil availability before rasterizing.
    let Ok(mut renderer) = crate::Renderer::try_create(&device, crate::OFFSCREEN_FORMAT, false)
    else {
        return;
    };
    if !matches!(renderer.uber, crate::variant::Uber::Windfoil { .. }) {
        return;
    }
    // Force hardware GPU FillPass path even on software CI adapters (WARP / lavapipe) while
    // skipping only `wgpu::Backend::Noop` above.
    renderer.set_software_adapter_for_test(false);
    if !renderer.atlas.usage().contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT) {
        renderer.atlas =
            crate::Renderer::atlas_texture(&device, true, crate::ATLAS_PAGE0_START_ROWS).into();
        renderer.rebind_all(&device);
    }

    let mut text = rune_text::TextSystem::default();
    let _ = text.set_respect_user_font_smoothing(false);
    text.set_font_smoothing(rune_text::FontSmoothing::WindfoilChromium);
    renderer.attach_text(&mut text.atlas);

    let mut quads = Vec::new();
    for &(size, line) in &[
        (14.0f32, "GPU fill drift baseline 0123456789!"),
        (24.0f32, "Second shelf ABCDEFG"),
    ] {
        let style = rune_core::TextStyle::new(size, 400.0);
        let layout = text.layout_rich(line, &[], style, 1.0, None);
        quads.clear();
        text.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
    }
    assert!(text.atlas.has_pending_fills(), "expected Windfoil pending fills");

    // 1. Upload outlines and run GPU FillPass while retaining CPU outlines (`retain_cpu = true`).
    renderer.prepare_inner_impl(
        &device,
        &queue,
        &mut text.atlas,
        &[],
        (256, 256),
        false,
        false,
        true,
        false,
        true,
    );
    assert_eq!(text.atlas.outlines.backing(), rune_text::OutlineBacking::Cpu);

    let retained = renderer.fill_drift(&device, &queue, &text.atlas);
    assert!(retained.has_comparisons(), "expected compared GPU-filled masks");
    assert!(retained.is_complete(), "retained CPU outlines must report 0 unavailable masks");
    assert!(retained.texels > 0);
    assert!(
        retained.max <= 1 && retained.off_by[1] == 0 && retained.off_by[2] == 0,
        "retained GPU-vs-CPU fill drift should be at most 1 rounding level, got {retained:?}",
    );

    // 2. Drop CPU outline texels (`OutlineBacking::Gpu`): `fill_drift` must report every mask as
    //    `unavailable` instead of comparing against blank CPU references, while
    //    `fill_drift_with_text` reconstructs the exact CPU reference and matches `retained`.
    text.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!text.atlas.outlines.set_backing(rune_text::OutlineBacking::Gpu));
    assert_eq!(text.atlas.outlines.cpu_texel_bytes(), 0);

    let released = renderer.fill_drift(&device, &queue, &text.atlas);
    assert_eq!(released.masks, 0, "dropped CPU outlines must not compare against blank masks");
    assert_eq!(released.texels, 0);
    assert_eq!(released.max, 0);
    assert_eq!(released.off_by, [0; 3]);
    assert_eq!(released.unavailable, retained.masks);
    assert!(!released.has_comparisons());
    assert!(!released.is_complete());
    assert!(!released.is_exact());

    let regenerated = renderer.fill_drift_with_text(&device, &queue, &text);
    assert_eq!(
        regenerated, retained,
        "fill_drift_with_text after OutlineBacking::Gpu drop must match retained fill_drift identically",
    );

    // 3. Tamper with one filled glyph mask in the GPU atlas (`^ 0xFF`) and verify
    //    `fill_drift_with_text` catches the corruption instead of silently reporting clean.
    let (reconstructed_fills, unavail) = text.gpu_fills_reconstructed();
    assert_eq!(unavail, 0);
    let (page, [x, y, w, h], cpu) = reconstructed_fills
        .into_iter()
        .find(|(_, _, bytes)| bytes.iter().any(|&b| b > 0))
        .expect("expected at least one non-blank reconstructed glyph mask");
    let target: &rune_gpu::Texture = if page == 0 {
        renderer.atlas.as_ref()
    } else {
        renderer.atlas_pages[usize::from(page) - 1].0.as_ref()
    };
    let inverted: Vec<u8> = cpu.iter().map(|&b| b ^ 0xFF).collect();
    queue.write_texture(
        rune_gpu::TexelCopyTextureInfo {
            texture: target,
            mip_level: 0,
            origin: rune_gpu::Origin3d { x, y, z: 0 },
            aspect: rune_gpu::TextureAspect::All,
        },
        &inverted,
        rune_gpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(w),
            rows_per_image: Some(h),
        },
        rune_gpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );

    let tampered = renderer.fill_drift_with_text(&device, &queue, &text);
    assert_eq!(tampered.masks, retained.masks);
    assert_eq!(tampered.unavailable, 0);
    assert!(
        tampered.max >= 128 && tampered.off_by[2] > 0,
        "tampered GPU atlas texels must be caught by fill_drift_with_text, got {tampered:?}",
    );
    assert!(!tampered.is_exact());
}
