use core::time::Duration;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ash::vk::{self, Handle as _};

use super::fixup::{FixupTransition, plan_batch_layout_fixups};
use super::{RetainedObject, RetainedResources, SubmitSignal, VulkanSync};
use crate::types::{DeviceDescriptor, InstanceFlags, PowerPreference};
use crate::vulkan::device::{ImageAccessState, TimelineSource};
use crate::vulkan::swapchain::SwapchainRetired;
use crate::vulkan::{VulkanInstance, lock_unpoison, state_for_layout};

fn make_transition(
    tex_key: usize,
    raw_img: u64,
    mip: u32,
    layer: u32,
    assumed_initial: ImageAccessState,
    final_state: ImageAccessState,
) -> FixupTransition {
    FixupTransition {
        tex_key,
        image: vk::Image::from_raw(raw_img),
        aspect_mask: vk::ImageAspectFlags::COLOR,
        mip,
        layer,
        assumed_initial,
        final_state,
    }
}

#[test]
fn fixup_assumed_undefined_never_emits_image_barrier_to_undefined() {
    let cur_color = state_for_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    let dst_transfer = state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);
    let batches = vec![vec![make_transition(
        1,
        0x100,
        0,
        0,
        ImageAccessState::UNDEFINED,
        dst_transfer,
    )]];

    let plans = plan_batch_layout_fixups(&batches, |_, _, _| cur_color);
    assert_eq!(plans.len(), 1);
    assert!(
        plans[0].image_barriers.is_empty(),
        "must never emit VkImageMemoryBarrier with newLayout = UNDEFINED"
    );
    assert_eq!(plans[0].memory_barriers.len(), 1);
    let mb = plans[0].memory_barriers[0];
    assert_eq!(mb.src_stage, vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT);
    assert_eq!(mb.dst_stage, vk::PipelineStageFlags::ALL_COMMANDS);
    assert_eq!(mb.barrier.src_access_mask, cur_color.access);
    assert_eq!(
        mb.barrier.dst_access_mask,
        vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE
    );
}

#[test]
fn fixup_assumed_undefined_handles_empty_stage_and_clean_undefined() {
    let empty_stage_read = ImageAccessState {
        layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        stage: vk::PipelineStageFlags::empty(),
        access: vk::AccessFlags::SHADER_READ,
    };
    let dst = state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);

    let plans = plan_batch_layout_fixups(
        &[vec![make_transition(1, 0x101, 0, 0, ImageAccessState::UNDEFINED, dst)]],
        |_, _, _| empty_stage_read,
    );
    assert!(plans[0].image_barriers.is_empty());
    assert_eq!(plans[0].memory_barriers.len(), 1);
    assert_eq!(plans[0].memory_barriers[0].src_stage, vk::PipelineStageFlags::TOP_OF_PIPE);
    assert_eq!(plans[0].memory_barriers[0].barrier.src_access_mask, vk::AccessFlags::SHADER_READ);

    let clean_plans = plan_batch_layout_fixups(
        &[vec![make_transition(2, 0x102, 0, 0, ImageAccessState::UNDEFINED, dst)]],
        |_, _, _| ImageAccessState::UNDEFINED,
    );
    assert!(clean_plans[0].is_empty());
}

#[test]
fn fixup_interleaved_batch_advances_working_state_between_command_buffers() {
    let color = state_for_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    let sampled = state_for_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    let xfer_src = state_for_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL);

    let mut initial = HashMap::new();
    initial.insert((42usize, 0u32, 0u32), ImageAccessState::UNDEFINED);
    let mut snapshot_calls = 0usize;

    let batches = vec![
        // cb0: UNDEFINED -> COLOR_ATTACHMENT_OPTIMAL (write)
        vec![make_transition(42, 0x200, 0, 0, ImageAccessState::UNDEFINED, color)],
        // cb1: assumed SHADER_READ_ONLY_OPTIMAL -> TRANSFER_SRC_OPTIMAL (needs interleaved fixup after cb0)
        vec![make_transition(42, 0x200, 0, 0, sampled, xfer_src)],
        // cb2: assumed TRANSFER_SRC_OPTIMAL -> SHADER_READ_ONLY_OPTIMAL (matches cb1's read-only final state)
        vec![make_transition(42, 0x200, 0, 0, xfer_src, sampled)],
    ];

    let plans = plan_batch_layout_fixups(&batches, |_, _, tr| {
        snapshot_calls += 1;
        initial.get(&(tr.tex_key, tr.mip, tr.layer)).copied().unwrap_or(ImageAccessState::UNDEFINED)
    });

    assert_eq!(snapshot_calls, 1, "working map must lazily seed each subresource once");
    assert_eq!(plans.len(), 3);
    assert!(plans[0].is_empty(), "cb0 starts cleanly from global UNDEFINED");

    assert!(plans[1].memory_barriers.is_empty());
    assert_eq!(plans[1].image_barriers.len(), 1);
    let b1 = plans[1].image_barriers[0];
    assert_eq!(b1.src_stage, color.stage);
    assert_eq!(b1.dst_stage, sampled.stage);
    assert_eq!(b1.barrier.old_layout, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    assert_eq!(b1.barrier.new_layout, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    assert_eq!(b1.barrier.src_access_mask, color.access);
    assert_eq!(b1.barrier.dst_access_mask, sampled.access);

    assert!(plans[2].is_empty(), "cb2 matches cb1's read-only TRANSFER_SRC_OPTIMAL state");
}

#[test]
fn fixup_interleaved_batch_handles_same_layout_write_hazard_and_second_cb_undefined() {
    let xfer_dst = state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);
    let color = state_for_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);

    // Same layout after write: cb0 writes TRANSFER_DST, cb1 assumes TRANSFER_DST -> write barrier.
    let same_layout_plans = plan_batch_layout_fixups(
        &[
            vec![make_transition(7, 0x300, 0, 0, ImageAccessState::UNDEFINED, xfer_dst)],
            vec![make_transition(7, 0x300, 0, 0, xfer_dst, xfer_dst)],
        ],
        |_, _, _| ImageAccessState::UNDEFINED,
    );
    assert!(same_layout_plans[0].is_empty());
    assert_eq!(same_layout_plans[1].image_barriers.len(), 1);
    assert_eq!(
        same_layout_plans[1].image_barriers[0].barrier.old_layout,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL
    );
    assert_eq!(
        same_layout_plans[1].image_barriers[0].barrier.new_layout,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL
    );

    // cb0 leaves image in COLOR_ATTACHMENT_OPTIMAL; cb1 assumes UNDEFINED -> memory barrier only.
    let undef_after_write_plans = plan_batch_layout_fixups(
        &[
            vec![make_transition(8, 0x301, 0, 0, ImageAccessState::UNDEFINED, color)],
            vec![make_transition(8, 0x301, 0, 0, ImageAccessState::UNDEFINED, xfer_dst)],
        ],
        |_, _, _| ImageAccessState::UNDEFINED,
    );
    assert!(undef_after_write_plans[0].is_empty());
    assert!(undef_after_write_plans[1].image_barriers.is_empty());
    assert_eq!(undef_after_write_plans[1].memory_barriers.len(), 1);
    assert_eq!(
        undef_after_write_plans[1].memory_barriers[0].src_stage,
        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
    );
}

#[test]
fn retained_resources_take_matching_drains_target_surface_in_order_and_preserves_others() {
    let surf_a = vk::SurfaceKHR::from_raw(0x1001);
    let surf_b = vk::SurfaceKHR::from_raw(0x2002);
    let surf_c = vk::SurfaceKHR::from_raw(0x3003);

    let mk_swap = |surface: vk::SurfaceKHR, raw_id: u64| {
        RetainedObject::SwapchainGen(SwapchainRetired {
            surface,
            raw: vk::SwapchainKHR::from_raw(raw_id),
            views: Vec::new(),
            semaphores: Vec::new(),
        })
    };

    let cb_ran = Arc::new(AtomicBool::new(false));
    let cb_flag = Arc::clone(&cb_ran);

    let mut queue = RetainedResources::default();
    queue.push(
        2,
        vec![
            mk_swap(surf_a, 0xA1),
            RetainedObject::Callback(Box::new(move || cb_flag.store(true, Ordering::SeqCst))),
        ],
    );
    queue.push(4, vec![mk_swap(surf_b, 0xB1)]);
    queue.push(7, vec![mk_swap(surf_a, 0xA2), mk_swap(surf_b, 0xB2)]);

    assert_eq!(
        queue.max_serial_matching(|o| matches!(o, RetainedObject::SwapchainGen(r) if r.surface == surf_a)),
        Some(7)
    );
    assert_eq!(
        queue.max_serial_matching(|o| matches!(o, RetainedObject::SwapchainGen(r) if r.surface == surf_c)),
        None
    );

    let drained_a = queue.take_matching(|o| matches!(o, RetainedObject::SwapchainGen(r) if r.surface == surf_a));
    let ids_a: Vec<u64> = drained_a
        .into_iter()
        .map(|o| match o {
            RetainedObject::SwapchainGen(r) => r.raw.as_raw(),
            _ => panic!("expected SwapchainGen"),
        })
        .collect();
    assert_eq!(ids_a, vec![0xA1, 0xA2]);
    assert_eq!(
        queue.max_serial_matching(|o| matches!(o, RetainedObject::SwapchainGen(r) if r.surface == surf_a)),
        None
    );
    assert_eq!(queue.pending_batches(), 3, "other surfaces and callbacks remain queued");

    let drained_b = queue.take_matching(|o| matches!(o, RetainedObject::SwapchainGen(r) if r.surface == surf_b));
    let ids_b: Vec<u64> = drained_b
        .into_iter()
        .map(|o| match o {
            RetainedObject::SwapchainGen(r) => r.raw.as_raw(),
            _ => panic!("expected SwapchainGen"),
        })
        .collect();
    assert_eq!(ids_b, vec![0xB1, 0xB2]);
    assert_eq!(queue.pending_batches(), 1, "emptied batches are pruned");

    for item in queue.take_completed(2) {
        if let RetainedObject::Callback(cb) = item {
            cb();
        }
    }
    assert!(cb_ran.load(Ordering::SeqCst));
    assert_eq!(queue.pending_batches(), 0);
}

#[test]
fn fence_ring_concurrent_waiters_pin_slots_safely() {
    let Ok(inst) = VulkanInstance::new(InstanceFlags::empty()) else { return };
    let Ok(Some(adapter)) = inst.request_adapter(PowerPreference::None, None) else { return };
    let Ok((device, _queue)) = adapter.open(&DeviceDescriptor::default()) else { return };
    let sync = Arc::new(VulkanSync::new(device.raw(), TimelineSource::None).expect("fence sync"));
    assert!(!sync.uses_timeline_semaphore());

    for _ in 0..4 {
        let (serial, signal) = sync.prepare_submit(&device.shared.raw).expect("prepare");
        let fence = match &signal {
            SubmitSignal::Fence { slot, .. } => slot.raw,
            SubmitSignal::Timeline { .. } => unreachable!(),
        };
        {
            let _q = lock_unpoison(&device.shared.queue_lock);
            // SAFETY: empty submit signaling `fence` on `graphics_queue`.
            unsafe { device.shared.raw.queue_submit(device.shared.graphics_queue, &[], fence) }
                .expect("submit");
        }
        sync.commit_submit(signal, Vec::new());

        let mut threads = Vec::new();
        for _ in 0..4 {
            let s = Arc::clone(&sync);
            let sh = Arc::clone(&device.shared);
            threads.push(std::thread::spawn(move || {
                assert!(s.wait_for_serial(&sh, serial, Some(Duration::from_secs(5))).expect("wait"));
                let _ = s.poll_completed(&sh).expect("poll");
            }));
        }
        for t in threads {
            t.join().expect("join");
        }
        assert!(sync.last_completed_serial() >= serial);
    }
    sync.shutdown(&device.shared);
}
