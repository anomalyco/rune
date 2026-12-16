//! Unit tests for native Metal steady-frame submission pooling (`SubmitPool`, `SubmitSlots`,
//! `Keep` slot recycling, `Rec` / `MTLRenderPassDescriptor` / `PassBindings` / `ViewRaw` reuse,
//! and idle trim cleanup).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::SharedTextureFence;
use crate::lazy_init::{Subresource, SubresourceRange};

use super::pool::{INLINE_SUBMIT_SLOTS, METAL_POOL_GAUGE, PoolStats, SubmitPool, SubmitSlots};
use super::submit::{Keep, SLOT_PENDING, TextureUses};

#[test]
fn submit_slots_inline_and_overflow_drain_and_trim_cleanly() {
    let mut slots = SubmitSlots::default();
    assert!(slots.is_empty());
    assert_eq!(slots.overflow_capacity(), 0);

    for i in 0..INLINE_SUBMIT_SLOTS {
        slots.push(Arc::new(std::sync::atomic::AtomicU64::new(i as u64)));
    }
    assert_eq!(slots.len(), INLINE_SUBMIT_SLOTS);
    assert_eq!(
        slots.overflow_capacity(),
        0,
        "up to INLINE_SUBMIT_SLOTS must stay inline with zero heap allocation"
    );

    // Pushing beyond INLINE_SUBMIT_SLOTS spills cleanly into overflow.
    for i in INLINE_SUBMIT_SLOTS..(INLINE_SUBMIT_SLOTS + 20) {
        slots.push(Arc::new(std::sync::atomic::AtomicU64::new(i as u64)));
    }
    assert_eq!(slots.len(), INLINE_SUBMIT_SLOTS + 20);
    assert!(slots.overflow_capacity() >= 20);

    slots.store_all(77);
    let mut drained = 0usize;
    slots.drain_each(|slot| {
        assert_eq!(slot.load(Ordering::Acquire), 77);
        drained += 1;
    });
    assert_eq!(drained, INLINE_SUBMIT_SLOTS + 20);
    assert!(slots.is_empty());

    slots.trim_overflow();
    assert_eq!(
        slots.overflow_capacity(),
        0,
        "spike overflow (> 16) must shrink to 0 on trim"
    );
}

#[test]
fn keep_submit_slot_recycles_on_steady_submits_and_never_reuses_fenced_slot() {
    let pool = SubmitPool::default();
    let uses = Arc::new(TextureUses::new());
    let mut keep = Keep::with_capacity(16);

    // Frame 1 allocates one SubmitSlot and reclaims it into `keep.spare_slot` after stamp_submit.
    keep.use_texture(&uses);
    keep.stamp_submit_with_pool(1, Some(&pool));
    let first_ptr = keep
        .spare_slot_ptr()
        .expect("uncontested slot must be reclaimed into Keep::spare_slot");
    keep.clear_with_pool(Some(&pool));
    assert_eq!(uses.active(), 0);
    assert_eq!(keep.spare_slot_ptr(), Some(first_ptr));

    // Steady frames 2..=10 reuse the exact same Arc<AtomicU64> with zero allocations.
    for serial in 2..=10u64 {
        keep.use_texture(&uses);
        keep.stamp_submit_with_pool(serial, Some(&pool));
        assert_eq!(
            keep.spare_slot_ptr(),
            Some(first_ptr),
            "frame {serial} must reuse the same SubmitSlot allocation"
        );
        keep.clear_with_pool(Some(&pool));
        assert_eq!(uses.active(), 0);
    }

    // When a SharedTextureFence captures the slot while encoding, stamp_submit must NOT recycle it
    // (otherwise resetting to SLOT_PENDING would corrupt the live fence).
    keep.use_texture(&uses);
    let mut fence = uses.capture_fence();
    // Hold a clone of the captured fence across the next allocation so the allocator cannot
    // legitimately reuse `first_ptr` after `fence` promotes to `Idle`.
    let held_fence = fence.clone();
    assert!(matches!(fence, SharedTextureFence::PendingEncode { .. }));
    keep.stamp_submit_with_pool(20, Some(&pool));
    assert_eq!(
        keep.spare_slot_ptr(),
        None,
        "fenced slot must not be recycled while fence holds a reference"
    );
    assert_eq!(pool.stats().submit_slots, 0);
    assert!(!uses.is_fence_complete(19, &mut fence));
    assert_eq!(fence, SharedTextureFence::Submission(20));
    assert!(uses.is_fence_complete(20, &mut fence));
    assert_eq!(fence, SharedTextureFence::Idle);
    keep.clear_with_pool(Some(&pool));
    assert_eq!(uses.active(), 0);

    // Unsubmitted cancellation without a live fence also recycles its slot cleanly.
    keep.use_texture(&uses);
    keep.clear_with_pool(Some(&pool));
    assert_eq!(uses.active(), 0);
    let cancel_ptr = keep
        .spare_slot_ptr()
        .expect("uncontested cancelled slot must be reclaimed");
    assert_ne!(cancel_ptr, first_ptr);
    drop(held_fence);

    // Unsubmitted cancellation WITH a live fence must NOT recycle the slot.
    keep.use_texture(&uses);
    let mut cancel_fence = uses.capture_fence();
    keep.clear_with_pool(Some(&pool));
    assert_eq!(keep.spare_slot_ptr(), None);
    assert!(uses.is_fence_complete(20, &mut cancel_fence));
    assert_eq!(cancel_fence, SharedTextureFence::Idle);
    assert_eq!(uses.active(), 0);
}

#[test]
fn multi_pass_append_returns_extra_submit_slots_to_pool_and_trim_releases_all() {
    let pool = SubmitPool::default();
    let uses = Arc::new(TextureUses::new());

    let mut enc_keep = Keep::with_capacity(16);
    let mut pass_a = Keep::with_capacity(16);
    let mut pass_b = Keep::with_capacity(16);

    pass_a.use_texture(&uses);
    pass_b.use_texture(&uses);
    enc_keep.append(&mut pass_a);
    enc_keep.append(&mut pass_b);
    assert_eq!(uses.active(), 2);

    enc_keep.stamp_submit_with_pool(42, Some(&pool));
    assert!(enc_keep.spare_slot_ptr().is_some());
    assert_eq!(
        pool.stats().submit_slots,
        1,
        "extra merged slot must return to device SubmitPool"
    );

    let pooled = pool
        .take_submit_slot()
        .expect("pooled submit slot must be available");
    assert_eq!(pooled.load(Ordering::Acquire), SLOT_PENDING);
    assert_eq!(pool.stats().submit_slots, 0);

    pool.recycle_submit_slot(pooled);
    assert_eq!(pool.stats().submit_slots, 1);

    pool.trim();
    assert_eq!(pool.stats(), PoolStats::default());

    enc_keep.clear_with_pool(Some(&pool));
    assert_eq!(uses.active(), 0);
}

#[test]
fn submit_pool_recycles_pass_bindings_and_pending_scratch_and_releases_on_trim() {
    let pool = SubmitPool::default();

    let mut bindings = pool.take_pass_bindings();
    bindings.set_immediates(0, &[1, 2, 3, 4]);
    pool.recycle_pass_bindings(bindings);
    assert_eq!(pool.stats().pass_bindings, 1);

    let reused = pool.take_pass_bindings();
    assert_eq!(pool.stats().pass_bindings, 0);
    pool.recycle_pass_bindings(reused);
    assert_eq!(pool.stats().pass_bindings, 1);

    // Pending-op scratch Vecs retain steady capacity across recycles and drop spikes (> 256).
    let mut inits: Vec<(Arc<super::resource::TextureRaw>, SubresourceRange)> =
        Vec::with_capacity(8);
    let init_ptr = inits.as_ptr();
    pool.recycle_pending_inits(inits);
    assert_eq!(pool.stats().pending_inits, 1);
    inits = pool.take_pending_inits();
    assert_eq!(inits.as_ptr(), init_ptr);
    assert_eq!(inits.capacity(), 8);
    pool.recycle_pending_inits(inits);

    let spike_zeroes: Vec<(Arc<super::resource::TextureRaw>, SubresourceRange)> =
        Vec::with_capacity(512);
    pool.recycle_pending_cpu_zeroes(spike_zeroes);
    assert_eq!(
        pool.stats().pending_cpu_zeroes,
        0,
        "spike-capacity (> 256) pending vec must be dropped instead of parked"
    );

    let discards: Vec<(Arc<super::resource::TextureRaw>, Subresource)> = Vec::with_capacity(4);
    let discard_ptr = discards.as_ptr();
    pool.recycle_pending_discards(discards);
    assert_eq!(pool.stats().pending_discards, 1);
    let reused_discards = pool.take_pending_discards();
    assert_eq!(reused_discards.as_ptr(), discard_ptr);
    pool.recycle_pending_discards(reused_discards);

    assert_eq!(METAL_POOL_GAUGE.name(), "rune.gpu.metal.pool");
    assert_eq!(METAL_POOL_GAUGE.kind(), procwatch::GaugeKind::Heap);
    if procwatch::gauges_enabled() {
        assert!(
            pool.gauge_bytes() > 0,
            "pooled scratch must be accounted on rune.gpu.metal.pool"
        );
        assert!(METAL_POOL_GAUGE.get() >= pool.gauge_bytes() as i64);
    }

    pool.trim();
    assert_eq!(pool.stats(), PoolStats::default());
    assert_eq!(pool.gauge_bytes(), 0, "trim must zero rune.gpu.metal.pool lease");
    drop(pool);
    assert!(
        METAL_POOL_GAUGE.get() >= 0,
        "rune.gpu.metal.pool must never underflow"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn steady_metal_frames_reuse_rec_pass_descriptor_bindings_and_views_and_trim_on_idle() {
    use super::custom_test::{clear, gpu};
    use super::device::MetalDevice;
    use super::resource::MetalView;

    let (device, queue) = gpu();
    let shared = device.as_custom::<MetalDevice>().unwrap().shared.clone();
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pool steady target"),
        size: wgpu::Extent3d {
            width: 32,
            height: 32,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });

    // Warmup frame populates Rec, MTLRenderPassDescriptor, PassBindings, and ViewRaw pools.
    let first_view_ptr = {
        let view = target.create_view(&Default::default());
        let ptr = Arc::as_ptr(&view.as_custom::<MetalView>().unwrap().raw).addr();
        let mut encoder = device.create_command_encoder(&Default::default());
        drop(clear(&mut encoder, &view));
        let index = queue.submit([encoder.finish()]);
        drop(view);
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            })
            .unwrap();
        ptr
    };

    let after_warmup = shared.pool.stats();
    assert_eq!(after_warmup.recs, 1, "encoder Rec must return to pool");
    assert_eq!(
        after_warmup.render_pass_descs, 1,
        "MTLRenderPassDescriptor must return to pool"
    );
    assert_eq!(
        after_warmup.pass_bindings, 1,
        "PassBindings must return to pool"
    );
    assert_eq!(
        after_warmup.views, 1,
        "retired transient ViewRaw shell must return to pool"
    );

    // Steady subsequent frames reuse the exact same ViewRaw Arc and keep pool occupancy bounded.
    for _ in 0..8 {
        let view = target.create_view(&Default::default());
        let ptr = Arc::as_ptr(&view.as_custom::<MetalView>().unwrap().raw).addr();
        assert_eq!(
            ptr, first_view_ptr,
            "steady frame must reuse recycled ViewRaw Arc allocation"
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        drop(clear(&mut encoder, &view));
        let index = queue.submit([encoder.finish()]);
        drop(view);
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            })
            .unwrap();
    }
    assert_eq!(shared.pool.stats(), after_warmup);

    // Idle wait (submission_index: None) trims every pooled shell back to zero.
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(
        shared.pool.stats(),
        PoolStats::default(),
        "idle wait must trim all pooled steady-frame shells"
    );
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[test]
fn pooled_render_pass_descriptor_resets_all_objc_attachments_and_releases_targets() {
    use objc2_metal::{MTLCounterDontSample, MTLLoadAction, MTLStoreAction};

    use super::device::MetalDevice;
    use super::resource::{MetalTexture, MetalView};

    let adapter = rune_core::task::block_on(super::custom_test::instance().request_adapter(&Default::default())).unwrap();
    let ts_feature = adapter.features() & wgpu::Features::TIMESTAMP_QUERY;
    let (device, queue) = rune_core::task::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: ts_feature,
        ..Default::default()
    }))
    .unwrap();
    let shared = device.as_custom::<MetalDevice>().unwrap().shared.clone();
    let has_timestamps = !ts_feature.is_empty() && shared.counter_caps.timestamp_stage;

    let msaa_color = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pool reset msaa color"),
        size: wgpu::Extent3d {
            width: 16,
            height: 16,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 4,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let resolve_color = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pool reset resolve color"),
        size: wgpu::Extent3d {
            width: 16,
            height: 16,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let depth_stencil = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pool reset depth stencil"),
        size: wgpu::Extent3d {
            width: 16,
            height: 16,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 4,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth24PlusStencil8,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let occlusion_qs = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("pool reset occlusion"),
        ty: wgpu::QueryType::Occlusion,
        count: 1,
    });
    let timestamp_qs = has_timestamps.then(|| {
        device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("pool reset timestamps"),
            ty: wgpu::QueryType::Timestamp,
            count: 2,
        })
    });

    let msaa_view = msaa_color.create_view(&Default::default());
    let resolve_view = resolve_color.create_view(&Default::default());
    let ds_view = depth_stencil.create_view(&Default::default());
    let ds_tex_weak = Arc::downgrade(&depth_stencil.as_custom::<MetalTexture>().unwrap().raw);
    let ds_view_weak = Arc::downgrade(&ds_view.as_custom::<MetalView>().unwrap().raw);

    // Pass 1 exercises color + MSAA resolve + depth + stencil + occlusion + optional timestamps.
    let mut enc1 = device.create_command_encoder(&Default::default());
    {
        let ts_writes = timestamp_qs.as_ref().map(|qs| wgpu::RenderPassTimestampWrites {
            query_set: qs,
            beginning_of_pass_write_index: Some(0),
            end_of_pass_write_index: Some(1),
        });
        let _pass = enc1.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("full attachments"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &msaa_view,
                resolve_target: Some(&resolve_view),
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLUE),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &ds_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0),
                    store: wgpu::StoreOp::Discard,
                }),
            }),
            timestamp_writes: ts_writes,
            occlusion_query_set: Some(&occlusion_qs),
            multiview_mask: None,
        });
    }
    let idx1 = queue.submit([enc1.finish()]);
    drop((ds_view, depth_stencil, msaa_view, msaa_color, occlusion_qs, timestamp_qs));
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(idx1),
            timeout: None,
        })
        .unwrap();

    // Pooled descriptor must have cleared every Objective-C attachment property before parking.
    assert_eq!(shared.pool.stats().render_pass_descs, 1);
    assert_eq!(
        ds_tex_weak.strong_count(),
        0,
        "pooled descriptor must not retain depth-stencil MTLTexture"
    );
    assert_eq!(
        ds_view_weak.strong_count(),
        0,
        "retired depth-stencil view must drop cleanly"
    );
    {
        let lease = shared.pool.lease_render_pass_desc();
        let d = lease.raw();
        // SAFETY: index 0 always exists on `MTLRenderPassDescriptor::colorAttachments`.
        let color0 = unsafe { d.colorAttachments().objectAtIndexedSubscript(0) };
        assert!(color0.texture().is_none(), "color[0].texture must be nil");
        assert!(color0.resolveTexture().is_none(), "color[0].resolveTexture must be nil");
        assert_eq!(color0.level(), 0);
        assert_eq!(color0.slice(), 0);
        assert_eq!(color0.depthPlane(), 0);
        assert_eq!(color0.loadAction(), MTLLoadAction::DontCare);
        assert_eq!(color0.storeAction(), MTLStoreAction::DontCare);

        let depth_att = d.depthAttachment();
        assert!(depth_att.texture().is_none(), "depthAttachment.texture must be nil");
        assert_eq!(depth_att.loadAction(), MTLLoadAction::DontCare);
        assert_eq!(depth_att.storeAction(), MTLStoreAction::DontCare);

        let stencil_att = d.stencilAttachment();
        assert!(stencil_att.texture().is_none(), "stencilAttachment.texture must be nil");
        assert_eq!(stencil_att.loadAction(), MTLLoadAction::DontCare);
        assert_eq!(stencil_att.storeAction(), MTLStoreAction::DontCare);

        assert!(
            d.visibilityResultBuffer().is_none(),
            "visibilityResultBuffer must be nil"
        );
        if has_timestamps {
            // SAFETY: attachment 0 always exists on `MTLRenderPassDescriptor::sampleBufferAttachments`.
            let sample0 = unsafe { d.sampleBufferAttachments().objectAtIndexedSubscript(0) };
            assert!(
                sample0.sampleBuffer().is_none(),
                "sampleBufferAttachments[0].sampleBuffer must be nil"
            );
            assert_eq!(sample0.startOfVertexSampleIndex(), MTLCounterDontSample);
            assert_eq!(sample0.endOfVertexSampleIndex(), MTLCounterDontSample);
            assert_eq!(sample0.startOfFragmentSampleIndex(), MTLCounterDontSample);
            assert_eq!(sample0.endOfFragmentSampleIndex(), MTLCounterDontSample);
        }
    }

    // Pass 2 reuses the same pooled descriptor for a plain 1x color-only pass with zero Metal errors.
    let mut enc2 = device.create_command_encoder(&Default::default());
    {
        let _pass = enc2.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("color-only reuse"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &resolve_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::GREEN),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }
    let idx2 = queue.submit([enc2.finish()]);
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(idx2),
            timeout: None,
        })
        .unwrap();
    assert_eq!(shared.pool.stats().render_pass_descs, 1);
}