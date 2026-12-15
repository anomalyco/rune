//! Unit and headless-GPU tests for the per-window CPU/GPU resource residency ledger.

use super::residency::{
    MemoryDomain, OwnerResidency, ResidencyLedger, ResourceOwner, SharedAllocation,
    SharedHandleKey, WindowResidency, mip_chain_bytes, texture_logical_bytes,
};
use super::*;

#[test]
fn mip_chain_math_exact_single_multi_non_pow2_layers_and_edge_cases() {
    // 1-mip textures across all Rune texel formats.
    assert_eq!(mip_chain_bytes(2048, 256, 1, 1, 1), 512 * 1024); // R8 glyph atlas page 0 start
    assert_eq!(mip_chain_bytes(2048, 2048, 1, 1, 1), 4 * 1024 * 1024); // full R8 page
    assert_eq!(mip_chain_bytes(1024, 64, 1, 1, 4), 256 * 1024); // RGBA8 image shelf start
    assert_eq!(mip_chain_bytes(1024, 4, 1, 1, 16), 64 * 1024); // Rgba32Uint outlines start (MIN_ROWS)
    assert_eq!(mip_chain_bytes(1024, 16, 1, 1, 16), 256 * 1024); // 16-row Rgba32Uint outlines
    assert_eq!(mip_chain_bytes(1920, 1080, 1, 1, 4), 8_294_400); // 1080p SDR target
    assert_eq!(mip_chain_bytes(1920, 1080, 1, 1, 8), 16_588_800); // 1080p HDR Rgba16Float target

    // Power-of-two 3-mip chain: (4*4 + 2*2 + 1*1) * 4 = 21 * 4 = 84.
    assert_eq!(mip_chain_bytes(4, 4, 3, 1, 4), 84);

    // 7-mip backdrop blur pyramid (one chain): 256x128 @ Rgba16Float (8 B/px).
    let expected_pyr = (256u64 * 128 + 128 * 64 + 64 * 32 + 32 * 16 + 16 * 8 + 8 * 4 + 4 * 2) * 8;
    assert_eq!(mip_chain_bytes(256, 128, 7, 1, 8), expected_pyr);

    // Non-power-of-two clamping to max(1, w >> i) * max(1, h >> i):
    // 13x7 across 5 mips: (13*7) + (6*3) + (3*1) + (1*1) + (1*1) = 91 + 18 + 3 + 1 + 1 = 114.
    assert_eq!(mip_chain_bytes(13, 7, 5, 1, 4), 114 * 4);

    // Array layers multiply the full mip chain.
    assert_eq!(mip_chain_bytes(13, 7, 5, 3, 4), 114 * 4 * 3);

    // Zero inputs return 0 cleanly.
    assert_eq!(mip_chain_bytes(0, 64, 1, 1, 4), 0);
    assert_eq!(mip_chain_bytes(64, 0, 1, 1, 4), 0);
    assert_eq!(mip_chain_bytes(64, 64, 0, 1, 4), 0);
    assert_eq!(mip_chain_bytes(64, 64, 1, 0, 4), 0);
    assert_eq!(mip_chain_bytes(64, 64, 1, 1, 0), 0);

    // Extreme mip counts (>= 32) never shift-overflow; levels past 1x1 clamp to 1x1.
    assert_eq!(mip_chain_bytes(2, 2, 35, 1, 4), (4 + 34) * 4);

    // Saturating overflow safety.
    assert_eq!(
        mip_chain_bytes(u32::MAX, u32::MAX, 1, u32::MAX, u64::MAX),
        u64::MAX
    );
}

#[test]
fn owner_invariants_and_domain_separation_hold() {
    let mut snap = WindowResidency::new(7, 42);
    snap.owner_mut(ResourceOwner::GpuGlyphAtlas)
        .add_pinned(512 * 1024, 128 * 1024, 1);
    snap.owner_mut(ResourceOwner::CpuGlyphAtlas).add_classified(
        1024 * 1024,
        256 * 1024,
        512 * 1024,
        512 * 1024,
        0,
        2,
    );
    snap.owner_mut(ResourceOwner::LayerSurfaces)
        .add_evictable(4 * 1024 * 1024, 0, 3);
    snap.owner_mut(ResourceOwner::StagingRings)
        .add_in_flight(256 * 1024, 256 * 1024, 2);

    // Defensive clamping: passing used > allocated or classified > allocated still preserves invariants.
    let mut clamped = OwnerResidency::default();
    clamped.add_classified(100, 999, 70, 50, 50, 1);
    assert!(clamped.check_invariants());
    assert_eq!(clamped.allocated_bytes, 100);
    assert_eq!(clamped.used_bytes, 100);
    assert_eq!(clamped.pinned_bytes, 70);
    assert_eq!(clamped.evictable_bytes, 30);
    assert_eq!(clamped.in_flight_bytes, 0);

    assert!(snap.check_invariants());

    // GPU logical totals strictly exclude CpuGlyphAtlas (`MemoryDomain::CpuHeap`).
    let gpu = snap.gpu_logical_totals();
    assert_eq!(
        gpu.allocated_bytes,
        512 * 1024 + 4 * 1024 * 1024 + 256 * 1024
    );
    assert_eq!(gpu.used_bytes, 128 * 1024 + 256 * 1024);
    assert_eq!(gpu.pinned_bytes, 512 * 1024);
    assert_eq!(gpu.evictable_bytes, 4 * 1024 * 1024);
    assert_eq!(gpu.in_flight_bytes, 256 * 1024);
    assert!(gpu.check_invariants());

    // CPU heap totals strictly include CpuGlyphAtlas only.
    let cpu = snap.cpu_heap_totals();
    assert_eq!(cpu.allocated_bytes, 1024 * 1024);
    assert_eq!(cpu.used_bytes, 256 * 1024);
    assert_eq!(cpu.pinned_bytes, 512 * 1024);
    assert_eq!(cpu.evictable_bytes, 512 * 1024);
    assert_eq!(cpu.in_flight_bytes, 0);
    assert!(cpu.check_invariants());

    // Canonical owner names and domains.
    assert_eq!(ResourceOwner::CpuGlyphAtlas.domain(), MemoryDomain::CpuHeap);
    for owner in ResourceOwner::ALL {
        if owner != ResourceOwner::CpuGlyphAtlas {
            assert_eq!(owner.domain(), MemoryDomain::GpuLogical);
        }
        assert!(!owner.as_str().is_empty());
    }
}

#[test]
fn ledger_deduplicates_shared_handles_across_windows() {
    let mut ledger = ResidencyLedger::new();

    // Window 1 and Window 2 have distinct exclusive layer targets on epoch 1.
    let mut w1 = WindowResidency::new(1, 101);
    w1.owner_mut(ResourceOwner::LayerSurfaces)
        .add_pinned(2 << 20, 2 << 20, 1);
    let mut w2 = WindowResidency::new(1, 102);
    w2.owner_mut(ResourceOwner::LayerSurfaces)
        .add_pinned(3 << 20, 3 << 20, 1);
    ledger.record_window(w1);
    ledger.record_window(w2);

    // Both windows reference the SAME shared native-surface texture handle (8 MiB).
    let shared_key = SharedHandleKey {
        device_epoch: 1,
        owner: ResourceOwner::NativeSurfaceImports,
        handle_id: 0xDEAD_BEEF,
    };
    let mut shared_res = OwnerResidency::default();
    shared_res.add_pinned(8 << 20, 8 << 20, 1);
    let shared_alloc = SharedAllocation {
        key: shared_key,
        residency: shared_res,
    };
    ledger.record_shared(101, shared_alloc);
    ledger.record_shared(102, shared_alloc);

    let agg = ledger.aggregate();
    assert!(agg.check_invariants());
    assert_eq!(agg.window_count, 2);
    assert_eq!(agg.shared_handle_count, 1);
    assert_eq!(
        agg.owner(ResourceOwner::LayerSurfaces).allocated_bytes,
        5 << 20
    );
    // Counted ONCE (8 MiB), NOT doubled to 16 MiB!
    assert_eq!(
        agg.owner(ResourceOwner::NativeSurfaceImports)
            .allocated_bytes,
        8 << 20
    );
    assert_eq!(agg.gpu_logical.allocated_bytes, (5 + 8) << 20);

    // Closing window 1 keeps the shared handle alive for window 2.
    ledger.remove_window(101);
    let after_w1 = ledger.aggregate();
    assert_eq!(after_w1.window_count, 1);
    assert_eq!(after_w1.shared_handle_count, 1);
    assert_eq!(
        after_w1.owner(ResourceOwner::LayerSurfaces).allocated_bytes,
        3 << 20
    );
    assert_eq!(
        after_w1
            .owner(ResourceOwner::NativeSurfaceImports)
            .allocated_bytes,
        8 << 20
    );

    // Closing window 2 drops the shared handle completely.
    ledger.remove_window(102);
    let after_w2 = ledger.aggregate();
    assert_eq!(after_w2.window_count, 0);
    assert_eq!(after_w2.shared_handle_count, 0);
    assert_eq!(after_w2.gpu_logical.allocated_bytes, 0);
}

#[test]
fn device_epoch_bump_resets_stale_device_entries_cleanly() {
    let mut ledger = ResidencyLedger::new();

    // Epoch 1 entries (simulating pre-device-loss WebGPU / DX12 resources).
    let mut old_w1 = WindowResidency::new(1, 1);
    old_w1
        .owner_mut(ResourceOwner::GpuGlyphAtlas)
        .add_pinned(4 << 20, 2 << 20, 1);
    old_w1
        .owner_mut(ResourceOwner::BlurSurfaces)
        .add_evictable(6 << 20, 0, 2);
    ledger.record_window(old_w1);

    let old_shared = SharedHandleKey {
        device_epoch: 1,
        owner: ResourceOwner::ImageAtlas,
        handle_id: 77,
    };
    let mut old_img = OwnerResidency::default();
    old_img.add_pinned(4 << 20, 4 << 20, 1);
    ledger.record_shared(
        1,
        SharedAllocation {
            key: old_shared,
            residency: old_img,
        },
    );

    // Epoch 2 entry (fresh recreated device after loss).
    let mut fresh_w2 = WindowResidency::new(2, 2);
    fresh_w2
        .owner_mut(ResourceOwner::GpuGlyphAtlas)
        .add_pinned(512 << 10, 64 << 10, 1);
    ledger.record_window(fresh_w2);

    // Advance device epoch to 2: every epoch-1 window and shared handle is purged cleanly.
    let dropped = ledger.advance_device_epoch(2);
    assert_eq!(
        dropped, 2,
        "stale epoch-1 window and shared handle must both be dropped"
    );
    assert!(ledger.window(1).is_none());
    assert_eq!(ledger.window(2), Some(fresh_w2));

    let agg = ledger.aggregate();
    assert!(agg.check_invariants());
    assert_eq!(agg.device_epoch, Some(2));
    assert_eq!(agg.window_count, 1);
    assert_eq!(agg.shared_handle_count, 0);
    assert_eq!(
        agg.owner(ResourceOwner::GpuGlyphAtlas).allocated_bytes,
        512 << 10
    );
    assert_eq!(agg.owner(ResourceOwner::BlurSurfaces).allocated_bytes, 0);
    assert_eq!(agg.owner(ResourceOwner::ImageAtlas).allocated_bytes, 0);

    // Purging epoch 2 explicitly clears the remaining device cleanly too.
    assert_eq!(ledger.purge_device_epoch(2), 1);
    assert_eq!(ledger.aggregate().gpu_logical.allocated_bytes, 0);
}

#[test]
fn runtime_headless_residency_separates_cpu_glyph_atlas_from_gpu_logical() {
    use crate::{Env, Runtime, el, text};
    let mut rt = Runtime::new(
        (),
        |_, _| el().child(text("Residency ledger glyph test 1234567890")),
        (320.0, 120.0),
        Env::default(),
    );
    rt.frame(0.0);

    let snap = rt.residency_snapshot();
    assert!(snap.check_invariants());
    assert_ne!(snap.window_id, 0);
    // Headless runtime with no GPU renderer attached reports 0 GPU logical bytes and non-zero CPU glyph bytes.
    assert_eq!(snap.gpu_logical_totals().allocated_bytes, 0);
    let cpu = snap.owner(ResourceOwner::CpuGlyphAtlas);
    assert!(
        cpu.allocated_bytes > 0,
        "rendered text allocates CPU glyph atlas rows"
    );
    assert!(cpu.used_bytes <= cpu.allocated_bytes);
    assert_eq!(snap.cpu_heap_totals().allocated_bytes, cpu.allocated_bytes);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_texture_logical_bytes_matches_mip_chain_math() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("residency-mip-test"),
        size: rune_gpu::Extent3d {
            width: 64,
            height: 32,
            depth_or_array_layers: 1,
        },
        mip_level_count: 4,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
        usage: rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let expected = mip_chain_bytes(64, 32, 4, 1, 4);
    assert_eq!(texture_logical_bytes(&tex), expected);
    assert_eq!(expected, (64 * 32 + 32 * 16 + 16 * 8 + 8 * 4) * 4);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn renderer_evictable_bytes_drop_to_zero_after_trim_unused_and_rest_release() {
    use crate::{Color, Env, Runtime, el};

    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);

    struct ViewState {
        show: bool,
        img: crate::Pixels,
    }
    fn view(s: &ViewState, _: &mut crate::Cx<ViewState>) -> crate::El {
        if s.show {
            el().size(200.0, 200.0)
                .fill(Color {
                    r: 0.1,
                    g: 0.2,
                    b: 0.3,
                    a: 1.0,
                })
                .child(
                    el().size(120.0, 80.0)
                        .fill(Color {
                            r: 0.8,
                            g: 0.2,
                            b: 0.2,
                            a: 1.0,
                        })
                        .opacity(0.95)
                        .key("cached-card")
                        .cache()
                        .child(el().size(64.0, 64.0).pixels(&s.img)),
                )
                .child(
                    el().size(100.0, 60.0)
                        .fill(Color {
                            r: 1.0,
                            g: 1.0,
                            b: 1.0,
                            a: 0.2,
                        })
                        .backdrop_blur(12.0),
                )
        } else {
            el().size(200.0, 200.0).fill(Color {
                r: 0.1,
                g: 0.2,
                b: 0.3,
                a: 1.0,
            })
        }
    }
    let img = crate::Pixels::new();
    img.set(64, 64, vec![200u8; 64 * 64 * 4]);
    let mut rt = Runtime::new(
        ViewState { show: true, img },
        view,
        (200.0, 200.0),
        Env::default(),
    );

    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("residency-target"),
        size: rune_gpu::Extent3d {
            width: 200,
            height: 200,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());

    // Frame 1: cached layer + image + backdrop blur all active.
    rt.frame(0.0);
    {
        let core = rt.core_mut();
        renderer.upload_images(device, queue, &mut core.images);
        renderer.prepare_ui(
            device,
            queue,
            &mut core.text.atlas,
            &core.instances,
            (200, 200),
        );
    }
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &view, rt.clear_color());
    queue.submit([enc.finish()]);
    rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).ok();

    let active_snap =
        renderer.residency_snapshot(1, Some(&rt.core().text.atlas), Some(&rt.core().images));
    assert!(active_snap.check_invariants());
    assert_eq!(active_snap.device_epoch, renderer.device_key().as_u64());
    assert!(
        active_snap
            .owner(ResourceOwner::GpuGlyphAtlas)
            .allocated_bytes
            >= 512 * 1024
    );
    assert!(
        active_snap
            .owner(ResourceOwner::InstanceBuffers)
            .allocated_bytes
            > 0
    );
    assert!(
        active_snap
            .owner(ResourceOwner::LayerSurfaces)
            .allocated_bytes
            > 0
    );
    assert!(
        active_snap
            .owner(ResourceOwner::BlurSurfaces)
            .allocated_bytes
            > 0
    );
    assert!(active_snap.owner(ResourceOwner::ImageAtlas).allocated_bytes > 4);

    // Frame 2: hide cached layer, image, and backdrop blur and advance past any exit transition
    // so their GPU surfaces move into retained/spare/inactive pools and become evictable.
    rt.state.show = false;
    rt.invalidate();
    rt.frame(1.0);
    rt.frame(1.0);
    {
        let core = rt.core_mut();
        renderer.upload_images(device, queue, &mut core.images);
        renderer.prepare_ui(
            device,
            queue,
            &mut core.text.atlas,
            &core.instances,
            (200, 200),
        );
    }
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &view, rt.clear_color());
    queue.submit([enc.finish()]);
    rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).ok();

    let before_reclaim =
        renderer.residency_snapshot(1, Some(&rt.core().text.atlas), Some(&rt.core().images));
    assert!(before_reclaim.check_invariants());
    assert!(
        before_reclaim
            .owner(ResourceOwner::LayerSurfaces)
            .evictable_bytes
            > 0,
        "hidden El::cache target must be reported as evictable before trim/rest: active={:?} before={:?} stats={:?} spare={} insts={}",
        active_snap.owner(ResourceOwner::LayerSurfaces),
        before_reclaim.owner(ResourceOwner::LayerSurfaces),
        renderer.layer_stats(),
        renderer.spare_layers(),
        rt.instances.len(),
    );
    assert!(
        before_reclaim
            .owner(ResourceOwner::BlurSurfaces)
            .evictable_bytes
            > 0,
        "unused backdrop copy and blur pyramid must be reported as evictable before trim/rest"
    );
    assert!(
        before_reclaim
            .owner(ResourceOwner::ImageAtlas)
            .evictable_bytes
            > 0,
        "unshown image page must be reported as evictable before trim/rest"
    );

    // Run active trim (`trim_unused`) after enough frames to pass retained grace:
    // blur surfaces and unshown image pages drop immediately.
    for _ in 0..4 {
        let core = rt.core_mut();
        renderer.prepare_ui(
            device,
            queue,
            &mut core.text.atlas,
            &core.instances,
            (200, 200),
        );
    }
    {
        let core = rt.core_mut();
        core.images.trim_unused();
        renderer.trim_unused(&mut core.text.atlas.resident_caches, &core.images);
    }
    let after_trim =
        renderer.residency_snapshot(1, Some(&rt.core().text.atlas), Some(&rt.core().images));
    assert!(after_trim.check_invariants());
    assert_eq!(
        after_trim
            .owner(ResourceOwner::BlurSurfaces)
            .evictable_bytes,
        0,
        "TrimUnused must drop evictable blur surfaces to 0"
    );
    assert_eq!(
        after_trim.owner(ResourceOwner::ImageAtlas).evictable_bytes,
        0,
        "TrimUnused must prune emptied image pages so evictable_bytes drops to 0"
    );

    // Run rest release (`give_back(true)` + `trim_uploads()`): EVERY GPU owner's evictable bytes drop to 0.
    {
        let core = rt.core_mut();
        core.rest();
        renderer.give_back(true, &mut core.text.atlas.resident_caches, &core.images);
        rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).ok();
        renderer.trim_uploads();
    }
    let after_rest =
        renderer.residency_snapshot(1, Some(&rt.core().text.atlas), Some(&rt.core().images));
    assert!(after_rest.check_invariants());
    assert_eq!(
        after_rest.total_evictable_gpu_bytes(),
        0,
        "after give_back(true) + trim_uploads(), all GPU evictable_bytes must drop to 0: {after_rest:?}"
    );
    assert_eq!(
        after_rest
            .owner(ResourceOwner::StagingRings)
            .evictable_bytes,
        0,
        "trim_uploads() must drop reusable staging ring chunks to 0"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn staging_residency_tracks_pinned_in_flight_evictable_and_trim_to_zero() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let staging = rune_staging::Staging::new(device, queue);
    let dst = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("residency-staging-dst"),
        size: 4096,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::VERTEX,
        mapped_at_creation: false,
    });

    // 1. Pending write in active chunk => pinned > 0, used <= allocated.
    let payload = vec![7u8; 1024];
    staging.write_buffer(&dst, 0, &payload);
    let r_active = staging.residency();
    assert!(r_active.used_bytes <= r_active.allocated_bytes);
    if r_active.allocated_bytes > 0 {
        assert!(r_active.pinned_bytes > 0);
        assert_eq!(r_active.in_flight_bytes, 0);
    }

    // 2. Submit and wait for GPU completion => chunk moves to returned/evictable (or 0 if direct writer).
    staging.submit();
    rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).ok();
    let r_returned = staging.residency();
    assert!(r_returned.used_bytes <= r_returned.allocated_bytes);
    assert_eq!(r_returned.in_flight_bytes, 0);
    assert_eq!(r_returned.pinned_bytes, 0);

    // 3. trim() frees all reusable chunks => evictable_bytes == 0.
    staging.trim();
    let r_trimmed = staging.residency();
    assert_eq!(r_trimmed.evictable_bytes, 0);
    assert_eq!(r_trimmed.allocated_bytes, 0);
    assert_eq!(r_trimmed.used_bytes, 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_backed_atlas_and_outline_shadows_drop_cleanly_without_losing_gpu_usage() {
    use crate::{Env, Runtime, el, text};

    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new(
        (),
        |_, _| el().child(text("GPU-backed shadow drop residency check 0123456789")),
        (320.0, 120.0),
        Env::default(),
    );
    rt.frame(0.0);

    // Prepare on GPU: switches Atlas/OutlineStore into GPU-backed mode and uploads dirty rows.
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("residency-gpu-shadow-target"),
        size: rune_gpu::Extent3d {
            width: 320,
            height: 120,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    {
        let core = rt.core_mut();
        renderer.prepare_ui(
            device,
            queue,
            &mut core.text.atlas,
            &core.instances,
            (320, 120),
        );
    }
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &view, rt.clear_color());
    queue.submit([enc.finish()]);
    rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).ok();

    let snap = renderer.residency_snapshot(7, Some(&rt.core().text.atlas), Some(&rt.core().images));
    assert!(snap.check_invariants());
    // Deferred partial-damage texture stays unallocated (0 B) until two consecutive eligible arms.
    assert!(!renderer.has_retained_damage());
    assert_eq!(snap.owner(ResourceOwner::LayerSurfaces).allocated_bytes, 0);
    // GPU glyph atlas retains accurate allocated and used bytes even after CPU flat shadow drop.
    let gpu_glyph = snap.owner(ResourceOwner::GpuGlyphAtlas);
    let cpu_glyph = snap.owner(ResourceOwner::CpuGlyphAtlas);
    assert!(gpu_glyph.allocated_bytes >= 512 * 1024);
    assert!(gpu_glyph.used_bytes <= gpu_glyph.allocated_bytes);
    assert!(cpu_glyph.used_bytes <= cpu_glyph.allocated_bytes);
    // GPU-backed flat page 0 shadow (`Atlas::data`) is released after upload (no 256 KiB flat copy).
    assert_eq!(rt.core().text.atlas.data.capacity(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn frame_residency_publishing_is_off_by_default_until_enabled() {
    use super::residency::{
        ResidencyDetail, publish_frame_residency_if_enabled, remove_window_residency,
        residency_tracking_enabled, set_residency_tracking, window_residency_snapshot,
    };
    use crate::{Env, Runtime, el, text};

    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new(
        (),
        |_, _| el().child(text("opt-in frame publish gate")),
        (160.0, 80.0),
        Env::default(),
    );
    rt.frame(0.0);
    {
        let core = rt.core_mut();
        renderer.prepare_ui(
            &gpu.device,
            &gpu.queue,
            &mut core.text.atlas,
            &core.instances,
            (160, 80),
        );
    }

    let wid = 0x5EED_CAFE_1234_5678;
    remove_window_residency(wid);
    set_residency_tracking(false);
    assert!(!residency_tracking_enabled());

    // Off by default: frame helper skips pool walk and global ledger publish.
    assert!(
        publish_frame_residency_if_enabled(
            &renderer,
            wid,
            &rt.core().text.atlas,
            &rt.core().images,
            ResidencyDetail::LayerPools,
        )
        .is_none()
    );
    assert!(window_residency_snapshot(wid).is_none());

    // Once enabled: publishes into the global ledger cleanly.
    set_residency_tracking(true);
    let published = publish_frame_residency_if_enabled(
        &renderer,
        wid,
        &rt.core().text.atlas,
        &rt.core().images,
        ResidencyDetail::Owners,
    )
    .expect("enabled tracking must publish snapshot");
    assert_eq!(
        published.layer_pools(),
        None,
        "owner-only publication carries no breakdown"
    );
    let published = published.residency();
    assert!(published.check_invariants());
    assert_eq!(window_residency_snapshot(wid), Some(published));

    // A detailed frame publication: one walk, the ledger gets the same owners, pools reconcile.
    let detailed = publish_frame_residency_if_enabled(
        &renderer,
        wid,
        &rt.core().text.atlas,
        &rt.core().images,
        ResidencyDetail::LayerPools,
    )
    .expect("enabled tracking must publish snapshot");
    assert_eq!(
        detailed.residency(),
        published,
        "detail must not change the owner totals"
    );
    assert!(detailed.layer_pools().is_some() && detailed.reconciles());
    assert_eq!(window_residency_snapshot(wid), Some(detailed.residency()));

    // Clean up global state.
    set_residency_tracking(false);
    remove_window_residency(wid);
    assert!(window_residency_snapshot(wid).is_none());
}
