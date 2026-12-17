//! Tests for fail-closed layer descriptor upload caching (`LayerSlabs` projection/quad slots
//! and `ScrollFade::blur` strip uniforms/quads).
//!
//! Guards covered:
//! 1. Exact bytes per physical slot: `A -> B -> A`, mutable opacity/transform/clip/fade/UV/hole,
//!    and spare <-> tile target recycling always upload the right descriptor and match a cold
//!    reference renderer pixel-for-pixel.
//! 2. Queue submission order vs callback order (out-of-order callbacks never confirm an
//!    overwritten epoch), canceled frames, dropped unsubmitted encoders (`Staging::lost()`),
//!    held-unsubmitted encoders (including unchanged-frame `layers_kept` bypass with resident
//!    instances), late-submitted held encoders, trim-before-flush (`stage B -> trim -> hold B ->
//!    complete A -> submit B -> next A re-uploads`), rejected submissions (`error_gen`), detached
//!    renderers without `GpuHost`, cross-target isolation, lost device, rebind, `give_back`, and
//!    first acquisition never expose uninitialized or stale descriptors.

use super::{
    DescriptorCommit, DescriptorCtx, DescriptorSlot, PROJECTION_BYTES, QUAD_BYTES,
    SCROLL_FADE_BLUR_UNIFORM_BYTES,
};

#[test]
fn descriptor_slot_state_machine_fail_closed_and_pipelined_convergence() {
    // Host state overhead stays small and inline.
    assert!(std::mem::size_of::<DescriptorSlot<PROJECTION_BYTES>>() <= 64);
    assert!(std::mem::size_of::<DescriptorSlot<SCROLL_FADE_BLUR_UNIFORM_BYTES>>() <= 112);
    assert!(std::mem::size_of::<DescriptorSlot<QUAD_BYTES>>() <= 176);

    let ctx0 = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };
    let ctx1 = DescriptorCtx { lost_gen: 1, error_gen: 0, device_lost: false };
    let ctx_err = DescriptorCtx { lost_gen: 1, error_gen: 1, device_lost: false };
    let ctx_lost = DescriptorCtx { lost_gen: 1, error_gen: 1, device_lost: true };

    let mut commit = DescriptorCommit::default();
    let mut slot = DescriptorSlot::<PROJECTION_BYTES>::new();
    let a = [1u8; PROJECTION_BYTES];
    let b = [2u8; PROJECTION_BYTES];

    // 1. First acquisition always uploads and stages a pending batch.
    assert!(slot.needs_upload(&a, ctx0, &mut commit));
    assert!(!slot.is_confirmed_for(ctx0));
    assert!(commit.has_pending());

    // 2. Unflushed (canceled) frame: same bytes MUST still fail closed and upload.
    assert!(slot.needs_upload(&a, ctx0, &mut commit));
    assert!(!slot.is_confirmed_for(ctx0));

    // 3. Flushed into encoder 1 (not yet completed): Frame 2 MUST still fail closed and upload
    //    into encoder 2 (same epoch).
    let mut c1 = commit.take_pending().expect("batch 1 pending guard");
    assert!(!commit.has_pending());
    assert!(slot.needs_upload(&a, ctx0, &mut commit));
    let c2 = commit.take_pending().expect("batch 2 pending guard");

    // 4. Pipelined convergence: once encoder 1 completes (`c1.complete()`) while same-value
    //    encoder 2 is still in flight, Frame 3 skips upload with zero pending allocation.
    c1.complete();
    assert!(!slot.needs_upload(&a, ctx0, &mut commit));
    assert!(slot.is_confirmed_for(ctx0));
    assert!(!commit.has_pending());
    drop(c2);

    // 5. Mirror pipelined case: if encoder 1 stays held (`m1` uncompleted) while same-value
    //    encoder 2 completes (`m2.complete()`), slot still converges cleanly.
    let mut slot_mirror = DescriptorSlot::<PROJECTION_BYTES>::new();
    assert!(slot_mirror.needs_upload(&a, ctx0, &mut commit));
    let m1 = commit.take_pending().expect("mirror batch 1");
    assert!(slot_mirror.needs_upload(&a, ctx0, &mut commit));
    let mut m2 = commit.take_pending().expect("mirror batch 2");
    m2.complete();
    assert!(!slot_mirror.needs_upload(&a, ctx0, &mut commit));
    assert!(slot_mirror.is_confirmed_for(ctx0));
    assert!(!commit.has_pending());
    drop(m1);

    // 6. Cross-target held-encoder isolation: completing encoder 2 for `slot2` must NEVER vouch
    //    for `slot1` whose own encoder 1 has not completed.
    let mut slot1 = DescriptorSlot::<PROJECTION_BYTES>::new();
    let mut slot2 = DescriptorSlot::<PROJECTION_BYTES>::new();
    assert!(slot1.needs_upload(&a, ctx0, &mut commit));
    let held_enc1 = commit.take_pending().expect("held enc1 guard");
    assert!(slot2.needs_upload(&b, ctx0, &mut commit));
    let mut done_enc2 = commit.take_pending().expect("done enc2 guard");
    done_enc2.complete();
    assert!(!slot2.needs_upload(&b, ctx0, &mut commit), "slot2 batch completed");
    assert!(slot1.needs_upload(&a, ctx0, &mut commit), "slot1 held encoder must still fail closed");
    drop(held_enc1);
    assert!(commit.take_pending().is_some());

    // 7. Conflicting held encoder B + late submission of B after A completes:
    //    - While B is held, completing A MUST NOT allow A to skip (`total > same`).
    //    - Once B submits & completes late (after A), it invalidates A so next A MUST re-upload.
    //    - Once that re-uploaded A completes, steady skipping reconverges.
    let mut slot_late = DescriptorSlot::<PROJECTION_BYTES>::new();
    assert!(slot_late.needs_upload(&b, ctx0, &mut commit), "stage B");
    let mut enc_b_held = commit.take_pending().expect("held B guard");
    assert!(slot_late.needs_upload(&a, ctx0, &mut commit), "stage A over held B");
    let mut enc_a = commit.take_pending().expect("A guard");
    enc_a.complete();
    assert!(!slot_late.is_confirmed_for(ctx0), "held conflicting B must block A confirmation");
    assert!(slot_late.needs_upload(&a, ctx0, &mut commit), "A must re-upload while B is held");
    let mut enc_a2 = commit.take_pending().expect("A2 guard");
    enc_a2.complete();
    // Now B submits and completes LATE after both A encoders completed!
    enc_b_held.complete();
    assert!(!slot_late.is_confirmed_for(ctx0), "late-completed B must invalidate A");
    assert!(slot_late.needs_upload(&a, ctx0, &mut commit), "next A after late B must re-upload");
    let mut enc_a3 = commit.take_pending().expect("A3 guard");
    enc_a3.complete();
    assert!(slot_late.is_confirmed_for(ctx0), "fresh A after late B reconverges");
    assert!(!slot_late.needs_upload(&a, ctx0, &mut commit));

    // 8. Queue submission order + out-of-order callbacks:
    //    - Attach A first (seq 1), then attach B second (seq 2, synchronously overwrites
    //      `last_submitted_epoch` to B BEFORE callbacks run).
    //    - Fire callbacks OUT OF ORDER (`B` first, `A` second!): `A` MUST NOT confirm, and `B`
    //      must fail closed because conflicting `A` completed out of order.
    let mut slot_ooo = DescriptorSlot::<PROJECTION_BYTES>::new();
    assert!(slot_ooo.needs_upload(&a, ctx0, &mut commit));
    let mut ooo_a = commit.take_pending().expect("ooo A");
    assert!(slot_ooo.needs_upload(&b, ctx0, &mut commit));
    let mut ooo_b = commit.take_pending().expect("ooo B");
    ooo_b.complete();
    assert!(!slot_ooo.is_confirmed_for(ctx0), "in-flight A must block B confirmation");
    ooo_a.complete();
    assert!(!slot_ooo.is_confirmed_for(ctx0), "out-of-order A callback must fail closed");
    assert!(slot_ooo.needs_upload(&b, ctx0, &mut commit), "must re-upload B cleanly");
    let mut ooo_b2 = commit.take_pending().expect("ooo B2");
    ooo_b2.complete();
    assert!(slot_ooo.is_confirmed_for(ctx0), "clean B2 reconverges");

    //    - Double inversion: held `B` (seq 1) attached before `A` (seq 2), `B` callback fires
    //      BEFORE `A` callback while `A` is current -> `A` MUST NOT confirm!
    let mut slot_inv = DescriptorSlot::<PROJECTION_BYTES>::new();
    assert!(slot_inv.needs_upload(&b, ctx0, &mut commit));
    let mut inv_b = commit.take_pending().expect("inv B");
    assert!(slot_inv.needs_upload(&a, ctx0, &mut commit));
    let mut inv_a = commit.take_pending().expect("inv A");
    inv_b.complete();
    inv_a.complete();
    assert!(!slot_inv.is_confirmed_for(ctx0), "conflicting B completing while A is latest fails closed");
    assert!(slot_inv.needs_upload(&a, ctx0, &mut commit), "next A re-uploads cleanly");
    let mut inv_a2 = commit.take_pending().expect("inv A2");
    inv_a2.complete();
    assert!(slot_inv.is_confirmed_for(ctx0));

    // 9. Dropping a held conflicting B unsubmitted releases its outstanding count cleanly.
    assert!(slot_late.needs_upload(&b, ctx0, &mut commit), "A -> B uploads");
    let b_dropped = commit.take_pending().expect("dropped B guard");
    assert!(slot_late.needs_upload(&a, ctx0, &mut commit), "B -> A uploads");
    let mut a_after_drop = commit.take_pending().expect("A after B guard");
    a_after_drop.complete();
    assert!(!slot_late.is_confirmed_for(ctx0), "held B blocks A until dropped");
    drop(b_dropped);
    assert!(slot_late.is_confirmed_for(ctx0), "dropping unsubmitted B unblocks completed A");
    assert!(!slot_late.needs_upload(&a, ctx0, &mut commit));

    // 10. Trim / invalidate before flush retains pending batch tracking (`stage B -> invalidate ->
    //     flush & hold B -> complete A -> submit B -> next A re-uploads`).
    let mut slot_trim = DescriptorSlot::<PROJECTION_BYTES>::new();
    assert!(slot_trim.needs_upload(&b, ctx0, &mut commit), "stage B before trim");
    slot_trim.invalidate();
    assert!(commit.has_pending(), "invalidation must NOT drop pending staged writes");
    let mut trim_b = commit.take_pending().expect("B batch survives trim before flush");
    assert!(slot_trim.needs_upload(&a, ctx0, &mut commit), "stage A");
    let mut trim_a = commit.take_pending().expect("A batch");
    trim_a.complete();
    assert!(!slot_trim.is_confirmed_for(ctx0), "held B after trim must still block A");
    trim_b.complete();
    assert!(!slot_trim.is_confirmed_for(ctx0), "late B after trim must invalidate A");
    assert!(slot_trim.needs_upload(&a, ctx0, &mut commit), "next A must re-upload");
    let mut trim_a2 = commit.take_pending().expect("A2 batch");
    trim_a2.complete();
    assert!(slot_trim.is_confirmed_for(ctx0));

    // 11. Rejected submission (`lost_gen` or `error_gen` growth) forces re-upload even after `complete()`.
    assert!(slot.needs_upload(&a, ctx1, &mut commit), "lost_gen growth must re-upload");
    let mut rejected = commit.take_pending().expect("rejected batch");
    rejected.complete();
    assert!(!slot.is_confirmed_for(ctx_err), "post-error error_gen must reject prior completion");
    assert!(slot.needs_upload(&a, ctx_err, &mut commit), "must re-upload at new error_gen");
    let mut clean = commit.take_pending().expect("clean batch");
    clean.complete();
    assert!(!slot.needs_upload(&a, ctx_err, &mut commit), "clean batch reconverges");

    // 12. Device loss forces upload and invalidates confirmation (never skips).
    assert!(slot.needs_upload(&a, ctx_lost, &mut commit), "device_lost must force upload");
    assert!(!slot.is_confirmed_for(ctx_err));
    assert!(slot.needs_upload(&a, ctx_err, &mut commit), "post-device_lost stays invalidated");
    assert!(commit.take_pending().is_some());
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu_tests {
    use super::super::super::tests::{pixels, rect};
    use super::super::super::*;

    fn attached_renderer(gpu: &Gpu) -> Renderer {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.attach_gpu(gpu);
        renderer
    }

    fn render_and_poll(
        gpu: &Gpu,
        renderer: &mut Renderer,
        atlas: &mut crate::text::Atlas,
        target: &Offscreen,
        instances: &[Instance],
        size: (u32, u32),
    ) -> Vec<u8> {
        renderer.prepare(&gpu.device, &gpu.queue, atlas, instances, size);
        pixels(gpu, renderer, target)
    }

    fn cold_reference(gpu: &Gpu, instances: &[Instance], size: (u32, u32)) -> Vec<u8> {
        let mut ref_renderer = attached_renderer(gpu);
        let mut atlas = crate::text::TextSystem::default().atlas;
        let target = Offscreen::new(&gpu.device, size.0, size.1);
        render_and_poll(gpu, &mut ref_renderer, &mut atlas, &target, instances, size)
    }

    fn cached_layer(bounds: [f32; 4], node: u64, sig: u64, spec: LayerSpec, child_color: [f32; 4]) -> Vec<Instance> {
        let mut scope = Instance::begin_layer(bounds, NO_CLIP, spec);
        scope.params[3] = 1.0;
        scope.radii = pack_u64_f32(node);
        scope.uv = pack_u64_f32(sig);
        vec![scope, rect(bounds, child_color), Instance::end_layer()]
    }

    #[test]
    fn stable_layer_descriptors_skip_writes_after_submit_and_track_all_mutations_and_a_b_a() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let size = (64, 64);
        let mut renderer = attached_renderer(&gpu);
        let mut atlas = crate::text::TextSystem::default().atlas;
        let target = Offscreen::new(&gpu.device, size.0, size.1);

        let bounds_a = [8.0, 8.0, 32.0, 24.0];
        let bounds_b = [20.0, 24.0, 32.0, 24.0];
        let make_uncached = |bounds: [f32; 4], spec: LayerSpec, clip: [f32; 4], fade: [u32; 4], hole: [f32; 4], turn: Option<LayerTransform>, color: [f32; 4]| {
            let mut scope = Instance::begin_layer(bounds, clip, spec);
            if let Some(t) = turn {
                scope = scope.with_layer_transform(t);
            }
            scope.fade = fade;
            scope.radii = hole;
            vec![scope, rect(bounds, color), Instance::end_layer()]
        };

        // 1. First acquisition uploads both projection and quad.
        let frame_a1 = make_uncached(
            bounds_a,
            LayerSpec { opacity: 0.5, ..Default::default() },
            NO_CLIP,
            [0; 4],
            [0.0; 4],
            None,
            [1.0, 0.0, 0.0, 1.0],
        );
        let w0 = renderer.layers_fx().descriptor_writes();
        let px_a1 = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &frame_a1, size);
        assert!(renderer.layers_fx().descriptor_writes() >= w0 + 2, "first acquisition must upload projection + quad");
        assert_eq!(px_a1, cold_reference(&gpu, &frame_a1, size));

        // 2. Child color mutates while layer rect/quad stay identical: `prepare_layers` + `!skip_render`
        //    run, yet BOTH projection (16 B) and quad (128 B) skip redundant GPU writes!
        let frame_a2 = make_uncached(
            bounds_a,
            LayerSpec { opacity: 0.5, ..Default::default() },
            NO_CLIP,
            [0; 4],
            [0.0; 4],
            None,
            [0.0, 1.0, 0.0, 1.0],
        );
        let (w_before, s_before) = (renderer.layers_fx().descriptor_writes(), renderer.layers_fx().descriptor_skips());
        let px_a2 = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &frame_a2, size);
        assert_eq!(renderer.layers_fx().descriptor_writes(), w_before, "stable layer must skip both projection and quad writes");
        assert_eq!(renderer.layers_fx().descriptor_skips(), s_before + 2, "must record 2 descriptor skips (projection + quad)");
        assert_eq!(px_a2, cold_reference(&gpu, &frame_a2, size));

        // 3. A -> B -> A must always upload B and then re-upload A.
        let frame_b = make_uncached(
            bounds_b,
            LayerSpec { opacity: 0.75, ..Default::default() },
            NO_CLIP,
            [0; 4],
            [0.0; 4],
            None,
            [0.0, 0.5, 1.0, 1.0],
        );
        let w_b = renderer.layers_fx().descriptor_writes();
        let px_b = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &frame_b, size);
        assert!(renderer.layers_fx().descriptor_writes() >= w_b + 2, "A -> B must upload projection + quad");
        assert_eq!(px_b, cold_reference(&gpu, &frame_b, size));

        let w_back = renderer.layers_fx().descriptor_writes();
        let px_back = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &frame_a1, size);
        assert!(renderer.layers_fx().descriptor_writes() >= w_back + 2, "B -> A must upload projection + quad");
        assert_eq!(px_back, px_a1, "B -> A must restore exact A pixels");

        // 4. Every mutable descriptor field (transform, clip, fade, hole) must re-upload and match cold ref.
        let mutations = [
            make_uncached(
                bounds_a,
                LayerSpec { opacity: 0.5, ..Default::default() },
                NO_CLIP,
                [0; 4],
                [0.0; 4],
                Some(LayerTransform::Rotate { angle: 0.35, pivot: [24.0, 20.0] }),
                [1.0, 0.0, 0.0, 1.0],
            ),
            make_uncached(
                bounds_a,
                LayerSpec { opacity: 0.5, ..Default::default() },
                [12.0, 12.0, 32.0, 28.0],
                [0; 4],
                [0.0; 4],
                None,
                [1.0, 0.0, 0.0, 1.0],
            ),
            make_uncached(
                bounds_a,
                LayerSpec { opacity: 0.5, ..Default::default() },
                [8.0, 8.0, 40.0, 32.0],
                pack_fade([0.0, 8.0, 0.0, 8.0], [8.0, 8.0, 40.0, 32.0], [8.0, 8.0, 40.0, 32.0]),
                [0.0; 4],
                None,
                [1.0, 0.0, 0.0, 1.0],
            ),
            make_uncached(
                bounds_a,
                LayerSpec { opacity: 0.5, ..Default::default() },
                NO_CLIP,
                [0; 4],
                [14.0, 14.0, 12.0, 8.0],
                None,
                [1.0, 0.0, 0.0, 1.0],
            ),
        ];
        for (i, scene) in mutations.iter().enumerate() {
            let before = renderer.layers_fx().descriptor_writes();
            let got = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, scene, size);
            assert!(renderer.layers_fx().descriptor_writes() > before, "mutation {i} must upload updated descriptor");
            assert_eq!(got, cold_reference(&gpu, scene, size), "mutation {i} must match cold reference pixels");
        }

        // 5. Cached layer: steady hit skips quad write; resized rect (`quad.uv != [0;4]`) re-uploads.
        let cache_a = cached_layer([8.0, 8.0, 24.0, 20.0], 77, 1, LayerSpec { opacity: 0.8, ..Default::default() }, [0.2, 0.7, 0.9, 1.0]);
        let px_cache_first = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &cache_a, size);
        assert_eq!(px_cache_first, cold_reference(&gpu, &cache_a, size));
        let (w_c, s_c) = (renderer.layers_fx().descriptor_writes(), renderer.layers_fx().descriptor_skips());
        let px_cached = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &cache_a, size);
        assert_eq!(renderer.layers_fx().descriptor_writes(), w_c, "stable cached hit must skip quad upload");
        assert!(renderer.layers_fx().descriptor_skips() > s_c, "stable cached hit must record skip");
        assert_eq!(px_cached, cold_reference(&gpu, &cache_a, size));

        let mut cache_uv = cached_layer([8.0, 8.0, 40.0, 20.0], 77, 1, LayerSpec { opacity: 0.8, ..Default::default() }, [0.2, 0.7, 0.9, 1.0]);
        cache_uv.remove(1);
        let w_uv = renderer.layers_fx().descriptor_writes();
        let px_uv = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &cache_uv, size);
        assert!(renderer.layers_fx().descriptor_writes() > w_uv, "cached layer UV/rect change must re-upload quad");
        assert_ne!(px_uv, px_cached, "UV-stretched cached layer must visibly change pixels");
    }

    #[test]
    fn spare_and_tile_reuse_always_uploads_fresh_descriptors() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let size = (500, 500);
        let mut renderer = attached_renderer(&gpu);
        let mut atlas = crate::text::TextSystem::default().atlas;
        let target = Offscreen::new(&gpu.device, size.0, size.1);

        // 1. Render a monolithic 500x500 layer (bucket 512x512) and park it into `spare`.
        let mono = vec![
            Instance::begin_layer([0.0, 0.0, 500.0, 500.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
            rect([0.0, 0.0, 500.0, 500.0], [1.0, 0.0, 0.0, 1.0]),
            Instance::end_layer(),
        ];
        let px_mono = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &mono, size);
        assert_eq!(px_mono, cold_reference(&gpu, &mono, size));
        assert!(!render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &[], size).is_empty());
        assert_eq!(renderer.layers_fx().spare.len(), 1, "512x512 monolithic target parked in spare");
        let allocs_before_tile = renderer.layer_stats().allocations;

        // 2. Tiled `El::cache` (500x5000 -> 512x512 tile bucket) takes the spare target!
        let make_tiled = |scroll_y: f32| {
            let mut scope = Instance::begin_layer([0.0, -scroll_y, 500.0, 5000.0], NO_CLIP, LayerSpec::default());
            scope.params[3] = 1.0;
            scope.radii = pack_u64_f32(9001);
            scope.uv = pack_u64_f32(1);
            vec![
                scope,
                rect([0.0, -scroll_y, 500.0, 250.0], [0.0, 1.0, 0.0, 1.0]),
                rect([0.0, 250.0 - scroll_y, 500.0, 250.0], [0.0, 0.0, 1.0, 1.0]),
                rect([0.0, 500.0 - scroll_y, 500.0, 500.0], [1.0, 1.0, 0.0, 1.0]),
                Instance::end_layer(),
            ]
        };
        let tiled_0 = make_tiled(0.0);
        let w_tile0 = renderer.layers_fx().descriptor_writes();
        let px_tile0 = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &tiled_0, size);
        assert_eq!(renderer.layer_stats().allocations, allocs_before_tile, "tiled cache must reuse parked 512x512 spare");
        assert!(renderer.layers_fx().descriptor_writes() >= w_tile0 + 2, "reused spare -> tile must upload fresh projection + quad");
        assert_eq!(px_tile0, cold_reference(&gpu, &tiled_0, size), "reused spare -> tile pixels must match cold ref");

        // 3. Steady tiled frame: tile hits must skip redundant tile quad uploads!
        let mut tiled_steady = tiled_0.clone();
        tiled_steady.push(rect([490.0, 490.0, 4.0, 4.0], [1.0, 1.0, 1.0, 1.0]));
        let (w_ts, s_ts) = (renderer.layers_fx().descriptor_writes(), renderer.layers_fx().descriptor_skips());
        let px_ts = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &tiled_steady, size);
        assert_eq!(renderer.layers_fx().descriptor_writes(), w_ts, "steady tiled hits must skip quad upload");
        assert!(renderer.layers_fx().descriptor_skips() > s_ts, "steady tiled hits must record skip");
        assert_eq!(px_ts, cold_reference(&gpu, &tiled_steady, size));

        // 4. Scrolling tiled layer shifts tile rect -> must upload updated quad and render scrolled pixels.
        let tiled_scrolled = make_tiled(120.0);
        let w_scroll = renderer.layers_fx().descriptor_writes();
        let px_scrolled = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &tiled_scrolled, size);
        assert!(renderer.layers_fx().descriptor_writes() > w_scroll, "scrolled tile must upload new quad");
        assert_eq!(px_scrolled, cold_reference(&gpu, &tiled_scrolled, size));

        // 5. Clear tiled cache tags (parks tile targets back into `spare`), then reopen monolithic layer.
        renderer.clear_layer_cache_tags();
        assert!(!renderer.layers_fx().spare.is_empty(), "cleared tile targets must park in spare");
        let allocs_before_mono = renderer.layer_stats().allocations;
        let w_mono2 = renderer.layers_fx().descriptor_writes();
        let px_mono2 = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &mono, size);
        assert_eq!(renderer.layer_stats().allocations, allocs_before_mono, "monolithic layer must reuse parked tile target");
        assert!(renderer.layers_fx().descriptor_writes() >= w_mono2 + 2, "tile -> spare -> monolithic must upload projection + quad");
        assert_eq!(px_mono2, px_mono, "tile -> spare -> monolithic pixels must match original monolithic render");
    }

    #[test]
    fn abandoned_canceled_held_trim_and_late_submitted_encoders_never_expose_stale_descriptors() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let size = (64, 64);
        let mut renderer = attached_renderer(&gpu);
        let mut atlas = crate::text::TextSystem::default().atlas;
        let images = crate::pixels::ImageAtlas::default();
        let target = Offscreen::new(&gpu.device, size.0, size.1);

        let make_a = |color: [f32; 4]| {
            vec![
                Instance::begin_layer([4.0, 4.0, 24.0, 24.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
                rect([4.0, 4.0, 24.0, 24.0], color),
                Instance::end_layer(),
            ]
        };
        let scene_a_red = make_a([1.0, 0.0, 0.0, 1.0]);
        let scene_a_green = make_a([0.0, 1.0, 0.0, 1.0]);
        let scene_b = vec![
            Instance::begin_layer([32.0, 32.0, 24.0, 24.0], NO_CLIP, LayerSpec { opacity: 0.75, ..Default::default() }),
            rect([32.0, 32.0, 24.0, 24.0], [0.0, 0.0, 1.0, 1.0]),
            Instance::end_layer(),
        ];
        let expected_a_red = cold_reference(&gpu, &scene_a_red, size);
        let expected_a_green = cold_reference(&gpu, &scene_a_green, size);
        let expected_b = cold_reference(&gpu, &scene_b, size);

        // Sub-case A: Canceled frame (prepared, never flushed/encoded).
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &scene_a_red, size);
        let w_after_cancel = renderer.layers_fx().descriptor_writes();
        let px_green = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &scene_a_green, size);
        assert!(renderer.layers_fx().descriptor_writes() >= w_after_cancel + 2, "canceled unflushed frame must not suppress next frame's upload");
        assert_eq!(px_green, expected_a_green);

        // Sub-case B: Dropped unsubmitted encoder (`Staging::lost()` increments on staged uploads;
        // unified-memory direct writes advance `Staging::stats().direct` instead).
        let stats_before = renderer.uploads.staging(&gpu.device, &gpu.queue).stats();
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &scene_b, size);
        let mut enc_dropped = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc_dropped, &target.view, [0.0; 4]);
        let stats_after = renderer.uploads.staging(&gpu.device, &gpu.queue).stats();
        let lost_before = renderer.uploads.staging(&gpu.device, &gpu.queue).lost();
        drop(enc_dropped);
        if stats_after.flushes > stats_before.flushes {
            assert!(
                renderer.uploads.staging(&gpu.device, &gpu.queue).lost() > lost_before,
                "dropped unsubmitted encoder must increment staging.lost()"
            );
        } else {
            assert!(
                stats_after.direct > stats_before.direct,
                "direct upload path must advance staging.stats().direct"
            );
        }
        let w_after_drop = renderer.layers_fx().descriptor_writes();
        let px_b = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &scene_b, size);
        assert!(renderer.layers_fx().descriptor_writes() >= w_after_drop + 2, "dropped encoder must force descriptor resend");
        assert_eq!(px_b, expected_b, "recovered pixels must show scene B, never stale scene A");

        // Sub-case C: Held-unsubmitted encoder with ALREADY-RESIDENT child instances and UNCHANGED
        // child color (exercises `layers_kept == true` bypass while `staging.lost() == 0` without
        // staged-backend block-hash masking the descriptor check).
        let mut fresh = attached_renderer(&gpu);
        let mut fresh_atlas = crate::text::TextSystem::default().atlas;
        // Frame 0 makes `scene_a_red`'s instance buffer resident on GPU, then drops layer targets
        // and slabs so Frame 1 allocates fresh zeroed slabs while reusing the resident instances.
        assert_eq!(render_and_poll(&gpu, &mut fresh, &mut fresh_atlas, &target, &scene_a_red, size), expected_a_red);
        fresh.drop_layer_pipelines(true);

        fresh.prepare(&gpu.device, &gpu.queue, &mut fresh_atlas, &scene_a_red, size);
        let mut enc_held = gpu.device.create_command_encoder(&Default::default());
        fresh.draw(&mut enc_held, &target.view, [0.0; 4]);
        assert_eq!(
            fresh.uploads.staging(&gpu.device, &gpu.queue).lost(),
            0,
            "held encoder has not dropped yet, so staging.lost() is still 0"
        );

        // Frame 2 keeps child color UNCHANGED (`scene_a_red`) and submits BEFORE `enc_held` drops.
        // Even on the kept-plan unchanged-frame path, unconfirmed slots MUST upload & re-render!
        let w_held = fresh.layers_fx().descriptor_writes();
        let px_live = render_and_poll(&gpu, &mut fresh, &mut fresh_atlas, &target, &scene_a_red, size);
        assert!(
            fresh.layers_fx().descriptor_writes() >= w_held + 2,
            "held unsubmitted encoder must force projection + quad upload even on unchanged-frame bypass"
        );
        assert_eq!(px_live, expected_a_red, "Frame 2 must render exact red pixels, never uninitialized black");

        // Dropping `enc_held` increments `staging.lost()` on staged backends so Frame 3 re-uploads
        // descriptors; on UMA direct-write (`lost` unchanged), confirmed descriptors stay valid.
        let lost_before_c = fresh.uploads.staging(&gpu.device, &gpu.queue).lost();
        drop(enc_held);
        let w_post_held = fresh.layers_fx().descriptor_writes();
        let px_post = render_and_poll(&gpu, &mut fresh, &mut fresh_atlas, &target, &scene_a_red, size);
        if fresh.uploads.staging(&gpu.device, &gpu.queue).lost() > lost_before_c {
            assert!(fresh.layers_fx().descriptor_writes() >= w_post_held + 2, "late drop of held encoder must invalidate");
        } else {
            assert_eq!(
                fresh.layers_fx().descriptor_writes(),
                w_post_held,
                "UMA direct-write keeps confirmed descriptors when dropping an unsubmitted encoder"
            );
        }
        assert_eq!(px_post, expected_a_red);

        // Sub-case D: Late submission of a held conflicting encoder B AFTER A completes on the same
        // physical slab slot. Keep the child instance identical across A and B while varying only
        // the layer bounds and opacity descriptors so staged-backend `upload/block_hash.rs` child
        // caching stays valid while proving descriptor upload parity when late B overwrites the
        // physical slab slot with `staging.lost() == 0`.
        let shared_child = rect([12.0, 12.0, 16.0, 16.0], [1.0, 0.0, 0.0, 1.0]);
        let scene_late_a = vec![
            Instance::begin_layer([4.0, 4.0, 24.0, 24.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
            shared_child,
            Instance::end_layer(),
        ];
        let scene_late_b = vec![
            Instance::begin_layer([12.0, 12.0, 24.0, 24.0], NO_CLIP, LayerSpec { opacity: 0.9, ..Default::default() }),
            shared_child,
            Instance::end_layer(),
        ];
        let scene_late_a_green = vec![
            Instance::begin_layer([4.0, 4.0, 24.0, 24.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
            rect([12.0, 12.0, 16.0, 16.0], [0.0, 1.0, 0.0, 1.0]),
            Instance::end_layer(),
        ];
        let expected_late_a = cold_reference(&gpu, &scene_late_a, size);
        let expected_late_b = cold_reference(&gpu, &scene_late_b, size);
        let expected_late_a_green = cold_reference(&gpu, &scene_late_a_green, size);
        assert_ne!(expected_late_a, expected_late_b, "late A and B descriptors must render distinct pixels");

        let mut late = attached_renderer(&gpu);
        let mut late_atlas = crate::text::TextSystem::default().atlas;
        assert_eq!(render_and_poll(&gpu, &mut late, &mut late_atlas, &target, &scene_late_a, size), expected_late_a);
        let allocs_late = late.layer_stats().allocations;

        late.prepare(&gpu.device, &gpu.queue, &mut late_atlas, &scene_late_b, size);
        let mut enc_b = gpu.device.create_command_encoder(&Default::default());
        late.draw(&mut enc_b, &target.view, [0.0; 4]);
        assert_eq!(late.layer_stats().allocations, allocs_late, "A and B must share the same physical target");

        let px_a1 = render_and_poll(&gpu, &mut late, &mut late_atlas, &target, &scene_late_a, size);
        assert_eq!(late.layer_stats().allocations, allocs_late, "A and B must share the same physical target");
        assert_eq!(px_a1, expected_late_a);

        let w_while_b_held = late.layers_fx().descriptor_writes();
        let px_a2 = render_and_poll(&gpu, &mut late, &mut late_atlas, &target, &scene_late_a, size);
        assert!(
            late.layers_fx().descriptor_writes() >= w_while_b_held + 2,
            "outstanding held conflicting B must block A from skipping descriptor upload"
        );
        assert_eq!(px_a2, expected_late_a);

        gpu.queue.submit([enc_b.finish()]);
        rune_staging::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely())
            .expect("poll GPU after late submit");
        assert_eq!(late.uploads.staging(&gpu.device, &gpu.queue).lost(), 0, "submitted late encoder must not bump lost()");

        let w_after_late_b = late.layers_fx().descriptor_writes();
        let px_a3 = render_and_poll(&gpu, &mut late, &mut late_atlas, &target, &scene_late_a, size);
        assert!(
            late.layers_fx().descriptor_writes() >= w_after_late_b + 2,
            "late-submitted B must invalidate cached A descriptors and force re-upload"
        );
        assert_eq!(px_a3, expected_late_a, "next A after late-submitted B must render A, never stale B");

        let (w_reconv, s_reconv) = (late.layers_fx().descriptor_writes(), late.layers_fx().descriptor_skips());
        let px_a_green = render_and_poll(&gpu, &mut late, &mut late_atlas, &target, &scene_late_a_green, size);
        assert_eq!(late.layers_fx().descriptor_writes(), w_reconv, "reconverged A must skip descriptor uploads");
        assert_eq!(late.layers_fx().descriptor_skips(), s_reconv + 2, "reconverged A must record 2 skips");
        assert_eq!(px_a_green, expected_late_a_green);

        // Sub-case E: Trim before flush (`stage B -> trim_unused -> encode & hold B -> complete A ->
        // submit B -> next A re-uploads`) must keep B's writer record intact while Staging holds B!
        let mut trim_late = attached_renderer(&gpu);
        let mut trim_atlas = crate::text::TextSystem::default().atlas;
        assert_eq!(render_and_poll(&gpu, &mut trim_late, &mut trim_atlas, &target, &scene_late_a, size), expected_late_a);
        trim_late.prepare(&gpu.device, &gpu.queue, &mut trim_atlas, &scene_late_b, size);
        trim_late.trim_unused(&mut trim_atlas.resident_caches, &images);
        let mut enc_trim_b = gpu.device.create_command_encoder(&Default::default());
        trim_late.draw(&mut enc_trim_b, &target.view, [0.0; 4]);

        let px_ta1 = render_and_poll(&gpu, &mut trim_late, &mut trim_atlas, &target, &scene_late_a, size);
        assert_eq!(px_ta1, expected_late_a);
        gpu.queue.submit([enc_trim_b.finish()]);
        rune_staging::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely())
            .expect("poll GPU after trim+late B submit");
        assert_eq!(trim_late.uploads.staging(&gpu.device, &gpu.queue).lost(), 0);

        let w_after_trim_b = trim_late.layers_fx().descriptor_writes();
        let px_ta2 = render_and_poll(&gpu, &mut trim_late, &mut trim_atlas, &target, &scene_late_a, size);
        assert!(
            trim_late.layers_fx().descriptor_writes() >= w_after_trim_b + 2,
            "trim before flush must not lose B's writer record; next A must re-upload"
        );
        assert_eq!(px_ta2, expected_late_a, "next A after trim+late B must render A, never stale B");
    }

    #[test]
    fn device_loss_error_gen_detached_rebind_trim_and_give_back_invalidate_descriptor_cache() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let size = (64, 64);
        let mut renderer = attached_renderer(&gpu);
        let mut atlas = crate::text::TextSystem::default().atlas;
        let images = crate::pixels::ImageAtlas::default();
        let target = Offscreen::new(&gpu.device, size.0, size.1);

        let make_scene = |color: [f32; 4]| {
            vec![
                Instance::begin_layer([8.0, 8.0, 32.0, 24.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
                rect([8.0, 8.0, 32.0, 24.0], color),
                Instance::end_layer(),
            ]
        };
        let scene_a = make_scene([0.9, 0.3, 0.2, 1.0]);
        let scene_b = make_scene([0.2, 0.8, 0.4, 1.0]);
        let expected_a = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &scene_a, size);

        // Steady hit before invalidation.
        let (w_steady, s_steady) = (renderer.layers_fx().descriptor_writes(), renderer.layers_fx().descriptor_skips());
        let expected_b = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &scene_b, size);
        assert_eq!(renderer.layers_fx().descriptor_writes(), w_steady, "steady frame must skip descriptor uploads");
        assert_eq!(renderer.layers_fx().descriptor_skips(), s_steady + 2, "steady frame must skip projection + quad");
        assert_eq!(expected_b, cold_reference(&gpu, &scene_b, size));

        // 1. Rebind invalidates cached descriptors and next prepare uploads unconditionally.
        renderer.rebind_layers(&gpu.device);
        let w_rebind = renderer.layers_fx().descriptor_writes();
        let px_rebind = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &scene_a, size);
        assert!(renderer.layers_fx().descriptor_writes() >= w_rebind + 2, "rebind_layers must force descriptor upload");
        assert_eq!(px_rebind, expected_a);

        // 2. `trim_unused` invalidates cached descriptors.
        renderer.trim_unused(&mut atlas.resident_caches, &images);
        let w_trim = renderer.layers_fx().descriptor_writes();
        let px_trim = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &scene_b, size);
        assert!(renderer.layers_fx().descriptor_writes() >= w_trim + 2, "trim_unused must force descriptor upload");
        assert_eq!(px_trim, expected_b);

        // 3. `give_back(false)` invalidates cached descriptors.
        renderer.give_back(false, &mut atlas.resident_caches, &images);
        let w_gb = renderer.layers_fx().descriptor_writes();
        let px_gb = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &scene_a, size);
        assert!(renderer.layers_fx().descriptor_writes() >= w_gb + 2, "give_back must force descriptor upload");
        assert_eq!(px_gb, expected_a);

        // 4. Uncaptured GPU error generation (`error_gen`) invalidates cached descriptors.
        gpu.bump_error_gen();
        let w_err = renderer.layers_fx().descriptor_writes();
        let px_err = render_and_poll(&gpu, &mut renderer, &mut atlas, &target, &scene_b, size);
        assert!(renderer.layers_fx().descriptor_writes() >= w_err + 2, "error_gen change must force descriptor upload");
        assert_eq!(px_err, expected_b);

        // 5. Detached renderer without `attach_gpu` fails closed and never skips descriptor uploads.
        let mut detached = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let mut det_atlas = crate::text::TextSystem::default().atlas;
        assert_eq!(render_and_poll(&gpu, &mut detached, &mut det_atlas, &target, &scene_a, size), expected_a);
        let (w_det, s_det) = (detached.layers_fx().descriptor_writes(), detached.layers_fx().descriptor_skips());
        assert_eq!(render_and_poll(&gpu, &mut detached, &mut det_atlas, &target, &scene_b, size), expected_b);
        assert!(detached.layers_fx().descriptor_writes() >= w_det + 2, "detached renderer without GpuHost must fail closed");
        assert_eq!(detached.layers_fx().descriptor_skips(), s_det, "detached renderer must never skip");

        // 6. Lost device never suppresses descriptor uploads and invalidates cached slots.
        gpu.mark_lost();
        assert!(renderer.device_lost(), "marked-lost GPU must report device_lost()");
        let (w_lost, s_lost) = (renderer.layers_fx().descriptor_writes(), renderer.layers_fx().descriptor_skips());
        renderer.prepare_layers(&gpu.device, &gpu.queue, &scene_a, size);
        assert!(renderer.layers_fx().descriptor_writes() > w_lost, "device_lost must force descriptor upload");
        assert_eq!(renderer.layers_fx().descriptor_skips(), s_lost, "device_lost must never skip descriptor uploads");
    }

    #[test]
    fn scroll_fade_blur_strips_skip_identical_descriptors_after_submit_and_resend_on_change() {
        let Some(gpu) = Gpu::test_headless() else { return };
        const W: u32 = 160;
        const H: u32 = 200;
        fn view(sigma: &f32, _: &mut crate::Cx<f32>) -> crate::El {
            let vp = crate::col()
                .key("sfb-vp")
                .size(W as f32, H as f32)
                .scroll(crate::ScrollSpec::default())
                .scroll_fade(crate::ScrollFade::strength(36.0).blur(*sigma))
                .children((0..20).map(|i| {
                    let c = if i % 2 == 0 {
                        crate::Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 }
                    } else {
                        crate::Color { r: 0.2, g: 0.8, b: 0.3, a: 1.0 }
                    };
                    crate::el().key(format!("row-{i}")).size(W as f32, 24.0).fill(c)
                }));
            crate::el().size(W as f32, H as f32).child(vp)
        }
        let mut rt = crate::Runtime::new(6.0f32, view, (W as f32, H as f32), crate::Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_instant("sfb-vp", 0.0, 96.0));
        rt.frame(1.0 / 60.0);

        let mut renderer = attached_renderer(&gpu);
        let target = Offscreen::new(&gpu.device, W, H);

        // Frame 1: first acquisition uploads projection, pass1, pass2, and quad descriptors.
        let w1 = renderer.layers_fx().descriptor_writes();
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let px1 = target.read(&gpu.device);
        assert!(renderer.layers_fx().descriptor_writes() >= w1 + 4, "first scroll-fade-blur strip must upload all 4 descriptors");

        // Frame 2: identical resting strip skips pass2_uniform + quad uploads (skip_render skips pass0/1 too!).
        let (w2, s2) = (renderer.layers_fx().descriptor_writes(), renderer.layers_fx().descriptor_skips());
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let px2 = target.read(&gpu.device);
        assert_eq!(renderer.layers_fx().descriptor_writes(), w2, "resting scroll-fade-blur strip must upload 0 descriptors");
        assert!(renderer.layers_fx().descriptor_skips() >= s2 + 2, "resting strip must skip pass2_uniform and quad");
        assert_eq!(px2, px1, "resting strip must render identical pixels");

        // Frame 3: changing blur sigma mutates pass1 + pass2 uniforms and must re-upload!
        rt.update(|s, _| *s = 12.0);
        rt.frame(2.0 / 60.0);
        let w3 = renderer.layers_fx().descriptor_writes();
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let px3 = target.read(&gpu.device);
        assert!(renderer.layers_fx().descriptor_writes() > w3, "changed blur sigma must re-upload strip uniforms");
        let mut ref_renderer = attached_renderer(&gpu);
        ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        assert_eq!(px3, target.read(&gpu.device), "changed blur sigma must match cold reference pixels");
    }
}