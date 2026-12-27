//! Unit tests (and optional live-device escape-hatch checks) for skipping redundant Vulkan
//! texture zero-initialization.

use crate::types::{
    DeviceDescriptor, Extent3d, ImageSubresourceRange, InstanceDescriptor, LoadOp, Origin3d,
    RequestAdapterOptions, TextureAspect, TextureDescriptor, TextureDimension, TextureFormat,
    TextureUsages,
};
use crate::vulkan::command::scratch::EncoderUses;
use crate::vulkan::copy_check::CopyTextureMeta;
use crate::vulkan::device::ImageAccessState;
use crate::vulkan::exports;
use crate::vulkan::pipeline::{load_op_code, vk_load_op};
use crate::vulkan::state_for_layout;
use crate::vulkan::vk_ffi as vk;

use super::fixup::{FixupTransition, plan_batch_layout_fixups};
use super::pending_init::{
    InitTouch, collect_skipped_pending_inits, depth_stencil_clears_all_aspects,
    discard_transition_src_stage, is_full_attachment_clear, is_full_texture_clear_range,
    is_full_texture_copy_overwrite, is_full_texture_overwrite,
};
use super::submit::INLINE_SUBMIT_SCRATCH;

fn meta_2d(width: u32, height: u32, format: TextureFormat) -> CopyTextureMeta {
    CopyTextureMeta {
        format,
        dimension: TextureDimension::D2,
        size: Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        array_layer_count: 1,
        sample_count: 1,
    }
}

fn ext(width: u32, height: u32, depth_or_array_layers: u32) -> Extent3d {
    Extent3d {
        width,
        height,
        depth_or_array_layers,
    }
}

fn touch(tex_key: usize, first_use_full_overwrite: bool) -> InitTouch {
    InitTouch {
        tex_key,
        first_use_full_overwrite,
    }
}

#[test]
fn full_texture_overwrite_accepts_only_complete_single_subresource_color_copies() {
    let rgba = meta_2d(64, 32, TextureFormat::Rgba8Unorm);
    assert!(is_full_texture_overwrite(
        rgba,
        0,
        Origin3d::ZERO,
        ext(64, 32, 1),
        TextureAspect::All,
    ));

    // Partial extents, zero extents, and non-zero origins keep zero-init.
    for (origin, size) in [
        (Origin3d::ZERO, ext(63, 32, 1)),
        (Origin3d::ZERO, ext(64, 31, 1)),
        (Origin3d::ZERO, ext(0, 32, 1)),
        (Origin3d::ZERO, ext(64, 0, 1)),
        (Origin3d::ZERO, ext(64, 32, 0)),
        (Origin3d { x: 1, y: 0, z: 0 }, ext(63, 32, 1)),
        (Origin3d { x: 0, y: 1, z: 0 }, ext(64, 31, 1)),
        (Origin3d { x: 0, y: 0, z: 1 }, ext(64, 32, 1)),
        (Origin3d { x: 4, y: 4, z: 0 }, ext(64, 32, 1)),
    ] {
        assert!(!is_full_texture_overwrite(
            rgba,
            0,
            origin,
            size,
            TextureAspect::All,
        ));
    }

    // Zero-sized metadata is rejected.
    let empty = meta_2d(0, 32, TextureFormat::Rgba8Unorm);
    assert!(!is_full_texture_overwrite(
        empty,
        0,
        Origin3d::ZERO,
        ext(0, 32, 1),
        TextureAspect::All,
    ));

    // Multi-mip, non-zero mip level, texture arrays, and MSAA keep zero-init.
    assert!(!is_full_texture_overwrite(
        CopyTextureMeta {
            mip_level_count: 2,
            ..rgba
        },
        0,
        Origin3d::ZERO,
        ext(64, 32, 1),
        TextureAspect::All,
    ));
    assert!(!is_full_texture_overwrite(
        rgba,
        1,
        Origin3d::ZERO,
        ext(32, 16, 1),
        TextureAspect::All,
    ));
    assert!(!is_full_texture_overwrite(
        CopyTextureMeta {
            size: ext(64, 32, 4),
            array_layer_count: 4,
            ..rgba
        },
        0,
        Origin3d::ZERO,
        ext(64, 32, 4),
        TextureAspect::All,
    ));
    assert!(!is_full_texture_overwrite(
        CopyTextureMeta {
            size: ext(64, 32, 2),
            array_layer_count: 1,
            ..rgba
        },
        0,
        Origin3d::ZERO,
        ext(64, 32, 2),
        TextureAspect::All,
    ));
    assert!(!is_full_texture_overwrite(
        CopyTextureMeta {
            sample_count: 4,
            ..rgba
        },
        0,
        Origin3d::ZERO,
        ext(64, 32, 1),
        TextureAspect::All,
    ));

    // Non-All aspects keep zero-init.
    for aspect in [
        TextureAspect::DepthOnly,
        TextureAspect::StencilOnly,
        TextureAspect::Plane0,
        TextureAspect::Plane1,
    ] {
        assert!(!is_full_texture_overwrite(
            rgba,
            0,
            Origin3d::ZERO,
            ext(64, 32, 1),
            aspect,
        ));
    }
}

#[test]
fn full_texture_overwrite_handles_1d_3d_compressed_depth_and_planar_formats() {
    let d1 = CopyTextureMeta {
        format: TextureFormat::R8Unorm,
        dimension: TextureDimension::D1,
        size: ext(128, 1, 1),
        mip_level_count: 1,
        array_layer_count: 1,
        sample_count: 1,
    };
    assert!(is_full_texture_overwrite(
        d1,
        0,
        Origin3d::ZERO,
        ext(128, 1, 1),
        TextureAspect::All,
    ));

    let d3 = CopyTextureMeta {
        format: TextureFormat::Rgba8Unorm,
        dimension: TextureDimension::D3,
        size: ext(16, 16, 8),
        mip_level_count: 1,
        array_layer_count: 1,
        sample_count: 1,
    };
    assert!(is_full_texture_overwrite(
        d3,
        0,
        Origin3d::ZERO,
        ext(16, 16, 8),
        TextureAspect::All,
    ));
    assert!(!is_full_texture_overwrite(
        d3,
        0,
        Origin3d::ZERO,
        ext(16, 16, 4),
        TextureAspect::All,
    ));
    assert!(!is_full_texture_overwrite(
        d3,
        0,
        Origin3d { x: 0, y: 0, z: 2 },
        ext(16, 16, 6),
        TextureAspect::All,
    ));

    // Compressed block-aligned full mip-0 is allowed; unaligned dimensions are rejected.
    let bc7 = meta_2d(16, 12, TextureFormat::Bc7RgbaUnorm);
    assert!(is_full_texture_overwrite(
        bc7,
        0,
        Origin3d::ZERO,
        ext(16, 12, 1),
        TextureAspect::All,
    ));
    assert!(!is_full_texture_overwrite(
        meta_2d(14, 12, TextureFormat::Bc7RgbaUnorm),
        0,
        Origin3d::ZERO,
        ext(14, 12, 1),
        TextureAspect::All,
    ));
    assert!(!is_full_texture_overwrite(
        meta_2d(16, 10, TextureFormat::Bc7RgbaUnorm),
        0,
        Origin3d::ZERO,
        ext(16, 10, 1),
        TextureAspect::All,
    ));
    assert!(!is_full_texture_overwrite(
        bc7,
        0,
        Origin3d::ZERO,
        ext(8, 12, 1),
        TextureAspect::All,
    ));

    // Depth/stencil and multi-planar copies stay conservatively zero-initialized.
    for fmt in [
        TextureFormat::Depth16Unorm,
        TextureFormat::Depth24Plus,
        TextureFormat::Depth32Float,
        TextureFormat::Stencil8,
        TextureFormat::Depth24PlusStencil8,
        TextureFormat::Depth32FloatStencil8,
        TextureFormat::NV12,
        TextureFormat::P010,
    ] {
        let m = meta_2d(16, 16, fmt);
        assert!(!is_full_texture_overwrite(
            m,
            0,
            Origin3d::ZERO,
            ext(16, 16, 1),
            TextureAspect::All,
        ));
    }
}

#[test]
fn clear_range_and_render_pass_attachment_clear_predicates() {
    let load = load_op_code(&LoadOp::<f32>::Load);
    let clear = load_op_code(&LoadOp::Clear(0.0_f32));
    let dont_care = 2_u8;
    assert_eq!(vk_load_op(dont_care), vk::AttachmentLoadOp::DONT_CARE);

    // clear_texture supports full uncompressed color and depth/stencil with Aspect::All.
    let rgba = meta_2d(32, 32, TextureFormat::Rgba8Unorm);
    assert!(is_full_texture_clear_range(
        rgba,
        0,
        1,
        0,
        1,
        TextureAspect::All
    ));
    assert!(!is_full_texture_clear_range(
        rgba,
        0,
        0,
        0,
        1,
        TextureAspect::All
    ));
    assert!(!is_full_texture_clear_range(
        rgba,
        1,
        1,
        0,
        1,
        TextureAspect::All
    ));
    assert!(!is_full_texture_clear_range(
        rgba,
        0,
        1,
        1,
        1,
        TextureAspect::All
    ));
    assert!(!is_full_texture_clear_range(
        rgba,
        0,
        1,
        0,
        1,
        TextureAspect::DepthOnly
    ));
    assert!(!is_full_texture_clear_range(
        CopyTextureMeta {
            mip_level_count: 2,
            ..rgba
        },
        0,
        2,
        0,
        1,
        TextureAspect::All,
    ));
    assert!(!is_full_texture_clear_range(
        meta_2d(16, 16, TextureFormat::Bc7RgbaUnorm),
        0,
        1,
        0,
        1,
        TextureAspect::All,
    ));
    let d24s8 = meta_2d(32, 32, TextureFormat::Depth24PlusStencil8);
    assert!(is_full_texture_clear_range(
        d24s8,
        0,
        1,
        0,
        1,
        TextureAspect::All
    ));
    assert!(!is_full_texture_clear_range(
        d24s8,
        0,
        1,
        0,
        1,
        TextureAspect::DepthOnly
    ));

    // Depth/stencil aspect-clear checks require LoadOp::Clear on every present aspect.
    assert!(depth_stencil_clears_all_aspects(
        TextureFormat::Depth32Float,
        clear,
        dont_care
    ));
    assert!(!depth_stencil_clears_all_aspects(
        TextureFormat::Depth32Float,
        load,
        clear
    ));
    assert!(!depth_stencil_clears_all_aspects(
        TextureFormat::Depth32Float,
        dont_care,
        clear
    ));
    assert!(depth_stencil_clears_all_aspects(
        TextureFormat::Stencil8,
        dont_care,
        clear
    ));
    assert!(!depth_stencil_clears_all_aspects(
        TextureFormat::Stencil8,
        clear,
        load
    ));
    assert!(depth_stencil_clears_all_aspects(
        TextureFormat::Depth24PlusStencil8,
        clear,
        clear
    ));
    assert!(!depth_stencil_clears_all_aspects(
        TextureFormat::Depth24PlusStencil8,
        clear,
        load
    ));
    assert!(!depth_stencil_clears_all_aspects(
        TextureFormat::Depth24PlusStencil8,
        clear,
        dont_care,
    ));
    assert!(!depth_stencil_clears_all_aspects(
        TextureFormat::Depth24PlusStencil8,
        load,
        clear
    ));
    assert!(!depth_stencil_clears_all_aspects(
        TextureFormat::Rgba8Unorm,
        clear,
        clear
    ));

    // Render-pass attachment clears accept full 2D views (including sRGB view aliases).
    assert!(is_full_attachment_clear(
        rgba,
        TextureFormat::Rgba8Unorm,
        0,
        1,
        0,
        1,
        ext(32, 32, 1),
        true,
    ));
    assert!(is_full_attachment_clear(
        rgba,
        TextureFormat::Rgba8UnormSrgb,
        0,
        1,
        0,
        1,
        ext(32, 32, 1),
        true,
    ));
    assert!(!is_full_attachment_clear(
        rgba,
        TextureFormat::Rgba8Unorm,
        0,
        1,
        0,
        1,
        ext(32, 32, 1),
        false,
    ));
    // Aspect-narrowed view of combined depth/stencil must not skip zero-init.
    assert!(!is_full_attachment_clear(
        d24s8,
        TextureFormat::Depth24Plus,
        0,
        1,
        0,
        1,
        ext(32, 32, 1),
        true,
    ));
    assert!(!is_full_attachment_clear(
        d24s8,
        TextureFormat::Stencil8,
        0,
        1,
        0,
        1,
        ext(32, 32, 1),
        true,
    ));
    assert!(is_full_attachment_clear(
        d24s8,
        TextureFormat::Depth24PlusStencil8,
        0,
        1,
        0,
        1,
        ext(32, 32, 1),
        true,
    ));
    // Mismatched extent, MSAA, or non-2D texture stays zero-initialized.
    assert!(!is_full_attachment_clear(
        rgba,
        TextureFormat::Rgba8Unorm,
        0,
        1,
        0,
        1,
        ext(16, 16, 1),
        true,
    ));
    assert!(!is_full_attachment_clear(
        CopyTextureMeta {
            sample_count: 4,
            ..rgba
        },
        TextureFormat::Rgba8Unorm,
        0,
        1,
        0,
        1,
        ext(32, 32, 1),
        true,
    ));
    assert!(!is_full_attachment_clear(
        CopyTextureMeta {
            dimension: TextureDimension::D3,
            ..rgba
        },
        TextureFormat::Rgba8Unorm,
        0,
        1,
        0,
        1,
        ext(32, 32, 1),
        true,
    ));
}

#[test]
fn collect_skipped_pending_inits_respects_order_conflicts_raw_cmds_and_spill() {
    // Empty inputs.
    assert!(collect_skipped_pending_inits([], [(false, vec![touch(1, true)])]).is_empty());
    assert!(collect_skipped_pending_inits([1, 2], [(false, Vec::new())]).is_empty());

    // Multi-CB ordering:
    // 1: full overwrite in cb0, read in cb1 -> skip.
    // 2: read in cb0, full overwrite in cb1 -> must init.
    // 3: untouched in cb0, full overwrite in cb1 -> skip.
    // 4: untouched in all CBs -> must init.
    // 99: not pending -> ignored.
    let skipped = collect_skipped_pending_inits(
        [1, 2, 3, 4, 1],
        [
            (
                false,
                vec![touch(1, true), touch(2, false), touch(99, true)],
            ),
            (false, vec![touch(1, false), touch(2, true), touch(3, true)]),
        ],
    );
    assert_eq!(skipped.len(), 2);
    assert!(skipped.contains(1));
    assert!(!skipped.contains(2));
    assert!(skipped.contains(3));
    assert!(!skipped.contains(4));
    assert!(!skipped.contains(99));

    // Within-CB conflicting entries (any iteration order) stay conservative.
    for pair in [
        vec![touch(10, true), touch(10, false)],
        vec![touch(10, false), touch(10, true)],
    ] {
        let res = collect_skipped_pending_inits([10], [(false, pair)]);
        assert!(!res.contains(10));
    }

    // Raw Vulkan escape hatch stops scanning for still-unseen textures while preserving
    // textures already committed as overwritten by earlier command buffers.
    let raw_res = collect_skipped_pending_inits(
        [1, 2, 3],
        [
            (false, vec![touch(1, true)]),
            (true, vec![touch(2, true)]),
            (false, vec![touch(3, true)]),
        ],
    );
    assert!(raw_res.contains(1));
    assert!(!raw_res.contains(2));
    assert!(!raw_res.contains(3));

    // Inline up to INLINE_SUBMIT_SCRATCH, spills to FxHashMap above it.
    let inline_keys: Vec<usize> = (1..=INLINE_SUBMIT_SCRATCH).collect();
    let inline_touches: Vec<InitTouch> = inline_keys.iter().map(|&k| touch(k, true)).collect();
    let inline_skip = collect_skipped_pending_inits(inline_keys, [(false, inline_touches)]);
    assert_eq!(inline_skip.len(), INLINE_SUBMIT_SCRATCH);
    assert!(!inline_skip.spilled());

    let spill_count = INLINE_SUBMIT_SCRATCH + 5;
    let spill_keys: Vec<usize> = (100..100 + spill_count).collect();
    let spill_touches: Vec<InitTouch> = spill_keys.iter().map(|&k| touch(k, true)).collect();
    let spill_skip = collect_skipped_pending_inits(spill_keys.clone(), [(false, spill_touches)]);
    assert_eq!(spill_skip.len(), spill_count);
    assert!(spill_skip.spilled());
    for key in spill_keys {
        assert!(spill_skip.contains(key));
    }
}

#[test]
fn fixup_with_skipped_undefined_override_emits_no_preamble_for_overwrite_and_reconciles_fallback() {
    let sampled = state_for_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    let transfer_src = state_for_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
    let skipped =
        collect_skipped_pending_inits([1, 2], [(false, vec![touch(1, true), touch(2, true)])]);

    // Texture 1: recorded UNDEFINED -> SHADER_READ_ONLY_OPTIMAL, then cb1 copies out.
    // Texture 2: recorded assuming SHADER_READ_ONLY_OPTIMAL (fallback when assumed_initial wasn't UNDEFINED).
    let batches = vec![
        vec![
            FixupTransition {
                tex_key: 1,
                image: vk::Image::from_raw(0x10),
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip: 0,
                layer: 0,
                assumed_initial: ImageAccessState::UNDEFINED,
                final_state: sampled,
                first_use_barrier: true, skip_preamble_fixup: false,
                required_aspects: vk::ImageAspectFlags::empty(),
                final_valid_aspects: None,
            },
            FixupTransition {
                tex_key: 2,
                image: vk::Image::from_raw(0x20),
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip: 0,
                layer: 0,
                assumed_initial: sampled,
                final_state: sampled,
                first_use_barrier: true, skip_preamble_fixup: false,
                required_aspects: vk::ImageAspectFlags::empty(),
                final_valid_aspects: None,
            },
        ],
        vec![FixupTransition {
            tex_key: 1,
            image: vk::Image::from_raw(0x10),
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip: 0,
            layer: 0,
            assumed_initial: sampled,
            final_state: transfer_src,
            first_use_barrier: true, skip_preamble_fixup: false,
            required_aspects: vk::ImageAspectFlags::empty(),
            final_valid_aspects: None,
        }],
    ];

    let plans = plan_batch_layout_fixups(&batches, |_, _, tr| {
        if skipped.contains(tr.tex_key) {
            ImageAccessState::UNDEFINED
        } else {
            sampled
        }
    });
    assert!(plans[0].memory_barriers.is_empty());
    assert_eq!(plans[0].image_barriers.len(), 1);
    let ib = plans[0].image_barriers[0].barrier;
    assert_eq!(ib.image, vk::Image::from_raw(0x20));
    assert_eq!(ib.old_layout, vk::ImageLayout::UNDEFINED);
    assert_eq!(ib.new_layout, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    // cb1 starts from cb0's committed sampled state, so no extra preamble is emitted.
    assert!(plans[1].is_empty());
}

#[test]
fn full_texture_copy_overwrite_validates_source_aspect_and_format_compatibility() {
    let rgba = meta_2d(32, 32, TextureFormat::Rgba8Unorm);
    let rgba_srgb = meta_2d(32, 32, TextureFormat::Rgba8UnormSrgb);
    let r8 = meta_2d(32, 32, TextureFormat::R8Unorm);
    let full = ext(32, 32, 1);

    // Matching color formats (including sRGB/linear alias) with All/All pass.
    assert!(is_full_texture_copy_overwrite(
        TextureFormat::Rgba8Unorm,
        TextureAspect::All,
        rgba,
        0,
        Origin3d::ZERO,
        full,
        TextureAspect::All,
    ));
    assert!(is_full_texture_copy_overwrite(
        TextureFormat::Rgba8Unorm,
        TextureAspect::All,
        rgba_srgb,
        0,
        Origin3d::ZERO,
        full,
        TextureAspect::All,
    ));
    assert!(is_full_texture_copy_overwrite(
        TextureFormat::Rgba8UnormSrgb,
        TextureAspect::All,
        rgba,
        0,
        Origin3d::ZERO,
        full,
        TextureAspect::All,
    ));

    // Invalid source aspects on a color source must not mark the destination as fully overwritten.
    for bad_src in [
        TextureAspect::DepthOnly,
        TextureAspect::StencilOnly,
        TextureAspect::Plane0,
        TextureAspect::Plane1,
        TextureAspect::Plane2,
    ] {
        assert!(!is_full_texture_copy_overwrite(
            TextureFormat::Rgba8Unorm,
            bad_src,
            rgba,
            0,
            Origin3d::ZERO,
            full,
            TextureAspect::All,
        ));
        assert!(!is_full_texture_copy_overwrite(
            TextureFormat::Rgba8Unorm,
            bad_src,
            rgba,
            0,
            Origin3d::ZERO,
            full,
            bad_src,
        ));
    }

    // Mismatched aspects, incompatible formats, depth/stencil, planar, and partial copies stay false.
    assert!(!is_full_texture_copy_overwrite(
        TextureFormat::R8Unorm,
        TextureAspect::All,
        rgba,
        0,
        Origin3d::ZERO,
        full,
        TextureAspect::All,
    ));
    assert!(!is_full_texture_copy_overwrite(
        TextureFormat::Depth32Float,
        TextureAspect::DepthOnly,
        meta_2d(32, 32, TextureFormat::Depth32Float),
        0,
        Origin3d::ZERO,
        full,
        TextureAspect::All,
    ));
    assert!(!is_full_texture_copy_overwrite(
        TextureFormat::Depth32Float,
        TextureAspect::All,
        meta_2d(32, 32, TextureFormat::Depth32Float),
        0,
        Origin3d::ZERO,
        full,
        TextureAspect::All,
    ));
    assert!(!is_full_texture_copy_overwrite(
        TextureFormat::NV12,
        TextureAspect::Plane0,
        r8,
        0,
        Origin3d::ZERO,
        full,
        TextureAspect::All,
    ));
    assert!(!is_full_texture_copy_overwrite(
        TextureFormat::NV12,
        TextureAspect::All,
        meta_2d(32, 32, TextureFormat::NV12),
        0,
        Origin3d::ZERO,
        full,
        TextureAspect::All,
    ));
    assert!(!is_full_texture_copy_overwrite(
        TextureFormat::Rgba8Unorm,
        TextureAspect::All,
        rgba,
        0,
        Origin3d::ZERO,
        ext(16, 32, 1),
        TextureAspect::All,
    ));
}

#[test]
fn discard_transition_src_stage_chains_with_fixup_memory_barrier() {
    // First transition from empty UNDEFINED snapshot promotes TOP_OF_PIPE/empty to ALL_COMMANDS
    // so it chains with `fixup`'s `dstStageMask = ALL_COMMANDS` global `VkMemoryBarrier`.
    let discard_stage = discard_transition_src_stage(true, ImageAccessState::UNDEFINED);
    assert_eq!(discard_stage, vk::PipelineStageFlags::ALL_COMMANDS);
    assert_eq!(
        discard_transition_src_stage(
            true,
            ImageAccessState {
                layout: vk::ImageLayout::UNDEFINED,
                stage: vk::PipelineStageFlags::empty(),
                access: vk::AccessFlags::empty(),
            },
        ),
        vk::PipelineStageFlags::ALL_COMMANDS,
    );

    // Non-first transitions, non-empty prior access (e.g. discarded transient), and non-UNDEFINED
    // layouts preserve `prev.stage`.
    assert_eq!(
        discard_transition_src_stage(false, ImageAccessState::UNDEFINED),
        vk::PipelineStageFlags::TOP_OF_PIPE,
    );
    let discarded_transient = ImageAccessState {
        layout: vk::ImageLayout::UNDEFINED,
        stage: vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
        access: vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
    };
    assert_eq!(
        discard_transition_src_stage(true, discarded_transient),
        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
    );
    let transfer_dst = state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);
    assert_eq!(
        discard_transition_src_stage(true, transfer_dst),
        vk::PipelineStageFlags::TRANSFER,
    );

    // Same-batch WAW: cb0 writes the image, cb1 was recorded assuming UNDEFINED (e.g. via
    // `is_pending_init_hint()`). The preamble memory barrier and cb1's discard transition both use
    // `ALL_COMMANDS`, forming a valid Vulkan dependency chain.
    let sampled = state_for_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    let batches = vec![
        vec![FixupTransition {
            tex_key: 7,
            image: vk::Image::from_raw(0x70),
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip: 0,
            layer: 0,
            assumed_initial: sampled,
            final_state: transfer_dst,
            first_use_barrier: true, skip_preamble_fixup: false,
            required_aspects: vk::ImageAspectFlags::empty(),
            final_valid_aspects: None,
        }],
        vec![FixupTransition {
            tex_key: 7,
            image: vk::Image::from_raw(0x70),
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip: 0,
            layer: 0,
            assumed_initial: ImageAccessState::UNDEFINED,
            final_state: sampled,
            first_use_barrier: true, skip_preamble_fixup: false,
            required_aspects: vk::ImageAspectFlags::empty(),
            final_valid_aspects: None,
        }],
    ];
    let plans = plan_batch_layout_fixups(&batches, |_, _, _| sampled);
    assert!(plans[0].is_empty());
    assert!(plans[1].image_barriers.is_empty());
    assert_eq!(plans[1].memory_barriers.len(), 1);
    let mb = plans[1].memory_barriers[0];
    assert_eq!(mb.src_stage, vk::PipelineStageFlags::TRANSFER);
    assert_eq!(mb.barrier.src_access_mask, vk::AccessFlags::TRANSFER_WRITE);
    assert_eq!(mb.dst_stage, discard_stage);
    assert_eq!(
        mb.barrier.dst_access_mask,
        vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
    );
}

#[test]
fn encoder_uses_raw_vk_cmd_flag_round_trips_and_blocks_skip() {
    let mut uses = EncoderUses::default();
    assert!(!uses.has_raw_vk_cmd());
    assert!(uses.is_empty());
    uses.mark_raw_vk_cmd();
    assert!(uses.has_raw_vk_cmd());
    assert!(!uses.is_empty());

    let skipped = collect_skipped_pending_inits(
        [1, 2],
        [(uses.has_raw_vk_cmd(), vec![touch(1, true), touch(2, true)])],
    );
    assert!(skipped.is_empty());

    uses.clear();
    assert!(!uses.has_raw_vk_cmd());
    assert!(uses.is_empty());
}

fn open_test_device() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

#[test]
fn live_raw_escape_hatches_disable_skip_and_overwrite_flag() {
    let Some((device, _queue)) = open_test_device() else {
        return;
    };
    let tex = device
        .0
        .create_texture(&TextureDescriptor {
            label: Some("raw-escape-check"),
            size: ext(8, 8, 1),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .expect("tex");
    let full_range = ImageSubresourceRange {
        aspect: TextureAspect::All,
        base_mip_level: 0,
        mip_level_count: None,
        base_array_layer: 0,
        array_layer_count: None,
    };

    // Control: full clear with no raw escape hatch marks overwrite and starts from UNDEFINED.
    let mut enc = device.0.create_command_encoder().expect("enc");
    enc.clear_texture(&tex, &full_range).expect("clear");
    let cb = enc.finish().expect("finish");
    assert!(!cb.uses.has_raw_vk_cmd());
    assert_eq!(cb.uses.image_transitions.len(), 1);
    assert!(cb.uses.image_transitions[0].first_use_full_overwrite);
    assert_eq!(
        cb.uses.image_transitions[0].assumed_initial,
        ImageAccessState::UNDEFINED,
    );

    // `raw_handle` before clear prevents UNDEFINED assumption and disables overwrite flag.
    let mut enc = device.0.create_command_encoder().expect("enc");
    assert_ne!(enc.raw_handle(), vk::CommandBuffer::null());
    enc.clear_texture(&tex, &full_range).expect("clear");
    let cb = enc.finish().expect("finish");
    assert!(cb.uses.has_raw_vk_cmd());
    assert!(!cb.uses.image_transitions[0].first_use_full_overwrite);
    assert_ne!(
        cb.uses.image_transitions[0].assumed_initial.layout,
        vk::ImageLayout::UNDEFINED,
    );

    // `raw_handle`, `pipeline_barrier_raw`, and `with_raw_vk_cmd` after clear disable skip too.
    for mode in 0..3u8 {
        let mut enc = device.0.create_command_encoder().expect("enc");
        enc.clear_texture(&tex, &full_range).expect("clear");
        match mode {
            0 => assert_ne!(enc.raw_handle(), vk::CommandBuffer::null()),
            1 => {
                // SAFETY: empty barrier slices reference no handles while `enc` is recording.
                unsafe {
                    enc.pipeline_barrier_raw(
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        &[],
                        &[],
                        &[],
                    );
                }
            }
            _ => {
                // SAFETY: callback only inspects the live recording command buffer handle.
                unsafe {
                    enc.with_raw_vk_cmd(|_, cmd| assert_ne!(cmd, vk::CommandBuffer::null()));
                }
            }
        }
        let cb = enc.finish().expect("finish");
        assert!(cb.uses.has_raw_vk_cmd(), "mode {mode}");
        assert!(
            !cb.uses.image_transitions[0].first_use_full_overwrite,
            "mode {mode}"
        );
    }
}
