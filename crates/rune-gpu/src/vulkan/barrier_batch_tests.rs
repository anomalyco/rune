//! Pure, GPU-free unit tests for [`ImageBarrierBatch`] coalescing/hazard flushing and
//! [`PendingTransferBatch::needs_flush_before_write`].

use core::ptr;

use crate::vulkan::copy_check::{BufferSpan, MAX_PENDING_SPANS, PendingTransferBatch};
use crate::vulkan::device::ImageAccessState;
use crate::vulkan::vk_ffi as vk;

use super::{INLINE_IMAGE_BARRIERS, ImageBarrierBatch, image_barrier};

struct Emitted {
    src_stage: vk::PipelineStageFlags,
    dst_stage: vk::PipelineStageFlags,
    dependency_flags: vk::DependencyFlags,
    barriers: Vec<vk::ImageMemoryBarrier>,
}

fn state(
    layout: vk::ImageLayout,
    stage: vk::PipelineStageFlags,
    access: vk::AccessFlags,
) -> ImageAccessState {
    ImageAccessState { layout, stage, access }
}

fn undef_state() -> ImageAccessState {
    state(vk::ImageLayout::UNDEFINED, vk::PipelineStageFlags::ALL_COMMANDS, vk::AccessFlags::empty())
}

fn shader_read_state() -> ImageAccessState {
    state(
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        vk::PipelineStageFlags::FRAGMENT_SHADER,
        vk::AccessFlags::SHADER_READ,
    )
}

fn color_att_state() -> ImageAccessState {
    state(
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
        vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
    )
}

fn depth_att_state() -> ImageAccessState {
    state(
        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
        vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
        vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
    )
}

fn push(
    batch: &mut ImageBarrierBatch,
    src_stage: vk::PipelineStageFlags,
    dst_stage: vk::PipelineStageFlags,
    dep: vk::DependencyFlags,
    barrier: vk::ImageMemoryBarrier,
    out: &mut Vec<Emitted>,
) {
    batch.push(src_stage, dst_stage, dep, barrier, |s, d, f, bs| {
        out.push(Emitted {
            src_stage: s,
            dst_stage: d,
            dependency_flags: f,
            barriers: bs.to_vec(),
        });
    });
}

fn flush(batch: &mut ImageBarrierBatch, out: &mut Vec<Emitted>) {
    batch.flush(|s, d, f, bs| {
        out.push(Emitted {
            src_stage: s,
            dst_stage: d,
            dependency_flags: f,
            barriers: bs.to_vec(),
        });
    });
}

fn range(base_mip: u32, level_count: u32, base_layer: u32, layer_count: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: base_mip,
        level_count,
        base_array_layer: base_layer,
        layer_count,
    }
}

fn span(buf: u64, start: u64, end: u64) -> BufferSpan {
    BufferSpan::new(vk::Buffer::from_raw(buf), start, end)
}

#[test]
fn coalesces_cubemap_layers_mips_and_full_mip_layer_grids() {
    let img = vk::Image::from_raw(1);
    let prev = undef_state();
    let dst = shader_read_state();
    let dep = vk::DependencyFlags::empty();

    // 6 cubemap faces -> 1 barrier.
    let (mut batch, mut out) = (ImageBarrierBatch::new(), Vec::new());
    for layer in 0..6 {
        let b = image_barrier(img, vk::ImageAspectFlags::COLOR, 0, layer, prev, dst);
        push(&mut batch, prev.stage, dst.stage, dep, b, &mut out);
    }
    assert_eq!(batch.len(), 1);
    flush(&mut batch, &mut out);
    assert!(batch.is_empty());
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].barriers.len(), 1);
    assert_eq!(out[0].barriers[0].subresource_range, range(0, 1, 0, 6));
    assert_eq!((out[0].src_stage, out[0].dst_stage, out[0].dependency_flags), (prev.stage, dst.stage, dep));

    // 10 mips -> 1 barrier.
    out.clear();
    for mip in 0..10 {
        let b = image_barrier(img, vk::ImageAspectFlags::COLOR, mip, 0, prev, dst);
        push(&mut batch, prev.stage, dst.stage, dep, b, &mut out);
    }
    flush(&mut batch, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].barriers.len(), 1);
    assert_eq!(out[0].barriers[0].subresource_range, range(0, 10, 0, 1));

    // Exhaustive M in 1..=4, L in 1..=6 across mip-outer, layer-outer, and reverse orders.
    for mips in 1..=4 {
        for layers in 1..=6 {
            for order in 0..3 {
                out.clear();
                match order {
                    0 => {
                        for m in 0..mips {
                            for l in 0..layers {
                                let b = image_barrier(img, vk::ImageAspectFlags::COLOR, m, l, prev, dst);
                                push(&mut batch, prev.stage, dst.stage, dep, b, &mut out);
                            }
                        }
                    }
                    1 => {
                        for l in 0..layers {
                            for m in 0..mips {
                                let b = image_barrier(img, vk::ImageAspectFlags::COLOR, m, l, prev, dst);
                                push(&mut batch, prev.stage, dst.stage, dep, b, &mut out);
                            }
                        }
                    }
                    _ => {
                        for m in (0..mips).rev() {
                            for l in (0..layers).rev() {
                                let b = image_barrier(img, vk::ImageAspectFlags::COLOR, m, l, prev, dst);
                                push(&mut batch, prev.stage, dst.stage, dep, b, &mut out);
                            }
                        }
                    }
                }
                flush(&mut batch, &mut out);
                assert_eq!(out.len(), 1, "mips={mips} layers={layers} order={order}");
                assert_eq!(out[0].barriers.len(), 1, "mips={mips} layers={layers} order={order}");
                assert_eq!(out[0].barriers[0].subresource_range, range(0, mips, 0, layers));
            }
        }
    }

    // Gap-filling order (0, 2, 1) and non-zero base offset.
    out.clear();
    for layer in [0, 2, 1] {
        let b = image_barrier(img, vk::ImageAspectFlags::COLOR, 2, layer + 3, prev, dst);
        push(&mut batch, prev.stage, dst.stage, dep, b, &mut out);
    }
    flush(&mut batch, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].barriers.len(), 1);
    assert_eq!(out[0].barriers[0].subresource_range, range(2, 1, 3, 3));
}

#[test]
fn mixed_initial_layouts_and_incompatible_barriers_stay_separate() {
    let img = vk::Image::from_raw(7);
    let undef = undef_state();
    let sr = shader_read_state();
    let dst = color_att_state();
    let dep = vk::DependencyFlags::empty();

    // Mixed initial layouts: mip 0 in SHADER_READ, mips 1..M in UNDEFINED.
    let (mut batch, mut out) = (ImageBarrierBatch::new(), Vec::new());
    for mips in 1..=4 {
        for layers in 1..=6 {
            out.clear();
            for m in 0..mips {
                let prev = if m == 0 { sr } else { undef };
                for l in 0..layers {
                    let b = image_barrier(img, vk::ImageAspectFlags::COLOR, m, l, prev, dst);
                    push(&mut batch, prev.stage, dst.stage, dep, b, &mut out);
                }
            }
            flush(&mut batch, &mut out);
            assert_eq!(out.len(), 1);
            let expected_barriers = if mips == 1 { 1 } else { 2 };
            assert_eq!(out[0].barriers.len(), expected_barriers);
            let expected_src = if mips == 1 { sr.stage } else { sr.stage | undef.stage };
            assert_eq!(out[0].src_stage, expected_src);
            assert_eq!(out[0].dst_stage, dst.stage);
            let mut covered = vec![vec![false; layers as usize]; mips as usize];
            for b in &out[0].barriers {
                let r = b.subresource_range;
                for m in r.base_mip_level..(r.base_mip_level + r.level_count) {
                    for l in r.base_array_layer..(r.base_array_layer + r.layer_count) {
                        assert!(!covered[m as usize][l as usize], "duplicate ({m},{l})");
                        covered[m as usize][l as usize] = true;
                        let expected_old = if m == 0 { sr.layout } else { undef.layout };
                        assert_eq!(b.old_layout, expected_old);
                    }
                }
            }
            assert!(covered.into_iter().flatten().all(|seen| seen));
        }
    }

    // Non-adjacent layers & mips stay separate inside one pipeline barrier.
    out.clear();
    for layer in [0, 2, 4] {
        let b = image_barrier(img, vk::ImageAspectFlags::COLOR, 0, layer, undef, sr);
        push(&mut batch, undef.stage, sr.stage, dep, b, &mut out);
    }
    flush(&mut batch, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].barriers.len(), 3);

    out.clear();
    for mip in [0, 2] {
        let b = image_barrier(img, vk::ImageAspectFlags::COLOR, mip, 0, undef, sr);
        push(&mut batch, undef.stage, sr.stage, dep, b, &mut out);
    }
    flush(&mut batch, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].barriers.len(), 2);

    // Adjacent layers with differing metadata (old/new layout, access, QFI, image, p_next) stay separate.
    let sentinel = 1u8;
    out.clear();
    let base = image_barrier(img, vk::ImageAspectFlags::COLOR, 0, 0, sr, dst);
    push(&mut batch, sr.stage, dst.stage, dep, base, &mut out);

    let mut diff_old = image_barrier(img, vk::ImageAspectFlags::COLOR, 0, 1, undef, dst);
    push(&mut batch, undef.stage, dst.stage, dep, diff_old, &mut out);

    let mut diff_new = image_barrier(img, vk::ImageAspectFlags::COLOR, 0, 2, sr, sr);
    push(&mut batch, sr.stage, sr.stage, dep, diff_new, &mut out);

    diff_old.subresource_range.base_array_layer = 3;
    diff_old.old_layout = sr.layout;
    diff_old.src_access_mask = vk::AccessFlags::SHADER_WRITE;
    push(&mut batch, sr.stage, dst.stage, dep, diff_old, &mut out);

    diff_new.subresource_range.base_array_layer = 4;
    diff_new.new_layout = dst.layout;
    diff_new.dst_access_mask = vk::AccessFlags::SHADER_READ;
    push(&mut batch, sr.stage, dst.stage, dep, diff_new, &mut out);

    let mut diff_qfi = image_barrier(img, vk::ImageAspectFlags::COLOR, 0, 5, sr, dst);
    diff_qfi.src_queue_family_index = 1;
    push(&mut batch, sr.stage, dst.stage, dep, diff_qfi, &mut out);

    let mut diff_dqfi = image_barrier(img, vk::ImageAspectFlags::COLOR, 0, 6, sr, dst);
    diff_dqfi.dst_queue_family_index = 2;
    push(&mut batch, sr.stage, dst.stage, dep, diff_dqfi, &mut out);

    let mut diff_pnext = image_barrier(img, vk::ImageAspectFlags::COLOR, 0, 7, sr, dst);
    diff_pnext.p_next = ptr::from_ref(&sentinel).cast();
    push(&mut batch, sr.stage, dst.stage, dep, diff_pnext, &mut out);

    let diff_img = image_barrier(vk::Image::from_raw(8), vk::ImageAspectFlags::COLOR, 0, 8, sr, dst);
    push(&mut batch, sr.stage, dst.stage, dep, diff_img, &mut out);

    flush(&mut batch, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].barriers.len(), 9);
}

#[test]
fn overlapping_subresource_and_dependency_flags_flush_early() {
    let img = vk::Image::from_raw(10);
    let undef = undef_state();
    let ca = color_att_state();
    let sr = shader_read_state();
    let dep = vk::DependencyFlags::empty();

    // Sequential transitions on the same (image, mip, layer) must flush in between.
    let (mut batch, mut out) = (ImageBarrierBatch::new(), Vec::new());
    flush(&mut batch, &mut out);
    assert!(out.is_empty());

    let b0 = image_barrier(img, vk::ImageAspectFlags::COLOR, 0, 0, undef, ca);
    let b1 = image_barrier(img, vk::ImageAspectFlags::COLOR, 0, 0, ca, sr);
    push(&mut batch, undef.stage, ca.stage, dep, b0, &mut out);
    push(&mut batch, ca.stage, sr.stage, dep, b1, &mut out);
    flush(&mut batch, &mut out);
    assert_eq!(out.len(), 2);
    assert_eq!((out[0].src_stage, out[0].dst_stage, out[0].barriers.len()), (undef.stage, ca.stage, 1));
    assert_eq!((out[1].src_stage, out[1].dst_stage, out[1].barriers.len()), (ca.stage, sr.stage, 1));

    // Partial overlap against an already-coalesced (4x2) range triggers flush.
    out.clear();
    for m in 0..4 {
        for l in 0..2 {
            let b = image_barrier(img, vk::ImageAspectFlags::COLOR, m, l, undef, ca);
            push(&mut batch, undef.stage, ca.stage, dep, b, &mut out);
        }
    }
    let overlap = image_barrier(img, vk::ImageAspectFlags::COLOR, 2, 1, ca, sr);
    push(&mut batch, ca.stage, sr.stage, dep, overlap, &mut out);
    flush(&mut batch, &mut out);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].barriers[0].subresource_range, range(0, 4, 0, 2));
    assert_eq!(out[1].barriers[0].subresource_range, range(2, 1, 1, 1));

    // Disjoint aspects (DEPTH vs STENCIL) on the same subresource share one barrier call without merging.
    out.clear();
    let d_state = depth_att_state();
    let bd = image_barrier(img, vk::ImageAspectFlags::DEPTH, 0, 0, undef, d_state);
    let bs = image_barrier(img, vk::ImageAspectFlags::STENCIL, 0, 0, undef, d_state);
    push(&mut batch, undef.stage, d_state.stage, dep, bd, &mut out);
    push(&mut batch, undef.stage, d_state.stage, dep, bs, &mut out);
    flush(&mut batch, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].barriers.len(), 2);

    // Differing dependency_flags flushes even for disjoint images and resets stages.
    out.clear();
    let a = image_barrier(vk::Image::from_raw(1), vk::ImageAspectFlags::COLOR, 0, 0, undef, ca);
    let b = image_barrier(vk::Image::from_raw(2), vk::ImageAspectFlags::COLOR, 0, 0, sr, ca);
    push(&mut batch, undef.stage, ca.stage, dep, a, &mut out);
    push(&mut batch, sr.stage, ca.stage, vk::DependencyFlags::BY_REGION, b, &mut out);
    flush(&mut batch, &mut out);
    assert_eq!(out.len(), 2);
    assert_eq!((out[0].src_stage, out[0].dependency_flags), (undef.stage, dep));
    assert_eq!((out[1].src_stage, out[1].dependency_flags), (sr.stage, vk::DependencyFlags::BY_REGION));

    // Empty subresource ranges are ignored.
    out.clear();
    let mut empty_mip = image_barrier(img, vk::ImageAspectFlags::COLOR, 0, 0, undef, ca);
    empty_mip.subresource_range.level_count = 0;
    let mut empty_layer = image_barrier(img, vk::ImageAspectFlags::COLOR, 0, 0, undef, ca);
    empty_layer.subresource_range.layer_count = 0;
    push(&mut batch, undef.stage, ca.stage, dep, empty_mip, &mut out);
    push(&mut batch, undef.stage, ca.stage, dep, empty_layer, &mut out);
    assert!(batch.is_empty());
    flush(&mut batch, &mut out);
    assert!(out.is_empty());

    // `u32::MAX` (`VK_REMAINING_*`) sentinel is never merged and triggers overlap on higher mips.
    out.clear();
    let mut rem = image_barrier(img, vk::ImageAspectFlags::COLOR, 1, 0, undef, ca);
    rem.subresource_range.level_count = u32::MAX;
    let before = image_barrier(img, vk::ImageAspectFlags::COLOR, 0, 0, undef, ca);
    let inside = image_barrier(img, vk::ImageAspectFlags::COLOR, 3, 0, undef, ca);
    push(&mut batch, undef.stage, ca.stage, dep, before, &mut out);
    push(&mut batch, undef.stage, ca.stage, dep, rem, &mut out);
    assert_eq!(batch.len(), 2);
    push(&mut batch, undef.stage, ca.stage, dep, inside, &mut out);
    flush(&mut batch, &mut out);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].barriers.len(), 2);
    assert_eq!(out[1].barriers.len(), 1);
}

#[test]
fn multi_attachment_pass_and_inline_spill_emit_single_barrier() {
    let undef = undef_state();
    let ca = color_att_state();
    let da = depth_att_state();
    let dep = vk::DependencyFlags::empty();

    let (mut batch, mut out) = (ImageBarrierBatch::new(), Vec::new());
    let color = image_barrier(vk::Image::from_raw(100), vk::ImageAspectFlags::COLOR, 0, 0, undef, ca);
    let resolve = image_barrier(vk::Image::from_raw(101), vk::ImageAspectFlags::COLOR, 0, 0, undef, ca);
    let depth = image_barrier(
        vk::Image::from_raw(102),
        vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        0,
        0,
        undef,
        da,
    );
    push(&mut batch, undef.stage, ca.stage, dep, color, &mut out);
    push(&mut batch, undef.stage, ca.stage, dep, resolve, &mut out);
    push(&mut batch, undef.stage, da.stage, dep, depth, &mut out);
    flush(&mut batch, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].barriers.len(), 3);
    assert_eq!(out[0].dst_stage, ca.stage | da.stage);

    // Exceeding `INLINE_IMAGE_BARRIERS` spills cleanly to heap while still emitting 1 barrier call.
    out.clear();
    let total = INLINE_IMAGE_BARRIERS + 5;
    for i in 0..total {
        let b = image_barrier(vk::Image::from_raw((i + 1) as u64), vk::ImageAspectFlags::COLOR, 0, 0, undef, ca);
        push(&mut batch, undef.stage, ca.stage, dep, b, &mut out);
    }
    assert_eq!(batch.len(), total);
    flush(&mut batch, &mut out);
    assert!(batch.is_empty());
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].barriers.len(), total);
}

#[test]
fn pending_transfer_needs_flush_before_write_hazards() {
    let mut batch = PendingTransferBatch::new();
    assert!(!batch.needs_flush_before_write(span(1, 0, 64)));
    assert!(!batch.needs_flush_before_write(BufferSpan::empty()));

    // Pending copy: buf 1 [0..64) -> buf 2 [0..64).
    batch.record(span(1, 0, 64), span(2, 0, 64));

    // WAW (overlapping prior write) -> flush.
    assert!(batch.needs_flush_before_write(span(2, 0, 64)));
    assert!(batch.needs_flush_before_write(span(2, 32, 96)));
    assert!(batch.needs_flush_before_write(span(2, 60, 64)));

    // WAR (overlapping prior read) -> flush.
    assert!(batch.needs_flush_before_write(span(1, 0, 64)));
    assert!(batch.needs_flush_before_write(span(1, 16, 48)));
    assert!(batch.needs_flush_before_write(span(1, 0, 4)));

    // Adjacent non-overlapping ranges -> no flush.
    assert!(!batch.needs_flush_before_write(span(2, 64, 128)));
    assert!(!batch.needs_flush_before_write(span(1, 64, 128)));

    // Different buffer -> no flush.
    assert!(!batch.needs_flush_before_write(span(3, 0, 64)));

    // Empty spans (including `BufferSpan::empty()` and non-zero-offset empty spans) -> no flush.
    assert!(!batch.needs_flush_before_write(BufferSpan::empty()));
    assert!(!batch.needs_flush_before_write(span(2, 16, 16)));
    batch.record(BufferSpan::empty(), BufferSpan::new(vk::Buffer::null(), 0, 64));
    assert!(!batch.needs_flush_before_write(BufferSpan::empty()));

    // Recording a disjoint write-only clear groups cleanly, then blocks RAW/WAW while allowing disjoint writes.
    batch.record(BufferSpan::empty(), span(2, 64, 128));
    assert!(batch.needs_flush_before(span(2, 96, 128), span(4, 0, 32)));
    assert!(batch.needs_flush_before_write(span(2, 64, 80)));
    assert!(!batch.needs_flush_before_write(span(2, 128, 192)));

    // Leading adjacent range -> no flush.
    assert!(!batch.needs_flush_before_write(span(4, 64, 128)));
    batch.record(BufferSpan::empty(), span(4, 64, 128));
    assert!(!batch.needs_flush_before_write(span(4, 0, 64)));

    // Capacity cap triggers flush so callers never exceed `MAX_PENDING_SPANS`.
    let mut full = PendingTransferBatch::new();
    for i in 0..(MAX_PENDING_SPANS as u64) {
        assert!(!full.needs_flush_before_write(span(10, i * 4, (i + 1) * 4)));
        full.record(BufferSpan::empty(), span(10, i * 4, (i + 1) * 4));
    }
    assert!(full.needs_flush_before_write(span(99, 0, 64)));
}
