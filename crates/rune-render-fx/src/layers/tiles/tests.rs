//! Unit tests for tiled `El::cache` encoder-confirmation guards, scissor saturation, and
//! `sync_resident_cache_tiles` coordinate-buffer reuse.

#![forbid(unsafe_code)]

#[allow(unused_imports)]
use crate::RendererFxAccessExt as _;
use rune_core::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use bytemuck::Zeroable;

use super::gpu::{saturate_tile_scissor, tile_scissor};
use super::resize::{
    RESIZE_CHANGE_WINDOW, RESIZE_COOL_FRAMES, RESIZE_STALE_GAP, TileResizeTracker,
    layer_can_inline_on_resize,
};
use super::{
    MAX_RESIDENT_COORD_CAP, MAX_RESIDENT_COORD_POOL, TiledLayers, pack_tile_coord,
    recycle_coord_buf, take_coord_buf,
};
#[cfg(not(target_arch = "wasm32"))]
use super::super::plan::Disposition;
use super::super::plan::{Layer, Planned};
#[cfg(not(target_arch = "wasm32"))]
use crate::{Instance, KIND_RECT, LayerSpec, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::{Blend, BlendMode, LayerTransform, NO_CLIP};

#[test]
fn saturate_tile_scissor_clamps_bounds_and_rejects_empty_or_oob() {
    crate::install_fx_bootstrap();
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
    crate::install_fx_bootstrap();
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
    crate::install_fx_bootstrap();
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
    let mut out = HashMap::default();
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
    crate::install_fx_bootstrap();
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
    assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Tiled { .. }));
    assert!(renderer.layers_fx().tiled.active[0].tiles[0].needs_render);
    assert!(!renderer.layers_fx().tiled.active[0].tiles[0].target.encode_sync.is_confirmed());

    renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
    assert!(renderer.layers_fx().tiled.retained.is_empty());
    assert!(renderer.layers_fx().tiled.active[0].tiles[0].needs_render);

    // 2. Encoder dropped before `before_submit` must not poison the slot (full or elided next frame).
    let mut enc_drop = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_drop);
    assert!(renderer.layers_fx().tiled.active[0].tiles[0].target.encode_sync.has_unsubmitted());
    assert!(!renderer.layers_fx().tiled.active[0].tiles[0].target.encode_sync.is_confirmed());
    drop(enc_drop);
    assert!(!renderer.layers_fx().tiled.active[0].tiles[0].target.encode_sync.has_unsubmitted());
    assert!(!renderer.layers_fx().tiled.active[0].tiles[0].target.encode_sync.is_confirmed());

    renderer.prepare(&device, &queue, &mut atlas, &elided, vp);
    assert!(renderer.layers_fx().tiled.active.is_empty());
    assert!(renderer.layers_fx().tiled.retained.is_empty());
    assert!(!atlas.resident_cache_tiles.contains_key(&77));
    assert!(!atlas.resident_caches.contains_key(&77));

    // 3. Held unsubmitted encoder forces a fresh physical target so the old encoder cannot overwrite it.
    renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
    let held_id = renderer.layers_fx().tiled.active[0].tiles[0].target.identity;
    let mut enc_held = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_held);
    renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
    assert!(renderer.layers_fx().tiled.active[0].tiles[0].needs_render);
    assert_ne!(renderer.layers_fx().tiled.active[0].tiles[0].target.identity, held_id);
    drop(enc_held);

    // 4. Encoder dropped after `before_submit` without submission also invalidates confirmation.
    let mut enc_abort = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_abort);
    renderer.before_submit(&mut enc_abort);
    drop(enc_abort);
    assert!(!renderer.layers_fx().tiled.active[0].tiles[0].target.encode_sync.is_confirmed());
    renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
    assert!(renderer.layers_fx().tiled.active[0].tiles[0].needs_render);

    // 5. Submitted encoder confirms the tile; subsequent frames reuse it with zero extra passes.
    let ok_id = renderer.layers_fx().tiled.active[0].tiles[0].target.identity;
    let mut enc_ok = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_ok);
    renderer.submit(&queue, enc_ok);
    assert!(renderer.layers_fx().tiled.active[0].tiles[0].target.encode_sync.is_confirmed());

    renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    assert!(!renderer.layers_fx().tiled.active[0].tiles[0].needs_render);
    assert_eq!(renderer.layers_fx().tiled.active[0].tiles[0].target.identity, ok_id);

    renderer.prepare(&device, &queue, &mut atlas, &elided, vp);
    assert_eq!(renderer.layers_fx().tiled.active[0].tiles[0].target.identity, ok_id);
    assert!(!renderer.layers_fx().tiled.active[0].tiles[0].needs_render);
    assert!(atlas.resident_cache_tiles.contains_key(&77));

    // 6. Invalidating an already-retained tile rejects it on the next frame and omits it from sync.
    renderer.prepare(&device, &queue, &mut atlas, &[], vp);
    assert_eq!(renderer.layers_fx().tiled.retained.len(), 1);
    renderer.layers_fx().tiled.retained[0].target.encode_sync.invalidate();
    let mut out = HashMap::default();
    renderer.sync_resident_cache_tiles(&mut out);
    assert!(out.is_empty());

    renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
    assert!(renderer.layers_fx().tiled.retained.is_empty());
    assert!(renderer.layers_fx().tiled.active[0].tiles[0].needs_render);

    // 7. Over-budget `<= max_dim` elided scope also ignores unconfirmed retained tiles.
    renderer.layers_fx_mut().tiled.clear();
    renderer.set_cache_budget(2 * 1024 * 1024);
    let ob_rect = [0.0, 0.0, 1000.0, 1200.0];
    let ob_scene = cached_scene(88, 1, ob_rect, clip, true);
    let ob_elided = cached_scene(88, 1, ob_rect, clip, false);
    renderer.prepare(&device, &queue, &mut atlas, &ob_scene, vp);
    assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Tiled { .. }));
    let mut enc_ob = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_ob);
    drop(enc_ob);
    renderer.prepare(&device, &queue, &mut atlas, &ob_elided, vp);
    assert!(renderer.layers_fx().tiled.active.is_empty());
    assert!(renderer.layers_fx().tiled.retained.is_empty());
    assert!(!atlas.resident_cache_tiles.contains_key(&88));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn sync_resident_cache_tiles_reuses_vec_capacity_across_160hz_frames() {
    crate::install_fx_bootstrap();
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
    let tile_count = renderer.layers_fx().tiled.active[0].tiles.len();
    assert!(tile_count >= 1);

    let mut out = HashMap::default();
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
    renderer.layers_fx_mut().tiled.retained.clear();
    renderer.layers_fx_mut().tiled.resident_coords_pool.clear();

    renderer.sync_resident_cache_tiles(&mut out);
    assert!(!out.contains_key(&77));
    let entry_b = out.get(&88).expect("node 88 synced");
    assert_eq!(entry_b.3.as_ptr(), ptr_a);
    assert_eq!(entry_b.3.capacity(), cap_a);
    assert_eq!(entry_b.3, expected_coords);

    // Clearing all tiled targets returns the buffer to `resident_coords_pool` with capacity intact.
    renderer.layers_fx_mut().tiled.clear();
    renderer.sync_resident_cache_tiles(&mut out);
    assert!(out.is_empty());
    assert_eq!(renderer.layers_fx().tiled.resident_coords_pool.len(), 1);
    assert!(renderer.layers_fx().tiled.resident_coords_pool[0].is_empty());
    assert_eq!(renderer.layers_fx().tiled.resident_coords_pool[0].as_ptr(), ptr_a);
    assert_eq!(renderer.layers_fx().tiled.resident_coords_pool[0].capacity(), cap_a);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn sync_resident_cache_tiles_omits_unsubmitted_tiles_until_confirmed() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_cache_budget(16 * 1024 * 1024);
    let mut atlas = rune_text::Atlas::new();
    let vp = (640, 320);
    let rect = [0.0, 0.0, 5000.0, 5000.0];
    let scene_one = cached_scene(77, 1, rect, [0.0, 0.0, 256.0, 256.0], true);
    let scene_two = cached_scene(77, 1, rect, [0.0, 0.0, 600.0, 256.0], true);

    // Prepare-only frame must not advertise unconfirmed tiles in either residency map.
    renderer.prepare(&device, &queue, &mut atlas, &scene_one, vp);
    assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Tiled { .. }));
    assert!(!atlas.resident_cache_tiles.contains_key(&77));
    assert!(!atlas.resident_caches.contains_key(&77));

    let mut tiles_out = HashMap::default();
    let mut caches_out = HashMap::default();
    renderer.sync_resident_cache_tiles(&mut tiles_out);
    renderer.sync_resident_caches(&mut caches_out);
    assert!(tiles_out.is_empty());
    assert!(caches_out.is_empty());

    // Encoded-but-unsubmitted tile must remain omitted until submitted.
    let mut enc_unsubmitted = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_unsubmitted);
    assert!(renderer.layers_fx().tiled.active[0].tiles[0].target.encode_sync.has_unsubmitted());
    assert!(!renderer.layers_fx().tiled.active[0].tiles[0].target.encode_sync.is_confirmed());
    renderer.sync_resident_cache_tiles(&mut tiles_out);
    renderer.sync_resident_caches(&mut caches_out);
    assert!(tiles_out.is_empty());
    assert!(caches_out.is_empty());

    // A subsequent prepare while the encoder is still held or after it drops also stays omitted.
    renderer.prepare(&device, &queue, &mut atlas, &scene_one, vp);
    assert!(!atlas.resident_cache_tiles.contains_key(&77));
    assert!(!atlas.resident_caches.contains_key(&77));
    drop(enc_unsubmitted);
    renderer.sync_resident_cache_tiles(&mut tiles_out);
    assert!(tiles_out.is_empty());

    let mut enc_ok = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_ok);
    renderer.sync_resident_cache_tiles(&mut tiles_out);
    assert!(tiles_out.is_empty());
    renderer.submit(&queue, enc_ok);
    renderer.sync_resident_cache_tiles(&mut tiles_out);
    renderer.sync_resident_caches(&mut caches_out);
    assert_eq!(tiles_out[&77].3, [pack_tile_coord(0, 0)]);
    assert_eq!(caches_out.get(&77), Some(&1));

    // When a second visible tile (1, 0) is encoded but unsubmitted, only confirmed (0, 0) is
    // reported until the new encoder submits.
    renderer.prepare(&device, &queue, &mut atlas, &scene_two, vp);
    let mut enc_part = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_part);
    renderer.sync_resident_cache_tiles(&mut tiles_out);
    assert_eq!(tiles_out[&77].3, [pack_tile_coord(0, 0)]);

    renderer.submit(&queue, enc_part);
    renderer.sync_resident_cache_tiles(&mut tiles_out);
    assert_eq!(tiles_out[&77].3, [pack_tile_coord(0, 0), pack_tile_coord(1, 0)]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn unsubmitted_tile_reader_blocks_slot_recycling_until_submitted_or_dropped() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_cache_budget(16 * 1024 * 1024);
    let mut atlas = rune_text::Atlas::new();
    let vp = (320, 320);
    let target = Offscreen::new(&device, vp.0, vp.1);
    let rect = [0.0, 0.0, 5000.0, 5000.0];
    let clip = [0.0, 0.0, 256.0, 256.0];
    let s1 = cached_scene(77, 1, rect, clip, true);
    let s2 = cached_scene(77, 2, rect, clip, true);
    let s3 = cached_scene(77, 3, rect, clip, true);
    let s4 = cached_scene(77, 4, rect, clip, true);

    // Warm and confirm tile `id1` for signature 1.
    renderer.prepare(&device, &queue, &mut atlas, &s1, vp);
    let mut enc1 = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc1);
    renderer.submit(&queue, enc1);
    let id1 = renderer.layers_fx().tiled.active[0].tiles[0].target.identity;
    let sync1 = Arc::clone(&renderer.layers_fx().tiled.active[0].tiles[0].target.encode_sync);
    assert!(sync1.is_confirmed());
    assert!(!sync1.has_unsubmitted());
    assert!(!sync1.has_unsubmitted_readers());

    // Compositing the warm tile via `draw` records an unsubmitted reader on `enc_read`.
    renderer.prepare(&device, &queue, &mut atlas, &s1, vp);
    assert!(!renderer.layers_fx().tiled.active[0].tiles[0].needs_render);
    assert_eq!(renderer.layers_fx().tiled.active[0].tiles[0].target.identity, id1);
    let mut enc_read = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_read, &target.view, [0.0; 4]);
    assert!(!sync1.has_unsubmitted());
    assert!(sync1.has_unsubmitted_readers());

    // Another warm hit with the same signature may still read `id1` concurrently.
    renderer.prepare(&device, &queue, &mut atlas, &s1, vp);
    assert_eq!(renderer.layers_fx().tiled.active[0].tiles[0].target.identity, id1);

    // Invalidating signature 1 -> 2 while `enc_read` is held must allocate a fresh target instead
    // of recycling `id1` (or parking it in `spare`).
    renderer.prepare(&device, &queue, &mut atlas, &s2, vp);
    let id2 = renderer.layers_fx().tiled.active[0].tiles[0].target.identity;
    assert_ne!(id2, id1);
    assert_eq!(renderer.spare_layers(), 0);
    drop(enc_read);
    assert!(!sync1.has_unsubmitted_readers());

    // Once a reader encoder is submitted, the tile slot becomes recyclable again.
    let mut enc2 = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc2);
    renderer.submit(&queue, enc2);
    let sync2 = Arc::clone(&renderer.layers_fx().tiled.active[0].tiles[0].target.encode_sync);
    renderer.prepare(&device, &queue, &mut atlas, &s2, vp);
    let mut enc_read2 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_read2, &target.view, [0.0; 4]);
    assert!(sync2.has_unsubmitted_readers());
    renderer.submit(&queue, enc_read2);
    assert!(!sync2.has_unsubmitted_readers());

    renderer.prepare(&device, &queue, &mut atlas, &s3, vp);
    assert_eq!(renderer.layers_fx().tiled.active[0].tiles[0].target.identity, id2);

    // `draw_target_range_with` (`ActivePass::Owned`) tracks readers and releases them on drop.
    let mut enc3 = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc3);
    renderer.submit(&queue, enc3);
    renderer.prepare(&device, &queue, &mut atlas, &s3, vp);
    let mut enc_owned = device.create_command_encoder(&Default::default());
    renderer.draw_target_range_with(
        &mut enc_owned,
        &target.view,
        OFFSCREEN_FORMAT,
        rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
        0..s3.len() as u32,
        &mut |_, _| {},
    );
    assert!(sync2.has_unsubmitted_readers());
    drop(enc_owned);
    assert!(!sync2.has_unsubmitted_readers());

    renderer.prepare(&device, &queue, &mut atlas, &s4, vp);
    assert_eq!(renderer.layers_fx().tiled.active[0].tiles[0].target.identity, id2);

    // `encode_layers` + caller-owned `draw_range` also tracks warm tiles on `encoder`.
    let mut enc4 = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc4);
    renderer.submit(&queue, enc4);
    renderer.prepare(&device, &queue, &mut atlas, &s4, vp);
    let mut enc_range = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_range);
    {
        let mut pass = enc_range.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("tile reader range"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        renderer.draw_range(&mut pass, OFFSCREEN_FORMAT, 0..s4.len() as u32);
    }
    assert!(sync2.has_unsubmitted_readers());
    renderer.submit(&queue, enc_range);
    assert!(!sync2.has_unsubmitted_readers());
}

fn plain_test_layer(begin: u32, end: u32, parent: Option<usize>) -> Layer {
    Layer {
        begin,
        end,
        parent,
        edges: [0.0, 0.0, 5000.0, 5000.0],
        vis: [0.0, 0.0, 256.0, 256.0],
        clip: [0.0, 0.0, 256.0, 256.0],
        limit: NO_CLIP,
        fade: [0; 4],
        opacity: 1.0,
        blend: Blend::SourceOver,
        blend_mode: BlendMode::Normal,
        isolated: false, filter: crate::LayerFilter::Linear, mips: false,
        blur: 0.0,
        blur_atlas: false,
        shader: None,
        mask: None,
        motion_blur: None,
        motion_blur_reach: [0.0; 2],
        scroll_fade_blur: None,
        drop_shadow: None,
        drop_shadow_reach: [0.0; 4], render_effect: None, render_effect_reach: [0.0; 4],
        fade_stops: None,
        support: 0.0,
        cache: Some((77, 1)),
        cached_hit: false,
        planned: Planned::Inline,
        turn: None,
        free: false,
        hw_bilinear: false,
        frame: [0.0; 4],
        hole: [0.0; 4],
        inline_cutout: super::super::cutout::InlineCutout::None, dither: Default::default(),
    }
}

#[test]
fn resize_tracker_keeps_steady_and_one_shot_tiled_and_inlines_consecutive_flights() {
    let (mut tracker, mut seq) = (TileResizeTracker::default(), 0u64);
    let mut next = || { seq += 1; seq };

    // Baseline + steady frames stay tiled with no pending promotion.
    tracker.begin_frame(next());
    assert!(!tracker.should_inline(7, [600, 6000], true));
    assert!(!tracker.has_deferred());
    tracker.begin_frame(next());
    assert!(!tracker.should_inline(7, [600, 6000], true));

    // Single-frame 1-shot resize stays tiled; after the change window elapses, a second 1-shot
    // resize also stays tiled.
    tracker.begin_frame(next());
    assert!(!tracker.should_inline(7, [620, 6000], true));
    assert!(!tracker.has_deferred());
    for _ in 0..RESIZE_CHANGE_WINDOW {
        tracker.begin_frame(next());
        assert!(!tracker.should_inline(7, [620, 6000], true));
    }
    tracker.begin_frame(next());
    assert!(!tracker.should_inline(7, [640, 6000], true));

    // A second change on the very next frame enters resize flight and stays inline across a burst.
    for step in 1..=20u32 {
        tracker.begin_frame(next());
        assert!(tracker.should_inline(7, [640 + step * 10, 6000], true));
        assert!(tracker.has_deferred());
    }
    let settled = [840, 6000];

    // Stays inline for `RESIZE_COOL_FRAMES - 1` steady frames, then promotes back on frame `N`.
    for _ in 1..RESIZE_COOL_FRAMES {
        tracker.begin_frame(next());
        assert!(tracker.should_inline(7, settled, true));
        assert!(tracker.has_deferred());
    }
    tracker.begin_frame(next());
    assert!(!tracker.should_inline(7, settled, true));
    assert!(!tracker.has_deferred());

    // Stepped resize (changing every other frame, within the 3-frame window) also stays inline.
    tracker.begin_frame(next());
    assert!(!tracker.should_inline(7, [850, 6000], true));
    tracker.begin_frame(next());
    assert!(!tracker.should_inline(7, [850, 6000], true));
    tracker.begin_frame(next());
    assert!(tracker.should_inline(7, [860, 6000], true));
    tracker.begin_frame(next());
    assert!(tracker.should_inline(7, [860, 6000], true));
    tracker.begin_frame(next());
    assert!(tracker.should_inline(7, [870, 6000], true));
}

#[test]
fn resize_tracker_respects_allow_inline_dedup_pruning_and_kept_frames() {
    let (mut tracker, mut seq) = (TileResizeTracker::default(), 0u64);
    let mut next = || { seq += 1; seq };

    // `allow_inline == false` never demotes or sets `has_deferred`, even on consecutive resizes.
    for w in [600, 610, 620, 630] {
        tracker.begin_frame(next());
        assert!(!tracker.should_inline(1, [w, 6000], false));
        assert!(!tracker.has_deferred());
    }

    // Node 2 enters flight independently; duplicate calls in one frame do not double-tick.
    tracker.begin_frame(next());
    assert!(!tracker.should_inline(2, [500, 5000], true));
    tracker.begin_frame(next());
    assert!(!tracker.should_inline(2, [510, 5000], true));
    assert!(!tracker.should_inline(2, [520, 5000], true));
    tracker.begin_frame(next());
    assert!(tracker.should_inline(2, [520, 5000], true));
    assert!(tracker.has_deferred());

    // A kept frame ticks timers down while leaving `has_deferred` armed until `begin_frame`.
    for _ in 0..RESIZE_COOL_FRAMES {
        tracker.tick_kept_frame(next());
        assert!(tracker.has_deferred());
    }
    tracker.begin_frame(next());
    assert!(!tracker.has_deferred());
    assert!(!tracker.should_inline(2, [520, 5000], true));

    // Kept frames also expire a 1-shot resize window so a later 1-shot resize stays tiled.
    tracker.begin_frame(next());
    assert!(!tracker.should_inline(2, [530, 5000], true));
    for _ in 0..RESIZE_CHANGE_WINDOW {
        tracker.tick_kept_frame(next());
    }
    tracker.begin_frame(next());
    assert!(!tracker.should_inline(2, [540, 5000], true));

    // Empty frame immediately clears `has_deferred` and prunes absent nodes on the next frame.
    tracker.begin_frame(next());
    assert!(tracker.should_inline(2, [550, 5000], true));
    assert!(tracker.has_deferred());
    tracker.begin_frame(next());
    assert!(!tracker.has_deferred());
    tracker.begin_frame(next());
    assert!(!tracker.should_inline(2, [560, 5000], true));
    tracker.begin_frame(next());
    assert!(!tracker.should_inline(2, [570, 5000], true));
    tracker.clear();
    assert!(!tracker.has_deferred());
}

#[test]
fn layer_can_inline_on_resize_rejects_every_isolation_requirement() {
    let base = plain_test_layer(0, 3, None);
    assert!(layer_can_inline_on_resize(&base, &[base]));
    let unclipped = Layer { clip: NO_CLIP, ..base };
    assert!(layer_can_inline_on_resize(&unclipped, &[unclipped]));

    let blocked = [
        Layer { opacity: 0.75, ..base },
        Layer { isolated: true, ..base },
        Layer { blur: 2.0, ..base },
        Layer { blur_atlas: true, ..base },
        Layer { shader: Some(0), ..base },
        Layer { mask: Some(0), ..base },
        Layer { motion_blur: Some(0), ..base },
        Layer { scroll_fade_blur: Some(0), ..base },
        Layer { drop_shadow: Some(0), ..base },
        Layer { fade: [0, 0, 0, 1], ..base },
        Layer { fade: [1, 0, 0, 0], ..unclipped },
        Layer { fade_stops: Some([0.0, 1.0]), ..base },
        Layer { clip: [0.5, 0.0, 256.0, 256.0], ..base },
        Layer { hole: [32.0, 32.0, 8.0, 16.0], ..base },
        Layer { blend: Blend::PlusLighter, ..base },
        Layer { blend_mode: BlendMode::Multiply, ..base },
        Layer { turn: Some(LayerTransform::Rotate { angle: 0.1, pivot: [0.0, 0.0] }), ..base },
        Layer { free: true, ..base },
    ];
    for layer in blocked {
        assert!(!layer_can_inline_on_resize(&layer, &[layer]), "must block {layer:?}");
    }

    let add_parent = Layer { blend: Blend::PlusLighter, ..base };
    let child = plain_test_layer(1, 2, Some(0));
    assert!(!layer_can_inline_on_resize(&child, &[add_parent, child]));
    assert!(layer_can_inline_on_resize(&child, &[base, child]));
}

#[cfg(not(target_arch = "wasm32"))]
fn cached_scene_with_spec(
    node_id: u64,
    sig: u64,
    rect: [f32; 4],
    clip: [f32; 4],
    spec: LayerSpec,
    with_child: bool,
) -> Vec<Instance> {
    let mut begin = Instance::begin_layer(rect, clip, spec);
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
fn encode_and_submit(device: &rune_gpu::Device, queue: &rune_gpu::Queue, renderer: &Renderer) {
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc);
    renderer.submit(queue, enc);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn consecutive_layer_size_changes_auto_inline_tiled_cache_and_promote_after_settling() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_cache_budget(16 * 1024 * 1024);
    let mut atlas = rune_text::Atlas::new();
    let vp = (320, 320);
    let clip = [0.0, 0.0, 256.0, 256.0];
    let scene_w = |w: f32| cached_scene(101, 1, [0.0, 0.0, w, 5000.0], clip, true);

    // Frame 0 (baseline) and Frame 1 (1-shot resize) stay tiled.
    for w in [5000.0, 5016.0] {
        let scene = scene_w(w);
        renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
        assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Tiled { .. }));
        encode_and_submit(&device, &queue, &renderer);
    }
    renderer.sync_resident_cache_tiles(&mut atlas.resident_cache_tiles);
    renderer.sync_resident_caches(&mut atlas.resident_caches);
    assert!(atlas.resident_cache_tiles.contains_key(&101));
    assert!(atlas.resident_caches.contains_key(&101));
    let allocs_before_flight = renderer.layer_stats().allocations;

    // Consecutive width changes demote to `Disposition::Inline`, evict stale retained tiles,
    // and avoid encoding offscreen tile passes or allocating new tile textures.
    let mut last_scene = Vec::new();
    for w in [5032.0, 5048.0, 5064.0, 5080.0, 5096.0] {
        last_scene = scene_w(w);
        renderer.prepare(&device, &queue, &mut atlas, &last_scene, vp);
        assert_eq!(renderer.layers_fx().planner.dispositions[0], Disposition::Inline);
        assert!(renderer.layers_fx().tiled.active.is_empty());
        assert!(renderer.layers_fx().tiled.retained.is_empty());
        assert!(renderer.layers_fx().tiled.has_deferred_resize());
        assert_eq!(renderer.layer_stats().extra_passes, 0);
        assert_eq!(renderer.layer_stats().allocations, allocs_before_flight);
        assert!(!atlas.resident_cache_tiles.contains_key(&101));
        assert!(!atlas.resident_caches.contains_key(&101));
    }

    // First steady frame stays inline (even with identical instances); second steady frame promotes
    // cleanly back to `Disposition::Tiled` and reuses parked spare tile textures.
    for _ in 1..RESIZE_COOL_FRAMES {
        renderer.prepare(&device, &queue, &mut atlas, &last_scene, vp);
        assert_eq!(renderer.layers_fx().planner.dispositions[0], Disposition::Inline);
        assert_eq!(renderer.layer_stats().extra_passes, 0);
    }
    renderer.prepare(&device, &queue, &mut atlas, &last_scene, vp);
    assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Tiled { .. }));
    assert!(!renderer.layers_fx().tiled.has_deferred_resize());
    assert_eq!(renderer.layers_fx().tiled.active.len(), 1);
    encode_and_submit(&device, &queue, &renderer);
    let allocs_after_promote = renderer.layer_stats().allocations;

    // Following steady frame hits the confirmed tile with zero offscreen passes or allocations.
    renderer.prepare(&device, &queue, &mut atlas, &last_scene, vp);
    assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Tiled { .. }));
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    assert_eq!(renderer.layer_stats().allocations, allocs_after_promote);
    assert!(atlas.resident_cache_tiles.contains_key(&101));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn over_budget_tiled_layer_auto_inlines_during_resize_flight_and_promotes_back() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_cache_budget(2 * 1024 * 1024);
    let mut atlas = rune_text::Atlas::new();
    let vp = (320, 320);
    let clip = [0.0, 0.0, 256.0, 256.0];
    let scene_w = |w: f32| cached_scene(202, 1, [0.0, 0.0, w, 1200.0], clip, true);

    for w in [1000.0, 1016.0] {
        let scene = scene_w(w);
        renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
        assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Tiled { .. }));
        encode_and_submit(&device, &queue, &renderer);
    }
    let allocs_before = renderer.layer_stats().allocations;

    let mut settled = Vec::new();
    for w in [1032.0, 1048.0] {
        settled = scene_w(w);
        renderer.prepare(&device, &queue, &mut atlas, &settled, vp);
        assert_eq!(renderer.layers_fx().planner.dispositions[0], Disposition::Inline);
        assert!(renderer.layers_fx().tiled.active.is_empty());
        assert!(renderer.layers_fx().tiled.retained.is_empty());
        assert_eq!(renderer.layer_stats().extra_passes, 0);
        assert_eq!(renderer.layer_stats().allocations, allocs_before);
    }

    for _ in 1..RESIZE_COOL_FRAMES {
        renderer.prepare(&device, &queue, &mut atlas, &settled, vp);
        assert_eq!(renderer.layers_fx().planner.dispositions[0], Disposition::Inline);
    }
    renderer.prepare(&device, &queue, &mut atlas, &settled, vp);
    assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Tiled { .. }));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn isolated_tiled_layers_stay_tiled_during_consecutive_resizes() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    let vp = (320, 320);
    let cases = [
        (301, [0.0, 0.0, 256.0, 256.0], LayerSpec { opacity: 0.75, ..Default::default() }),
        (302, [0.0, 0.0, 256.0, 256.0], LayerSpec { clip_radius: 12.0, ..Default::default() }),
        (303, [0.5, 0.0, 256.5, 256.0], LayerSpec::default()),
    ];
    for (node, clip, spec) in cases {
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        renderer.set_cache_budget(16 * 1024 * 1024);
        let mut atlas = rune_text::Atlas::new();
        for w in [5000.0, 5016.0, 5032.0, 5048.0] {
            let scene = cached_scene_with_spec(node, 1, [0.0, 0.0, w, 5000.0], clip, spec, true);
            renderer.prepare(&device, &queue, &mut atlas, &scene, vp);
            assert!(
                matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Tiled { .. }),
                "isolated node {node} at width {w} must remain Tiled: {:?}",
                renderer.layers_fx().planner.dispositions[0],
            );
            assert!(!renderer.layers_fx().tiled.has_deferred_resize());
        }
    }
}

#[test]
fn resize_tracker_expires_after_frame_seq_gap_and_decays_skipped_frames() {
    let mut tracker = TileResizeTracker::default();
    let obs = |t: &mut TileResizeTracker, s, w| { t.begin_frame(s); t.should_inline(7, [w, 6000], true) };
    assert!(!obs(&mut tracker, 1, 600) && !obs(&mut tracker, 2, 610));
    // 100 skipped frames expire the entry so the next isolated resize stays tiled.
    assert!(!obs(&mut tracker, 102, 620) && !tracker.has_deferred());
    assert!(!obs(&mut tracker, 103, 630) && obs(&mut tracker, 104, 640));
    // 100 skipped frames while deferred also expire the flight even if size changes.
    assert!(!obs(&mut tracker, 204, 650) && !tracker.has_deferred());
    // Gap 2 (1 skipped frame) stays in window; gap 3 decays window; gap 4 expires the entry.
    assert!(!obs(&mut tracker, 205, 660) && obs(&mut tracker, 207, 670));
    assert!(!obs(&mut tracker, 212, 670) && !obs(&mut tracker, 213, 680));
    let at_edge = 213 + RESIZE_STALE_GAP;
    assert!(!obs(&mut tracker, at_edge, 690));
    let expired = at_edge + RESIZE_STALE_GAP + 1;
    assert!(!obs(&mut tracker, expired, 700));
    assert!(!obs(&mut tracker, expired + 1, 710) && obs(&mut tracker, expired + 2, 720));
    tracker.tick_kept_frame(expired + 102);
    assert!(tracker.has_deferred() && !obs(&mut tracker, expired + 103, 730));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tiled_inline_backing_transitions_require_full_rect_damage_and_gap_skips_deferral() {
    use crate::damaged::hazards::{BlurPrefix, FrameRenderMode, RetainedHazards, check_hazards_for_rects};
    use crate::damaged::{LayerHazards, LayerPartialMode};
    use crate::KeptDraw;
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_cache_budget(16 * 1024 * 1024);
    let mut atlas = rune_text::Atlas::new();
    let (vp, clear, clip) = ((320, 320), [0.06, 0.06, 0.09, 1.0], [0.0, 0.0, 128.0, 128.0]);
    let target = Offscreen::new(&device, vp.0, vp.1);
    let scene_w = |w: f32| cached_scene(404, 1, [0.0, 0.0, w, 5000.0], clip, true);
    let (far, sub, synth) = ([[200u32, 0, 16, 16]], [[0u32, 0, 64, 64]], [[0u32, 0, 1, 1]]);
    let step = |r: &mut Renderer, a: &mut rune_text::Atlas, scene: &[Instance], rects: &[[u32; 4]], is_synth| {
        r.arm_damage_culled_with_synthetic(&device, &queue, scene, rects, clear, vp, OFFSCREEN_FORMAT, false, is_synth);
        r.prepare(&device, &queue, a, scene, vp);
        let mut enc = device.create_command_encoder(&Default::default());
        r.draw(&mut enc, &target.view, clear);
        let drawn = r.damage_drawn();
        r.submit(&queue, enc);
        drawn
    };
    let s0 = scene_w(5000.0);
    assert_eq!(step(&mut renderer, &mut atlas, &s0, &far, false), Ok(KeptDraw::Whole));
    assert_eq!(step(&mut renderer, &mut atlas, &s0, &far, false), Ok(KeptDraw::Whole));
    let tiled_haz = renderer.layers.hazards.entries[0].clone();
    assert_eq!((tiled_haz.partial_mode, tiled_haz.local_bounds), (LayerPartialMode::Pointwise, [0, 0, 129, 129]));
    assert_eq!(tiled_haz.content, crate::hash_bits::LayerContentSig::Tiled { node: 404 });
    // 100 skipped frames via `layers.frame_seq` prevent two isolated resizes from deferring.
    assert_eq!(step(&mut renderer, &mut atlas, &scene_w(5008.0), &far, false), Ok(KeptDraw::Partial));
    renderer.layers.frame_seq += 100;
    assert_eq!(step(&mut renderer, &mut atlas, &scene_w(5016.0), &far, false), Ok(KeptDraw::Partial));
    assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Tiled { .. }));
    assert_eq!(step(&mut renderer, &mut atlas, &scene_w(5024.0), &far, false), Ok(KeptDraw::Partial));
    // Tiled -> Inline with uncovered partial sub-rect must abort to a full redraw.
    assert_eq!(step(&mut renderer, &mut atlas, &scene_w(5032.0), &sub, false), Err("layer"));
    assert_eq!(renderer.layers_fx().planner.dispositions[0], Disposition::Inline);
    assert!(renderer.layers.hazards.entries.is_empty());
    // Re-seed retained while Inline, then promote Inline -> Tiled with identical instances.
    let settled = scene_w(5048.0);
    assert_eq!(step(&mut renderer, &mut atlas, &settled, &far, false), Ok(KeptDraw::Whole));
    for _ in 1..RESIZE_COOL_FRAMES {
        assert_eq!(step(&mut renderer, &mut atlas, &settled, &far, false), Ok(KeptDraw::Partial));
    }
    assert_eq!(step(&mut renderer, &mut atlas, &settled, &synth, true), Err("layer"));
    assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Tiled { .. }));
    let mode = FrameRenderMode {
        viewport_matches: true, dst_copy_src: false, srgb_blend: renderer.srgb_blend,
        fade_stops: [0, 0], allow_layer_redraw: true,
    };
    let prev_t = RetainedHazards { layers: vec![tiled_haz.clone()], srgb_blend: mode.srgb_blend, ..Default::default() };
    let prev_i = RetainedHazards { srgb_blend: mode.srgb_blend, ..Default::default() };
    let (curr_t, curr_i) = (LayerHazards { entries: vec![tiled_haz], ..Default::default() }, LayerHazards::default());
    for (p, c) in [(&prev_t, &curr_i), (&prev_i, &curr_t)] {
        assert_eq!(check_hazards_for_rects(Some(p), &[], c, &[], mode, BlurPrefix::NONE), Err("layer"));
        assert_eq!(check_hazards_for_rects(Some(p), &[], c, &[[0, 0, 1, 1]], mode, BlurPrefix::NONE), Err("layer"));
        assert_eq!(check_hazards_for_rects(Some(p), &[], c, &[[0, 0, 129, 129]], mode, BlurPrefix::NONE), Ok(()));
    }
}
