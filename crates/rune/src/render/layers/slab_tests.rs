//! Unit and GPU tests for shared layer projection/quad buffer slabs.

use super::slab::{
    INITIAL_CAPACITY, PROJ_BYTES, QUAD_STRIDE, align_projection_stride, next_slab_capacity,
    projection_offset, quad_offset,
};
#[cfg(not(target_arch = "wasm32"))]
use super::slab::LayerSlabs;
#[cfg(not(target_arch = "wasm32"))]
use super::*;

#[cfg(not(target_arch = "wasm32"))]
fn solid(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance { rect, fill, clip: NO_CLIP, ..bytemuck::Zeroable::zeroed() }
}

#[cfg(not(target_arch = "wasm32"))]
fn isolated_group(bounds: [f32; 4], fill: [f32; 4]) -> [Instance; 3] {
    [
        Instance::begin_layer(bounds, NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        solid(bounds, fill),
        Instance::end_layer(),
    ]
}

#[test]
fn projection_stride_satisfies_uniform_and_copy_alignment() {
    // WebGPU guarantees `min_uniform_buffer_offset_alignment` is a power of two; also verify 0
    // clamps cleanly without panicking.
    for &min_align in &[0u32, 1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024] {
        let stride = align_projection_stride(min_align);
        assert!(stride >= PROJ_BYTES, "min_align={min_align}: stride {stride} < {PROJ_BYTES}");
        assert_eq!(
            stride % wgpu::COPY_BUFFER_ALIGNMENT,
            0,
            "min_align={min_align}: stride {stride} must satisfy COPY_BUFFER_ALIGNMENT",
        );
        let divisor = u64::from(min_align.max(1));
        assert_eq!(
            stride % divisor,
            0,
            "min_align={min_align}: stride {stride} must be a multiple of uniform alignment",
        );
        assert!(stride.is_power_of_two(), "min_align={min_align}: stride {stride} should be pow2");
    }
    assert_eq!(align_projection_stride(256), 256);
    assert_eq!(align_projection_stride(64), 64);
    assert_eq!(align_projection_stride(32), 32);
    assert_eq!(align_projection_stride(16), 16);
    assert_eq!(align_projection_stride(4), 16);
    assert_eq!(align_projection_stride(0), 16);
}

#[test]
fn slab_offsets_and_capacity_growth_are_exact() {
    assert_eq!(QUAD_STRIDE, 128);
    for &stride in &[32u64, 64, 256] {
        assert_eq!(projection_offset(0, stride), 0);
        assert_eq!(projection_offset(1, stride), stride);
        assert_eq!(projection_offset(15, stride), 15 * stride);
        assert_eq!(projection_offset(31, stride), 31 * stride);
    }
    assert_eq!(quad_offset(0), 0);
    assert_eq!(quad_offset(1), 128);
    assert_eq!(quad_offset(16), 16 * 128);

    assert_eq!(next_slab_capacity(0), INITIAL_CAPACITY);
    assert_eq!(next_slab_capacity(1), INITIAL_CAPACITY);
    assert_eq!(next_slab_capacity(INITIAL_CAPACITY), INITIAL_CAPACITY);
    assert_eq!(next_slab_capacity(INITIAL_CAPACITY + 1), INITIAL_CAPACITY * 2);
    assert_eq!(next_slab_capacity(INITIAL_CAPACITY * 2), INITIAL_CAPACITY * 2);
    assert_eq!(next_slab_capacity(INITIAL_CAPACITY * 2 + 1), INITIAL_CAPACITY * 4);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn slab_reuses_lowest_freed_slots_grows_and_clears() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let device = &gpu.device;
    let staging = rune_staging::Staging::new(device, &gpu.queue);
    let expected_stride = align_projection_stride(device.limits().min_uniform_buffer_offset_alignment);

    let mut slabs = LayerSlabs::default();
    assert_eq!(slabs.buffer_bytes(), (0, 0));
    assert_eq!(slabs.capacity(), 0);
    assert_eq!(slabs.live_slots(), 0);

    // Fill initial capacity (16 slots): single allocation pair, generation 1.
    let mut slots: Vec<_> = (0..INITIAL_CAPACITY).map(|_| slabs.alloc_slot(device)).collect();
    assert_eq!(slabs.capacity(), INITIAL_CAPACITY);
    assert_eq!(slabs.generation(), 1);
    assert_eq!(slabs.live_slots(), INITIAL_CAPACITY);
    assert_eq!(slabs.proj_stride(), expected_stride);
    assert_eq!(
        slabs.buffer_bytes(),
        (u64::from(INITIAL_CAPACITY) * expected_stride, u64::from(INITIAL_CAPACITY) * QUAD_STRIDE),
    );
    for (i, slot) in slots.iter().enumerate() {
        assert_eq!(slot.index(), i as u32);
        let (_, offset) = slabs.projection_binding(slot.index()).expect("slab allocated");
        assert_eq!(offset, u64::from(slot.index()) * expected_stride);
        slabs.write_projection(slot.index(), [i as f32, 0.0, 32.0, 32.0]);
        slabs.write_quad(slot.index(), &solid([i as f32, 0.0, 32.0, 32.0], [1.0; 4]));
    }
    slabs.flush(&staging);

    // Dropping slots 7 and 3 returns them to the min-heap freelist; lowest slot (3) reuses first.
    drop(slots.remove(7));
    drop(slots.remove(3));
    assert_eq!(slabs.live_slots(), INITIAL_CAPACITY - 2);
    let reused_a = slabs.alloc_slot(device);
    let reused_b = slabs.alloc_slot(device);
    assert_eq!(reused_a.index(), 3, "min-heap freelist must reuse lowest freed slot first");
    assert_eq!(reused_b.index(), 7);
    assert_eq!(slabs.capacity(), INITIAL_CAPACITY);
    assert_eq!(slabs.generation(), 1, "reusing free slots must not grow or reallocate slabs");
    slots.push(reused_a);
    slots.push(reused_b);

    // Allocating one past INITIAL_CAPACITY doubles both GPU slabs and bumps generation.
    let extra = slabs.alloc_slot(device);
    assert_eq!(extra.index(), INITIAL_CAPACITY);
    assert_eq!(slabs.capacity(), INITIAL_CAPACITY * 2);
    assert_eq!(slabs.generation(), 2);
    assert_eq!(slabs.live_slots(), INITIAL_CAPACITY + 1);
    assert_eq!(
        slabs.buffer_bytes(),
        (
            u64::from(INITIAL_CAPACITY * 2) * expected_stride,
            u64::from(INITIAL_CAPACITY * 2) * QUAD_STRIDE,
        ),
    );
    slabs.write_projection(extra.index(), [100.0, 0.0, 16.0, 16.0]);
    slabs.write_quad(extra.index(), &solid([100.0, 0.0, 16.0, 16.0], [0.5; 4]));
    slabs.flush(&staging);
    slots.push(extra);

    // Dropping all slots and clearing drops both GPU buffers and resets capacity to 0.
    slots.clear();
    assert_eq!(slabs.live_slots(), 0);
    slabs.clear();
    assert_eq!(slabs.buffer_bytes(), (0, 0));
    assert_eq!(slabs.capacity(), 0);
    assert_eq!(slabs.live_slots(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn renderer_layers_share_slab_allocations_across_growth_and_release_on_give_back() {
    use crate::render::residency::{GpuResourceKind, ResourceOwner};

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let images = crate::pixels::ImageAtlas::default();

    // 20 distinct isolated layers exceed INITIAL_CAPACITY (16), forcing slab growth to 32.
    const COUNT: usize = 20;
    let mut insts = Vec::with_capacity(COUNT * 3);
    for i in 0..COUNT {
        let x = (i as f32) * 16.0;
        insts.extend(isolated_group([x, 0.0, 12.0, 12.0], [0.2, 0.4, 0.8, 1.0]));
    }
    renderer.prepare(device, queue, &mut atlas, &insts, (400, 64));

    assert_eq!(renderer.layer_stats().targets, COUNT);
    assert_eq!(renderer.layers.slabs.capacity(), INITIAL_CAPACITY * 2);

    // Residency accounts 1 texture per target + 2 shared slab buffers (NOT 3 allocations/target).
    let snap = renderer.residency();
    assert!(snap.check_invariants());
    let layer_res = snap.owner(ResourceOwner::LayerSurfaces);
    assert_eq!(
        layer_res.allocations,
        COUNT as u32 + 2,
        "20 layer targets must account 20 textures + 2 shared slab buffers, got {layer_res:?}",
    );
    let gpu_usage = renderer.gpu_resource_usage();
    assert_eq!(gpu_usage.count(GpuResourceKind::LayerTargetsLive), COUNT as u32);
    assert!(renderer.layers.slabs.buffer_bytes().0 > 0);
    assert!(renderer.layers.slabs.buffer_bytes().1 > 0);

    // Clear scene and rest (`give_back(true)`): slabs drop back to 0 bytes / 0 allocations.
    renderer.prepare(device, queue, &mut atlas, &[], (400, 64));
    renderer.give_back(true, &mut atlas.resident_caches, &images);
    assert_eq!(renderer.layers.slabs.buffer_bytes(), (0, 0));
    let rested = renderer.residency();
    assert!(rested.check_invariants());
    assert_eq!(rested.owner(ResourceOwner::LayerSurfaces).allocated_bytes, 0);
    assert_eq!(rested.owner(ResourceOwner::LayerSurfaces).allocations, 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn shared_slab_renders_pre_growth_post_growth_and_nested_layers_accurately() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;

    // 18 layers across 2 rows (> INITIAL_CAPACITY = 16) plus a nested child inside layer 0.
    // Layer 0 (pre-growth) has a red background and a nested pure-blue child on its right half;
    // layer 17 (post-growth) is green.
    let (w, h) = (192u32, 32u32);
    // Layer 0 (outer, at x=0..16, y=0..16) with nested isolated child at x=8..16, y=0..16.
    let mut insts = vec![
        Instance::begin_layer([0.0, 0.0, 16.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.99, ..Default::default() }),
        solid([0.0, 0.0, 16.0, 16.0], [1.0, 0.0, 0.0, 1.0]),
        Instance::begin_layer([8.0, 0.0, 8.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.99, ..Default::default() }),
        solid([8.0, 0.0, 8.0, 16.0], [0.0, 0.0, 1.0, 1.0]),
        Instance::end_layer(),
        Instance::end_layer(),
    ];

    // 16 more sibling layers (total 18 targets, forcing slab growth 16 -> 32 mid-commit).
    for i in 1..17usize {
        let col = (i % 12) as f32;
        let row = (i / 12) as f32;
        let fill = if i == 16 { [0.0, 1.0, 0.0, 1.0] } else { [0.3, 0.3, 0.3, 1.0] };
        insts.push(Instance::begin_layer(
            [col * 16.0, row * 16.0, 16.0, 16.0],
            NO_CLIP,
            LayerSpec { opacity: 0.99, ..Default::default() },
        ));
        insts.push(solid([col * 16.0, row * 16.0, 16.0, 16.0], fill));
        insts.push(Instance::end_layer());
    }

    renderer.prepare(device, queue, &mut atlas, &insts, (w, h));
    assert_eq!(renderer.layer_stats().targets, 18);
    assert_eq!(renderer.layers.slabs.capacity(), INITIAL_CAPACITY * 2);

    let out_target = Offscreen::new(device, w, h);
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &out_target.view, [0.0, 0.0, 0.0, 1.0]);
    out_target.copy(&mut encoder);
    renderer.submit(queue, encoder);
    let out = out_target.read(device);
    let px = |x: usize, y: usize| {
        let o = (y * w as usize + x) * 4;
        [out[o], out[o + 1], out[o + 2]]
    };

    // Pre-growth layer 0 left half: red.
    let left = px(3, 8);
    assert!(left[0] > 230 && left[1] < 15 && left[2] < 15, "layer 0 left should be red, got {left:?}");
    // Nested child inside layer 0 right half: blue (verifies parent projection composite binding after growth!).
    let right = px(12, 8);
    assert!(right[2] > 230 && right[0] < 15 && right[1] < 15, "nested child should be blue, got {right:?}");
    // Post-growth layer 16 (col=4, row=1 -> x=64..80, y=16..32): green.
    let post = px(72, 24);
    assert!(post[1] > 230 && post[0] < 15 && post[2] < 15, "post-growth layer should be green, got {post:?}");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn dropped_encoder_resends_isolated_layer_slab_uploads() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let out_target = Offscreen::new(device, 32, 32);

    let insts = [
        Instance::begin_layer([4.0, 4.0, 24.0, 24.0], NO_CLIP, LayerSpec { opacity: 0.99, ..Default::default() }),
        solid([4.0, 4.0, 24.0, 24.0], [1.0, 0.0, 0.0, 1.0]),
        Instance::end_layer(),
    ];

    // Frame 1: flush projection + quad slab writes into an encoder, then drop it unsubmitted.
    renderer.prepare(device, queue, &mut atlas, &insts, (32, 32));
    let mut dropped_enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut dropped_enc, &out_target.view, [0.0, 0.0, 0.0, 1.0]);
    drop(dropped_enc);

    // Frame 2: identical instances must re-upload both projection and quad slabs via `mark_all_dirty`.
    renderer.prepare(device, queue, &mut atlas, &insts, (32, 32));
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &out_target.view, [0.0, 0.0, 0.0, 1.0]);
    out_target.copy(&mut encoder);
    renderer.submit(queue, encoder);
    let out = out_target.read(device);
    let o = (16 * 32 + 16) * 4;
    let rgb = [out[o], out[o + 1], out[o + 2]];
    assert!(
        rgb[0] > 230 && rgb[1] < 15 && rgb[2] < 15,
        "isolated layer must re-upload slabs after a dropped encoder, got {rgb:?}",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn parked_cached_target_survives_slab_growth_and_reuses_cleanly() {
    use crate::{Color, Cx, El, Env, Runtime, el};

    #[derive(Clone, Copy)]
    struct State {
        show_cached: bool,
        burst: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el().size(256.0, 64.0).fill(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 });
        if s.show_cached {
            root = root.child(
                el().absolute(0.0, 0.0)
                    .size(32.0, 32.0)
                    .motion(crate::Spring::NONE)
                    .opacity(0.99)
                    .key("cached-keep")
                    .cache()
                    .fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 })
                    .child(el().size(16.0, 16.0).fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 })),
            );
        }
        for i in 0..s.burst {
            let col = (i % 12) as f32;
            let row = (i / 12) as f32;
            root = root.child(
                el().absolute(col * 16.0, row * 16.0)
                    .size(12.0, 12.0)
                    .motion(crate::Spring::NONE)
                    .opacity(0.5)
                    .fill(Color { r: 0.8, g: 0.2, b: 0.2, a: 1.0 })
                    .child(el().size(6.0, 6.0).fill(Color { r: 0.9, g: 0.4, b: 0.4, a: 1.0 })),
            );
        }
        root
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let out = Offscreen::new(device, 256, 64);
    let mut rt = Runtime::new(State { show_cached: true, burst: 0 }, view, (256.0, 64.0), Env::new(true, 1.0));

    // Frame 1: render cached layer at slab capacity 16 (gen 1).
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(device, queue, &out, &mut rt);
    assert_eq!(renderer.layers.slabs.capacity(), INITIAL_CAPACITY);
    let gen_before = renderer.layers.slabs.generation();

    // Frame 2: hide cached layer (parks into `layers.retained`) and allocate 18 burst targets so
    // the slab grows to 32 while the cached target is parked; parked targets must rebind to the
    // new slab generation immediately so the old buffer is released.
    rt.state = State { show_cached: false, burst: 18 };
    rt.invalidate();
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(device, queue, &out, &mut rt);
    assert_eq!(renderer.layers.slabs.capacity(), INITIAL_CAPACITY * 2);
    let gen_after = renderer.layers.slabs.generation();
    assert!(gen_after > gen_before);
    assert_eq!(renderer.layers.retained.len(), 1);
    assert_eq!(
        renderer.layers.retained[0].slab_gen, gen_after,
        "parked retained target must rebind to the post-growth slab generation",
    );

    // Frame 3: bring cached layer back (reclaimed from `retained` as `Disposition::Cached`) and
    // verify its pixels composite cleanly from the grown quad slab.
    rt.state = State { show_cached: true, burst: 0 };
    rt.invalidate();
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(device, queue, &out, &mut rt);
    let px = out.read(device);
    let o = (16 * 256 + 16) * 4;
    let rgb = [px[o], px[o + 1], px[o + 2]];
    assert!(
        rgb[2] > 230 && rgb[0] < 15 && rgb[1] < 15,
        "reclaimed cached layer must composite blue after slab growth, got {rgb:?}",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn slab_growth_inside_commit_tiled_layers_renders_monolithic_and_tiled_accurately() {
    use crate::{Color, Cx, El, Env, Runtime, el};

    const W: u32 = 640;
    const H: u32 = 640;
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = el()
            .size(W as f32, H as f32)
            .fill(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 })
            // Oversized cached sheet triggers `Disposition::Tiled` (4 tiles allocated in
            // `commit_tiled_layers` AFTER `paint_layers` finishes the 15 monolithic layers).
            .child(
                el().absolute(0.0, 0.0)
                    .size(640.0, 6000.0)
                    .motion(crate::Spring::NONE)
                    .opacity(0.99)
                    .key("tiled-sheet")
                    .cache()
                    .fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 })
                    .child(el().absolute(520.0, 520.0).size(80.0, 80.0).fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 })),
            );
        // 15 monolithic isolated siblings occupy slots 0..15 (still within INITIAL_CAPACITY = 16);
        // the 4 tiles push total slots to 19, forcing slab growth 16 -> 32 inside `commit_tiled_layers`.
        for i in 0..15usize {
            let fill = if i == 0 {
                Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }
            } else {
                Color { r: 0.2, g: 0.2, b: 0.6, a: 1.0 }
            };
            root = root.child(
                el().absolute((i as f32) * 32.0, 0.0)
                    .size(24.0, 24.0)
                    .motion(crate::Spring::NONE)
                    .opacity(0.99)
                    .fill(fill)
                    .child(el().size(24.0, 24.0).fill(fill)),
            );
        }
        root
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let out = Offscreen::new(device, W, H);
    let mut rt = Runtime::new((), view, (W as f32, H as f32), Env::new(true, 1.0));

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(device, queue, &out, &mut rt);
    assert!(
        renderer.layers.planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })),
        "oversized cache must use Disposition::Tiled",
    );
    assert_eq!(
        renderer.layers.slabs.capacity(),
        INITIAL_CAPACITY * 2,
        "15 monolithic layers + 4 tiles must grow slab from 16 to 32 inside commit_tiled_layers",
    );

    let px = out.read(device);
    let at = |x: usize, y: usize| {
        let o = (y * W as usize + x) * 4;
        [px[o], px[o + 1], px[o + 2]]
    };
    // Monolithic layer 0 (written before commit_tiled_layers grew the slab): red at (12, 12).
    let mono = at(12, 12);
    assert!(mono[0] > 230 && mono[1] < 15 && mono[2] < 15, "pre-growth monolithic layer 0 must be red, got {mono:?}");
    // Tiled sheet (allocated inside commit_tiled_layers): green at (560, 560) in tile (1, 1).
    let tiled = at(560, 560);
    assert!(tiled[1] > 230 && tiled[0] < 15 && tiled[2] < 15, "post-growth tiled sheet must be green, got {tiled:?}");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn slab_shrinks_with_4x_hysteresis_and_compacts_freelist() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let device = &gpu.device;
    let staging = rune_staging::Staging::new(device, &gpu.queue);
    let stride = align_projection_stride(device.limits().min_uniform_buffer_offset_alignment);

    let mut slabs = LayerSlabs::default();
    let mut slots: Vec<_> = (0..(INITIAL_CAPACITY * 4)).map(|_| slabs.alloc_slot(device)).collect();
    assert_eq!(slabs.capacity(), INITIAL_CAPACITY * 4);
    assert_eq!(slabs.generation(), 3);
    for slot in &slots {
        slabs.write_projection(slot.index(), [slot.index() as f32, 0.0, 16.0, 16.0]);
        slabs.write_quad(slot.index(), &solid([slot.index() as f32, 0.0, 16.0, 16.0], [1.0; 4]));
    }
    slabs.flush(&staging);

    // Without a live device, shrink_scratch only drops CPU upload scratch.
    assert!(!slabs.shrink_scratch(None));
    assert_eq!(slabs.capacity(), INITIAL_CAPACITY * 4);

    // Keep 17 live slots (highest_live_slot + 1 == 17 > 64 / 4 = 16): hysteresis prevents shrink.
    slots.truncate(17);
    assert!(!slabs.shrink_scratch(Some(device)));
    assert_eq!(slabs.capacity(), INITIAL_CAPACITY * 4);
    assert_eq!(slabs.generation(), 3);

    // Drop one more slot (highest_live_slot + 1 == 16 <= 64 / 4): shrinks 64 -> 32 (2x headroom).
    slots.truncate(16);
    assert!(slabs.shrink_scratch(Some(device)));
    assert_eq!(slabs.capacity(), INITIAL_CAPACITY * 2);
    assert_eq!(slabs.generation(), 4);
    assert_eq!(slabs.live_slots(), 16);
    assert_eq!(
        slabs.buffer_bytes(),
        (u64::from(INITIAL_CAPACITY * 2) * stride, u64::from(INITIAL_CAPACITY * 2) * QUAD_STRIDE),
    );

    // Drop to 8 live slots (<= 32 / 4 = 8): shrinks 32 -> 16 (INITIAL_CAPACITY) with 2x headroom.
    slots.truncate(8);
    assert!(slabs.shrink_scratch(Some(device)));
    assert_eq!(slabs.capacity(), INITIAL_CAPACITY);
    assert_eq!(slabs.generation(), 5);
    assert_eq!(slabs.live_slots(), 8);
    assert_eq!(
        slabs.buffer_bytes(),
        (u64::from(INITIAL_CAPACITY) * stride, u64::from(INITIAL_CAPACITY) * QUAD_STRIDE),
    );

    // At INITIAL_CAPACITY, shrinking further is a no-op even with few live slots.
    slots.truncate(2);
    assert!(!slabs.shrink_scratch(Some(device)));
    assert_eq!(slabs.capacity(), INITIAL_CAPACITY);
    assert_eq!(slabs.live_slots(), 2);

    // Allocating reuses the lowest free slot cleanly, and clearing after dropping all slots passes.
    let reused = slabs.alloc_slot(device);
    assert_eq!(reused.index(), 2);
    slots.push(reused);
    slots.clear();
    slabs.clear();
    assert_eq!(slabs.capacity(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn renderer_give_back_shrinks_oversized_layer_slabs_and_rebinds_surviving_targets() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let images = crate::pixels::ImageAtlas::default();

    // 20 isolated layers grow LayerSlabs from 16 -> 32.
    let mut burst = Vec::with_capacity(20 * 3);
    for i in 0..20 {
        burst.extend(isolated_group([(i as f32) * 16.0, 0.0, 12.0, 12.0], [0.2, 0.4, 0.8, 1.0]));
    }
    renderer.prepare(device, queue, &mut atlas, &burst, (400, 64));
    assert_eq!(renderer.layers.slabs.capacity(), INITIAL_CAPACITY * 2);

    // Drop down to 2 live layers (slots 0..2); the remaining 18 become parked spares.
    let mut small = Vec::with_capacity(2 * 3);
    for i in 0..2 {
        small.extend(isolated_group([(i as f32) * 16.0, 0.0, 12.0, 12.0], [0.8, 0.2, 0.2, 1.0]));
    }
    renderer.prepare(device, queue, &mut atlas, &small, (400, 64));
    let gen_before = renderer.layers.slabs.generation();

    // Visible idle rest drops the 18 spares, leaving 2 live targets (<= 32 / 4 = 8), shrinking
    // LayerSlabs back to INITIAL_CAPACITY and rebinding every surviving target to the new slab.
    renderer.give_back(false, &mut atlas.resident_caches, &images);
    assert_eq!(renderer.layers.slabs.capacity(), INITIAL_CAPACITY);
    let gen_after = renderer.layers.slabs.generation();
    assert!(gen_after > gen_before, "shrinking slabs must bump slab generation");
    let surviving: Vec<_> = renderer.layers.targets.iter().flatten().collect();
    assert_eq!(surviving.len(), 2);
    for t in surviving {
        assert_eq!(t.slab_gen, gen_after, "surviving target must rebind to shrunk slab");
    }
    assert!(renderer.residency().check_invariants());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn renderer_trim_unused_shrinks_layer_slabs_and_draws_surviving_pixels_without_prepare() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let images = crate::pixels::ImageAtlas::default();
    let (w, h) = (192u32, 32u32);

    // Surviving pair: Layer 0 (outer red) with a nested isolated blue child on its right half.
    let small = vec![
        Instance::begin_layer([0.0, 0.0, 16.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.99, ..Default::default() }),
        solid([0.0, 0.0, 16.0, 16.0], [1.0, 0.0, 0.0, 1.0]),
        Instance::begin_layer([8.0, 0.0, 8.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.99, ..Default::default() }),
        solid([8.0, 0.0, 8.0, 16.0], [0.0, 0.0, 1.0, 1.0]),
        Instance::end_layer(),
        Instance::end_layer(),
    ];

    // Add 18 cached sibling layers (total 20 targets -> grows LayerSlabs from 16 -> 32).
    let mut burst = small.clone();
    for i in 1..=18u64 {
        let col = ((i as usize) % 12) as f32;
        let row = ((i as usize) / 12) as f32;
        let bounds = [col * 16.0, row * 16.0, 16.0, 16.0];
        let mut open = Instance::begin_layer(bounds, NO_CLIP, LayerSpec::default());
        open.params[3] = 1.0;
        open.radii = crate::render::pack_u64_f32(i);
        open.uv = crate::render::pack_u64_f32(1);
        burst.push(open);
        burst.push(solid(bounds, [0.3, 0.3, 0.3, 1.0]));
        burst.push(Instance::end_layer());
    }
    renderer.prepare(device, queue, &mut atlas, &burst, (w, h));
    assert_eq!(renderer.layers.slabs.capacity(), INITIAL_CAPACITY * 2);

    // Prepare 4 frames of `small` so the 18 cached siblings move to `retained` and expire (>= 4 frames).
    for _ in 0..4 {
        renderer.prepare(device, queue, &mut atlas, &small, (w, h));
    }
    let gen_before = renderer.layers.slabs.generation();

    // Active soft trim evicts expired retained caches, shrinks LayerSlabs 32 -> 16, stages
    // surviving projection/quad mirror bytes, and rebinds surviving targets.
    renderer.trim_unused(&mut atlas.resident_caches, &images);
    assert_eq!(renderer.layers.slabs.capacity(), INITIAL_CAPACITY);
    let gen_after = renderer.layers.slabs.generation();
    assert!(gen_after > gen_before);
    for t in renderer.layers.targets.iter().flatten() {
        assert_eq!(t.slab_gen, gen_after);
    }

    // Direct draw() without another prepare() must render exact surviving red + nested blue pixels.
    let out_target = Offscreen::new(device, w, h);
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &out_target.view, [0.0, 0.0, 0.0, 1.0]);
    out_target.copy(&mut encoder);
    renderer.submit(queue, encoder);
    let out = out_target.read(device);
    let px = |x: usize, y: usize| {
        let o = (y * w as usize + x) * 4;
        [out[o], out[o + 1], out[o + 2]]
    };
    let left = px(3, 8);
    assert!(left[0] > 230 && left[1] < 15 && left[2] < 15, "surviving layer 0 left must be red, got {left:?}");
    let right = px(12, 8);
    assert!(right[2] > 230 && right[0] < 15 && right[1] < 15, "surviving nested child must be blue, got {right:?}");
}
