use super::{BoundedCache, CachedPlaneViews, CoupledIngestCache, DualKey, PlaneViewKey, SeenRing};
use crate::native_surface::Format;
use std::sync::{Arc, Weak};

#[derive(Clone, Debug)]
struct FakeHandle(Arc<u32>);

impl PartialEq for FakeHandle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[test]
fn bounded_cache_reuses_hits_and_evicts_least_recently_used() {
    let mut cache: BoundedCache<(usize, u32, [u32; 2]), u32> = BoundedCache::new(3, 60);
    let mut builds = 0u32;
    let fetch = |cache: &mut BoundedCache<(usize, u32, [u32; 2]), u32>,
                 builds: &mut u32,
                 frame: u64,
                 slot: usize,
                 tex: u32,
                 sz: [u32; 2]| {
        let (_, &val) = cache.get_or_insert_by(
            frame,
            |k: &(usize, u32, [u32; 2])| k.0 == slot && k.1 == tex && k.2 == sz,
            || {
                *builds += 1;
                ((slot, tex, sz), *builds)
            },
        );
        val
    };

    let v1 = fetch(&mut cache, &mut builds, 1, 0, 10, [1920, 1080]);
    let v2 = fetch(&mut cache, &mut builds, 2, 0, 20, [1920, 1080]);
    let v3 = fetch(&mut cache, &mut builds, 3, 0, 30, [1920, 1080]);
    assert_eq!((v1, v2, v3, builds), (1, 2, 3, 3));

    for frame in 4..=63u64 {
        let tex = match frame % 3 {
            1 => 10,
            2 => 20,
            _ => 30,
        };
        assert!(fetch(&mut cache, &mut builds, frame, 0, tex, [1920, 1080]) <= 3);
    }
    assert_eq!(builds, 3);

    assert_eq!(fetch(&mut cache, &mut builds, 64, 0, 10, [1920, 1080]), 1);
    assert_eq!(fetch(&mut cache, &mut builds, 65, 0, 20, [1920, 1080]), 2);
    assert_eq!(fetch(&mut cache, &mut builds, 66, 0, 40, [1920, 1080]), 4);
    assert_eq!(cache.len(), 3);
    assert_eq!(fetch(&mut cache, &mut builds, 67, 0, 10, [1920, 1080]), 1);
    assert_eq!(fetch(&mut cache, &mut builds, 68, 0, 20, [1920, 1080]), 2);
    assert_eq!(fetch(&mut cache, &mut builds, 69, 0, 30, [1920, 1080]), 5);
}

#[test]
fn coupled_eviction_removes_dependent_dual_binds_and_releases_handles() {
    // Cap at 3 entries and 128 MiB; each 4K RGBA16F slot is 64 MiB so at most 2 fit.
    let mib = 1024 * 1024;
    let mut cache: CoupledIngestCache<FakeHandle, FakeHandle, u32> =
        CoupledIngestCache::new(3, 128 * mib, 32, 4);

    let insert = |cache: &mut CoupledIngestCache<FakeHandle, FakeHandle, u32>,
                  frame: u64,
                  slot: usize,
                  id: u32,
                  size: [u32; 2],
                  format: Format,
                  bytes: u64,
                  biplanar: bool|
     -> (Weak<u32>, Weak<u32>, Option<Weak<u32>>) {
        let tex0 = FakeHandle(Arc::new(id));
        let view0 = FakeHandle(Arc::new(id * 100 + 1));
        let (tex1, view1) = if biplanar {
            (Some(FakeHandle(Arc::new(id * 100 + 2))), Some(FakeHandle(Arc::new(id * 100 + 3))))
        } else {
            (None, None)
        };
        let w_t0 = Arc::downgrade(&tex0.0);
        let w_v0 = Arc::downgrade(&view0.0);
        let w_v1 = view1.as_ref().map(|v| Arc::downgrade(&v.0));
        let b_view = view1.clone().unwrap_or_else(|| view0.clone());
        cache.insert_plane(
            frame,
            PlaneViewKey { stream_slot: slot, plane0: tex0, plane1: tex1, size, format, byte_size: bytes },
            CachedPlaneViews { view0: view0.clone(), view1 },
        );
        // Bind the plane views in dual under BOTH the ingest slot and another slot to verify
        // cascade matches by view identity, not just uniform slot.
        cache.dual.push(frame, DualKey { uniform_slot: slot, a_view: view0.clone(), b_view: b_view.clone(), size }, id);
        cache.dual.push(frame, DualKey { uniform_slot: 9, a_view: b_view, b_view: view0, size }, id + 1000);
        (w_t0, w_v0, w_v1)
    };

    // Insert two 64 MiB planes (128 MiB total) plus one unrelated dual bind (ping-pong wipe).
    let (wt1, wv1, _) = insert(&mut cache, 1, 0, 1, [3840, 2160], Format::Rgba16Float, 64 * mib, false);
    let (wt2, wv2, _) = insert(&mut cache, 2, 0, 2, [3840, 2160], Format::Rgba16Float, 64 * mib, false);
    let ping_a = FakeHandle(Arc::new(900));
    let ping_b = FakeHandle(Arc::new(901));
    cache.dual.push(2, DualKey { uniform_slot: 5, a_view: ping_a, b_view: ping_b, size: [3840, 2160] }, 77);
    assert_eq!((cache.plane_views.len(), cache.plane_view_bytes, cache.dual.len()), (2, 128 * mib, 5));

    // 1. Byte-cap eviction: inserting a third 64 MiB plane evicts plane 1 AND both of its dual binds.
    let (wt3, wv3, wv3_c) = insert(&mut cache, 3, 0, 3, [3840, 2160], Format::Nv12Video, 64 * mib, true);
    assert_eq!((wt1.strong_count(), wv1.strong_count()), (0, 0), "evicted plane 1 must not stay pinned");
    assert_eq!((wt2.strong_count(), wv2.strong_count()), (1, 5));
    assert_eq!((cache.plane_views.len(), cache.plane_view_bytes, cache.dual.len()), (2, 128 * mib, 5));

    // 2. Resize invalidation: resizing slot 0 drops planes 2 and 3 (incl. chroma view) and all 4
    // dependent dual binds while keeping the unrelated ping-pong bind.
    cache.invalidate_stream_mismatch(0, [1920, 1080], Format::Nv12Video);
    assert_eq!((wt2.strong_count(), wv2.strong_count()), (0, 0));
    assert_eq!((wt3.strong_count(), wv3.strong_count(), wv3_c.unwrap().strong_count()), (0, 0, 0));
    assert_eq!((cache.plane_views.len(), cache.plane_view_bytes, cache.dual.len()), (0, 0, 1));

    // 3. Idle-frame expiry cascades to dependent dual binds too (max_idle = 4).
    let (wt4, wv4, _) = insert(&mut cache, 10, 0, 4, [1920, 1080], Format::Nv12Video, 16 * mib, false);
    // Keep one dual bind artificially touched at frame 15 to verify plane-view expiry still clears it.
    cache.dual.touch(15, |k| k.uniform_slot == 9);
    cache.prune_idle(15);
    assert_eq!((wt4.strong_count(), wv4.strong_count()), (0, 0), "idle expiry must drop dependent dual bind");
    assert_eq!((cache.plane_views.len(), cache.plane_view_bytes, cache.dual.len()), (0, 0, 0));

    // 4. Entry-cap eviction (3 small 1 MiB planes, then 4th evicts oldest and its dual binds).
    let (wa, wva, _) = insert(&mut cache, 20, 0, 10, [64, 64], Format::Bgra, mib, false);
    let _b = insert(&mut cache, 21, 0, 11, [64, 64], Format::Bgra, mib, false);
    let _c = insert(&mut cache, 22, 0, 12, [64, 64], Format::Bgra, mib, false);
    let _d = insert(&mut cache, 23, 0, 13, [64, 64], Format::Bgra, mib, false);
    assert_eq!((wa.strong_count(), wva.strong_count()), (0, 0));
    assert_eq!((cache.plane_views.len(), cache.plane_view_bytes, cache.dual.len()), (3, 3 * mib, 6));
}

#[test]
fn seen_once_bypasses_32_distinct_one_shot_frames_and_promotes_repeats() {
    let mut seen: SeenRing<Weak<u32>> = SeenRing::new(16);
    let mut cached: Vec<Arc<u32>> = Vec::new();
    let mut dropped_weaks = Vec::new();

    // 32 distinct dropped one-shot frames: none promoted, zero retained.
    for i in 0..32u32 {
        let frame = Arc::new(i);
        dropped_weaks.push(Arc::downgrade(&frame));
        let promote = seen.observe(
            |w| w.strong_count() > 0,
            |w| w.strong_count() > 0 && std::ptr::eq(w.as_ptr(), Arc::as_ptr(&frame)),
            || Arc::downgrade(&frame),
        );
        assert!(!promote, "one-shot frame {i} must not promote on first sight");
    }
    seen.prune(|w| w.strong_count() > 0);
    assert_eq!(cached.len(), 0);
    assert_eq!(seen.len(), 0);
    assert!(dropped_weaks.iter().all(|w| w.strong_count() == 0));

    // 32 distinct frames held alive by caller: still 0 promoted and 0 extra strong refs.
    let live: Vec<Arc<u32>> = (100..132u32).map(Arc::new).collect();
    for frame in &live {
        let promote = seen.observe(
            |w| w.strong_count() > 0,
            |w| w.strong_count() > 0 && std::ptr::eq(w.as_ptr(), Arc::as_ptr(frame)),
            || Arc::downgrade(frame),
        );
        assert!(!promote);
        assert_eq!(Arc::strong_count(frame), 1);
    }
    assert!(seen.len() <= 16);

    // Repeating a live frame inside the window promotes on second sight and removes its token.
    let ring: Vec<Arc<u32>> = (200..203u32).map(Arc::new).collect();
    for f in &ring {
        assert!(!seen.observe(
            |w| w.strong_count() > 0,
            |w| w.strong_count() > 0 && std::ptr::eq(w.as_ptr(), Arc::as_ptr(f)),
            || Arc::downgrade(f),
        ));
    }
    for f in &ring {
        assert!(seen.observe(
            |w| w.strong_count() > 0,
            |w| w.strong_count() > 0 && std::ptr::eq(w.as_ptr(), Arc::as_ptr(f)),
            || Arc::downgrade(f),
        ));
        cached.push(Arc::clone(f));
    }
    assert_eq!(cached.len(), 3);
}

#[test]
fn bounded_cache_separates_lut_generations_and_evicts_stale_views() {
    let mut cache: BoundedCache<(u64, u32), u32> = BoundedCache::new(8, 60);
    cache.get_or_insert_by(1, |k| *k == (0xABCD, 1), || ((0xABCD, 1), 10));
    cache.get_or_insert_by(1, |k| *k == (0x1234, 2), || ((0x1234, 2), 20));

    // Re-uploading LUT 0xABCD under a new texture-view ID 3 evicts stale view 1, keeping 0x1234.
    cache.retain_keys(|k| !(k.0 == 0xABCD && k.1 != 3));
    assert_eq!(cache.len(), 1);
    let (_, &v_new) = cache.get_or_insert_by(2, |k| *k == (0xABCD, 3), || ((0xABCD, 3), 30));
    let (_, &v_other) = cache.get_or_insert_by(2, |k| *k == (0x1234, 2), || ((0x1234, 2), 99));
    assert_eq!((v_new, v_other), (30, 20));

    // Simulating LutTextureCache eviction of 0xABCD retains only resident 0x1234.
    cache.retain_keys(|k| k.0 == 0x1234);
    assert_eq!(cache.len(), 1);
}

#[cfg(not(target_arch = "wasm32"))]
fn headless_gpu_for_binds() -> Option<(rune_gpu::Adapter, rune_gpu::Device, rune_gpu::Queue)> {
    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    #[cfg(target_os = "windows")]
    {
        desc.backends = rune_gpu::Backends::DX12;
    }
    desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
    let instance = rune_gpu::Instance::new(desc);
    let Ok(pick) = rune_gpu::pick::pick(&instance, None, false) else { return None };
    let (device, queue) = rune_core::task::block_on(pick.adapter.request_device(
        &rune_gpu::DeviceDescriptor {
            label: Some("grade-bind-cache-test"),
            required_features: pick.adapter.features() & rune_gpu::backend::free_features(&pick.adapter),
            required_limits: rune_gpu::Limits::downlevel_defaults()
                .using_resolution(pick.adapter.limits())
                .using_alignment(pick.adapter.limits()),
            memory_hints: rune_gpu::MemoryHints::MemoryUsage,
            ..Default::default()
        },
    ))
    .expect("request device");
    Some((pick.adapter, device, queue))
}

#[cfg(not(target_arch = "wasm32"))]
fn make_rgba8_target(device: &rune_gpu::Device, w: u32, h: u32) -> (rune_gpu::Texture, rune_gpu::TextureView) {
    let tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("grade-bind-cache-dst"),
        size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::TEXTURE_BINDING
            | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&rune_gpu::TextureViewDescriptor::default());
    (tex, view)
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_grade_runner_caches_plane_views_and_bind_groups_across_ring_frames() {
    use crate::grade::{GradeChain, GradeInput, GradeOutput, GradeRunner, Lut3d, LutStage, PrimaryGrade};
    use crate::native_surface::{ByteFrame, ColorInfo, NativeSurface, SurfaceImporter};

    let Some((adapter, device, queue)) = headless_gpu_for_binds() else { return };
    let mut runner = GradeRunner::for_adapter(&adapter, &device);
    let mut importer = SurfaceImporter::new(&device);
    let surface = NativeSurface::new();
    surface
        .push_bytes(
            ByteFrame {
                width: 8,
                height: 8,
                format: Format::Nv12Video,
                color: ColorInfo::default(),
                planes: [vec![126u8; 64], vec![128u8; 32]],
            },
            1,
        )
        .expect("push nv12");
    let imported = importer.import(&queue, &surface).expect("import").expect("frame");
    let (_dst, dst_view) = make_rgba8_target(&device, 8, 8);
    let chain_a = GradeChain::new()
        .with_primary(PrimaryGrade { exposure: 0.25, ..PrimaryGrade::default() })
        .with_lut(LutStage::new(Arc::new(Lut3d::identity(2).expect("lut a"))));
    let chain_b = GradeChain::new()
        .with_primary(PrimaryGrade { exposure: 0.5, ..PrimaryGrade::default() })
        .with_lut(LutStage::new(Arc::new(Lut3d::identity(3).expect("lut b"))));

    let run = |runner: &mut GradeRunner, chain: &GradeChain| {
        let mut enc = device.create_command_encoder(&Default::default());
        runner
            .encode(
                &device,
                &queue,
                &mut enc,
                GradeInput::Imported(&imported),
                None,
                chain,
                GradeOutput { view: &dst_view, format: rune_gpu::TextureFormat::Rgba8Unorm, size: [8, 8] },
            )
            .expect("encode");
        queue.submit([enc.finish()]);
        device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    };

    // Frame 1: standalone exported import is non-reusable, so it records a weak token without
    // retaining plane views yet (plane_views == 0).
    run(&mut runner, &chain_a);
    assert_eq!(runner.bind_cache_counts().plane_views, 0);

    // Frame 2: second visit promotes the repeated import into `plane_views` and warms the swapped
    // ping-pong slot ordering `[1, 0]` (`TargetPool::acquire` breaks ties with `max_by_key`).
    run(&mut runner, &chain_a);
    let after_warmup = runner.bind_cache_stats();
    assert_eq!(runner.bind_cache_counts().plane_views, 1);

    // Steady-state frames with the same imported slot and LUT create zero new views or bind groups
    // (including when uniform-only primary parameters change or an identical LUT hash is passed).
    let chain_a_tweak = GradeChain::new()
        .with_primary(PrimaryGrade { exposure: 0.75, ..PrimaryGrade::default() })
        .with_lut(LutStage::new(Arc::new(Lut3d::identity(2).expect("lut a2"))));
    for _ in 0..6 {
        run(&mut runner, &chain_a_tweak);
    }
    assert_eq!(runner.bind_cache_stats(), after_warmup);

    // Switching LUT creates one new LUT bind group without recreating plane views.
    run(&mut runner, &chain_b);
    let after_lut = runner.bind_cache_stats();
    assert_eq!(after_lut.plane_view_creations, after_warmup.plane_view_creations);
    assert_eq!(after_lut.bind_group_creations, after_warmup.bind_group_creations + 1);

    // Clearing the pool drops cached views, seen tokens, and bind groups.
    runner.clear_pool();
    assert_eq!(runner.bind_cache_counts().plane_views, 0);
    assert_eq!(runner.bind_cache_counts().seen_once, 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_grade_runner_bypasses_32_distinct_one_shot_imports_and_cascades_lut_eviction() {
    use crate::grade::{GradeChain, GradeConfig, GradeInput, GradeOutput, GradeRunner, Lut3d, LutStage};
    use crate::native_surface::{ByteFrame, ColorInfo, NativeSurface, SurfaceImporter};

    let Some((adapter, device, queue)) = headless_gpu_for_binds() else { return };
    let cfg = GradeConfig { max_cached_luts: 1, ..GradeConfig::for_adapter(&adapter) };
    let mut runner = GradeRunner::with_config(&device, cfg);
    let mut importer = SurfaceImporter::new(&device);
    let surface = NativeSurface::new();
    let (_dst, dst_view) = make_rgba8_target(&device, 8, 8);
    let identity = GradeChain::new();

    // 1. Stream 32 distinct standalone one-shot NV12 frames: zero plane views or dual binds kept.
    for i in 1..=32u64 {
        surface
            .push_bytes(
                ByteFrame {
                    width: 8,
                    height: 8,
                    format: Format::Nv12Video,
                    color: ColorInfo::default(),
                    planes: [vec![(i as u8).wrapping_mul(7); 64], vec![128u8; 32]],
                },
                i,
            )
            .expect("push nv12");
        let imported = importer.import(&queue, &surface).expect("import").expect("frame");
        let mut enc = device.create_command_encoder(&Default::default());
        runner
            .encode(
                &device,
                &queue,
                &mut enc,
                GradeInput::Imported(&imported),
                None,
                &identity,
                GradeOutput { view: &dst_view, format: rune_gpu::TextureFormat::Rgba8Unorm, size: [8, 8] },
            )
            .expect("encode one-shot");
        queue.submit([enc.finish()]);
        device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
        drop(imported);
    }
    let counts = runner.bind_cache_counts();
    assert_eq!(counts.plane_views, 0, "one-shot frames must not retain plane views");
    assert_eq!(counts.plane_view_bytes, 0);
    assert_eq!(counts.dual_binds, 0, "one-shot frames must not retain ingest bind groups");

    // 2. With `max_cached_luts = 1`, switching LUT A -> B -> A must evict A's bind group when B
    // evicts A from `LutTextureCache`, then rebuild A on return.
    let (_src, src_view) = make_rgba8_target(&device, 8, 8);
    let lut_a = GradeChain::new().with_lut(LutStage::new(Arc::new(Lut3d::identity(2).expect("a"))));
    let lut_b = GradeChain::new().with_lut(LutStage::new(Arc::new(Lut3d::identity(3).expect("b"))));
    let run_lut = |runner: &mut GradeRunner, chain: &GradeChain| {
        let mut enc = device.create_command_encoder(&Default::default());
        runner
            .encode(
                &device,
                &queue,
                &mut enc,
                GradeInput::Texture2d { view: &src_view, size: [8, 8] },
                None,
                chain,
                GradeOutput { view: &dst_view, format: rune_gpu::TextureFormat::Rgba8Unorm, size: [8, 8] },
            )
            .expect("encode lut");
        queue.submit([enc.finish()]);
        device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    };

    run_lut(&mut runner, &lut_a);
    let after_a1 = runner.bind_cache_stats().bind_group_creations;
    assert_eq!(runner.bind_cache_counts().lut_binds, 1);

    run_lut(&mut runner, &lut_b);
    let after_b = runner.bind_cache_stats().bind_group_creations;
    assert_eq!(after_b, after_a1 + 1);
    assert_eq!(runner.bind_cache_counts().lut_binds, 1, "evicted LUT A bind group must be dropped");

    run_lut(&mut runner, &lut_a);
    let after_a2 = runner.bind_cache_stats().bind_group_creations;
    assert_eq!(after_a2, after_b + 1, "returning to evicted LUT A must rebuild its bind group");
    assert_eq!(runner.bind_cache_counts().lut_binds, 1);
}
