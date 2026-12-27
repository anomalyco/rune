use core::time::Duration;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};

use rune_alloc::SmallBuf;

use crate::vulkan::vk_ffi as vk;

use super::fixup::{
    FixupTransition, INLINE_IMAGE_BARRIERS, INLINE_MEMORY_BARRIERS, INLINE_WORKING_STATES,
    WorkingStates, plan_batch_layout_fixups, plan_batch_layout_fixups_checked,
};
use super::submit::INLINE_SUBMIT_SCRATCH;
use super::{RetainedObject, RetainedResources, SubmitSignal, VulkanSync};
use crate::types::{DeviceDescriptor, InstanceFlags, PowerPreference};
use crate::vulkan::device::ImageAccessState;
use crate::vulkan::surface::VulkanSurfaceHandle;
use crate::vulkan::swapchain::SwapchainRetired;
use crate::vulkan::{VulkanError, VulkanInstance, lock_unpoison, state_for_layout};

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
        first_use_barrier: false, skip_preamble_fixup: false,
        required_aspects: vk::ImageAspectFlags::empty(),
        final_valid_aspects: None,
    }
}

fn with_first_use_barrier(mut tr: FixupTransition) -> FixupTransition {
    tr.first_use_barrier = true;
    tr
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
    let empty_stage_no_access = ImageAccessState {
        layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        stage: vk::PipelineStageFlags::empty(),
        access: vk::AccessFlags::empty(),
    };
    let dst = state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);

    // Non-empty access with empty stage must fall back to ALL_COMMANDS (never TOP_OF_PIPE).
    let plans = plan_batch_layout_fixups(
        &[vec![make_transition(1, 0x101, 0, 0, ImageAccessState::UNDEFINED, dst)]],
        |_, _, _| empty_stage_read,
    );
    assert!(plans[0].image_barriers.is_empty());
    assert_eq!(plans[0].memory_barriers.len(), 1);
    assert_eq!(plans[0].memory_barriers[0].src_stage, vk::PipelineStageFlags::ALL_COMMANDS);
    assert_eq!(plans[0].memory_barriers[0].barrier.src_access_mask, vk::AccessFlags::SHADER_READ);

    // Empty stage with empty access may legitimately use TOP_OF_PIPE.
    let no_access_plans = plan_batch_layout_fixups(
        &[vec![make_transition(3, 0x103, 0, 0, ImageAccessState::UNDEFINED, dst)]],
        |_, _, _| empty_stage_no_access,
    );
    assert!(no_access_plans[0].image_barriers.is_empty());
    assert_eq!(no_access_plans[0].memory_barriers.len(), 1);
    assert_eq!(no_access_plans[0].memory_barriers[0].src_stage, vk::PipelineStageFlags::TOP_OF_PIPE);
    assert_eq!(no_access_plans[0].memory_barriers[0].barrier.src_access_mask, vk::AccessFlags::empty());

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
fn fixup_skips_duplicate_write_barrier_only_when_first_use_barrier_matches() {
    let color = state_for_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    let general = state_for_layout(vk::ImageLayout::GENERAL);
    let sampled = state_for_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    let xfer_dst = state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);

    // (a) Same write layout + matching stage/access + first_use_barrier -> skipped (no preamble).
    let reused_color = plan_batch_layout_fixups(
        &[vec![with_first_use_barrier(make_transition(10, 0x400, 0, 0, color, color))]],
        |_, _, _| color,
    );
    assert!(reused_color[0].is_empty(), "matching first-use barrier must suppress duplicate fixup");

    // (b) Same write layout without a first-use barrier (e.g. in-pass GENERAL binding) -> kept.
    let no_first_barrier = plan_batch_layout_fixups(
        &[vec![make_transition(11, 0x401, 0, 0, general, general)]],
        |_, _, _| general,
    );
    assert!(no_first_barrier[0].memory_barriers.is_empty());
    assert_eq!(no_first_barrier[0].image_barriers.len(), 1);
    assert_eq!(no_first_barrier[0].image_barriers[0].barrier.old_layout, vk::ImageLayout::GENERAL);
    assert_eq!(no_first_barrier[0].image_barriers[0].barrier.new_layout, vk::ImageLayout::GENERAL);

    // (c) Changed snapshot layout -> fixup kept even when first_use_barrier is set.
    let changed_layout = plan_batch_layout_fixups(
        &[vec![with_first_use_barrier(make_transition(12, 0x402, 0, 0, color, color))]],
        |_, _, _| sampled,
    );
    assert_eq!(changed_layout[0].image_barriers.len(), 1);
    assert_eq!(changed_layout[0].image_barriers[0].barrier.old_layout, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    assert_eq!(changed_layout[0].image_barriers[0].barrier.new_layout, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);

    // (d) Different access mask or different stage mask -> fixup kept.
    let diff_access = ImageAccessState { access: vk::AccessFlags::MEMORY_WRITE, ..color };
    let diff_access_plans = plan_batch_layout_fixups(
        &[vec![with_first_use_barrier(make_transition(13, 0x403, 0, 0, color, color))]],
        |_, _, _| diff_access,
    );
    assert_eq!(diff_access_plans[0].image_barriers.len(), 1);
    assert_eq!(diff_access_plans[0].image_barriers[0].barrier.src_access_mask, vk::AccessFlags::MEMORY_WRITE);

    let diff_stage = ImageAccessState { stage: vk::PipelineStageFlags::ALL_COMMANDS, ..color };
    let diff_stage_plans = plan_batch_layout_fixups(
        &[vec![with_first_use_barrier(make_transition(14, 0x404, 0, 0, color, color))]],
        |_, _, _| diff_stage,
    );
    assert_eq!(diff_stage_plans[0].image_barriers.len(), 1);
    assert_eq!(diff_stage_plans[0].image_barriers[0].src_stage, vk::PipelineStageFlags::ALL_COMMANDS);

    // (e) Empty stage or TOP_OF_PIPE paired with non-empty write access -> fixup kept.
    for (key, stage) in [
        (15usize, vk::PipelineStageFlags::empty()),
        (16usize, vk::PipelineStageFlags::TOP_OF_PIPE),
    ] {
        let invalid_src = ImageAccessState {
            layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            stage,
            access: vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
        };
        let plans = plan_batch_layout_fixups(
            &[vec![with_first_use_barrier(make_transition(key, 0x405, 0, 0, invalid_src, color))]],
            |_, _, _| invalid_src,
        );
        assert_eq!(plans[0].image_barriers.len(), 1);
        assert_eq!(plans[0].image_barriers[0].src_stage, vk::PipelineStageFlags::ALL_COMMANDS);
    }

    // (f) assumed_initial = UNDEFINED with prior write -> global VkMemoryBarrier still emitted.
    let undef_plans = plan_batch_layout_fixups(
        &[vec![with_first_use_barrier(make_transition(
            17,
            0x406,
            0,
            0,
            ImageAccessState::UNDEFINED,
            xfer_dst,
        ))]],
        |_, _, _| color,
    );
    assert!(undef_plans[0].image_barriers.is_empty());
    assert_eq!(undef_plans[0].memory_barriers.len(), 1);
    assert_eq!(undef_plans[0].memory_barriers[0].src_stage, vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT);

    // (g) Multi-CB batch cb0 -> cb1: skipped when matching + first_use_barrier, kept otherwise.
    let multi_skipped = plan_batch_layout_fixups(
        &[
            vec![make_transition(18, 0x407, 0, 0, ImageAccessState::UNDEFINED, xfer_dst)],
            vec![with_first_use_barrier(make_transition(18, 0x407, 0, 0, xfer_dst, xfer_dst))],
        ],
        |_, _, _| ImageAccessState::UNDEFINED,
    );
    assert!(multi_skipped[0].is_empty());
    assert!(multi_skipped[1].is_empty(), "cb1 first-use barrier covers matching cb0 final write state");

    let multi_differing = plan_batch_layout_fixups(
        &[
            vec![make_transition(19, 0x408, 0, 0, ImageAccessState::UNDEFINED, color)],
            vec![with_first_use_barrier(make_transition(19, 0x408, 0, 0, xfer_dst, xfer_dst))],
        ],
        |_, _, _| ImageAccessState::UNDEFINED,
    );
    assert!(multi_differing[0].is_empty());
    assert_eq!(multi_differing[1].image_barriers.len(), 1);
    assert_eq!(multi_differing[1].image_barriers[0].barrier.old_layout, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    assert_eq!(multi_differing[1].image_barriers[0].barrier.new_layout, vk::ImageLayout::TRANSFER_DST_OPTIMAL);

    let multi_missing = plan_batch_layout_fixups(
        &[
            vec![make_transition(20, 0x409, 0, 0, ImageAccessState::UNDEFINED, xfer_dst)],
            vec![make_transition(20, 0x409, 0, 0, xfer_dst, xfer_dst)],
        ],
        |_, _, _| ImageAccessState::UNDEFINED,
    );
    assert!(multi_missing[0].is_empty());
    assert_eq!(multi_missing[1].image_barriers.len(), 1);
}

#[test]
fn retained_resources_take_matching_drains_target_surface_in_order_and_preserves_others() {
    let surf_a = vk::SurfaceKHR::from_raw(0x1001);
    let surf_b = vk::SurfaceKHR::from_raw(0x2002);
    let surf_c = vk::SurfaceKHR::from_raw(0x3003);
    let handle_a = Arc::new(VulkanSurfaceHandle::new_for_test(surf_a, |_| {}));
    let handle_b = Arc::new(VulkanSurfaceHandle::new_for_test(surf_b, |_| {}));

    let mk_swap = |surface_handle: &Arc<VulkanSurfaceHandle>, raw_id: u64| {
        RetainedObject::SwapchainGen(SwapchainRetired {
            raw: vk::SwapchainKHR::from_raw(raw_id),
            views: Vec::new(),
            semaphores: Vec::new(),
            surface_handle: Arc::clone(surface_handle),
        })
    };

    let cb_ran = Arc::new(AtomicBool::new(false));
    let cb_flag = Arc::clone(&cb_ran);

    let mut queue = RetainedResources::default();
    queue.push(
        2,
        vec![
            mk_swap(&handle_a, 0xA1),
            RetainedObject::Callback(Box::new(move || cb_flag.store(true, Ordering::SeqCst))),
        ],
    );
    queue.push(4, vec![mk_swap(&handle_b, 0xB1)]);
    queue.push(7, vec![mk_swap(&handle_a, 0xA2), mk_swap(&handle_b, 0xB2)]);

    assert_eq!(
        queue.max_serial_matching(|o| matches!(o, RetainedObject::SwapchainGen(r) if r.surface_raw() == surf_a)),
        Some(7)
    );
    assert_eq!(
        queue.max_serial_matching(|o| matches!(o, RetainedObject::SwapchainGen(r) if r.surface_raw() == surf_c)),
        None
    );

    let drained_a = queue.take_matching(|o| matches!(o, RetainedObject::SwapchainGen(r) if r.surface_raw() == surf_a));
    let ids_a: Vec<u64> = drained_a
        .into_iter()
        .map(|o| match o {
            RetainedObject::SwapchainGen(r) => r.raw.as_raw(),
            _ => panic!("expected SwapchainGen"),
        })
        .collect();
    assert_eq!(ids_a, vec![0xA1, 0xA2]);
    assert_eq!(
        queue.max_serial_matching(|o| matches!(o, RetainedObject::SwapchainGen(r) if r.surface_raw() == surf_a)),
        None
    );
    assert_eq!(queue.pending_batches(), 3, "other surfaces and callbacks remain queued");

    let drained_b = queue.take_matching(|o| matches!(o, RetainedObject::SwapchainGen(r) if r.surface_raw() == surf_b));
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
fn surface_handle_destroys_only_after_retired_and_live_swapchain_refs_drop() {
    let surf_raw = vk::SurfaceKHR::from_raw(0xCAFE);
    let events: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_hook = Arc::clone(&events);

    let surface_owner = Arc::new(VulkanSurfaceHandle::new_for_test(surf_raw, move |raw| {
        assert_eq!(raw, surf_raw);
        lock_unpoison(&ev_hook).push("destroy_surface");
    }));

    // Simulate one SwapchainRetired queued on the device AND one live VulkanSurfaceTexture ref.
    let live_surface_texture_ref = Arc::clone(&surface_owner);
    let mut queue = RetainedResources::default();
    queue.push(
        3,
        vec![RetainedObject::SwapchainGen(SwapchainRetired {
            raw: vk::SwapchainKHR::from_raw(0xBEEF),
            views: Vec::new(),
            semaphores: Vec::new(),
            surface_handle: Arc::clone(&surface_owner),
        })],
    );

    // Dropping VulkanSurface while retired/live refs remain must NOT destroy the VkSurfaceKHR yet.
    drop(surface_owner);
    assert!(lock_unpoison(&events).is_empty());

    // Draining and destroying the retired swapchain drops its ref strictly after swapchain teardown.
    let drained = queue.take_matching(|o| matches!(o, RetainedObject::SwapchainGen(r) if r.surface_raw() == surf_raw));
    assert_eq!(drained.len(), 1);
    lock_unpoison(&events).push("destroy_swapchain");
    drop(drained);
    assert_eq!(*lock_unpoison(&events), vec!["destroy_swapchain"]);

    // Dropping the final live texture ref finally triggers VkSurfaceKHR destruction.
    drop(live_surface_texture_ref);
    assert_eq!(*lock_unpoison(&events), vec!["destroy_swapchain", "destroy_surface"]);
}

#[test]
fn retained_resources_deferred_items_do_not_block_completed_serials_and_keep_surface_alive() {
    let surf_raw = vk::SurfaceKHR::from_raw(0xD00D);
    let destroyed = Arc::new(AtomicBool::new(false));
    let destroyed_hook = Arc::clone(&destroyed);
    let handle = Arc::new(VulkanSurfaceHandle::new_for_test(surf_raw, move |_| {
        destroyed_hook.store(true, Ordering::SeqCst);
    }));

    let cb_ran = Arc::new(AtomicBool::new(false));
    let cb_flag = Arc::clone(&cb_ran);

    let mut queue = RetainedResources::default();
    queue.push_deferred(RetainedObject::SwapchainGen(SwapchainRetired {
        raw: vk::SwapchainKHR::from_raw(0xF00D),
        views: Vec::new(),
        semaphores: Vec::new(),
        surface_handle: Arc::clone(&handle),
    }));
    queue.push(1, vec![RetainedObject::Callback(Box::new(move || cb_flag.store(true, Ordering::SeqCst)))]);
    drop(handle);

    // Normal serial completion reaps serial 1 without head-of-line blocking and without destroying deferred swapchain.
    for item in queue.take_completed(10) {
        if let RetainedObject::Callback(cb) = item { cb(); }
    }
    assert!(cb_ran.load(Ordering::SeqCst));
    assert!(!destroyed.load(Ordering::SeqCst), "deferred swapchain must keep VkSurfaceKHR alive");

    // Device teardown (`drain_all`) or a later confirmed-idle `take_matching` finally reaps it.
    let drained = queue.drain_all();
    assert_eq!(drained.len(), 1);
    drop(drained);
    assert!(destroyed.load(Ordering::SeqCst));
}

#[test]
fn fence_ring_concurrent_waiters_pin_slots_safely() {
    let Ok(inst) = VulkanInstance::new(InstanceFlags::empty()) else { return };
    let Ok(Some(adapter)) = inst.request_adapter(PowerPreference::None, None) else { return };
    let Ok((device, _queue)) = adapter.open(&DeviceDescriptor::default()) else { return };
    // SAFETY: `device` outlives `sync` and `sync.shutdown(&device.shared)` runs before return.
    let sync = Arc::new(unsafe { VulkanSync::new(device.raw(), false) }.expect("fence sync"));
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
    assert!(sync.shutdown(&device.shared));
}

fn make_transient_transition(
    tex_key: usize,
    raw_img: u64,
    aspect_mask: vk::ImageAspectFlags,
    assumed_initial: ImageAccessState,
    final_state: ImageAccessState,
    required_aspects: vk::ImageAspectFlags,
    final_valid_aspects: vk::ImageAspectFlags,
) -> FixupTransition {
    FixupTransition {
        tex_key,
        image: vk::Image::from_raw(raw_img),
        aspect_mask,
        mip: 0,
        layer: 0,
        assumed_initial,
        final_state,
        first_use_barrier: false, skip_preamble_fixup: false,
        required_aspects,
        final_valid_aspects: Some(final_valid_aspects),
    }
}

#[test]
fn fixup_transient_store_then_load_preserves_contents_and_rejects_uninitialized_or_discarded() {
    use crate::vulkan::texture::transient_post_pass_state;

    let color = state_for_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    let color_discarded = transient_post_pass_state(color, vk::ImageAspectFlags::empty());
    let ds = state_for_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
    let ds_discarded = transient_post_pass_state(ds, vk::ImageAspectFlags::empty());
    let empty = vk::ImageAspectFlags::empty();
    let c_mask = vk::ImageAspectFlags::COLOR;
    let d_mask = vk::ImageAspectFlags::DEPTH;
    let s_mask = vk::ImageAspectFlags::STENCIL;
    let ds_mask = d_mask | s_mask;

    // Separately recorded cb0 (Clear + Store) -> cb1 (Load + Store) preserves contents via a
    // COLOR_ATTACHMENT_OPTIMAL -> COLOR_ATTACHMENT_OPTIMAL barrier (no UNDEFINED discard).
    let cb_store = with_first_use_barrier(make_transient_transition(
        100,
        0x500,
        c_mask,
        ImageAccessState::UNDEFINED,
        color,
        empty,
        c_mask,
    ));
    let cb_load_store = make_transient_transition(100, 0x500, c_mask, color, color, c_mask, c_mask);
    let cb_load_discard =
        make_transient_transition(100, 0x500, c_mask, color, color_discarded, c_mask, empty);

    let plans = plan_batch_layout_fixups_checked(
        &[vec![cb_store], vec![cb_load_store], vec![cb_load_discard]],
        |_, _, _| (ImageAccessState::UNDEFINED, empty),
    )
    .expect("Store -> Load+Store -> Load+Discard across separate CBs must succeed");
    assert!(plans[0].is_empty());
    assert!(plans[1].memory_barriers.is_empty());
    assert_eq!(plans[1].image_barriers.len(), 1);
    assert_eq!(
        plans[1].image_barriers[0].barrier.old_layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
    assert_eq!(
        plans[1].image_barriers[0].barrier.new_layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
    assert_eq!(plans[2].image_barriers.len(), 1);
    assert_eq!(
        plans[2].image_barriers[0].barrier.old_layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
    assert_eq!(
        plans[2].image_barriers[0].barrier.new_layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );

    // First-use Load (color & depth/stencil) and out-of-order [Load, Store] are rejected.
    let ds_load = make_transient_transition(101, 0x501, ds_mask, ds, ds, d_mask, d_mask);
    for (label, batch) in [
        ("first-use color load", vec![vec![cb_load_discard]]),
        (
            "out-of-order load before store",
            vec![vec![cb_load_store], vec![cb_store]],
        ),
        ("first-use depth load", vec![vec![ds_load]]),
    ] {
        assert!(
            matches!(
                plan_batch_layout_fixups_checked(&batch, |_, _, _| (
                    ImageAccessState::UNDEFINED,
                    empty
                )),
                Err(VulkanError::InvalidArgument(_))
            ),
            "{label}"
        );
    }

    // Post-discard Load across CBs is rejected even when the texture started initialized globally.
    let cb_clear_discard = with_first_use_barrier(make_transient_transition(
        102,
        0x502,
        c_mask,
        color,
        color_discarded,
        empty,
        empty,
    ));
    let cb_load_102 = make_transient_transition(102, 0x502, c_mask, color, color, c_mask, c_mask);
    assert!(matches!(
        plan_batch_layout_fixups_checked(
            &[vec![cb_clear_discard], vec![cb_load_102]],
            |_, _, _| (color, c_mask)
        ),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert!(matches!(
        plan_batch_layout_fixups_checked(
            &[vec![cb_store], vec![cb_load_discard], vec![cb_load_store]],
            |_, _, _| (ImageAccessState::UNDEFINED, empty),
        ),
        Err(VulkanError::InvalidArgument(_))
    ));

    // A Clear+Discard after Clear+Discard still synchronizes with a global VkMemoryBarrier
    // (never emits an illegal newLayout = UNDEFINED image barrier).
    let cb_clear_100 = with_first_use_barrier(make_transient_transition(
        100,
        0x500,
        c_mask,
        ImageAccessState::UNDEFINED,
        color_discarded,
        empty,
        empty,
    ));
    let discard_chain =
        plan_batch_layout_fixups_checked(&[vec![cb_clear_100], vec![cb_clear_100]], |_, _, _| {
            (ImageAccessState::UNDEFINED, empty)
        })
        .expect("Clear+Discard -> Clear+Discard must succeed");
    assert!(discard_chain[0].is_empty());
    assert!(discard_chain[1].image_barriers.is_empty());
    assert_eq!(discard_chain[1].memory_barriers.len(), 1);

    // Depth/stencil: partial discard (depth stored, stencil discarded) permits depth-only load,
    // rejects stencil or combined load; full discard rejects depth load.
    let ds_store_depth_only = with_first_use_barrier(make_transient_transition(
        103,
        0x503,
        ds_mask,
        ImageAccessState::UNDEFINED,
        ds,
        empty,
        d_mask,
    ));
    let ds_load_depth_only =
        make_transient_transition(103, 0x503, ds_mask, ds, ds_discarded, d_mask, empty);
    let ds_load_both =
        make_transient_transition(103, 0x503, ds_mask, ds, ds_discarded, ds_mask, empty);
    let ds_load_stencil =
        make_transient_transition(103, 0x503, ds_mask, ds, ds_discarded, s_mask, empty);
    let ds_ok = plan_batch_layout_fixups_checked(
        &[vec![ds_store_depth_only], vec![ds_load_depth_only]],
        |_, _, _| (ImageAccessState::UNDEFINED, empty),
    )
    .expect("stored depth may be loaded while stencil is discarded");
    assert_eq!(ds_ok[1].image_barriers.len(), 1);
    assert_eq!(
        ds_ok[1].image_barriers[0].barrier.old_layout,
        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
    );
    assert!(matches!(
        plan_batch_layout_fixups_checked(
            &[vec![ds_store_depth_only], vec![ds_load_both]],
            |_, _, _| (ImageAccessState::UNDEFINED, empty),
        ),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert!(matches!(
        plan_batch_layout_fixups_checked(
            &[vec![ds_store_depth_only], vec![ds_load_stencil]],
            |_, _, _| (ImageAccessState::UNDEFINED, empty),
        ),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert!(matches!(
        plan_batch_layout_fixups_checked(
            &[
                vec![ds_store_depth_only],
                vec![ds_load_depth_only],
                vec![ds_load_depth_only],
            ],
            |_, _, _| (ImageAccessState::UNDEFINED, empty),
        ),
        Err(VulkanError::InvalidArgument(_))
    ));

    // Defense-in-depth: a transition claiming required_aspects with assumed_initial = UNDEFINED
    // is rejected even when the texture is currently stored and valid.
    let bad_undef_load = make_transient_transition(
        104,
        0x504,
        c_mask,
        ImageAccessState::UNDEFINED,
        color,
        c_mask,
        c_mask,
    );
    assert!(matches!(
        plan_batch_layout_fixups_checked(&[vec![bad_undef_load]], |_, _, _| (color, c_mask)),
        Err(VulkanError::InvalidArgument(_))
    ));
}

#[test]
fn fixup_working_states_inline_and_spill_parity() {
    let color = state_for_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    let sampled = state_for_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    let xfer_dst = state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);
    let c_mask = vk::ImageAspectFlags::COLOR;
    let empty = vk::ImageAspectFlags::empty();

    let mut working = WorkingStates::new();
    let mut expected = HashMap::new();
    assert!(!working.spilled());

    // Populate up to INLINE_WORKING_STATES (8) distinct subresources: must stay inline.
    for i in 0..INLINE_WORKING_STATES {
        let key = (i + 1, (i % 3) as u32, (i / 3) as u32);
        let state = (if i % 2 == 0 { color } else { sampled }, c_mask);
        let mut called = false;
        let got = working.get_or_insert_with(key, || {
            called = true;
            state
        });
        assert!(called);
        assert_eq!(got, state);
        assert!(!working.spilled());
        expected.insert(key, state);
    }

    // Re-reading and updating an existing key while full must not invoke init or spill.
    let existing = (1, 0, 0);
    let got_existing =
        working.get_or_insert_with(existing, || panic!("existing inline key re-seeded"));
    assert_eq!(got_existing, expected[&existing]);
    working.insert(existing, (xfer_dst, empty));
    expected.insert(existing, (xfer_dst, empty));
    assert!(!working.spilled());

    // Adding the 9th through 12th distinct subresources spills to FxHashMap while keeping parity.
    for i in INLINE_WORKING_STATES..12 {
        let key = (i + 1, 0, i as u32);
        let state = (if i % 2 == 0 { xfer_dst } else { color }, c_mask);
        let mut called = false;
        let got = working.get_or_insert_with(key, || {
            called = true;
            state
        });
        assert!(called);
        assert_eq!(got, state);
        assert!(working.spilled());
        expected.insert(key, state);
    }

    // Updates to both pre-spill and post-spill keys match the reference map.
    working.insert((2, 1, 0), (sampled, empty));
    expected.insert((2, 1, 0), (sampled, empty));
    working.insert((12, 0, 11), (sampled, c_mask));
    expected.insert((12, 0, 11), (sampled, c_mask));
    let got_spilled =
        working.get_or_insert_with((12, 0, 11), || panic!("existing spilled key re-seeded"));
    assert_eq!(got_spilled, (sampled, c_mask));
    for (&key, &state) in &expected {
        assert_eq!(working.get(key), Some(state));
    }
    assert_eq!(working.get((999, 0, 0)), None);

    // Direct insert on the 9th distinct key also spills cleanly and preserves prior entries.
    let mut direct = WorkingStates::new();
    for i in 0..=INLINE_WORKING_STATES {
        direct.insert((i, 0, 0), (color, c_mask));
        assert_eq!(direct.spilled(), i >= INLINE_WORKING_STATES);
    }
    for i in 0..=INLINE_WORKING_STATES {
        assert_eq!(direct.get((i, 0, 0)), Some((color, c_mask)));
    }
}

#[test]
fn fixup_plan_small_buf_inline_and_spill_parity() {
    let color = state_for_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    let sampled = state_for_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    let c_mask = vk::ImageAspectFlags::COLOR;

    // 8 distinct subresources stay inline in WorkingStates and image_barriers; 12 spill both and
    // preserve exact per-subresource transition parity across Vec, SmallBuf, and streaming inputs.
    for (count, expect_img_spill) in [(INLINE_IMAGE_BARRIERS, false), (12usize, true)] {
        let mut cb0: SmallBuf<FixupTransition, INLINE_IMAGE_BARRIERS> = SmallBuf::new();
        let mut cb1 = Vec::with_capacity(count);
        for i in 0..count {
            let key = 1000 + i;
            let raw = 0x1000 + i as u64;
            cb0.push(make_transition(
                key,
                raw,
                0,
                0,
                ImageAccessState::UNDEFINED,
                color,
            ));
            cb1.push(make_transition(key, raw, 0, 0, sampled, sampled));
        }
        assert_eq!(cb0.spilled(), expect_img_spill);

        let mut snapshots_vec = 0usize;
        let vec_batches = [cb0.iter().copied().collect::<Vec<_>>(), cb1.clone()];
        let plans_vec = plan_batch_layout_fixups_checked(&vec_batches, |_, _, _| {
            snapshots_vec += 1;
            (ImageAccessState::UNDEFINED, vk::ImageAspectFlags::empty())
        })
        .expect("vec batch plan");

        let mut snapshots_stream = 0usize;
        let plans_stream = plan_batch_layout_fixups_checked(
            vec_batches.iter().map(|b| b.iter().copied()),
            |_, _, _| {
                snapshots_stream += 1;
                (ImageAccessState::UNDEFINED, vk::ImageAspectFlags::empty())
            },
        )
        .expect("streaming batch plan");

        let mut snapshots_small = 0usize;
        let small_batches = [cb0, cb1.into_iter().collect()];
        let plans_small = plan_batch_layout_fixups_checked(&small_batches, |_, _, _| {
            snapshots_small += 1;
            (ImageAccessState::UNDEFINED, vk::ImageAspectFlags::empty())
        })
        .expect("smallbuf batch plan");

        assert_eq!(
            (snapshots_vec, snapshots_stream, snapshots_small),
            (count, count, count)
        );
        for plans in [&plans_vec, &plans_stream, &plans_small] {
            assert!(!plans.spilled());
            assert_eq!(plans.len(), 2);
            assert!(plans[0].is_empty());
            assert!(plans[1].memory_barriers.is_empty());
            assert_eq!(plans[1].image_barriers.len(), count);
            assert_eq!(plans[1].image_barriers.spilled(), expect_img_spill);
            for i in 0..count {
                let ib = plans[1].image_barriers[i];
                assert_eq!(ib.barrier.image, vk::Image::from_raw(0x1000 + i as u64));
                assert_eq!(
                    ib.barrier.old_layout,
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
                );
                assert_eq!(
                    ib.barrier.new_layout,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                );
                assert_eq!(ib.src_stage, color.stage);
                assert_eq!(ib.dst_stage, sampled.stage);
            }
        }
    }

    // Memory-barrier SmallBuf stays inline at 2 and spills at 3 without dropping barriers.
    for (count, expect_mem_spill) in [
        (INLINE_MEMORY_BARRIERS, false),
        (INLINE_MEMORY_BARRIERS + 1, true),
    ] {
        let cb: Vec<FixupTransition> = (0..count)
            .map(|i| {
                make_transition(
                    2000 + i,
                    0x2000 + i as u64,
                    0,
                    0,
                    ImageAccessState::UNDEFINED,
                    sampled,
                )
            })
            .collect();
        let plans = plan_batch_layout_fixups_checked(&[cb], |_, _, _| (color, c_mask))
            .expect("memory barrier plan");
        assert_eq!(plans[0].memory_barriers.len(), count);
        assert_eq!(plans[0].memory_barriers.spilled(), expect_mem_spill);
        assert!(plans[0].image_barriers.is_empty());
        for i in 0..count {
            assert_eq!(plans[0].memory_barriers[i].src_stage, color.stage);
        }
    }

    // Outer plans SmallBuf stays inline at 8 CBs and spills at 9 CBs.
    for (cb_count, expect_plans_spill) in [
        (INLINE_SUBMIT_SCRATCH, false),
        (INLINE_SUBMIT_SCRATCH + 1, true),
    ] {
        let batches: Vec<Vec<FixupTransition>> = (0..cb_count)
            .map(|i| {
                vec![make_transition(
                    3000 + i,
                    0x3000 + i as u64,
                    0,
                    0,
                    ImageAccessState::UNDEFINED,
                    sampled,
                )]
            })
            .collect();
        let plans = plan_batch_layout_fixups_checked(&batches, |_, _, _| (color, c_mask))
            .expect("multi-cb plan");
        assert_eq!(plans.len(), cb_count);
        assert_eq!(plans.spilled(), expect_plans_spill);
        for i in 0..cb_count {
            assert_eq!(plans[i].memory_barriers.len(), 1);
            assert!(!plans[i].memory_barriers.spilled());
        }
    }
}
