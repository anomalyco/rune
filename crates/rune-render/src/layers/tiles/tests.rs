//! Unit tests for tiled `El::cache` encoder-confirmation guards, scissor saturation, and
//! `sync_resident_cache_tiles` coordinate-buffer reuse.

#![forbid(unsafe_code)]

use std::collections::HashMap;

#[cfg(not(target_arch = "wasm32"))]
use bytemuck::Zeroable;

use super::gpu::{saturate_tile_scissor, tile_scissor};
use super::{
    MAX_RESIDENT_COORD_CAP, MAX_RESIDENT_COORD_POOL, TiledLayers, pack_tile_coord,
    recycle_coord_buf, take_coord_buf,
};
#[cfg(not(target_arch = "wasm32"))]
use super::super::plan::Disposition;
#[cfg(not(target_arch = "wasm32"))]
use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT, Renderer};

#[test]
fn saturate_tile_scissor_clamps_bounds_and_rejects_empty_or_oob() {
    assert_eq!(saturate_tile_scissor([0, 0, 64, 48], [64, 48]), Some([0, 0, 64, 48]));
    assert_eq!(saturate_tile_scissor([50, 40, 100, 100], [64, 48]), Some([50, 40, 14, 8]));
    assert_eq!(saturate_tile_scissor([10, 10, u32::MAX, u32::MAX], [64, 48]), Some([10, 10, 54, 38]));
    assert_eq!(
        saturate_tile_scissor([u32::MAX - 5, 0, 100, 10], [u32::MAX, 16]),
        Some([u32::MAX - 5, 0, 5, 10]),
    );
    assert_eq!(saturate_tile_scissor([64, 0, 10, 10], [64, 48]), None);
    assert_eq!(saturate_tile_scissor([0, 48, 10, 10], [64, 48]), None);
    assert_eq!(saturate_tile_scissor([u32::MAX, 0, 1, 1], [64, 48]), None);
    assert_eq!(saturate_tile_scissor([0, 0, 0, 10], [64, 48]), None);
    assert_eq!(saturate_tile_scissor([0, 0, 10, 0], [64, 48]), None);
    assert_eq!(saturate_tile_scissor([0, 0, 10, 10], [0, 48]), None);
    assert_eq!(saturate_tile_scissor([0, 0, 10, 10], [64, 0]), None);
}

#[test]
fn tile_scissor_rejects_non_finite_negative_and_saturates_huge_or_outer_bounds() {
    let size = [512, 512];
    let origin = [0.0, 0.0];

    // Basic, subpixel, and negative-zero clips.
    assert_eq!(tile_scissor([10.0, 20.0, 100.0, 80.0], origin, size, None), Some([10, 20, 90, 60]));
    assert_eq!(tile_scissor([10.2, 20.8, 10.7, 21.1], origin, size, None), Some([10, 20, 1, 2]));
    assert_eq!(tile_scissor([-0.0, -0.0, 16.0, 12.0], origin, size, None), Some([0, 0, 16, 12]));

    // Partially negative local coords clamp to 0; fully negative/disjoint/inverted return None.
    assert_eq!(tile_scissor([-50.0, -40.0, 30.0, 25.0], origin, size, None), Some([0, 0, 30, 25]));
    assert_eq!(tile_scissor([-50.0, -40.0, -10.0, 25.0], origin, size, None), None);
    assert_eq!(tile_scissor([0.0, -40.0, 50.0, 0.0], origin, size, None), None);
    assert_eq!(tile_scissor([512.0, 0.0, 600.0, 100.0], origin, size, None), None);
    assert_eq!(tile_scissor([20.0, 0.0, 20.0, 10.0], origin, size, None), None);
    assert_eq!(tile_scissor([25.0, 0.0, 10.0, 10.0], origin, size, None), None);

    // Scrolled tile with negative world origin still clips accurately in tile-local space.
    assert_eq!(
        tile_scissor([-50.0, -50.0, -10.0, -10.0], [-100.0, -100.0], [64, 64], None),
        Some([50, 50, 14, 14]),
    );

    // Non-finite clip or origin coordinates always fail closed.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(tile_scissor([bad, 0.0, 100.0, 100.0], origin, size, None), None);
        assert_eq!(tile_scissor([0.0, bad, 100.0, 100.0], origin, size, None), None);
        assert_eq!(tile_scissor([0.0, 0.0, bad, 100.0], origin, size, None), None);
        assert_eq!(tile_scissor([0.0, 0.0, 100.0, bad], origin, size, None), None);
        assert_eq!(tile_scissor([0.0, 0.0, 100.0, 100.0], [bad, 0.0], size, None), None);
        assert_eq!(tile_scissor([0.0, 0.0, 100.0, 100.0], [0.0, bad], size, None), None);
    }

    // Zero target dimensions and huge finite bounds (including u32 values above 2^24 that round up in f32).
    assert_eq!(tile_scissor([0.0, 0.0, 10.0, 10.0], origin, [0, 512], None), None);
    assert_eq!(tile_scissor([0.0, 0.0, 10.0, 10.0], origin, [512, 0], None), None);
    assert_eq!(
        tile_scissor([-f32::MAX, -f32::MAX, f32::MAX, f32::MAX], origin, size, None),
        Some([0, 0, 512, 512]),
    );
    let large = [(1u32 << 24) + 3, u32::MAX];
    let got = tile_scissor([-f32::MAX, -f32::MAX, f32::MAX, f32::MAX], origin, large, None)
        .expect("large target scissor");
    assert_eq!(got, [0, 0, large[0], large[1]]);
    assert_eq!(tile_scissor([1e30, 0.0, 2e30, 10.0], origin, size, None), None);

    // Overflowing, OOB, and empty outer scissors saturate instead of wrapping or panicking.
    assert_eq!(
        tile_scissor([0.0, 0.0, 512.0, 512.0], origin, size, Some([16, 24, u32::MAX, u32::MAX])),
        Some([16, 24, 496, 488]),
    );
    assert_eq!(
        tile_scissor([0.0, 0.0, 512.0, 512.0], origin, size, Some([512, 0, 10, 10])),
        None,
    );
    assert_eq!(
        tile_scissor([0.0, 0.0, 512.0, 512.0], origin, size, Some([10, 10, 0, 10])),
        None,
    );
}

#[test]
fn resident_coord_pool_retains_capacity_and_enforces_bounds() {
    let mut pool = Vec::new();
    let mut buf = Vec::with_capacity(8);
    buf.push(pack_tile_coord(1, 2));
    buf.push(pack_tile_coord(3, 4));
    let ptr = buf.as_ptr();
    let cap = buf.capacity();
    recycle_coord_buf(&mut pool, buf);
    assert_eq!(pool.len(), 1);
    assert!(pool[0].is_empty());
    assert_eq!(pool[0].capacity(), cap);

    let reused = take_coord_buf(&mut pool, 4);
    assert!(pool.is_empty());
    assert!(reused.is_empty());
    assert_eq!(reused.as_ptr(), ptr);
    assert_eq!(reused.capacity(), cap);

    // Zero-capacity vectors are ignored; pool size and per-vector burst capacity stay bounded.
    recycle_coord_buf(&mut pool, Vec::new());
    assert!(pool.is_empty());
    let huge = Vec::with_capacity(MAX_RESIDENT_COORD_CAP * 4);
    recycle_coord_buf(&mut pool, huge);
    assert!(pool[0].capacity() <= MAX_RESIDENT_COORD_CAP * 2);
    for _ in 0..(MAX_RESIDENT_COORD_POOL + 8) {
        recycle_coord_buf(&mut pool, Vec::with_capacity(4));
    }
    assert_eq!(pool.len(), MAX_RESIDENT_COORD_POOL);

    // Syncing an empty `TiledLayers` drains `out` into `resident_coords_pool` without dropping capacity.
    let mut tiled = TiledLayers::default();
    let mut out = HashMap::new();
    let coords = vec![pack_tile_coord(0, 0), pack_tile_coord(1, 0), pack_tile_coord(0, 1)];
    let out_ptr = coords.as_ptr();
    let out_cap = coords.capacity();
    out.insert(9, (1, 512, [1024, 1024], coords));
    tiled.sync_resident_tiles(&mut out);
    assert!(out.is_empty());
    assert_eq!(tiled.resident_coords_pool.len(), 1);
    assert!(tiled.resident_coords_pool[0].is_empty());
    assert_eq!(tiled.resident_coords_pool[0].as_ptr(), out_ptr);
    assert_eq!(tiled.resident_coords_pool[0].capacity(), out_cap);

    tiled.clear();
    assert!(tiled.resident_coords_pool.is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok(pair) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some(pair);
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
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cached_scene(
    node_id: u64,
    sig: u64,
    rect: [f32; 4],
    clip: [f32; 4],
    with_child: bool,
) -> Vec<Instance> {
    let mut begin = Instance::begin_layer(rect, clip, LayerSpec::default());
    begin.params[3] = 1.0;
    begin.radii = crate::pack_u64_f32(node_id);
    begin.uv = crate::pack_u64_f32(sig);
    let mut out = Vec::with_capacity(if with_child { 3 } else { 2 });
    out.push(begin);
    if with_child {
        out.push(Instance {
            rect: [8.0, 8.0, 120.0, 120.0],
            fill: [1.0, 0.0, 0.0, 1.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        });
    }
    out.push(Instance::end_layer());
    out
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn unconfirmed_or_dropped_tile_encoder_never_poisons_cache_while_confirmed_hits() {
    let Some((device, queue)) = test_device_and_queue() else { return };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_cache_budget(16 * 1024 * 1024);
    let mut atlas = rune_text::Atlas::new();
    let vp = (320, 320);
    let rect = [0.0, 0.0, 5000.0, 5000.0];
    let clip = [0.0, 0.0, 256.0, 256.0];
    let scene = cached_scene(77, 1, rect, clip, true);
    let elided = cached_scene(77, 1, rect, clip, false);

    // 1. Prepare-only frame (never encoded) must not become a warm hit on the next frame.
    renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
    assert!(matches!(renderer.layers.planner.dispositions[0], Disposition::Tiled { .. }));
    assert!(renderer.layers.tiled.active[0].tiles[0].needs_render);
    assert!(!renderer.layers.tiled.active[0].tiles[0].target.encode_sync.is_confirmed());

    renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
    assert!(renderer.layers.tiled.retained.is_empty());
    assert!(renderer.layers.tiled.active[0].tiles[0].needs_render);

    // 2. Encoder dropped before `before_submit` must not poison the slot (full or elided next frame).
    let mut enc_drop = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_drop);
    assert!(renderer.layers.tiled.active[0].tiles[0].target.encode_sync.has_unsubmitted());
    assert!(!renderer.layers.tiled.active[0].tiles[0].target.encode_sync.is_confirmed());
    drop(enc_drop);
    assert!(!renderer.layers.tiled.active[0].tiles[0].target.encode_sync.has_unsubmitted());
    assert!(!renderer.layers.tiled.active[0].tiles[0].target.encode_sync.is_confirmed());

    renderer.prepare(&device, &queue, &mut atlas, &elided, vp);
    assert!(renderer.layers.tiled.active.is_empty());
    assert!(renderer.layers.tiled.retained.is_empty());
    assert!(!atlas.resident_cache_tiles.contains_key(&77));
    assert!(!atlas.resident_caches.contains_key(&77));

    // 3. Held unsubmitted encoder forces a fresh physical target so the old encoder cannot overwrite it.
    renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
    let held_id = renderer.layers.tiled.active[0].tiles[0].target.identity;
    let mut enc_held = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_held);
    renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
    assert!(renderer.layers.tiled.active[0].tiles[0].needs_render);
    assert_ne!(renderer.layers.tiled.active[0].tiles[0].target.identity, held_id);
    drop(enc_held);

    // 4. Encoder dropped after `before_submit` without submission also invalidates confirmation.
    let mut enc_abort = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_abort);
    renderer.before_submit(&mut enc_abort);
    drop(enc_abort);
    assert!(!renderer.layers.tiled.active[0].tiles[0].target.encode_sync.is_confirmed());
    renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
    assert!(renderer.layers.tiled.active[0].tiles[0].needs_render);

    // 5. Submitted encoder confirms the tile; subsequent frames reuse it with zero extra passes.
    let ok_id = renderer.layers.tiled.active[0].tiles[0].target.identity;
    let mut enc_ok = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_ok);
    renderer.submit(&queue, enc_ok);
    assert!(renderer.layers.tiled.active[0].tiles[0].target.encode_sync.is_confirmed());

    renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    assert!(!renderer.layers.tiled.active[0].tiles[0].needs_render);
    assert_eq!(renderer.layers.tiled.active[0].tiles[0].target.identity, ok_id);

    renderer.prepare(&device, &queue, &mut atlas, &elided, vp);
    assert_eq!(renderer.layers.tiled.active[0].tiles[0].target.identity, ok_id);
    assert!(!renderer.layers.tiled.active[0].tiles[0].needs_render);
    assert!(atlas.resident_cache_tiles.contains_key(&77));

    // 6. Invalidating an already-retained tile rejects it on the next frame and omits it from sync.
    renderer.prepare(&device, &queue, &mut atlas, &[], vp);
    assert_eq!(renderer.layers.tiled.retained.len(), 1);
    renderer.layers.tiled.retained[0].target.encode_sync.invalidate();
    let mut out = HashMap::new();
    renderer.sync_resident_cache_tiles(&mut out);
    assert!(out.is_empty());

    renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
    assert!(renderer.layers.tiled.retained.is_empty());
    assert!(renderer.layers.tiled.active[0].tiles[0].needs_render);

    // 7. Over-budget `<= max_dim` elided scope also ignores unconfirmed retained tiles.
    renderer.layers.tiled.clear();
    renderer.set_cache_budget(2 * 1024 * 1024);
    let ob_rect = [0.0, 0.0, 1000.0, 1200.0];
    let ob_scene = cached_scene(88, 1, ob_rect, clip, true);
    let ob_elided = cached_scene(88, 1, ob_rect, clip, false);
    renderer.prepare(&device, &queue, &mut atlas, &ob_scene, vp);
    assert!(matches!(renderer.layers.planner.dispositions[0], Disposition::Tiled { .. }));
    let mut enc_ob = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_ob);
    drop(enc_ob);
    renderer.prepare(&device, &queue, &mut atlas, &ob_elided, vp);
    assert!(renderer.layers.tiled.active.is_empty());
    assert!(renderer.layers.tiled.retained.is_empty());
    assert!(!atlas.resident_cache_tiles.contains_key(&88));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn sync_resident_cache_tiles_reuses_vec_capacity_across_160hz_frames() {
    let Some((device, queue)) = test_device_and_queue() else { return };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_cache_budget(16 * 1024 * 1024);
    let mut atlas = rune_text::Atlas::new();
    let vp = (600, 600);
    let rect = [0.0, 0.0, 5000.0, 5000.0];
    let clip = [0.0, 0.0, 600.0, 600.0];
    let scene_a = cached_scene(77, 1, rect, clip, true);
    let scene_b = cached_scene(88, 1, rect, clip, true);

    renderer.prepare(&device, &queue, &mut atlas, &scene_a, vp);
    let mut enc_a = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_a);
    renderer.submit(&queue, enc_a);
    let tile_count = renderer.layers.tiled.active[0].tiles.len();
    assert!(tile_count >= 1);

    let mut out = HashMap::new();
    renderer.sync_resident_cache_tiles(&mut out);
    let entry_a = out.get(&77).expect("node 77 synced");
    let ptr_a = entry_a.3.as_ptr();
    let cap_a = entry_a.3.capacity();
    let expected_coords = entry_a.3.clone();
    assert!(cap_a >= tile_count);

    for _ in 0..160 {
        renderer.sync_resident_cache_tiles(&mut out);
        let cur = out.get(&77).expect("node 77 remains synced");
        assert_eq!(cur.3.as_ptr(), ptr_a);
        assert_eq!(cur.3.capacity(), cap_a);
        assert_eq!(cur.3, expected_coords);
    }

    // Replacing node 77 with node 88 recycles the exact `Vec<u64>` allocation through the pool.
    renderer.prepare(&device, &queue, &mut atlas, &scene_b, vp);
    let mut enc_b = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_b);
    renderer.submit(&queue, enc_b);
    renderer.layers.tiled.retained.clear();
    renderer.layers.tiled.resident_coords_pool.clear();

    renderer.sync_resident_cache_tiles(&mut out);
    assert!(!out.contains_key(&77));
    let entry_b = out.get(&88).expect("node 88 synced");
    assert_eq!(entry_b.3.as_ptr(), ptr_a);
    assert_eq!(entry_b.3.capacity(), cap_a);
    assert_eq!(entry_b.3, expected_coords);

    // Clearing all tiled targets returns the buffer to `resident_coords_pool` with capacity intact.
    renderer.layers.tiled.clear();
    renderer.sync_resident_cache_tiles(&mut out);
    assert!(out.is_empty());
    assert_eq!(renderer.layers.tiled.resident_coords_pool.len(), 1);
    assert!(renderer.layers.tiled.resident_coords_pool[0].is_empty());
    assert_eq!(renderer.layers.tiled.resident_coords_pool[0].as_ptr(), ptr_a);
    assert_eq!(renderer.layers.tiled.resident_coords_pool[0].capacity(), cap_a);
}
