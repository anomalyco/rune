#![forbid(unsafe_code)]

#[allow(unused_imports)]
use crate::RendererFxAccessExt as _;
use super::encode::{
    LayersDropShadowEncodeLayerFxExt as _, SlabAction, SlabRegion, packed_drop_shadow_strides,
    packed_uniform_layout, plan_combined_slab,
};
#[cfg(not(target_arch = "wasm32"))]
use super::gpu::LayersDropShadowGpuFxExt as _;
use bytemuck::Zeroable;

use super::gpu::{DropShadowBlurKey, PendingBlurJob, can_hit_cached_blur, can_park_sync};
use super::pipelines::{
    INITIAL_BLUR_CAPACITY, INITIAL_COMP_CAPACITY, checked_slab_offset, next_slab_gen,
};
use super::{
    BLUR_BUCKET, CacheKeyIndex, DropShadowBlurUniforms, DropShadowCompositeUniforms, DropShadowEntry,
    DropShadowScratch, LayerDropShadowDraw, MAX_BLUR_JOBS_POOL,
    MAX_DROP_SHADOW_BLUR_SLOTS, MAX_DROP_SHADOWS, MAX_SPARE_R8, MAX_SPARE_R8_BYTES,
    MAX_WORK_R8_RETAIN_BYTES, R8SparePool, SPARE_R8_IDLE_FRAMES, StagedAccumBatch, StagedActive,
    StagedBlurPass, WORK_R8_IDLE_FRAMES, build_composite_plan, canon_bits, checked_bucket_r8,
    checked_viewport, compute_content_bounds, push_blur_pass_uniforms, r8_dims_fit,
    should_retain_work_r8, take_pooled_blur_jobs,
};
#[cfg(feature = "media")]
use super::{clear_media_before, collect_sorted_surface_befores, has_surface_in_span};
use crate::layers::cutout::InlineCutout;
use crate::layers::encode::TargetEncodeSync;
use crate::layers::{Layer, Planned};
use crate::{Blend, BlendMode, Instance, NO_CLIP};

fn make_layer(begin: u32, end: u32, parent: Option<usize>) -> Layer {
    Layer {
        begin,
        end,
        parent,
        edges: [0.0; 4],
        vis: [0.0; 4],
        clip: NO_CLIP,
        limit: NO_CLIP,
        fade: [0; 4],
        opacity: 1.0,
        blend: Blend::SourceOver,
        blend_mode: BlendMode::Normal,
        isolated: true, filter: crate::LayerFilter::Linear, mips: false,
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
        cache: None,
        cached_hit: false,
        planned: Planned::Inline,
        turn: None,
        free: false,
        hw_bilinear: false,
        frame: [0.0; 4],
        hole: [0.0; 4],
        inline_cutout: InlineCutout::None, dither: Default::default(),
    }
}

fn rect_inst(rect: [f32; 4]) -> Instance {
    Instance { rect, fill: [1.0; 4], clip: NO_CLIP, ..Zeroable::zeroed() }
}

fn sample_draw(sigmas: &[f32]) -> LayerDropShadowDraw {
    let entries: Vec<DropShadowEntry> = sigmas
        .iter()
        .enumerate()
        .map(|(i, &sigma_px)| DropShadowEntry {
            offset_px: [i as f32, (i as f32) * 2.0],
            sigma_px,
            color: [0.0, 0.0, 0.0, 0.4],
        })
        .collect();
    LayerDropShadowDraw::new(0, [16.0, 16.0, 64.0, 48.0], &entries).expect("valid draw")
}

#[test]
fn uniform_slab_planner_rotates_in_flight_defers_empty_and_caps_buffer_size() {
    crate::install_fx_bootstrap();
    let (bs, cs) = (2304u32, 768u32);
    let max_buf = 256 * 1024 * 1024u64;
    let br = |current, needed| SlabRegion { current, needed, stride: bs, initial: INITIAL_BLUR_CAPACITY };
    let cr = |current, needed| SlabRegion { current, needed, stride: cs, initial: INITIAL_COMP_CAPACITY };

    // Packed stride and composite base offset alignment across 256 B and 512 B limits.
    for (align, want_b, want_c) in [(0u32, 2304u32, 768u32), (16, 2304, 768), (256, 2304, 768), (512, 2560, 1024)] {
        let (b_str, c_str) = packed_drop_shadow_strides(align);
        assert_eq!((b_str, c_str), (want_b, want_c));
        let eff = u64::from(align.max(256));
        let layout = packed_uniform_layout(INITIAL_BLUR_CAPACITY, INITIAL_COMP_CAPACITY, b_str, c_str);
        assert!(layout.is_some());
        if let Some((comp_base, total)) = layout {
            assert_eq!(comp_base, INITIAL_BLUR_CAPACITY as u64 * u64::from(b_str));
            assert_eq!(comp_base % eff, 0);
            assert_eq!(total, comp_base + INITIAL_COMP_CAPACITY as u64 * u64::from(c_str));
            assert!(total <= 64 * 1024);
        }
    }
    #[cfg(target_pointer_width = "64")]
    assert_eq!(packed_uniform_layout(usize::MAX, 1, 2304, 768), None);

    // Steady state reuses existing slab; growth rounds to next power of two.
    assert_eq!(plan_combined_slab(br(16, 4), cr(8, 2), max_buf, false, false, false), SlabAction::Reuse);
    assert_eq!(plan_combined_slab(br(16, 17), cr(8, 2), max_buf, false, false, false), SlabAction::Allocate(32, 8));

    // 4× hysteresis shrink, cache-hit zero-blur retention, and deferred `shrink_pending` latch.
    assert_eq!(plan_combined_slab(br(512, 129), cr(512, 129), max_buf, false, false, false), SlabAction::Reuse);
    assert_eq!(plan_combined_slab(br(512, 128), cr(512, 128), max_buf, false, false, false), SlabAction::Allocate(256, 256));
    assert_eq!(plan_combined_slab(br(512, 64), cr(512, 64), max_buf, false, false, false), SlabAction::Allocate(128, 128));
    assert_eq!(plan_combined_slab(br(512, 1), cr(512, 1), max_buf, false, false, false), SlabAction::Allocate(16, 8));
    assert_eq!(plan_combined_slab(br(512, 0), cr(512, 512), max_buf, false, false, false), SlabAction::Reuse);
    assert_eq!(plan_combined_slab(br(512, 0), cr(512, 1), max_buf, false, false, true), SlabAction::Allocate(16, 8));
    assert_eq!(plan_combined_slab(br(512, 200), cr(512, 1), max_buf, false, false, true), SlabAction::Allocate(256, 8));

    // In-flight rotation allocates a fresh slab even when current capacity already fits.
    assert_eq!(plan_combined_slab(br(16, 4), cr(8, 2), max_buf, true, false, false), SlabAction::Allocate(16, 8));
    assert_eq!(plan_combined_slab(br(16, 17), cr(8, 2), max_buf, true, false, false), SlabAction::Allocate(32, 8));

    // In-flight rotation on an empty frame defers allocation until the next non-empty write.
    assert_eq!(plan_combined_slab(br(16, 0), cr(8, 0), max_buf, true, false, false), SlabAction::DeferRotate);
    assert_eq!(plan_combined_slab(br(16, 0), cr(8, 0), max_buf, false, true, false), SlabAction::Reuse);
    assert_eq!(plan_combined_slab(br(16, 2), cr(8, 0), max_buf, false, true, false), SlabAction::Allocate(16, 8));

    // Combined capacity is capped to `max_buffer_size` / `u32::MAX` and fails closed when too small.
    let small_max = u64::from(bs) * 16 + u64::from(cs) * 8;
    let capped = plan_combined_slab(br(16, 64), cr(8, 8), small_max, false, false, false);
    assert!(matches!(capped, SlabAction::Allocate(b, c) if packed_uniform_layout(b, c, bs, cs).is_some_and(|(_, t)| t <= small_max) && b >= 1 && c >= 1));
    assert_eq!(plan_combined_slab(br(0, 1), cr(0, 1), 0, false, false, false), SlabAction::FailClosed);
    assert_eq!(plan_combined_slab(br(16, 1), cr(8, 1), u64::from(bs) + u64::from(cs) - 1, true, false, false), SlabAction::FailClosed);
    assert_eq!(plan_combined_slab(SlabRegion { stride: 0, ..br(0, 1) }, cr(8, 1), max_buf, false, false, false), SlabAction::FailClosed);
    let huge = plan_combined_slab(br(0, usize::MAX), cr(0, usize::MAX), u64::MAX, false, false, false);
    assert_eq!(huge, SlabAction::Allocate((u32::MAX as u64 / u64::from(bs)) as usize, (u32::MAX as u64 / u64::from(cs)) as usize));

    // Checked dynamic offsets are distinct, stride-aligned, and guard against OOB / overflow.
    let offsets: Vec<u32> = (0..6).map(|i| checked_slab_offset(i, 6, 768).unwrap()).collect();
    assert_eq!(offsets, vec![0, 768, 1536, 2304, 3072, 3840]);
    assert_eq!(checked_slab_offset(6, 6, 768), None);
    assert_eq!(checked_slab_offset(usize::MAX, usize::MAX, 768), None);
    assert_eq!(checked_slab_offset(1_000_000, usize::MAX, 8192), None);

    // Slab generations are strictly monotonic and never zero.
    let g1 = next_slab_gen();
    let g2 = next_slab_gen();
    let g3 = next_slab_gen();
    assert!(g1 != 0 && g2 > g1 && g3 > g2);
}

#[test]
fn blur_and_composite_uniform_slots_are_distinct_across_multiple_shadows() {
    crate::install_fx_bootstrap();
    let mut blur_u = Vec::new();
    let (d0, idx0) = push_blur_pass_uniforms(&mut blur_u, 2.0, 6.0, [76.0, 60.0], [76.0, 60.0], [1.0, 1.0], [0.0, 0.0, 64.0, 48.0], false, false);
    assert!(d0);
    assert_eq!(&idx0[..2], &[0, 1]);

    let (d1, idx1) = push_blur_pass_uniforms(&mut blur_u, 12.0, 36.0, [136.0, 120.0], [34.0, 30.0], [4.0, 4.0], [0.0, 0.0, 64.0, 48.0], false, false);
    assert!(!d1);
    assert_eq!(idx1, [2, 3, 4]);

    let (d2, idx2) = push_blur_pass_uniforms(&mut blur_u, 1.5, 5.0, [40.0, 40.0], [40.0, 40.0], [1.0, 1.0], [0.0, 0.0, 30.0, 30.0], true, false);
    assert!(d2);
    assert_eq!(&idx2[..2], &[5, 6]);
    assert_eq!(blur_u.len(), 7);

    let mut comp_u = Vec::new();
    let mut batches = Vec::new();
    let draw4 = sample_draw(&[1.0, 2.0, 4.0, 8.0]);
    let (_, distinct4, map4) = draw4.resolve_sigma_slots();
    assert_eq!(distinct4, MAX_DROP_SHADOW_BLUR_SLOTS);
    let (u_comp, _, acc4) = build_composite_plan(
        &draw4, [16.0, 16.0, 64.0, 48.0], [16.0, 16.0], 2048, distinct4, &map4,
        &[[0.0; 4]; MAX_DROP_SHADOWS], &[[0.0; 4]; MAX_DROP_SHADOWS], &[Some(0); MAX_DROP_SHADOWS],
        &mut comp_u, &mut batches,
    ).expect("4-sigma composite");
    assert!(acc4.is_none());
    assert_eq!(u_comp.origin_meta[3] as u32, 0);
    comp_u.push(u_comp);

    let draw6 = sample_draw(&[1.0, 2.0, 4.0, 6.0, 8.0, 12.0]);
    let (_, distinct6, map6) = draw6.resolve_sigma_slots();
    assert_eq!(distinct6, 6);
    let (u_final, _, acc6) = build_composite_plan(
        &draw6, [16.0, 16.0, 64.0, 48.0], [16.0, 16.0], 2048, distinct6, &map6,
        &[[0.0; 4]; MAX_DROP_SHADOWS], &[[0.0; 4]; MAX_DROP_SHADOWS], &[Some(0); MAX_DROP_SHADOWS],
        &mut comp_u, &mut batches,
    ).expect("6-sigma accum composite");
    let acc6 = acc6.expect("accum needed");
    assert_eq!(u_final.origin_meta[3] as u32, 2);
    let slice = &batches[acc6.batches];
    assert_eq!(slice.len(), 2);
    let final_idx = comp_u.len();
    comp_u.push(u_final);
    assert_eq!(slice[0].comp_uniform_idx, 1);
    assert_eq!(slice[1].comp_uniform_idx, 2);
    assert_eq!(final_idx, 3);
}

#[test]
fn spare_r8_pool_enforces_byte_and_count_caps_and_reclaims_idle() {
    crate::install_fx_bootstrap();
    let mut pool: R8SparePool<(u32, u8)> = R8SparePool::default();
    assert!(pool.is_empty());

    // Zero-dimension or single-entry spikes exceeding `MAX_SPARE_R8_BYTES` are rejected without evicting.
    assert!(pool.park([64, 64], 4096, 1, 8, 16_384, (1, 0)));
    assert!(!pool.park([0, 64], 4096, 1, 8, 16_384, (2, 0)));
    assert!(!pool.park([64, 0], 4096, 1, 8, 16_384, (3, 0)));
    assert!(!pool.park([4096, 4096], 16_385, 1, 8, 16_384, (4, 0)));
    assert!(!pool.park([64, 64], 4096, 1, 0, 16_384, (5, 0)));
    assert_eq!(pool.len(), 1);
    assert_eq!(pool.total_bytes(), 4096);

    // Byte cap evicts oldest (tie-break largest) and never exceeds budget across transient spikes.
    assert!(pool.park([128, 64], 8192, 1, 8, 16_384, (6, 0)));
    assert!(pool.park([64, 64], 4096, 2, 8, 16_384, (7, 0)));
    assert_eq!(pool.total_bytes(), 16_384);
    assert!(pool.park([64, 64], 4096, 3, 8, 16_384, (8, 0)));
    assert!(pool.total_bytes() <= 16_384);
    let ids: Vec<u32> = pool.iter().map(|e| e.value.0).collect();
    assert!(!ids.contains(&6), "oldest largest entry (id=6) should be evicted first");

    // Count cap is enforced even when total bytes are well under budget.
    let mut tiny: R8SparePool<u32> = R8SparePool::default();
    for i in 0..(MAX_SPARE_R8 as u32 + 10) {
        assert!(tiny.park([64, 64], 64, u64::from(i), MAX_SPARE_R8, MAX_SPARE_R8_BYTES, i));
        assert!(tiny.len() <= MAX_SPARE_R8);
        assert!(tiny.total_bytes() <= MAX_SPARE_R8_BYTES);
    }

    // Best-fit selects smallest qualifying texture and respects predicate filtering.
    let mut fit: R8SparePool<(u32, u8)> = R8SparePool::default();
    assert!(fit.park([128, 64], 8192, 10, 8, 65_536, (10, 1)));
    assert!(fit.park([64, 64], 4096, 10, 8, 65_536, (20, 1)));
    assert!(fit.park([256, 256], 65_536, 10, 8, 131_072, (30, 1)));
    assert!(fit.park([64, 64], 4096, 10, 8, 131_072, (40, 2)));
    assert_eq!(fit.take_fit_where([64, 64], |&(_, fmt)| fmt == 1), Some((20, 1)));
    assert_eq!(fit.take_fit_where([64, 64], |&(_, fmt)| fmt == 1), Some((10, 1)));
    assert_eq!(fit.take_fit_where([64, 64], |&(_, fmt)| fmt == 1), None, ">2x area rejected");
    assert_eq!(fit.take_fit([64, 64]), Some((40, 2)));
    assert_eq!(fit.total_bytes(), 65_536);

    // Idle expiry keeps entries below `SPARE_R8_IDLE_FRAMES` and drops once elapsed.
    assert_eq!(fit.expire_idle(10, SPARE_R8_IDLE_FRAMES), 0);
    assert_eq!(fit.expire_idle(9, SPARE_R8_IDLE_FRAMES), 0);
    assert_eq!(fit.expire_idle(10 + SPARE_R8_IDLE_FRAMES - 1, SPARE_R8_IDLE_FRAMES), 0);
    assert_eq!(fit.expire_idle(10 + SPARE_R8_IDLE_FRAMES, SPARE_R8_IDLE_FRAMES), 1);
    assert!(fit.is_empty());
    assert_eq!(fit.total_bytes(), 0);
}

#[test]
fn work_r8_retention_drops_idle_oversized_and_in_flight() {
    crate::install_fx_bootstrap();
    assert!(should_retain_work_r8(4096, 10, 10, false));
    assert!(should_retain_work_r8(MAX_WORK_R8_RETAIN_BYTES, 10, 10 + WORK_R8_IDLE_FRAMES - 1, false));
    assert!(!should_retain_work_r8(4096, 10, 10 + WORK_R8_IDLE_FRAMES, false));
    assert!(!should_retain_work_r8(MAX_WORK_R8_RETAIN_BYTES + 1, 10, 10, false));
    assert!(!should_retain_work_r8(4096, 10, 10, true));
}

#[test]
fn drop_shadow_scratch_retains_capacity_across_frames_and_shrinks() {
    crate::install_fx_bootstrap();
    let mut scratch = DropShadowScratch::default();
    assert_eq!(scratch.heap_bytes(), 0);

    for i in 0..8 {
        scratch.comp_uniforms.push(DropShadowCompositeUniforms::zeroed());
        scratch.blur_uniforms.push(DropShadowBlurUniforms::zeroed());
        scratch.blur_passes.push(StagedBlurPass {
            cache_idx: i, layer_index: 0, direct: true, used: [64.0, 64.0], uniform_indices: [0, 1, 0],
        });
        scratch.accum_batches.push(StagedAccumBatch {
            comp_uniform_idx: i, cache_indices: [None; MAX_DROP_SHADOW_BLUR_SLOTS],
        });
        scratch.staged.push(StagedActive {
            layer_index: i, comp_uniform_idx: i, distinct_count: 1,
            blur_cache_indices: [None; MAX_DROP_SHADOW_BLUR_SLOTS], blur_passes: 0..1, accum: None,
        });
    }
    let draw = sample_draw(&[4.0]);
    let plan = vec![make_layer(0, 4, None), make_layer(1, 3, Some(0))];
    let instances = vec![
        Instance::begin_layer([16.0, 16.0, 64.0, 48.0], NO_CLIP, Default::default()),
        Instance::begin_layer([20.0, 20.0, 32.0, 24.0], NO_CLIP, Default::default()),
        rect_inst([20.0, 20.0, 32.0, 24.0]),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    let _ = compute_content_bounds(&plan, &[], 0, &draw, &instances, &mut scratch.bounds_stack);

    let empty_jobs = take_pooled_blur_jobs(&mut scratch.blur_jobs_pool, 0);
    assert_eq!(empty_jobs.capacity(), 0);
    for _ in 0..(MAX_BLUR_JOBS_POOL + 8) {
        scratch.recycle_blur_jobs(Vec::<PendingBlurJob>::with_capacity(4));
    }
    assert_eq!(scratch.blur_jobs_pool.len(), MAX_BLUR_JOBS_POOL);
    let reused = take_pooled_blur_jobs(&mut scratch.blur_jobs_pool, 2);
    assert!(reused.capacity() >= 4);
    scratch.recycle_blur_jobs(reused);

    let caps = (
        scratch.comp_uniforms.capacity(),
        scratch.blur_uniforms.capacity(),
        scratch.staged.capacity(),
        scratch.blur_passes.capacity(),
        scratch.accum_batches.capacity(),
        scratch.bounds_stack.capacity(),
    );
    let ptrs = (
        scratch.comp_uniforms.as_ptr(),
        scratch.blur_uniforms.as_ptr(),
        scratch.staged.as_ptr(),
        scratch.blur_passes.as_ptr(),
        scratch.accum_batches.as_ptr(),
        scratch.bounds_stack.as_ptr(),
    );
    assert!(scratch.heap_bytes() > 0);

    for _ in 0..5 {
        scratch.begin_frame();
        assert!(scratch.comp_uniforms.is_empty() && scratch.blur_uniforms.is_empty());
        assert!(scratch.staged.is_empty() && scratch.blur_passes.is_empty() && scratch.accum_batches.is_empty());
        assert!(scratch.bounds_stack.is_empty());
        for i in 0..4 {
            scratch.comp_uniforms.push(DropShadowCompositeUniforms::zeroed());
            scratch.blur_uniforms.push(DropShadowBlurUniforms::zeroed());
            scratch.blur_passes.push(StagedBlurPass {
                cache_idx: i, layer_index: 0, direct: true, used: [32.0, 32.0], uniform_indices: [0, 1, 0],
            });
            scratch.accum_batches.push(StagedAccumBatch {
                comp_uniform_idx: i, cache_indices: [None; MAX_DROP_SHADOW_BLUR_SLOTS],
            });
            scratch.staged.push(StagedActive {
                layer_index: i, comp_uniform_idx: i, distinct_count: 1,
                blur_cache_indices: [None; MAX_DROP_SHADOW_BLUR_SLOTS], blur_passes: 0..1, accum: None,
            });
        }
        let _ = compute_content_bounds(&plan, &[], 0, &draw, &instances, &mut scratch.bounds_stack);
        assert_eq!((
            scratch.comp_uniforms.capacity(),
            scratch.blur_uniforms.capacity(),
            scratch.staged.capacity(),
            scratch.blur_passes.capacity(),
            scratch.accum_batches.capacity(),
            scratch.bounds_stack.capacity(),
        ), caps);
        assert_eq!((
            scratch.comp_uniforms.as_ptr(),
            scratch.blur_uniforms.as_ptr(),
            scratch.staged.as_ptr(),
            scratch.blur_passes.as_ptr(),
            scratch.accum_batches.as_ptr(),
            scratch.bounds_stack.as_ptr(),
        ), ptrs);
    }

    scratch.clear_and_shrink();
    assert_eq!(scratch.heap_bytes(), 0);
}

#[test]
fn dimension_and_viewport_guards_fail_closed() {
    crate::install_fx_bootstrap();
    assert_eq!(checked_bucket_r8([0.0, 16.0], 256), None);
    assert_eq!(checked_bucket_r8([16.0, 0.0], 256), None);
    assert_eq!(checked_bucket_r8([-1.0, 16.0], 256), None);
    assert_eq!(checked_bucket_r8([f32::NAN, 16.0], 256), None);
    assert_eq!(checked_bucket_r8([f32::INFINITY, 16.0], 256), None);
    assert_eq!(checked_bucket_r8([16.0, f32::NEG_INFINITY], 256), None);
    assert_eq!(checked_bucket_r8([16.0, 16.0], 0), None);
    assert_eq!(checked_bucket_r8([257.0, 16.0], 256), None);
    assert_eq!(checked_bucket_r8([1.0, (BLUR_BUCKET + 1) as f32], 256), Some([BLUR_BUCKET, BLUR_BUCKET * 2]));
    assert_eq!(checked_bucket_r8([90.0, 16.0], 100), Some([100, BLUR_BUCKET]));
    assert_eq!(checked_bucket_r8([8.0, 8.0], 32), Some([32, 32]));

    assert_eq!(checked_viewport([0.0, 10.0], [64, 64]), None);
    assert_eq!(checked_viewport([10.0, -2.0], [64, 64]), None);
    assert_eq!(checked_viewport([f32::NAN, 10.0], [64, 64]), None);
    assert_eq!(checked_viewport([f32::INFINITY, 10.0], [64, 64]), None);
    assert_eq!(checked_viewport([10.0, 10.0], [0, 64]), None);
    assert_eq!(checked_viewport([10.0, 10.0], [64, 0]), None);
    assert_eq!(checked_viewport([200.0, 30.0], [128, 64]), None);
    assert_eq!(checked_viewport([30.0, 65.0], [128, 64]), None);
    assert_eq!(checked_viewport([128.0, 64.0], [128, 64]), Some([128.0, 64.0]));
    assert_eq!(checked_viewport([100.0, 30.0], [128, 64]), Some([100.0, 30.0]));

    assert!(r8_dims_fit([64, 64], [64, 64]));
    assert!(r8_dims_fit([128, 64], [64, 64]));
    assert!(!r8_dims_fit([128, 128], [64, 64]));
    assert!(!r8_dims_fit([32, 64], [64, 64]));
    assert!(!r8_dims_fit([64, 64], [0, 64]));
    assert!(r8_dims_fit([u32::MAX, u32::MAX], [u32::MAX, u32::MAX]));

    // `build_composite_plan` fails closed for >4 sigmas on zero `max_dim` or non-finite rect without partial pushes.
    let draw6 = sample_draw(&[1.0, 2.0, 4.0, 6.0, 8.0, 12.0]);
    let (_, distinct6, map6) = draw6.resolve_sigma_slots();
    let mut comp_u = Vec::new();
    let mut batches = Vec::new();
    for (rect, origin, cap) in [
        ([0.0, 0.0, 64.0, 64.0], [0.0, 0.0], 0),
        ([f32::NAN, 0.0, 64.0, 64.0], [0.0, 0.0], 256),
        ([0.0, 0.0, f32::INFINITY, 64.0], [0.0, 0.0], 256),
        ([f32::MAX, 0.0, f32::MAX, 64.0], [0.0, 0.0], 256),
        ([0.0, 0.0, 64.0, 64.0], [f32::INFINITY, 0.0], 256),
        ([0.0, 0.0, 300.0, 64.0], [0.0, 0.0], 256),
    ] {
        assert!(build_composite_plan(
            &draw6, rect, origin, cap, distinct6, &map6,
            &[[0.0; 4]; MAX_DROP_SHADOWS], &[[0.0; 4]; MAX_DROP_SHADOWS], &[None; MAX_DROP_SHADOWS],
            &mut comp_u, &mut batches,
        ).is_none());
    }
    assert!(comp_u.is_empty() && batches.is_empty());

    // `compute_content_bounds` ignores non-finite rects, params, and uv before `layer_bounds_non_scope`.
    let draw = sample_draw(&[4.0]);
    let mut nan_grow = rect_inst([20.0, 20.0, 10.0, 10.0]);
    nan_grow.params[2] = f32::NAN;
    let mut inf_rot = rect_inst([20.0, 20.0, 10.0, 10.0]);
    inf_rot.params[0] = f32::INFINITY;
    let mut nan_uv = rect_inst([20.0, 20.0, 10.0, 10.0]);
    nan_uv.uv = [f32::NAN, 0.0, -1.0, 1.0];
    let mut bad_child_layer = make_layer(5, 7, Some(0));
    bad_child_layer.blur = f32::NAN;
    let plan = vec![make_layer(0, 8, None), bad_child_layer];
    let instances = vec![
        Instance::begin_layer([16.0, 16.0, 64.0, 48.0], NO_CLIP, Default::default()),
        rect_inst([f32::NAN, f32::NAN, 100.0, 100.0]),
        rect_inst([f32::INFINITY, 0.0, 10.0, 10.0]),
        nan_grow,
        inf_rot,
        Instance::begin_layer([f32::NAN, 0.0, 10.0, 10.0], NO_CLIP, Default::default()),
        nan_uv,
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    let mut stack = Vec::new();
    let bounds = compute_content_bounds(&plan, &[], 0, &draw, &instances, &mut stack);
    assert_eq!(bounds, [16.0, 16.0, 80.0, 64.0]);
}

#[test]
fn target_encode_sync_guards_cache_hit_and_parking() {
    crate::install_fx_bootstrap();
    let sync = TargetEncodeSync::default();
    assert!(!can_hit_cached_blur(&sync, 0, 0, 0, 0, false));
    assert!(!can_hit_cached_blur(&sync, 0, 0, 0, 0, true));
    assert!(can_park_sync(&sync, false, true));
    assert!(!can_park_sync(&sync, false, false));
    assert!(!can_park_sync(&sync, true, true));

    sync.on_record(1);
    assert!(!can_hit_cached_blur(&sync, 0, 0, 0, 0, false));
    assert!(!can_park_sync(&sync, false, true));

    let read_sync = TargetEncodeSync::default();
    read_sync.on_read();
    assert!(!can_park_sync(&read_sync, false, true));
}

#[test]
fn drop_shadow_clock_advances_on_kept_frames_without_layer_stamp_progress() {
    crate::install_fx_bootstrap();
    let mut ds = super::DropShadowState::default();
    assert_eq!(ds.advance_clock(1, false), 1);
    assert_eq!(ds.advance_clock(1, false), 1);
    assert_eq!(ds.advance_clock(2, false), 2);
    // Kept-layer ticks advance even when `layers.frame_stamp` stays frozen at 2.
    assert_eq!(ds.advance_clock(2, true), 3);
    assert_eq!(ds.advance_clock(2, true), 4);
    // Next real prepare frame (layer_stamp 2 -> 3) still advances by 1 past clock=4.
    assert_eq!(ds.advance_clock(3, false), 5);
    assert_eq!(ds.advance_clock(3, false), 5);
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
#[test]
fn unsubmitted_drop_shadow_encoder_rotates_uniforms_and_work_r8_and_reclaims_idle() {
    crate::install_fx_bootstrap();
    use std::sync::atomic::Ordering;
    use super::LAYER_DROP_SHADOW_PARAM;

    let Some((device, queue)) = test_device_and_queue() else { return };
    let mut renderer = crate::Renderer::new(&device, crate::OFFSCREEN_FORMAT);
    let mut atlas = rune_text::Atlas::new();
    let vp = (128u32, 128u32);
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("drop shadow rotation target"),
        size: rune_gpu::Extent3d { width: vp.0, height: vp.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: crate::OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let draw = sample_draw(&[8.0]);
    let mut marker = Instance::begin_layer(draw.box_rect, NO_CLIP, Default::default());
    marker.params[3] = LAYER_DROP_SHADOW_PARAM;
    marker.uv = crate::pack_u64_f32(draw.state_hash);
    let instances = [marker, rect_inst(draw.box_rect), Instance::end_layer()];
    renderer.set_layer_drop_shadows(&[draw]);

    let snap = |r: &crate::Renderer| {
        let ds = &r.layers_fx().drop_shadow;
        let p = ds.pipelines.as_ref().expect("drop shadow pipelines");
        let w = ds.work_r8.as_ref().expect("drop shadow work_r8");
        (p.slab_gen, p.uniforms.clone_handle(), w.texture.clone_handle())
    };

    // Frame 1 -> 2 with no held encoder keeps GPU handles identical and retains scratch capacity.
    renderer.prepare(&device, &queue, &mut atlas, &instances, vp);
    let (sg1, ub1, wt1) = snap(&renderer);
    let scratch_bytes = renderer.layers_fx().drop_shadow.scratch.heap_bytes();
    assert!(scratch_bytes > 0);
    renderer.prepare(&device, &queue, &mut atlas, &instances, vp);
    let (sg2, ub2, wt2) = snap(&renderer);
    assert!(sg2 == sg1 && ub2 == ub1 && wt2 == wt1);
    assert!(renderer.layers_fx().drop_shadow.scratch.heap_bytes() >= scratch_bytes);

    // Held unsubmitted encoders force fresh uniform slabs and `work_r8` without parking old scratch.
    let mut enc1 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc1, &view, [0.0, 0.0, 0.0, 1.0]);
    renderer.prepare(&device, &queue, &mut atlas, &instances, vp);
    let (sg3, ub3, wt3) = snap(&renderer);
    assert!(sg3 != sg1 && ub3 != ub1 && wt3 != wt1);
    assert!(renderer.layers_fx().drop_shadow.spare_r8.is_empty());

    let mut enc2 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc2, &view, [0.0, 0.0, 0.0, 1.0]);
    renderer.prepare(&device, &queue, &mut atlas, &instances, vp);
    let (sg4, ub4, wt4) = snap(&renderer);
    assert!(sg4 != sg3 && ub4 != ub3 && wt4 != wt3);
    assert!(renderer.layers_fx().drop_shadow.spare_r8.is_empty());
    drop((enc1, enc2));

    // Submit one normal non-backdrop `Renderer::draw` -> `submit` frame: must confirm the blur
    // entry AND reuse the exact same packed uniform buffer on the next frame (no spurious rotation).
    renderer.prepare(&device, &queue, &mut atlas, &instances, vp);
    let (sg_s, ub_s) = {
        let p = renderer.layers_fx().drop_shadow.pipelines.as_ref().unwrap();
        (p.slab_gen, p.uniforms.clone_handle())
    };
    let mut enc_sub = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_sub, &view, [0.0, 0.0, 0.0, 1.0]);
    assert!(!renderer.layers_fx().drop_shadow.borrowed_read_pending.load(Ordering::Acquire));
    let _ = renderer.submit(&queue, enc_sub);
    rune_gpu::health::poll(&device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
    renderer.prepare(&device, &queue, &mut atlas, &instances, vp);
    let ci = renderer.layers_fx().drop_shadow.cache.iter().position(|e| e.encode_sync.is_confirmed()).expect("confirmed blur");
    assert!(!renderer.layers_fx().drop_shadow.cache[ci].borrowed_read.load(Ordering::Acquire));
    {
        let p = renderer.layers_fx().drop_shadow.pipelines.as_ref().unwrap();
        assert_eq!(p.slab_gen, sg_s);
        assert!(p.uniforms.clone_handle() == ub_s);
        assert!(!p.rotate_pending);
    }
    drop(ub_s);
    assert!(renderer.layers_fx().drop_shadow.active[0].blur_jobs.is_empty(), "expected cache hit");
    assert_eq!(renderer.uploads.outstanding_encoders.load(Ordering::Acquire), 0);
    assert!(!renderer.uploads.unsubmitted_flush.load(Ordering::Acquire));
    // The settled `prepare` after `drop((enc1, enc2))` parked the 3 idle dead-unconfirmed blur
    // entries from frames 2..=4 and popped 1 for the submitted frame, leaving 2 warm spares
    // within `SPARE_R8_IDLE_FRAMES`. The in-flight reader pass below must drop `work_r8` without
    // parking it or popping those pre-existing idle spares.
    let (sg_hit, ub_hit, spares_before, spare_bytes_before) = {
        let ds = &renderer.layers_fx().drop_shadow;
        let p = ds.pipelines.as_ref().unwrap();
        assert!(ds.work_r8.is_some());
        (p.slab_gen, p.uniforms.clone_handle(), ds.spare_r8.len(), ds.spare_r8.total_bytes())
    };
    assert_eq!(spares_before, 2);
    let mut enc3 = device.create_command_encoder(&Default::default());
    let mut recorded = rune_alloc::SmallBuf::new();
    let target0 = renderer.layers_fx().targets[0].as_ref().expect("layer target");
    renderer.encode_drop_shadow_blurs(&mut enc3, 0, target0, &mut recorded);
    assert!(renderer.layers_fx().drop_shadow.cache[ci].encode_sync.has_unsubmitted_readers());
    let staging_hit = renderer.uploads.staging(&device, &queue);
    renderer.prepare_drop_shadows(&device, &staging_hit, &instances);
    {
        let ds = &renderer.layers_fx().drop_shadow;
        let p = ds.pipelines.as_ref().unwrap();
        assert!(p.slab_gen != sg_hit && p.uniforms.clone_handle() != ub_hit);
        assert!(!p.rotate_pending);
        assert!(ds.work_r8.is_none());
        assert_eq!(ds.spare_r8.len(), spares_before);
        assert_eq!(ds.spare_r8.total_bytes(), spare_bytes_before);
    }
    drop((enc3, ub_hit));
    assert!(!renderer.layers_fx().drop_shadow.cache[ci].encode_sync.has_unsubmitted_readers());

    // Separate borrowed-pass encoder (`draw_range`) also rotates uniforms and blocks parking.
    let (sg_b, ub_b) = {
        let p = renderer.layers_fx().drop_shadow.pipelines.as_ref().unwrap();
        (p.slab_gen, p.uniforms.clone_handle())
    };
    let mut enc4 = device.create_command_encoder(&Default::default());
    {
        let mut rpass = enc4.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("borrowed drop shadow read"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &view, depth_slice: None, resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        renderer.draw_range(&mut rpass, crate::OFFSCREEN_FORMAT, 0..instances.len() as u32);
    }
    assert!(renderer.layers_fx().drop_shadow.borrowed_read_pending.load(Ordering::Acquire));
    assert!(renderer.layers_fx().drop_shadow.cache[ci].borrowed_read.load(Ordering::Acquire));
    let staging_b = renderer.uploads.staging(&device, &queue);
    renderer.prepare_drop_shadows(&device, &staging_b, &instances);
    {
        let ds = &renderer.layers_fx().drop_shadow;
        let p = ds.pipelines.as_ref().unwrap();
        assert!(p.slab_gen != sg_b && p.uniforms.clone_handle() != ub_b);
        assert!(!ds.borrowed_read_pending.load(Ordering::Acquire));
    }
    drop((enc4, ub_b, sg4));

    // Tracked encoder A held + external borrowed encoder B drawn -> A submits -> next prepare
    // still rotates away from B's uniforms (does not rely on global `outstanding_encoders`).
    let mut enc_a = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_a, &view, [0.0, 0.0, 0.0, 1.0]);
    assert!(renderer.uploads.outstanding_encoders.load(Ordering::Acquire) > 0);
    assert!(!renderer.layers_fx().drop_shadow.borrowed_read_pending.load(Ordering::Acquire));
    let (sg_ab, ub_ab) = {
        let p = renderer.layers_fx().drop_shadow.pipelines.as_ref().unwrap();
        (p.slab_gen, p.uniforms.clone_handle())
    };
    let mut enc_b = device.create_command_encoder(&Default::default());
    {
        let mut rpass = enc_b.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("external borrowed pass while A tracked"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &view, depth_slice: None, resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        renderer.draw_range(&mut rpass, crate::OFFSCREEN_FORMAT, 0..instances.len() as u32);
    }
    assert!(renderer.layers_fx().drop_shadow.borrowed_read_pending.load(Ordering::Acquire));
    let _ = renderer.submit(&queue, enc_a);
    rune_gpu::health::poll(&device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
    assert_eq!(renderer.uploads.outstanding_encoders.load(Ordering::Acquire), 0);
    renderer.prepare(&device, &queue, &mut atlas, &instances, vp);
    {
        let p = renderer.layers_fx().drop_shadow.pipelines.as_ref().unwrap();
        assert!(p.slab_gen != sg_ab && p.uniforms.clone_handle() != ub_ab);
        assert!(!renderer.layers_fx().drop_shadow.borrowed_read_pending.load(Ordering::Acquire));
    }
    drop((enc_b, ub_ab));

    // Deferred rotation on empty frames rotates on the next non-empty write, and residency reports 1 buffer.
    assert!(renderer.layers_fx().drop_shadow.pipelines.is_some());
    if let Some(p) = renderer.layers_fx_mut().drop_shadow.pipelines.as_mut() {
        let prev_buf = p.uniforms.clone_handle();
        let (_, _, replaced_empty) = p.ensure_uniform_capacity_or_recreate(&device, 0, 0, true);
        assert!(!replaced_empty && p.rotate_pending);
        let (_, _, replaced_next) = p.ensure_uniform_capacity_or_recreate(&device, 2, 0, false);
        assert!(replaced_next && !p.rotate_pending && p.uniforms.clone_handle() != prev_buf);
        assert_eq!(Some(p.uniforms.size()), packed_uniform_layout(p.blur_capacity, p.comp_capacity, p.blur_stride, p.comp_stride).map(|(_, t)| t));
    }
    let mut usage = crate::residency::GpuResourceUsage::default();
    renderer.layers_fx().drop_shadow.collect_gpu_resources(&mut usage);
    assert_eq!(usage.count(crate::residency::GpuResourceKind::UniformBuffers), 1);

    // External pipeline drop + rebuild advances generation past prior values (never aliases `1`)
    // and rebuilds cached single-blur composite bind groups against the new slab generation.
    let prev_gen = renderer.layers_fx().drop_shadow.pipelines.as_ref().map_or(0, |p| p.slab_gen);
    renderer.layers_fx_mut().drop_shadow.pipelines = None;
    renderer.prepare(&device, &queue, &mut atlas, &instances, vp);
    let sg_re = renderer.layers_fx().drop_shadow.pipelines.as_ref().map_or(0, |p| p.slab_gen);
    assert!(sg_re > prev_gen);
    assert_eq!(renderer.layers_fx().drop_shadow.cache[ci].single_composite_bind.as_ref().map(|(g, _)| *g), Some(sg_re));

    // Zero and oversized dimensions fail closed in preflight before allocating or popping `spare_r8`.
    let orig_dim = renderer.max_texture_dim;
    for cap in [0u32, 16u32] {
        renderer.layers_fx_mut().drop_shadow.release_targets();
        renderer.max_texture_dim = cap;
        let staging_cap = renderer.uploads.staging(&device, &queue);
        renderer.prepare_drop_shadows(&device, &staging_cap, &instances);
        assert!(renderer.layers_fx().drop_shadow.active.is_empty() && !renderer.layers_fx().drop_shadow.has_targets());
    }
    // Valid shadow (sigma 24 -> 26x24 <= 32) followed by oversized shadow (sigma 1 -> 70x54 > 32),
    // plus 5 valid blurs whose >4-sigma accum extent (> 200) exceeds cap=128: zero allocations or pops.
    for (mixed, cap) in [
        (sample_draw(&[24.0, 1.0]), 32u32),
        (sample_draw(&[24.0, 21.0, 18.0, 15.0, 12.0]), 128u32),
    ] {
        renderer.layers_fx_mut().drop_shadow.release_targets();
        let frame_stamp = renderer.layers_fx().frame_stamp;
        let cur_stamp = renderer.layers_fx_mut().drop_shadow.advance_clock(frame_stamp, false);
        let spare = super::pipelines::make_r8_texture(&device, "preflight spare", [32, 32]);
        assert!(renderer.layers_fx_mut().drop_shadow.spare_r8.park([32, 32], 1024, cur_stamp, MAX_SPARE_R8, MAX_SPARE_R8_BYTES, spare));
        let misses_before = renderer.layers_fx().drop_shadow.cache_misses;
        renderer.set_layer_drop_shadows(&[mixed]);
        renderer.max_texture_dim = cap;
        let staging_cap = renderer.uploads.staging(&device, &queue);
        renderer.prepare_drop_shadows(&device, &staging_cap, &instances);
        let ds = &renderer.layers_fx().drop_shadow;
        assert_eq!(ds.cache_misses, misses_before);
        assert_eq!(ds.spare_r8.len(), 1);
        assert!(ds.cache.is_empty() && ds.key_index.len() == 0 && ds.work_r8.is_none() && ds.active.is_empty());
    }
    renderer.layers_fx_mut().drop_shadow.release_targets();
    renderer.set_layer_drop_shadows(&[sample_draw(&[8.0])]);
    renderer.max_texture_dim = orig_dim;

    // Idle reclaim triggers via `Renderer::prepare_ui` even when an unchanged non-shadow layer
    // plan bypasses `prepare_drop_shadows` and leaves `layers.frame_stamp` frozen. Non-UI
    // `Renderer::prepare` (without `next_instances`) diffs against `Baseline::Hashes`, whose
    // conservative `DiffOutcome::full` always sets `layers_touched = true` and re-plans.
    renderer.prepare(&device, &queue, &mut atlas, &instances, vp);
    assert!(renderer.layers_fx().drop_shadow.work_r8.is_some());
    renderer.set_layer_drop_shadows(&[]);
    let plain_instances = [
        Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, Default::default()),
        rect_inst([4.0, 4.0, 32.0, 32.0]),
        Instance::end_layer(),
    ];
    renderer.prepare_ui(&device, &queue, &mut atlas, &plain_instances, vp);
    assert!(!renderer.layers_fx().plan.is_empty());
    assert!(renderer.layers_fx().drop_shadow.work_r8.is_some());
    renderer.layers_fx_mut().spare.clear();
    let prepares_after_b = renderer.layers_fx().prepares;
    let stamp_after_b = renderer.layers_fx().frame_stamp;
    for _ in 0..(WORK_R8_IDLE_FRAMES - 2) {
        renderer.prepare_ui(&device, &queue, &mut atlas, &plain_instances, vp);
    }
    assert!(renderer.layers_fx().drop_shadow.work_r8.is_some());
    renderer.prepare_ui(&device, &queue, &mut atlas, &plain_instances, vp);
    assert!(renderer.layers_fx().drop_shadow.work_r8.is_none());
    assert!(!renderer.layers_fx().drop_shadow.has_targets());
    assert_eq!(renderer.layers_fx().drop_shadow.scratch.heap_bytes(), 0);
    assert_eq!(renderer.layers_fx().prepares, prepares_after_b);
    assert_eq!(renderer.layers_fx().frame_stamp, stamp_after_b);

    // `release_targets` shrinks scratch to 0 bytes and latches `shrink_pending` when oversized;
    // `shrink_uniforms_to_initial` defers while `rotate_pending` is set and completes once cleared.
    assert!(renderer.layers_fx().drop_shadow.pipelines.is_some());
    if let Some(p) = renderer.layers_fx_mut().drop_shadow.pipelines.as_mut() {
        let (bc, cc, grew) = p.ensure_uniform_capacity_or_recreate(&device, 512, 512, false);
        assert!(grew && bc == 512 && cc == 512 && !p.shrink_pending);
        p.mark_rotate_pending();
    }
    renderer.layers_fx_mut().drop_shadow.release_targets();
    assert_eq!(renderer.layers_fx().drop_shadow.scratch.heap_bytes(), 0);
    renderer.layers_fx_mut().drop_shadow.shrink_uniforms_to_initial(&device);
    if let Some(p) = renderer.layers_fx_mut().drop_shadow.pipelines.as_mut() {
        assert!(p.shrink_pending && p.rotate_pending && p.blur_capacity == 512 && p.comp_capacity == 512);
        let (bc, cc, shrunk) = p.ensure_uniform_capacity_or_recreate(&device, 0, 1, false);
        assert!(shrunk && bc == INITIAL_BLUR_CAPACITY && cc == INITIAL_COMP_CAPACITY);
        assert!(!p.shrink_pending && !p.rotate_pending);
    }
    drop((ub1, wt1, ub2, wt2, ub3, wt3, ub4, wt4));
}

#[test]
fn blur_cache_key_index_matches_linear_scan_across_mutations() {
    crate::install_fx_bootstrap();
    use std::hash::BuildHasher as _;
    type Entry = (Option<DropShadowBlurKey>, bool);
    fn entry_key(e: &Entry) -> Option<DropShadowBlurKey> { e.0 }
    fn entry_ready(e: &Entry) -> bool { e.1 }

    let (k0, k_neg0) = (DropShadowBlurKey::test_key(7, canon_bits(0.0)), DropShadowBlurKey::test_key(7, canon_bits(-0.0)));
    assert_eq!(k0, k_neg0);
    assert_eq!(rune_core::FxBuildHasher.hash_one(k0), rune_core::FxBuildHasher.hash_one(k_neg0));

    let pool: [DropShadowBlurKey; 8] = std::array::from_fn(|i| DropShadowBlurKey::test_key(i as u64, (i as u32 + 1) * 100));
    let (mut items, mut idx, mut seed): (Vec<Entry>, CacheKeyIndex<DropShadowBlurKey>, u64) =
        (Vec::new(), CacheKeyIndex::default(), 0x9e37_79b9_7f4a_7c15);
    let mut next_u64 = || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed };
    for _ in 0..400 {
        match next_u64() % 10 {
            0..=4 => {
                let key = pool.get((next_u64() % 10) as usize).copied();
                let slot = items.len();
                items.push((key, (next_u64() & 1) == 0));
                idx.on_push(key, slot);
            }
            5 if !items.is_empty() => { let i = (next_u64() as usize) % items.len(); items[i].1 = !items[i].1; }
            6..=7 if !items.is_empty() => {
                let i = (next_u64() as usize) % items.len();
                let removed = items.swap_remove(i).0;
                idx.on_swap_remove(&items, i, removed, entry_key);
            }
            8 => { let new_len = (next_u64() as usize) % (items.len() + 3); idx.truncate(&mut items, new_len, entry_key); }
            _ if (next_u64() & 3) == 0 => { items.clear(); idx.clear_and_shrink(); assert_eq!(idx.capacity(), 0); }
            _ => idx.trim(items.len()),
        }
        let mut distinct = 0usize;
        for &k in &pool {
            assert_eq!(idx.lookup(&items, k, entry_key, entry_ready), items.iter().position(|e| e.0 == Some(k) && e.1));
            let count = items.iter().filter(|e| e.0 == Some(k)).count();
            if count == 0 {
                assert_eq!(idx.get(&k), None);
            } else {
                distinct += 1;
                let (slot, got) = idx.get(&k).expect("indexed key");
                assert!(got == count && items[slot].0 == Some(k));
            }
        }
        assert_eq!(idx.len(), distinct);
    }

    let (mut big, mut big_idx): (Vec<Entry>, CacheKeyIndex<DropShadowBlurKey>) = (Vec::new(), CacheKeyIndex::default());
    for i in 0..128u64 {
        let k = DropShadowBlurKey::test_key(i, 1);
        big_idx.on_push(Some(k), big.len());
        big.push((Some(k), true));
    }
    let peak = big_idx.capacity();
    assert!(peak >= 128);
    big_idx.truncate(&mut big, 4, entry_key);
    big_idx.trim(big.len());
    assert!(big_idx.capacity() < peak && big_idx.len() == 4);
    for i in 0..128u64 {
        assert_eq!(big_idx.lookup(&big, DropShadowBlurKey::test_key(i, 1), entry_key, entry_ready), (i < 4).then_some(i as usize));
    }
    big.clear();
    big_idx.trim(0);
    assert_eq!((big_idx.len(), big_idx.capacity()), (0, 0));
}

#[cfg(feature = "media")]
#[test]
fn media_before_collect_sort_reuse_and_span_bounds() {
    crate::install_fx_bootstrap();
    let mut buf = Vec::new();
    collect_sorted_surface_befores(0, |_| unreachable!(), &mut buf);
    assert!(buf.is_empty() && buf.capacity() == 0);
    for sample in [&[1u32, 3, 5, 5, 9][..], &[9, 5, 1, 5, 3], &[4, 4, 4], &[2, 8]] {
        collect_sorted_surface_befores(sample.len(), |i| sample[i], &mut buf);
        let mut expected = sample.to_vec();
        expected.sort_unstable();
        assert_eq!(buf, expected);
        for begin in 0..=10u32 {
            for end in 0..=10u32 {
                assert_eq!(has_surface_in_span(&buf, begin, end), sample.iter().any(|&b| b > begin && b <= end));
            }
        }
    }
    assert!(!has_surface_in_span(&[], 0, u32::MAX));
    assert!(has_surface_in_span(&[u32::MAX], u32::MAX - 1, u32::MAX));
    assert!(!has_surface_in_span(&[u32::MAX], u32::MAX, u32::MAX));

    collect_sorted_surface_befores(16, |i| i as u32, &mut buf);
    let (cap, ptr) = (buf.capacity(), buf.as_ptr());
    assert!(cap <= 64);
    for _ in 0..4 {
        collect_sorted_surface_befores(8, |i| (7 - i) as u32, &mut buf);
        assert_eq!((buf.capacity(), buf.as_ptr()), (cap, ptr));
    }
    clear_media_before(&mut buf);
    assert!(buf.is_empty() && buf.capacity() == cap);
    buf.reserve(128);
    clear_media_before(&mut buf);
    assert!(buf.is_empty() && buf.capacity() == 0);

    let mut scratch = DropShadowScratch::default();
    collect_sorted_surface_befores(4, |i| i as u32, &mut scratch.media_before);
    assert!(scratch.heap_bytes() >= 16);
    scratch.begin_frame();
    assert!(scratch.media_before.is_empty() && scratch.heap_bytes() >= 16);
    scratch.clear_and_shrink();
    assert_eq!(scratch.heap_bytes(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn inline_cutout_upload_defers_shrink_while_in_flight() {
    crate::install_fx_bootstrap();
    use crate::layers::cutout::{InlineCutoutDraw, InlineCutoutPipelines};
    use crate::layers::descriptor::{DescriptorCommit, DescriptorCtx};
    let Some((device, queue)) = test_device_and_queue() else { return };
    let mut renderer = crate::Renderer::new(&device, crate::OFFSCREEN_FORMAT);
    let staging = renderer.uploads.staging(&device, &queue);
    let mut pipes = InlineCutoutPipelines::new(&device, &renderer.bind_layout);
    let ctx = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };
    let lost = DescriptorCtx { device_lost: true, ..ctx };
    let mut commit = DescriptorCommit::default();
    let draw = InlineCutoutDraw {
        layer_instance: 0, leaf_instance: 1, leaf_is_image: false, image_page: 0,
        layer_clip: NO_CLIP, layer_fade: [0; 4], hole_count: 1, holes: [[0.0; 4]; 4],
    };
    let big = vec![draw; 200];
    pipes.upload(&device, &staging, &big[..128], ctx, &mut commit);
    assert_eq!((pipes.capacity(), pipes.shrink_pending()), (128, false));
    let h128 = pipes.uniform_handle();
    pipes.upload_with_shrink(&device, &staging, &[draw], ctx, &mut commit, false);
    assert!(pipes.capacity() == 128 && pipes.shrink_pending() && pipes.uniform_handle() == h128);
    pipes.upload_with_shrink(&device, &staging, &[draw], lost, &mut commit, true);
    assert!(pipes.capacity() == 128 && pipes.shrink_pending() && pipes.uniform_handle() == h128);
    pipes.upload_with_shrink(&device, &staging, &[draw], ctx, &mut commit, true);
    assert!(pipes.capacity() == 32 && !pipes.shrink_pending() && pipes.uniform_handle() != h128);
    pipes.upload_with_shrink(&device, &staging, &big[..128], ctx, &mut commit, true);
    pipes.upload_with_shrink(&device, &staging, &[draw], ctx, &mut commit, false);
    assert!(pipes.shrink_pending());
    pipes.upload_with_shrink(&device, &staging, &big, ctx, &mut commit, false);
    assert_eq!((pipes.capacity(), pipes.shrink_pending()), (256, true));
    pipes.upload_with_shrink(&device, &staging, &[draw], ctx, &mut commit, true);
    assert_eq!((pipes.capacity(), pipes.shrink_pending()), (32, false));
    pipes.upload_with_shrink(&device, &staging, &big[..128], ctx, &mut commit, true);
    pipes.upload_with_shrink(&device, &staging, &big[..64], ctx, &mut commit, true);
    assert_eq!((pipes.capacity(), pipes.shrink_pending()), (128, false));
    pipes.upload_with_shrink(&device, &staging, &big[..16], ctx, &mut commit, true);
    assert_eq!((pipes.capacity(), pipes.shrink_pending()), (32, false));
}

#[test]
fn build_gaussian_uniforms_clamps_extreme_and_non_finite_sigma() {
    let max_u = super::build_gaussian_uniforms(super::MAX_DROP_SHADOW_SIGMA);
    let min_u = super::build_gaussian_uniforms(0.001);
    for sigma in [f32::INFINITY, 1e30, f32::MAX] {
        let u = super::build_gaussian_uniforms(sigma);
        assert_eq!(u.config[3], max_u.config[3]);
        assert_eq!(u.taps[0], max_u.taps[0]);
    }
    for sigma in [f32::NEG_INFINITY, f32::NAN, -5.0, 0.0] {
        let u = super::build_gaussian_uniforms(sigma);
        let count = u.config[3] as usize;
        assert!((1..=super::BLUR_TAPS).contains(&count));
        assert_eq!(u.config[3], min_u.config[3]);
        assert_eq!(u.taps[0], min_u.taps[0]);
        for tap in &u.taps[..count] {
            assert!(tap[0].is_finite() && tap[1].is_finite());
        }
    }
}
