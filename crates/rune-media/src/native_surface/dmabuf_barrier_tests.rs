use super::dmabuf_barrier::{
    AccessMask, BarrierSpec, CacheLookup, DmabufSlotRing, ExternalQueueFamily, ImageLayout,
    MemoryBarrierSpec, PipelineStage, ReadTarget, TransferPhase, VK_QUEUE_FAMILY_EXTERNAL,
    VK_QUEUE_FAMILY_FOREIGN_EXT, dedup_handles,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

fn access_valid_for_stage(stage: PipelineStage, access: AccessMask) -> bool {
    match (stage, access) {
        (_, AccessMask::None) => true,
        (PipelineStage::TopOfPipe | PipelineStage::BottomOfPipe, _) => false,
        (PipelineStage::Transfer, AccessMask::TransferRead) => true,
        (PipelineStage::Transfer, _) => false,
        (PipelineStage::FragmentShader, AccessMask::ShaderRead) => true,
        (PipelineStage::FragmentShader, _) => false,
        (PipelineStage::AllCommands, _) => true,
    }
}

#[test]
fn queue_family_selection_prefers_foreign_ext_and_falls_back_to_external() {
    assert_eq!(VK_QUEUE_FAMILY_EXTERNAL, 0xFFFF_FFFE);
    assert_eq!(VK_QUEUE_FAMILY_FOREIGN_EXT, 0xFFFF_FFFD);

    let foreign = ExternalQueueFamily::from_extension_support(true);
    assert_eq!(foreign, ExternalQueueFamily::Foreign);
    assert_eq!(foreign.raw(), VK_QUEUE_FAMILY_FOREIGN_EXT);

    let fallback = ExternalQueueFamily::from_extension_support(false);
    assert_eq!(fallback, ExternalQueueFamily::ExternalFallback);
    assert_eq!(fallback.raw(), VK_QUEUE_FAMILY_EXTERNAL);
}

#[test]
fn foreign_acquire_and_release_barriers_round_trip_ownership_and_layout() {
    let qfi = 2;
    let acquire = BarrierSpec::plan(TransferPhase::Acquire, ExternalQueueFamily::Foreign, qfi);
    let release = BarrierSpec::plan(TransferPhase::Release, ExternalQueueFamily::Foreign, qfi);

    assert_eq!(
        acquire,
        BarrierSpec {
            src_stage: PipelineStage::TopOfPipe,
            dst_stage: PipelineStage::Transfer,
            src_access: AccessMask::None,
            dst_access: AccessMask::TransferRead,
            old_layout: ImageLayout::General,
            new_layout: ImageLayout::TransferSrcOptimal,
            src_queue_family: VK_QUEUE_FAMILY_FOREIGN_EXT,
            dst_queue_family: qfi,
            memory_barrier: None,
        }
    );
    assert_eq!(
        release,
        BarrierSpec {
            src_stage: PipelineStage::Transfer,
            dst_stage: PipelineStage::BottomOfPipe,
            src_access: AccessMask::TransferRead,
            dst_access: AccessMask::None,
            old_layout: ImageLayout::TransferSrcOptimal,
            new_layout: ImageLayout::General,
            src_queue_family: qfi,
            dst_queue_family: VK_QUEUE_FAMILY_FOREIGN_EXT,
            memory_barrier: None,
        }
    );
    assert_eq!(acquire.new_layout, release.old_layout);
    assert_eq!(release.new_layout, acquire.old_layout);
    assert_eq!(acquire.dst_queue_family, release.src_queue_family);
    assert_eq!(acquire.src_queue_family, release.dst_queue_family);
}

#[test]
fn direct_sample_foreign_and_external_barriers_round_trip_shader_read_layout() {
    let qfi = 1;
    let acq_foreign = BarrierSpec::plan_for(
        TransferPhase::Acquire,
        ReadTarget::DirectSample,
        ExternalQueueFamily::Foreign,
        qfi,
    );
    let rel_foreign = BarrierSpec::plan_for(
        TransferPhase::Release,
        ReadTarget::DirectSample,
        ExternalQueueFamily::Foreign,
        qfi,
    );
    assert_eq!(
        acq_foreign,
        BarrierSpec {
            src_stage: PipelineStage::TopOfPipe,
            dst_stage: PipelineStage::AllCommands,
            src_access: AccessMask::None,
            dst_access: AccessMask::ShaderRead,
            old_layout: ImageLayout::General,
            new_layout: ImageLayout::ShaderReadOnlyOptimal,
            src_queue_family: VK_QUEUE_FAMILY_FOREIGN_EXT,
            dst_queue_family: qfi,
            memory_barrier: None,
        }
    );
    assert_eq!(
        rel_foreign,
        BarrierSpec {
            src_stage: PipelineStage::AllCommands,
            dst_stage: PipelineStage::BottomOfPipe,
            src_access: AccessMask::ShaderRead,
            dst_access: AccessMask::None,
            old_layout: ImageLayout::ShaderReadOnlyOptimal,
            new_layout: ImageLayout::General,
            src_queue_family: qfi,
            dst_queue_family: VK_QUEUE_FAMILY_FOREIGN_EXT,
            memory_barrier: None,
        }
    );

    let acq_ext = BarrierSpec::plan_for(
        TransferPhase::Acquire,
        ReadTarget::DirectSample,
        ExternalQueueFamily::ExternalFallback,
        qfi,
    );
    let rel_ext = BarrierSpec::plan_for(
        TransferPhase::Release,
        ReadTarget::DirectSample,
        ExternalQueueFamily::ExternalFallback,
        qfi,
    );
    assert_eq!(acq_ext.old_layout, ImageLayout::General);
    assert_eq!(acq_ext.new_layout, ImageLayout::ShaderReadOnlyOptimal);
    assert_eq!(acq_ext.src_queue_family, VK_QUEUE_FAMILY_EXTERNAL);
    assert_eq!(acq_ext.dst_queue_family, qfi);
    assert_eq!(
        acq_ext.memory_barrier,
        Some(MemoryBarrierSpec {
            src_access: AccessMask::MemoryWrite,
            dst_access: AccessMask::ShaderRead,
        })
    );
    assert_eq!(rel_ext.old_layout, ImageLayout::ShaderReadOnlyOptimal);
    assert_eq!(rel_ext.new_layout, ImageLayout::General);
    assert_eq!(rel_ext.src_queue_family, qfi);
    assert_eq!(rel_ext.dst_queue_family, VK_QUEUE_FAMILY_EXTERNAL);
    assert_eq!(
        rel_ext.memory_barrier,
        Some(MemoryBarrierSpec {
            src_access: AccessMask::ShaderRead,
            dst_access: AccessMask::MemoryReadWrite,
        })
    );
}

#[test]
fn external_fallback_emits_memory_barriers_for_cache_invalidation_and_flush() {
    let qfi = 0;
    let acquire = BarrierSpec::plan(TransferPhase::Acquire, ExternalQueueFamily::ExternalFallback, qfi);
    let release = BarrierSpec::plan(TransferPhase::Release, ExternalQueueFamily::ExternalFallback, qfi);

    assert_eq!(acquire.src_queue_family, VK_QUEUE_FAMILY_EXTERNAL);
    assert_eq!(acquire.dst_queue_family, qfi);
    assert_eq!(acquire.src_stage, PipelineStage::AllCommands);
    assert_eq!(acquire.dst_stage, PipelineStage::Transfer);
    assert_eq!(
        acquire.memory_barrier,
        Some(MemoryBarrierSpec {
            src_access: AccessMask::MemoryWrite,
            dst_access: AccessMask::TransferRead,
        })
    );

    assert_eq!(release.src_queue_family, qfi);
    assert_eq!(release.dst_queue_family, VK_QUEUE_FAMILY_EXTERNAL);
    assert_eq!(release.src_stage, PipelineStage::Transfer);
    assert_eq!(release.dst_stage, PipelineStage::AllCommands);
    assert_eq!(
        release.memory_barrier,
        Some(MemoryBarrierSpec {
            src_access: AccessMask::TransferRead,
            dst_access: AccessMask::MemoryReadWrite,
        })
    );
}

#[test]
fn all_planned_barriers_satisfy_vulkan_stage_access_rules() {
    for target in [ReadTarget::TransferSrc, ReadTarget::DirectSample] {
        for external in [ExternalQueueFamily::Foreign, ExternalQueueFamily::ExternalFallback] {
            for phase in [TransferPhase::Acquire, TransferPhase::Release] {
                let spec = BarrierSpec::plan_for(phase, target, external, 3);
                assert!(
                    access_valid_for_stage(spec.src_stage, spec.src_access),
                    "invalid image src_access {spec:?}"
                );
                assert!(
                    access_valid_for_stage(spec.dst_stage, spec.dst_access),
                    "invalid image dst_access {spec:?}"
                );
                if let Some(mem) = spec.memory_barrier {
                    assert!(
                        access_valid_for_stage(spec.src_stage, mem.src_access),
                        "invalid memory src_access {spec:?}"
                    );
                    assert!(
                        access_valid_for_stage(spec.dst_stage, mem.dst_access),
                        "invalid memory dst_access {spec:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn dedup_handles_preserves_order_and_collapses_duplicate_batch_images() {
    assert_eq!(dedup_handles::<u64>(&[]), Vec::<u64>::new());
    assert_eq!(dedup_handles(&[7_u64]), vec![7]);
    assert_eq!(dedup_handles(&[10_u64, 20, 10, 30, 20, 40]), vec![10, 20, 30, 40]);
}

#[derive(Clone, Debug)]
struct TrackedTexture {
    id: u32,
    _drop_cb: Arc<DropCounter>,
}

#[derive(Debug)]
struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn direct_sample_slot_ring_reuses_idle_buffers_guards_in_flight_and_evicts_safely() {
    let drops = Arc::new(AtomicUsize::new(0));
    let mk_tex = |id: u32| TrackedTexture { id, _drop_cb: Arc::new(DropCounter(drops.clone())) };

    let mut ring: DmabufSlotRing<u32, TrackedTexture> = DmabufSlotRing::new(3, 1000);
    let b0 = Arc::new(0u32);
    let b1 = Arc::new(1u32);
    let b2 = Arc::new(2u32);
    let b3 = Arc::new(3u32);

    // Miss -> insert returns a lease.
    assert!(matches!(ring.lookup(&b0), CacheLookup::Miss));
    let lease0 = ring.insert(&b0, 300, mk_tex(10)).expect("insert b0");
    assert_eq!(ring.len(), 1);
    assert_eq!(ring.total_bytes_for_test(), 300);

    // Concurrent lookup of an active leased buffer returns InUse (forces one-shot bypass).
    assert!(matches!(ring.lookup(&b0), CacheLookup::InUse));

    // Once the lease drops, lookup hits and reuses the exact cached texture without reallocating.
    drop(lease0);
    let lease0_b = match ring.lookup(&b0) {
        CacheLookup::Hit { value, lease } => {
            assert_eq!(value.id, 10);
            lease
        }
        other => panic!("expected cache hit, got {other:?}"),
    };
    let lease1 = ring.insert(&b1, 300, mk_tex(20)).expect("insert b1");
    let lease2 = ring.insert(&b2, 300, mk_tex(30)).expect("insert b2");
    assert_eq!(ring.len(), 3);

    // When all 3 slots are actively leased, inserting a 4th returns None without evicting any
    // in-flight slot (safe one-shot fallback).
    assert!(ring.insert(&b3, 300, mk_tex(40)).is_none());
    assert_eq!(ring.len(), 3);
    assert_eq!(drops.load(Ordering::SeqCst), 1, "rejected one-shot texture drops immediately");

    // Releasing b0 (oldest) allows b3 to evict b0 (LRU) while keeping leased b1 and b2 intact.
    drop(lease0_b);
    let lease3 = ring.insert(&b3, 300, mk_tex(41)).expect("evicts idle LRU b0");
    assert_eq!(ring.len(), 3);
    assert_eq!(drops.load(Ordering::SeqCst), 2, "evicted b0 drop callback fired");
    assert!(matches!(ring.lookup(&b0), CacheLookup::Miss));
    assert!(matches!(ring.lookup(&b1), CacheLookup::InUse));
    assert!(matches!(ring.lookup(&b2), CacheLookup::InUse));
    assert!(matches!(ring.lookup(&b3), CacheLookup::InUse));

    // Byte budget eviction: release b1 and b2, then insert a 600-byte buffer (300 + 600 <= 1000
    // after evicting both idle entries; leased b3 stays protected).
    drop(lease1);
    drop(lease2);
    let b4 = Arc::new(4u32);
    let lease4 = ring.insert(&b4, 600, mk_tex(50)).expect("evicts idle slots to fit byte budget");
    assert_eq!(ring.len(), 2);
    assert_eq!(ring.total_bytes_for_test(), 900);
    assert_eq!(drops.load(Ordering::SeqCst), 4);

    // Dropping producer Arc while still leased keeps the entry until the lease drops; once the
    // lease also drops, `purge_dead` destroys the cached texture (no reference cycle).
    drop(b4);
    assert!(!ring.purge_dead(), "leased entry must not purge while GPU submission holds lease");
    drop(lease4);
    assert!(ring.purge_dead(), "dead unleased producer buffer purges promptly");
    assert_eq!(ring.len(), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 5);

    drop(lease3);
    drop(b3);
    assert!(ring.purge_dead());
    assert_eq!(ring.len(), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 6);

    // Single oversized buffer (> max_bytes) still caches when the ring is empty.
    let giant = Arc::new(99u32);
    let giant_lease = ring.insert(&giant, 5000, mk_tex(99)).expect("empty ring accepts oversized");
    assert_eq!(ring.len(), 1);
    drop(giant_lease);
}

#[test]
fn direct_sample_release_order_drops_texture_and_lease_before_on_read() {
    struct LogDrop {
        tag: &'static str,
        events: Arc<Mutex<Vec<&'static str>>>,
    }
    impl Drop for LogDrop {
        fn drop(&mut self) {
            self.events.lock().unwrap().push(self.tag);
        }
    }
    struct DirectBinding {
        _texture: LogDrop,
        _lease: (LogDrop, Arc<()>),
        sampled: bool,
    }
    struct MockFrameState {
        direct: Option<DirectBinding>,
        on_read: Option<Box<dyn FnOnce(Result<(), String>) + Send>>,
    }
    impl Drop for MockFrameState {
        fn drop(&mut self) {
            let direct = self.direct.take();
            let was_sampled = direct.as_ref().is_some_and(|d| d.sampled);
            drop(direct);
            if was_sampled && let Some(f) = self.on_read.take() {
                f(Ok(()));
            }
        }
    }

    let events = Arc::new(Mutex::new(Vec::new()));
    let mut ring: DmabufSlotRing<u32, u32> = DmabufSlotRing::new(4, 4096);
    let buf = Arc::new(1u32);
    let lease = ring.insert(&buf, 256, 7).expect("insert");
    let weak_lease = Arc::downgrade(&lease);

    // Sampled direct frame: texture drops first, lease drops second (slot becomes idle), then
    // on_read(Ok(())) runs strictly afterward.
    let ev = events.clone();
    let weak_check = weak_lease.clone();
    let frame = MockFrameState {
        direct: Some(DirectBinding {
            _texture: LogDrop { tag: "texture", events: events.clone() },
            _lease: (LogDrop { tag: "lease", events: events.clone() }, lease),
            sampled: true,
        }),
        on_read: Some(Box::new(move |res| {
            assert!(res.is_ok());
            assert_eq!(
                weak_check.strong_count(),
                0,
                "cache lease must already be released before on_read notifies producer"
            );
            ev.lock().unwrap().push("on_read");
        })),
    };
    drop(frame);
    assert_eq!(*events.lock().unwrap(), vec!["texture", "lease", "on_read"]);
    assert!(matches!(ring.lookup(&buf), CacheLookup::Hit { value: 7, .. }));

    // Unsampled direct frame (e.g. prepared then discarded before submit): releases texture and
    // lease cleanly without falsely calling on_read(Ok(())).
    let events2 = Arc::new(Mutex::new(Vec::new()));
    let buf2 = Arc::new(2u32);
    let lease2 = ring.insert(&buf2, 256, 8).expect("insert 2");
    let ev2 = events2.clone();
    let unsampled = MockFrameState {
        direct: Some(DirectBinding {
            _texture: LogDrop { tag: "texture", events: events2.clone() },
            _lease: (LogDrop { tag: "lease", events: events2.clone() }, lease2),
            sampled: false,
        }),
        on_read: Some(Box::new(move |_| {
            ev2.lock().unwrap().push("on_read");
        })),
    };
    drop(unsampled);
    assert_eq!(*events2.lock().unwrap(), vec!["texture", "lease"]);
}
