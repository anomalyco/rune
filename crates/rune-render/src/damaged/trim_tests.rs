//! Unit tests for `CullScratch` / `Occlusion` 2×-hysteresis trims and `rune.render.damage` /
//! `rune.render.uploads` heap gauge accounting.

#![forbid(unsafe_code)]

use std::sync::Arc;

use bytemuck::Zeroable;

use super::DAMAGE_GAUGE;
#[cfg(not(target_arch = "wasm32"))]
use crate::damaged::{gather_bounds, gather_bounds_inline};
use crate::damaged::{ClearQuadCache, CullScratch, DamageState, MAX_RECTS, RectList, RetainedHazards};
use crate::upload::occlude::Occlusion;
use crate::upload::{UPLOADS_GAUGE, Uploads};
use crate::{Instance, KIND_LAYER_END, KIND_RECT, LayerSpec, NO_CLIP};

fn rect_inst(x: f32, y: f32, w: f32, h: f32, alpha: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.3, 0.5, 0.7, alpha],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[test]
fn cull_scratch_trim_unused_applies_2x_hysteresis_and_frees_spare() {
    let mut scratch = CullScratch::default();
    assert_eq!(scratch.heap_bytes(), 0);

    // Spike capacity well past 2× live length for units, unit_blocks, runs, and spare.
    // Cull with 2 rects first, then 1 rect so `cull_runs_into` recycles the excess inner run vec
    // into `scratch.spare` via its real runtime path.
    let instances: Vec<Instance> = (0..1200)
        .map(|i| rect_inst((i % 20) as f32 * 10.0, (i / 20) as f32 * 10.0, 8.0, 8.0, 1.0))
        .collect();
    scratch.units.reserve(8192);
    scratch.unit_blocks.reserve(256);
    let mut fallback = None;
    let (runs2, _) = scratch
        .cull_instances(&mut fallback, &instances, (1000, 1000), &[[0, 0, 100, 100], [100, 0, 200, 100]])
        .expect("balanced instances");
    scratch.stash_runs(Some(runs2));
    let (runs1, _) = scratch
        .cull_instances(&mut fallback, &instances, (1000, 1000), &[[0, 0, 200, 200]])
        .expect("balanced instances");
    scratch.stash_runs(Some(runs1));
    if let Some(arc) = scratch.runs.as_mut()
        && let Some(vec) = Arc::get_mut(arc)
    {
        vec[0].reserve(512);
    }

    let spiked_units_cap = scratch.units.capacity();
    let spiked_blocks_cap = scratch.unit_blocks.capacity();
    let spiked_bytes = scratch.heap_bytes();
    assert!(spiked_units_cap >= 8192);
    assert!(spiked_blocks_cap >= 256);
    assert!(!scratch.spare.is_empty(), "2-rect -> 1-rect cull must recycle excess vec into spare");

    // First trim_unused shrinks >2× oversized buffers while preserving live units & blocks.
    scratch.trim_unused();
    let trimmed_units_cap = scratch.units.capacity();
    let trimmed_blocks_cap = scratch.unit_blocks.capacity();
    assert!(trimmed_units_cap < spiked_units_cap, "units must shrink on >2× spike");
    assert!(trimmed_units_cap >= instances.len(), "live units preserved");
    assert!(trimmed_blocks_cap < spiked_blocks_cap, "unit_blocks must shrink on >2× spike");
    assert_eq!(scratch.spare.capacity(), 0, "spare released on trim_unused");
    assert!(scratch.heap_bytes() < spiked_bytes);

    // Second trim_unused at the same live length must not thrash (2× hysteresis).
    let after_first_bytes = scratch.heap_bytes();
    scratch.trim_unused();
    assert_eq!(scratch.units.capacity(), trimmed_units_cap, "2× hysteresis prevents thrash");
    assert_eq!(scratch.unit_blocks.capacity(), trimmed_blocks_cap);
    assert_eq!(scratch.heap_bytes(), after_first_bytes);

    // Empty scratch releases everything on trim_unused.
    scratch.units.clear();
    scratch.unit_blocks.clear();
    scratch.runs = None;
    scratch.trim_unused();
    assert_eq!(scratch.heap_bytes(), 0);
}

#[test]
fn damage_state_gauge_tracks_scratch_and_hazards_and_releases_on_trim_and_drop() {
    assert_eq!(DAMAGE_GAUGE.name(), "rune.render.damage");
    assert_eq!(DAMAGE_GAUGE.kind(), procwatch::GaugeKind::Heap);

    let mut d = DamageState::default();
    assert_eq!(d.gauge_bytes(), 0);

    // RetainedHazards accounts for prefix/blurs/layers and shrinks with 2× hysteresis.
    let mut hazards = RetainedHazards::default();
    assert_eq!(hazards.heap_bytes(), 0);
    hazards.prefix.reserve(512);
    hazards.prefix.push(rect_inst(0.0, 0.0, 10.0, 10.0, 1.0));
    let spiked_hazards = hazards.heap_bytes();
    assert!(spiked_hazards >= 512 * std::mem::size_of::<Instance>());
    hazards.trim_unused();
    assert!(hazards.heap_bytes() < spiked_hazards);
    assert_eq!(hazards.prefix.len(), 1);

    // Shared Arc<Runs> between `cycle` and `runs` is counted once (no double-count, no drop to 0).
    let shared_runs = Arc::new(vec![Vec::with_capacity(64)]);
    let shared_bytes = super::runs_heap_bytes(&shared_runs);
    d.cycle = Some(((1, (100, 100)), Ok(Arc::new((vec![[0, 0, 10, 10]], Arc::clone(&shared_runs), false)))));
    d.runs = Some(Arc::clone(&shared_runs));
    let with_shared = d.heap_bytes();
    assert!(with_shared >= shared_bytes && with_shared < shared_bytes * 2);

    // Grow CullScratch + armed buffers and sync gauge.
    d.scratch.units.reserve(4096);
    d.scratch.unit_blocks.reserve(128);
    d.scratch.spare.push(Vec::with_capacity(256));
    d.armed.reserve(64);
    d.sync_gauge();

    let spiked = d.heap_bytes();
    assert!(spiked > with_shared);
    if procwatch::gauges_enabled() {
        assert_eq!(d.gauge_bytes(), spiked);
        assert!(DAMAGE_GAUGE.get() >= spiked as i64);
        assert!(
            procwatch::gauges().iter().any(|(n, _)| *n == "rune.render.damage"),
            "rune.render.damage must register in procwatch::gauges()"
        );
    }

    // Soft trim_unused shrinks spiked buffers and updates the gauge lease.
    d.trim_unused();
    let trimmed = d.heap_bytes();
    assert!(trimmed < spiked);
    if procwatch::gauges_enabled() {
        assert_eq!(d.gauge_bytes(), trimmed);
    }

    // clear_retained zeroes both heap_bytes and the lease; dropping stays non-negative.
    drop(d.clear_retained());
    assert_eq!(d.heap_bytes(), 0);
    assert_eq!(d.gauge_bytes(), 0);
    drop(d);
    if procwatch::gauges_enabled() {
        assert!(DAMAGE_GAUGE.get() >= 0);
    }
}

#[test]
fn occlusion_2x_hysteresis_shrink_and_uploads_gauge_accounting() {
    assert_eq!(UPLOADS_GAUGE.name(), "rune.render.uploads");
    assert_eq!(UPLOADS_GAUGE.kind(), procwatch::GaugeKind::Heap);

    let mut uploads = Uploads::default();
    assert_eq!(uploads.occlusion.heap_bytes(), 0);
    assert_eq!(uploads.gauge.bytes(), 0);

    // Build an occluded scene of 3000 instances (2999 covered glyphs + 1 full-screen opaque rect).
    let mut big: Vec<Instance> = (0..2999)
        .map(|i| rect_inst(10.0 + (i % 40) as f32, 10.0 + (i / 40) as f32, 4.0, 4.0, 1.0))
        .collect();
    big.push(rect_inst(0.0, 0.0, 1000.0, 1000.0, 1.0));
    // Also spike layer_ends with nested layers & surface_fences.
    let mut nested = Vec::new();
    for _ in 0..96 {
        nested.push(Instance::begin_layer([0.0, 0.0, 100.0, 100.0], NO_CLIP, LayerSpec::default()));
    }
    for _ in 0..96 {
        nested.push(Instance { params: [0.0, KIND_LAYER_END, 0.0, 0.0], ..Zeroable::zeroed() });
    }
    uploads.occlusion.rebuild(&nested);
    let fences: Vec<u32> = (0..128).collect();
    uploads.occlusion.rebuild_with_fences(&big, &fences);
    uploads.sync_gauge();

    let spiked_occ = uploads.occlusion.heap_bytes();
    assert!(spiked_occ >= big.len() * std::mem::size_of::<u32>());
    assert!(uploads.occlusion.layer_ends.capacity() >= 96);
    assert!(uploads.occlusion.surface_fences.capacity() >= 128);
    if procwatch::gauges_enabled() {
        assert_eq!(uploads.gauge.bytes(), spiked_occ);
        assert!(UPLOADS_GAUGE.get() >= spiked_occ as i64);
    }

    // Drop to a small occluded scene (100 instances) and 4 fences: capacities stay spiked until trim.
    let mut small: Vec<Instance> = (0..99)
        .map(|i| rect_inst(10.0 + (i % 10) as f32, 10.0, 4.0, 4.0, 1.0))
        .collect();
    small.push(rect_inst(0.0, 0.0, 1000.0, 1000.0, 1.0));
    uploads.occlusion.rebuild_with_fences(&small, &[1, 2, 3, 4]);
    let before_trim_occ = uploads.occlusion.heap_bytes();
    assert!(before_trim_occ >= spiked_occ);

    // First trim_unused shrinks >2× oversized occluded_by, layer_ends, and surface_fences.
    #[cfg(not(target_arch = "wasm32"))]
    let _demoted = uploads.trim_unused_shadow(rune_core::time::now());
    #[cfg(target_arch = "wasm32")]
    {
        uploads.occlusion.trim_unused();
        uploads.sync_gauge();
    }

    let trimmed_occ = uploads.occlusion.heap_bytes();
    assert!(trimmed_occ < before_trim_occ, "trim_unused must shrink oversized occlusion buffers");
    let occ_cap_after = uploads.occlusion.occluded_by.capacity();
    let layer_cap_after = uploads.occlusion.layer_ends.capacity();
    let fence_cap_after = uploads.occlusion.surface_fences.capacity();
    assert!(occ_cap_after <= 2048 && occ_cap_after >= small.len());
    assert!(layer_cap_after <= 64);
    assert!(fence_cap_after <= 32 && fence_cap_after >= 4);
    if procwatch::gauges_enabled() {
        assert_eq!(uploads.gauge.bytes(), trimmed_occ);
    }

    // Second trim_unused must not thrash (2× hysteresis holds).
    uploads.occlusion.trim_unused();
    assert_eq!(uploads.occlusion.occluded_by.capacity(), occ_cap_after);
    assert_eq!(uploads.occlusion.layer_ends.capacity(), layer_cap_after);
    assert_eq!(uploads.occlusion.surface_fences.capacity(), fence_cap_after);

    // Unoccluded rebuild + empty fences + trim_unused releases occluded_by & surface_fences to 0.
    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&big, &fences);
    assert!(occ.occluded_by.capacity() >= big.len());
    occ.rebuild_with_fences(&[rect_inst(0.0, 0.0, 10.0, 10.0, 0.5)], &[]);
    assert!(occ.occluded_by.is_empty());
    occ.trim_unused();
    assert_eq!(occ.occluded_by.capacity(), 0);
    assert_eq!(occ.surface_fences.capacity(), 0);
}

#[test]
fn rect_list_inline_ops_equality_map_and_fail_closed_overflow() {
    let mut list: RectList<[u32; 4]> = RectList::new();
    assert!(list.is_empty());
    assert_eq!(list.len(), 0);
    assert_eq!(list.as_slice(), &[[0u32; 4]; 0]);

    let single = RectList::single([10u32, 20, 30, 40]);
    assert_eq!(single.len(), 1);
    assert_eq!(single[0], [10, 20, 30, 40]);

    assert!(list.try_push([1, 2, 3, 4]));
    assert!(list.try_push([5, 6, 7, 8]));
    assert!(list.try_push([9, 10, 11, 12]));
    let removed = list.swap_remove(0);
    assert_eq!(removed, [1, 2, 3, 4]);
    assert_eq!(list.as_slice(), &[[9, 10, 11, 12], [5, 6, 7, 8]]);
    // PartialEq compares only the active prefix, ignoring stale tail slots after swap_remove.
    assert_eq!(list, RectList::try_from_slice(&[[9, 10, 11, 12], [5, 6, 7, 8]]).unwrap());

    list.retain(|r| r[0] == 5);
    assert_eq!(list.as_slice(), &[[5, 6, 7, 8]]);

    let mapped: RectList<[i32; 4]> = list.map(|r| r.map(|v| v as i32));
    assert_eq!(mapped.as_slice(), &[[5, 6, 7, 8]]);
    assert_eq!(mapped.to_vec(), vec![[5, 6, 7, 8]]);

    // try_from_slice fails closed (None) on > MAX_RECTS and accepts == MAX_RECTS.
    let many: Vec<[u32; 4]> = (0..(MAX_RECTS + 4) as u32).map(|i| [i, i, i + 1, i + 1]).collect();
    assert_eq!(RectList::try_from_slice(&many), None);
    let mut full = RectList::try_from_slice(&many[..MAX_RECTS]).expect("exact capacity fits");
    assert_eq!(full.len(), MAX_RECTS);
    assert!(!full.try_push([99, 99, 100, 100]), "try_push must fail closed at MAX_RECTS");
    assert_eq!(full.as_slice(), &many[..MAX_RECTS]);

    // Copy semantics preserve independent values with zero heap allocation.
    let copy = full;
    list.clear();
    assert!(list.is_empty());
    assert_eq!(copy.len(), MAX_RECTS);
}

#[test]
fn clear_quad_cache_requires_gpu_confirmation_and_invalidates_on_loss_or_held_encoder() {
    use crate::layers::descriptor::{DescriptorCommit, DescriptorCtx};

    let mut cache = ClearQuadCache::default();
    let mut commit = DescriptorCommit::default();
    let q0 = rect_inst(0.0, 0.0, 64.0, 32.0, 1.0);
    let q1 = rect_inst(100.0, 20.0, 48.0, 48.0, 1.0);
    let q2 = rect_inst(100.0, 20.0, 48.0, 49.0, 1.0);
    let ctx0 = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };

    // Empty fills never need upload; uncached non-empty fills always do.
    assert!(!cache.needs_upload(&[], ctx0));
    assert!(cache.needs_upload(&[q0, q1], ctx0));

    // Staged write stays pending (needs_upload == true) until flushed & completed on the GPU.
    cache.record_upload(&[q0, q1], ctx0, &mut commit);
    assert_eq!(cache.cached_len(), 2);
    assert!(cache.needs_upload(&[q0, q1], ctx0), "pending staged write must not skip");

    // Held unsubmitted encoder keeps needs_upload == true until completion.
    let mut guard = commit.take_pending().expect("pending descriptor batch");
    assert!(cache.needs_upload(&[q0, q1], ctx0), "held unsubmitted encoder must not skip");

    // Once the GPU finishes the submitted batch, identical fills and prefix skip re-upload.
    guard.complete();
    assert!(!cache.needs_upload(&[q0, q1], ctx0));
    assert!(!cache.needs_upload(&[q0], ctx0));

    // Changed bytes, Staging::lost(), error_gen, or device_lost (including detached renderer) fail closed.
    assert!(cache.needs_upload(&[q0, q2], ctx0));
    assert!(cache.needs_upload(&[q0, q1], DescriptorCtx { lost_gen: 1, ..ctx0 }));
    assert!(cache.needs_upload(&[q0, q1], DescriptorCtx { error_gen: 1, ..ctx0 }));
    assert!(cache.needs_upload(&[q0, q1], DescriptorCtx { device_lost: true, ..ctx0 }));

    // A dropped unsubmitted encoder leaves the cache unconfirmed.
    let ctx1 = DescriptorCtx { lost_gen: 1, error_gen: 0, device_lost: false };
    cache.record_upload(&[q0], ctx1, &mut commit);
    let dropped_guard = commit.take_pending().expect("pending batch");
    drop(dropped_guard);
    assert!(cache.needs_upload(&[q0], ctx1));

    // Confirming a shorter upload shrinks cached_len so requesting slot 1 again uploads.
    cache.record_upload(&[q0], ctx1, &mut commit);
    commit.take_pending().expect("pending batch").complete();
    assert_eq!(cache.cached_len(), 1);
    assert!(!cache.needs_upload(&[q0], ctx1));
    assert!(cache.needs_upload(&[q0, q1], ctx1));

    // Recording under device_lost or calling invalidate() clears confirmation.
    cache.record_upload(&[q0], DescriptorCtx { device_lost: true, ..ctx1 }, &mut commit);
    assert_eq!(cache.cached_len(), 0);
    assert!(cache.needs_upload(&[q0], ctx1));

    cache.record_upload(&[q0], ctx1, &mut commit);
    commit.take_pending().expect("pending batch").complete();
    assert!(!cache.needs_upload(&[q0], ctx1));
    cache.invalidate();
    assert_eq!(cache.cached_len(), 0);
    assert!(cache.needs_upload(&[q0], ctx1));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gather_bounds_inline_matches_gather_bounds_across_small_medium_and_overflow() {
    let size = (2000u32, 2000u32);
    for count in [0usize, 1, 5, 20, 80] {
        let input: Vec<[i32; 4]> = (0..count)
            .map(|i| {
                let x = (i % 10) as i32 * 180 + 10;
                let y = (i / 10) as i32 * 180 + 10;
                [x, y, x + 20, y + 20]
            })
            .collect();
        let expected = gather_bounds(input.iter().copied(), size);
        let inline = gather_bounds_inline(|| input.iter().copied(), size).expect("fits MAX_RECTS");
        assert_eq!(inline.as_slice(), expected.as_slice(), "parity mismatch for count={count}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn filtered_patched_scratch_is_accounted_trimmed_and_cleared() {
    let mut d = DamageState::default();
    let base = d.heap_bytes();
    d.filtered_patched.reserve(512);
    let spiked = d.heap_bytes();
    assert!(spiked >= base + 512 * std::mem::size_of::<u32>());
    d.trim_unused();
    assert_eq!(d.filtered_patched.capacity(), 0);
    assert_eq!(d.heap_bytes(), base);

    d.filtered_patched.extend(0..10u32);
    d.filtered_patched.reserve(512);
    d.trim_unused();
    assert!(d.filtered_patched.capacity() <= 128 && d.filtered_patched.capacity() >= 10);
    let _ = d.clear_retained();
    assert_eq!(d.filtered_patched.capacity(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn give_back_drains_cached_layer_pools_and_damage_volatile_requires_confirmed_idle_device() {
    use rune_gpu::PurgeableState;
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())).ok();
    let Some((device, queue)) = adapter.and_then(|a| {
        rune_core::task::block_on(a.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }) else {
        return;
    };

    let format = rune_gpu::TextureFormat::Rgba8Unorm;
    let mut renderer = crate::Renderer::new(&device, format);
    // Real cached-layer instance encoding (matching `crates/rune/src/render/layers/scan_tests.rs`).
    let mut cached_begin = Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec::default());
    cached_begin.params[3] = 1.0;
    cached_begin.radii = crate::pack_u64_f32(42);
    cached_begin.uv = crate::pack_u64_f32(1);
    let cached = [cached_begin, rect_inst(0.0, 0.0, 64.0, 64.0, 1.0), Instance::end_layer()];
    let plain = [rect_inst(0.0, 0.0, 64.0, 64.0, 1.0)];
    renderer.prepare_layers(&device, &queue, &cached, (128, 128));
    renderer.prepare_layers(&device, &queue, &plain, (128, 128));
    assert!(!renderer.layers_fx().retained.is_empty());

    // `give_back(false)` drains retained & spare pools completely (no unpromoted volatile leftovers).
    let mut resident = std::collections::HashMap::from([(42u64, 1u64)]);
    let images = rune_image::pixels::ImageAtlas::default();
    renderer.give_back(false, &mut resident, &images);
    assert!(renderer.layers_fx().retained.is_empty());
    assert!(renderer.layers_fx().spare.is_empty());
    assert!(!resident.contains_key(&42));

    // Detached renderer has no confirmed-idle device lease, so `mark_damage_retained_volatile`
    // fails closed (`false`) rather than risking mid-flight Metal purgeability mutation.
    assert!(!renderer.mark_damage_retained_volatile());
    assert!(!renderer.promote_damage_retained_with(|_| Some(PurgeableState::Empty)));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn retained_damage_volatile_tracking_skips_resident_promote_and_wires_focus_and_trim_unused() {
    use std::sync::atomic::Ordering;
    use rune_gpu::PurgeableState;
    use crate::damaged::retained::{PromoteResult, Retained, purge};

    struct IdleDeviceHooks(rune_gpu::Device);
    impl crate::HostDeviceHooks for IdleDeviceHooks {
        fn is_lost(&self) -> bool { false }
        fn error_gen(&self) -> u64 { 0 }
        fn is_lost_or_terminal_failed(&self) -> bool { false }
        fn with_live_device_for_trim(&self, f: &mut dyn FnMut(&rune_gpu::Device)) { f(&self.0); }
    }

    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())).ok();
    let Some((device, _queue)) = adapter.and_then(|a| {
        rune_core::task::block_on(a.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }) else {
        return;
    };

    let format = rune_gpu::TextureFormat::Rgba8Unorm;
    let mut renderer = crate::Renderer::new(&device, format);
    let tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("volatile-test-retained"),
        size: rune_gpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    renderer.damage.get_mut().unwrap().retained.install(Retained {
        texture: tex.into(),
        view,
        view_format: format,
        blit_bind: None,
        hazards: RetainedHazards::default(),
        scroll_back: None,
    });

    let is_volatile = |r: &crate::Renderer| {
        r.damage.lock().unwrap().retained.as_allocated().expect("allocated").hazards.volatile.load(Ordering::Relaxed)
    };

    // 1. Freshly allocated retained texture is non-volatile: promote fast-returns with zero FFI.
    assert!(!is_volatile(&renderer));
    let mut calls = 0usize;
    {
        let (r, _) = renderer.damage.get_mut().unwrap().retained.as_allocated_mut().unwrap();
        assert_eq!(
            purge::promote_non_volatile_with(r, |_| { calls += 1; Some(PurgeableState::Volatile) }),
            PromoteResult::Resident
        );
    }
    assert_eq!(calls, 0, "already non-volatile retained texture must skip Metal FFI promote");

    // 2. Detached renderer (no host hooks) fails closed on mark_damage_retained_volatile and focus loss.
    let t0 = rune_core::time::now();
    assert!(!renderer.mark_damage_retained_volatile());
    assert!(!is_volatile(&renderer));
    assert!(!renderer.set_window_focused_at(false, t0));
    assert!(!is_volatile(&renderer));
    assert!(!renderer.set_window_focused_at(true, t0));

    // 3. Attached idle device: focus-loss marks volatile == true, promote runs once, focus-gain clears volatile.
    renderer.set_host_hooks(Some(Arc::new(IdleDeviceHooks(device.clone()))));
    assert!(!renderer.set_window_focused_at(false, t0));
    assert!(is_volatile(&renderer), "focus loss on confirmed-idle device must mark retained volatile");

    {
        let (r, _) = renderer.damage.get_mut().unwrap().retained.as_allocated_mut().unwrap();
        assert_eq!(
            purge::promote_non_volatile_with(r, |_| { calls += 1; Some(PurgeableState::Volatile) }),
            PromoteResult::Resident
        );
        assert_eq!(
            purge::promote_non_volatile_with(r, |_| { calls += 1; Some(PurgeableState::Volatile) }),
            PromoteResult::Resident
        );
    }
    assert_eq!(calls, 1, "promote_non_volatile_with must invoke FFI once when volatile, then 0 times");
    assert!(!is_volatile(&renderer));

    assert!(!renderer.set_window_focused_at(false, t0));
    assert!(is_volatile(&renderer));
    assert!(!renderer.set_window_focused_at(true, t0));
    assert!(!is_volatile(&renderer), "focus gain must promote retained texture back to non-volatile");

    // 4. `trim_unused` at rest marks surviving allocated retained damage volatile.
    let mut resident = std::collections::HashMap::new();
    let images = rune_image::pixels::ImageAtlas::default();
    renderer.trim_unused(&mut resident, &images);
    assert!(is_volatile(&renderer), "trim_unused must mark surviving retained damage volatile");
}
