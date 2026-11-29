use super::dmabuf_barrier::{
    AccessMask, BarrierSpec, ExternalQueueFamily, ImageLayout, MemoryBarrierSpec, PipelineStage,
    TransferPhase, VK_QUEUE_FAMILY_EXTERNAL, VK_QUEUE_FAMILY_FOREIGN_EXT, dedup_handles,
};

fn access_valid_for_stage(stage: PipelineStage, access: AccessMask) -> bool {
    match (stage, access) {
        (_, AccessMask::None) => true,
        (PipelineStage::TopOfPipe | PipelineStage::BottomOfPipe, _) => false,
        (PipelineStage::Transfer, AccessMask::TransferRead) => true,
        (PipelineStage::Transfer, _) => false,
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
    for external in [ExternalQueueFamily::Foreign, ExternalQueueFamily::ExternalFallback] {
        for phase in [TransferPhase::Acquire, TransferPhase::Release] {
            let spec = BarrierSpec::plan(phase, external, 3);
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

#[test]
fn dedup_handles_preserves_order_and_collapses_duplicate_batch_images() {
    assert_eq!(dedup_handles::<u64>(&[]), Vec::<u64>::new());
    assert_eq!(dedup_handles(&[7_u64]), vec![7]);
    assert_eq!(dedup_handles(&[10_u64, 20, 10, 30, 20, 40]), vec![10, 20, 30, 40]);
}
