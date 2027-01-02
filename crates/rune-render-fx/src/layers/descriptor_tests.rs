use super::{
    DescriptorCommit, DescriptorCtx, DescriptorSlot, PROJECTION_BYTES, QUAD_BYTES,
    TrackedDescriptorRegistry,
};

#[test]
fn confirm_pending_synchronously_confirms_and_respects_fail_closed_ctx() {
    let ctx0 = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };
    let ctx_err = DescriptorCtx { lost_gen: 0, error_gen: 1, device_lost: false };
    let ctx_lost = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: true };

    let mut commit = DescriptorCommit::default();
    let mut slot = DescriptorSlot::<PROJECTION_BYTES>::new();
    let a = [7u8; PROJECTION_BYTES];
    let b = [9u8; PROJECTION_BYTES];

    // Empty commit is a fast no-op.
    assert!(!commit.confirm_pending());

    // First write stages pending; unconfirmed until confirm_pending runs.
    assert!(slot.needs_upload(&a, ctx0, &mut commit));
    assert!(!slot.is_confirmed_for(ctx0));
    assert!(commit.has_pending());

    // Synchronous confirmation (wasm32 path) drains pending and confirms slot immediately.
    assert!(commit.confirm_pending());
    assert!(!commit.has_pending());
    assert!(!commit.confirm_pending());
    assert!(slot.is_confirmed_for(ctx0));
    assert!(!slot.needs_upload(&a, ctx0, &mut commit));

    // Mutating bytes requires re-upload until confirmed again.
    assert!(slot.needs_upload(&b, ctx0, &mut commit));
    assert!(!slot.is_confirmed_for(ctx0));
    assert!(commit.confirm_pending());
    assert!(slot.is_confirmed_for(ctx0));

    // Uncaptured error or device loss still fails closed even after synchronous confirmation.
    assert!(!slot.is_confirmed_for(ctx_err));
    assert!(slot.needs_upload(&b, ctx_err, &mut commit));
    assert!(commit.confirm_pending());
    assert!(slot.is_confirmed_for(ctx_err));

    assert!(slot.needs_upload(&b, ctx_lost, &mut commit));
    assert!(!slot.is_confirmed_for(ctx_err));
}

#[test]
fn tracked_descriptor_registry_confirms_on_submit_drops_on_abandon_and_detects_late_conflicts() {
    let ctx0 = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };
    let mut commit = DescriptorCommit::default();
    let mut reg = TrackedDescriptorRegistry::<u64>::default();
    let mut slot = DescriptorSlot::<QUAD_BYTES>::new();
    let a = [1u8; QUAD_BYTES];
    let b = [2u8; QUAD_BYTES];

    // 1. External unregistered encoder returns Err(guard) for fallback callback attachment.
    assert!(slot.needs_upload(&a, ctx0, &mut commit));
    let guard = commit.take_pending().expect("pending batch");
    let mut returned = reg.try_park(&999, guard).expect_err("unregistered key must fall back");
    assert!(!slot.is_confirmed_for(ctx0));
    returned.complete();
    assert!(slot.is_confirmed_for(ctx0));

    // 2. Registered tracked encoder parks guard; confirms synchronously on submit.
    reg.register(1);
    reg.register(1); // idempotent
    assert_eq!(reg.len(), 1);
    assert!(slot.needs_upload(&b, ctx0, &mut commit));
    let guard_b = commit.take_pending().expect("pending b");
    assert!(reg.try_park(&1, guard_b).is_ok());
    assert!(!slot.is_confirmed_for(ctx0), "held tracked encoder must not confirm before submit");
    for mut g in reg.take(&1) {
        g.complete();
    }
    assert_eq!(reg.len(), 0);
    assert!(slot.is_confirmed_for(ctx0));
    assert!(!slot.needs_upload(&b, ctx0, &mut commit));

    // 3. Abandoned/unwound tracked encoder drops parked guard without confirming.
    reg.register(2);
    assert!(slot.needs_upload(&a, ctx0, &mut commit));
    let guard_a = commit.take_pending().expect("pending a");
    assert!(reg.try_park(&2, guard_a).is_ok());
    drop(reg.take(&2));
    assert_eq!(reg.len(), 0);
    assert!(!slot.is_confirmed_for(ctx0), "abandoned tracked encoder must fail closed");

    // 4. Held conflicting tracked encoder B blocks A confirmation and invalidates A if submitted late.
    reg.register(10);
    reg.register(11);
    assert!(slot.needs_upload(&b, ctx0, &mut commit));
    assert!(reg.try_park(&10, commit.take_pending().expect("held b")).is_ok());

    assert!(slot.needs_upload(&a, ctx0, &mut commit));
    assert!(reg.try_park(&11, commit.take_pending().expect("live a")).is_ok());
    for mut g in reg.take(&11) {
        g.complete();
    }
    assert!(!slot.is_confirmed_for(ctx0), "held conflicting tracked encoder B must block A");

    // Late submit of B completes out of order -> invalidates A so next A re-uploads.
    for mut g in reg.take(&10) {
        g.complete();
    }
    assert!(!slot.is_confirmed_for(ctx0), "late-submitted conflicting B must invalidate A");
    assert!(slot.needs_upload(&a, ctx0, &mut commit));

    // Clean follow-up A reconverges synchronously.
    reg.register(12);
    assert!(reg.try_park(&12, commit.take_pending().expect("fresh a")).is_ok());
    for mut g in reg.take(&12) {
        g.complete();
    }
    assert!(slot.is_confirmed_for(ctx0));
    assert!(!slot.needs_upload(&a, ctx0, &mut commit));
}

#[test]
fn independent_renderer_registries_with_identical_encoder_keys_never_collide() {
    let ctx0 = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };

    // Simulate two independent Renderers on separate wgpu::Instances whose encoders hash to the
    // exact same per-instance hub key (`shared_key = 42`).
    let mut commit_a = DescriptorCommit::default();
    let mut commit_b = DescriptorCommit::default();
    assert_ne!(commit_a.renderer_id(), commit_b.renderer_id());

    let mut reg_a = TrackedDescriptorRegistry::<u64>::default();
    let mut reg_b = TrackedDescriptorRegistry::<u64>::default();
    let shared_key = 42u64;
    reg_a.register(shared_key);
    reg_b.register(shared_key);

    let mut slot_a = DescriptorSlot::<PROJECTION_BYTES>::new();
    let mut slot_b = DescriptorSlot::<PROJECTION_BYTES>::new();
    let bytes_a = [3u8; PROJECTION_BYTES];
    let bytes_b = [4u8; PROJECTION_BYTES];

    assert!(slot_a.needs_upload(&bytes_a, ctx0, &mut commit_a));
    assert!(reg_a.try_park(&shared_key, commit_a.take_pending().expect("a batch")).is_ok());

    assert!(slot_b.needs_upload(&bytes_b, ctx0, &mut commit_b));
    assert!(reg_b.try_park(&shared_key, commit_b.take_pending().expect("b batch")).is_ok());

    // Confirming renderer A's encoder must NOT confirm renderer B's descriptors.
    for mut g in reg_a.take(&shared_key) {
        g.complete();
    }
    assert!(slot_a.is_confirmed_for(ctx0));
    assert!(!slot_b.is_confirmed_for(ctx0), "renderer A submit must never confirm renderer B");
    assert_eq!(reg_a.len(), 0);
    assert_eq!(reg_b.len(), 1);

    // Dropping renderer B's encoder unsubmitted leaves slot B unconfirmed while slot A stays valid.
    drop(reg_b.take(&shared_key));
    assert!(slot_a.is_confirmed_for(ctx0));
    assert!(!slot_b.is_confirmed_for(ctx0), "abandoned renderer B encoder must stay unconfirmed");
}

#[test]
fn tracked_descriptor_registry_parks_common_guards_inline_and_recycles_overflow_capacity() {
    use std::sync::{Arc, atomic::AtomicUsize};

    let ctx0 = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };
    let mut commit = DescriptorCommit::default();
    let mut reg = TrackedDescriptorRegistry::<u64>::default();
    let mut slot = DescriptorSlot::<QUAD_BYTES>::new();
    let counter = Arc::new(AtomicUsize::new(0));

    // Steady state (1 outstanding + 1 batch guard): zero overflow heap allocation.
    reg.register(1);
    assert!(reg.try_park_outstanding(&1, &counter));
    assert!(slot.needs_upload(&[1u8; QUAD_BYTES], ctx0, &mut commit));
    assert!(reg.try_park(&1, commit.take_pending().expect("batch 1")).is_ok());
    let mut g1 = reg.take(&1);
    assert_eq!(g1.overflow_capacity(), 0, "two guards must fit inline with zero heap alloc");
    g1.complete_all();
    assert_eq!(counter.load(std::sync::atomic::Ordering::Acquire), 0);

    // Overflow (>2 guards): recycles overflow Vec capacity on subsequent frames.
    reg.register(2);
    assert!(reg.try_park_outstanding(&2, &counter));
    for v in 2u8..=4 {
        assert!(slot.needs_upload(&[v; QUAD_BYTES], ctx0, &mut commit));
        assert!(reg.try_park(&2, commit.take_pending().expect("batch")).is_ok());
    }
    let mut g2 = reg.take(&2);
    let cap2 = g2.overflow_capacity();
    assert!(cap2 > 0, "4 guards spill into overflow Vec");
    g2.complete_all();
    reg.recycle_overflow(g2.into_overflow());
    assert_eq!(reg.spare_overflow_len(), 1);

    reg.register(3);
    assert!(reg.try_park_outstanding(&3, &counter));
    for v in 5u8..=7 {
        assert!(slot.needs_upload(&[v; QUAD_BYTES], ctx0, &mut commit));
        assert!(reg.try_park(&3, commit.take_pending().expect("batch")).is_ok());
    }
    let mut g3 = reg.take(&3);
    assert_eq!(reg.spare_overflow_len(), 0, "recycled overflow Vec must be popped and reused");
    assert!(g3.overflow_capacity() >= cap2);
    g3.complete_all();
    assert_eq!(counter.load(std::sync::atomic::Ordering::Acquire), 0);
}

#[test]
fn tracked_descriptor_registry_compacts_inline_holes_preserving_insertion_order() {
    let ctx0 = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };
    let mut commit = DescriptorCommit::default();
    let mut reg = TrackedDescriptorRegistry::<u64>::default();
    let mut slot_a = DescriptorSlot::<QUAD_BYTES>::new();
    let mut slot_b = DescriptorSlot::<QUAD_BYTES>::new();
    let mut slot_c = DescriptorSlot::<QUAD_BYTES>::new();

    // Park 3 raw guards: A (inline[0]), B (inline[1]), C (overflow[0]).
    assert!(slot_a.needs_upload(&[1u8; QUAD_BYTES], ctx0, &mut commit));
    let arc_a = reg.park_raw(7, commit.take_pending().expect("a"));
    assert!(slot_b.needs_upload(&[2u8; QUAD_BYTES], ctx0, &mut commit));
    let arc_b = reg.park_raw(7, commit.take_pending().expect("b"));
    assert!(slot_c.needs_upload(&[3u8; QUAD_BYTES], ctx0, &mut commit));
    let arc_c = reg.park_raw(7, commit.take_pending().expect("c"));

    // Drop A so retain prunes inline[0]; subsequent park of D must compact [B, C] and append D last.
    drop(arc_a);
    assert!(slot_a.needs_upload(&[4u8; QUAD_BYTES], ctx0, &mut commit));
    let _arc_d = reg.park_raw(7, commit.take_pending().expect("d"));

    let mut guards = reg.take(&7).into_iter();
    let mut first = guards.next().expect("first surviving guard must be B");
    first.complete();
    assert!(slot_b.is_confirmed_for(ctx0), "B must remain first after pruning A");
    assert!(!slot_c.is_confirmed_for(ctx0), "C must come after B");
    assert!(!slot_a.is_confirmed_for(ctx0), "D must come last after compaction");

    let mut second = guards.next().expect("second surviving guard must be C");
    second.complete();
    assert!(slot_c.is_confirmed_for(ctx0), "C must stay second after compaction");
    assert!(!slot_a.is_confirmed_for(ctx0), "D must stay strictly after C");

    let mut third = guards.next().expect("third guard must be D");
    third.complete();
    assert!(slot_a.is_confirmed_for(ctx0), "D must complete last");
    assert!(guards.next().is_none());
    drop((arc_b, arc_c));
}

#[cfg(not(target_arch = "wasm32"))]
mod replay_and_unconfirmed_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use bytemuck::Zeroable;
    use rune_render_core::draw::replay::ReplayLayerEntry;

    use crate::RendererFxAccessExt as _;
    use crate::{
        Instance, KIND_GLYPH, KIND_RECT, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT, Offscreen, Renderer,
        SpatialNode,
    };

    #[derive(Default)]
    struct TestHostHooks {
        lost: AtomicBool,
        error_gen: AtomicU64,
    }

    impl crate::HostDeviceHooks for TestHostHooks {
        fn is_lost(&self) -> bool {
            self.lost.load(Ordering::Acquire)
        }
        fn error_gen(&self) -> u64 {
            self.error_gen.load(Ordering::Acquire)
        }
        fn is_lost_or_terminal_failed(&self) -> bool {
            self.is_lost()
        }
        fn with_live_device_for_trim(&self, _f: &mut dyn FnMut(&rune_gpu::Device)) {}
    }

    fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
        let instance =
            rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
        if let Ok(adapter) = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        ) && let Ok(pair) = rune_core::task::block_on(
            adapter.request_device(&rune_gpu::DeviceDescriptor::default()),
        ) {
            return Some(pair);
        }
        #[cfg(feature = "test-gpu-noop")]
        {
            let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
            descriptor.backends = rune_gpu::Backends::NOOP;
            descriptor.backend_options.noop.enable = true;
            let instance = rune_gpu::Instance::new(descriptor);
            let adapter = rune_core::task::block_on(
                instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
            )
            .ok()?;
            rune_core::task::block_on(
                adapter.request_device(&rune_gpu::DeviceDescriptor::default()),
            )
            .ok()
        }
        #[cfg(not(feature = "test-gpu-noop"))]
        {
            None
        }
    }

    fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
        Instance {
            rect,
            fill,
            params: [0.0, KIND_RECT, 0.0, 0.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        }
    }

    fn glyph_inst(rect: [f32; 4]) -> Instance {
        Instance {
            rect,
            fill: [1.0; 4],
            params: [0.0, KIND_GLYPH, 0.0, 0.0],
            uv: [0.0, 0.0, 0.05, 0.05],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        }
    }

    fn submit_frame(
        renderer: &mut Renderer,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        target: &Offscreen,
    ) {
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0; 4]);
        renderer.submit(queue, enc);
    }

    #[test]
    fn capture_replay_layers_fails_closed_on_unconfirmed_missing_or_stale_targets() {
        crate::install_fx_bootstrap();
        let Some((device, queue)) = test_device_and_queue() else {
            return;
        };
        let size = (128u32, 64u32);
        let hooks = Arc::new(TestHostHooks::default());
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        renderer.set_host_hooks(Some(hooks.clone()));
        let target = Offscreen::new(&device, size.0, size.1);
        let mut atlas = rune_text::Atlas::new();

        let scene = vec![
            Instance::begin_layer(
                [8.0, 8.0, 40.0, 40.0],
                NO_CLIP,
                LayerSpec { opacity: 0.5, ..Default::default() },
            ),
            glyph_inst([12.0, 12.0, 16.0, 16.0]),
            Instance::end_layer(),
        ];

        // Prepared but not yet encoded/submitted -> must fail closed.
        renderer.prepare(&device, &queue, &mut atlas, &scene, size);
        assert!(
            super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT).is_none(),
            "unencoded layer target must not be captured for stall replay"
        );

        // Encoded on an unsubmitted encoder -> still unconfirmed.
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0; 4]);
        assert!(
            super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT).is_none(),
            "unsubmitted layer target must not be captured for stall replay"
        );
        renderer.submit(&queue, enc);

        // Confirmed after submit -> eligible with exact empty spatial mask.
        let entries = super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT)
            .expect("confirmed layer target must capture");
        assert!(matches!(
            entries.as_slice(),
            [ReplayLayerEntry::Composite { spatial_mask: [0, 0, 0, 0], .. }]
        ));

        // Unsubmitted staging flush -> fail closed.
        renderer.uploads.unsubmitted_flush.store(true, Ordering::Release);
        assert!(super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT).is_none());
        renderer.uploads.unsubmitted_flush.store(false, Ordering::Release);

        // Degraded descendant mip -> fail closed.
        renderer.layers_fx().targets[0]
            .as_ref()
            .unwrap()
            .child_mip_degraded
            .store(true, Ordering::Release);
        assert!(super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT).is_none());
        renderer.layers_fx().targets[0]
            .as_ref()
            .unwrap()
            .child_mip_degraded
            .store(false, Ordering::Release);

        // Uncaptured GPU error or device loss -> fail closed.
        hooks.error_gen.store(1, Ordering::Release);
        assert!(super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT).is_none());
        hooks.error_gen.store(0, Ordering::Release);
        hooks.lost.store(true, Ordering::Release);
        assert!(super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT).is_none());
        hooks.lost.store(false, Ordering::Release);

        // Detached host hooks -> fail closed.
        renderer.set_host_hooks(None);
        assert!(super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT).is_none());
        renderer.set_host_hooks(Some(hooks));

        // Forgotten projection descriptor -> fail closed until re-submitted.
        renderer.layers_fx_mut().forget_descriptors();
        assert!(super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT).is_none());
        renderer.prepare(&device, &queue, &mut atlas, &scene, size);
        submit_frame(&mut renderer, &device, &queue, &target);
        assert!(super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT).is_some());

        // Invalidated `encode_sync` (e.g. skipped by partial-damage layer culling) -> fail closed.
        renderer.layers_fx_mut().targets[0].as_mut().unwrap().encode_sync.invalidate();
        assert!(super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT).is_none());

        // Released `None` target on `Disposition::Render` -> `None`, never `ReplayLayerEntry::Skip`.
        let taken = renderer.layers_fx_mut().targets[0].take();
        assert!(taken.is_some());
        assert!(
            super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT).is_none(),
            "missing target on Disposition::Render must fail closed instead of skipping"
        );
        renderer.layers_fx_mut().targets[0] = taken;
    }

    #[test]
    fn capture_replay_layers_marks_unknown_spatial_mask_when_rendered_sig_is_none() {
        crate::install_fx_bootstrap();
        let Some((device, queue)) = test_device_and_queue() else {
            return;
        };
        let size = (128u32, 64u32);
        let hooks = Arc::new(TestHostHooks::default());
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        renderer.set_host_hooks(Some(hooks));
        renderer.set_cache_budget(16 * 1024 * 1024);
        let target = Offscreen::new(&device, size.0, size.1);
        let mut atlas = rune_text::Atlas::new();

        // Outer uncached layer wrapping a nested cached layer: `compute_layer_render_sig` returns
        // `None` and leaves `rendered_spatial_mask == [0; 4]`.
        let mut inner_cached =
            Instance::begin_layer([12.0, 12.0, 24.0, 24.0], NO_CLIP, LayerSpec::default());
        inner_cached.params[3] = 1.0;
        inner_cached.radii = crate::pack_u64_f32(7);
        inner_cached.uv = crate::pack_u64_f32(1);
        let nested = vec![
            Instance::begin_layer(
                [8.0, 8.0, 40.0, 40.0],
                NO_CLIP,
                LayerSpec { opacity: 0.5, ..Default::default() },
            ),
            inner_cached,
            rect_inst([14.0, 14.0, 16.0, 16.0], [1.0, 0.0, 0.0, 1.0]),
            Instance::end_layer(),
            Instance::end_layer(),
        ];
        renderer.prepare(&device, &queue, &mut atlas, &nested, size);
        submit_frame(&mut renderer, &device, &queue, &target);
        assert!(renderer.layers_fx().targets[0].as_ref().unwrap().rendered_sig.is_none());
        let entries = super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT)
            .expect("confirmed outer layer captures");
        assert!(
            matches!(
                entries.as_slice(),
                [ReplayLayerEntry::Composite { spatial_mask, .. }] if *spatial_mask == [u64::MAX; 4]
            ),
            "layer without rendered_sig must report conservative all-slots spatial_mask"
        );

        // Top-level `Disposition::Cached` also clears `rendered_sig` and must report `[u64::MAX; 4]`.
        let mut top_cached =
            Instance::begin_layer([8.0, 8.0, 40.0, 40.0], NO_CLIP, LayerSpec::default());
        top_cached.params[3] = 1.0;
        top_cached.radii = crate::pack_u64_f32(42);
        top_cached.uv = crate::pack_u64_f32(1);
        let cached_scene = vec![
            top_cached,
            rect_inst([10.0, 10.0, 20.0, 20.0], [0.0, 1.0, 0.0, 1.0]),
            Instance::end_layer(),
        ];
        renderer.prepare(&device, &queue, &mut atlas, &cached_scene, size);
        submit_frame(&mut renderer, &device, &queue, &target);
        let cached_ref = vec![top_cached, Instance::end_layer()];
        renderer.prepare(&device, &queue, &mut atlas, &cached_ref, size);
        submit_frame(&mut renderer, &device, &queue, &target);
        let entries = super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT)
            .expect("confirmed cached layer captures");
        assert!(matches!(
            entries.as_slice(),
            [ReplayLayerEntry::Composite { spatial_mask, .. }] if *spatial_mask == [u64::MAX; 4]
        ));

        // Uncached layer with a known spatial dependency fails closed once that slot moves.
        let mut nodes = [SpatialNode::IDENTITY; 2];
        nodes[1].offset = [0.0, 4.0];
        renderer.set_spatial_nodes(&nodes);
        let child = rect_inst([12.0, 12.0, 16.0, 16.0], [0.0, 0.0, 1.0, 1.0]).with_spatial_id(1);
        let sp_scene = vec![
            Instance::begin_layer(
                [8.0, 8.0, 40.0, 40.0],
                NO_CLIP,
                LayerSpec { opacity: 0.5, ..Default::default() },
            ),
            child,
            Instance::end_layer(),
        ];
        renderer.prepare(&device, &queue, &mut atlas, &sp_scene, size);
        submit_frame(&mut renderer, &device, &queue, &target);
        let entries = super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT)
            .expect("confirmed spatial layer captures");
        assert!(matches!(
            entries.as_slice(),
            [ReplayLayerEntry::Composite { spatial_mask: [2, 0, 0, 0], .. }]
        ));
        nodes[1].offset = [0.0, 12.0];
        renderer.set_spatial_nodes(&nodes);
        assert!(
            super::super::capture_replay_layers(&renderer, OFFSCREEN_FORMAT).is_none(),
            "stale spatial-node layer must fail closed before re-encode"
        );
    }

    #[test]
    fn unconfirmed_extra_passes_rechecks_skip_render_targets() {
        crate::install_fx_bootstrap();
        let Some((device, queue)) = test_device_and_queue() else {
            return;
        };
        let size = (128u32, 64u32);
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        renderer.set_host_hooks(Some(Arc::new(TestHostHooks::default())));
        let target = Offscreen::new(&device, size.0, size.1);
        let mut atlas = rune_text::Atlas::new();

        let scene = vec![
            Instance::begin_layer(
                [8.0, 8.0, 40.0, 40.0],
                NO_CLIP,
                LayerSpec { opacity: 0.5, ..Default::default() },
            ),
            glyph_inst([12.0, 12.0, 16.0, 16.0]),
            Instance::end_layer(),
        ];
        let promote_skip = |r: &mut Renderer, a: &mut rune_text::Atlas| {
            r.prepare(&device, &queue, a, &scene, size);
            submit_frame(r, &device, &queue, &target);
            r.prepare(&device, &queue, a, &scene, size);
            submit_frame(r, &device, &queue, &target);
            assert!(r.layers_fx().targets[0].as_ref().unwrap().skip_render);
            assert_eq!(r.layer_stats().extra_passes, 0);
            assert_eq!(crate::layers::rest::unconfirmed_extra_passes(r), 0);
        };

        promote_skip(&mut renderer, &mut atlas);
        renderer.layers.bump_atlas_content_gen();
        assert_eq!(renderer.layer_stats().extra_passes, 0);
        assert_eq!(
            crate::layers::rest::unconfirmed_extra_passes(&renderer),
            1,
            "atlas bump must fail closed even while skip_render is true"
        );

        promote_skip(&mut renderer, &mut atlas);
        renderer.layers_fx_mut().targets[0].as_mut().unwrap().encode_sync.invalidate();
        assert_eq!(renderer.layer_stats().extra_passes, 0);
        assert_eq!(
            crate::layers::rest::unconfirmed_extra_passes(&renderer),
            1,
            "invalidated encode_sync must fail closed even while skip_render is true"
        );

        promote_skip(&mut renderer, &mut atlas);
        renderer.layers_fx_mut().forget_descriptors();
        assert_eq!(renderer.layer_stats().extra_passes, 0);
        assert_eq!(
            crate::layers::rest::unconfirmed_extra_passes(&renderer),
            1,
            "forgotten descriptors must fail closed even while skip_render is true"
        );
    }
}