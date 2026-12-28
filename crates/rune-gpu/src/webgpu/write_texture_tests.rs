use super::write_texture::{
    StagedTextureWriteDecision, StagedTextureWritePlan, plan_staged_texture_write,
};
use crate::types::{
    AstcBlock, AstcChannel, COPY_BYTES_PER_ROW_ALIGNMENT, Extent3d, TexelCopyBufferLayout,
    TextureAspect, TextureFormat,
};

const DEFAULT_MAX_BUFFER: u64 = 256 * 1024 * 1024;

#[test]
fn zero_sized_extents_return_empty() {
    let layout = TexelCopyBufferLayout { offset: 0, bytes_per_row: None, rows_per_image: None };
    for size in [
        Extent3d { width: 0, height: 4, depth_or_array_layers: 1 },
        Extent3d { width: 4, height: 0, depth_or_array_layers: 1 },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 0 },
    ] {
        assert_eq!(
            plan_staged_texture_write(
                TextureFormat::Rgba8Unorm,
                TextureAspect::All,
                size,
                layout,
                0,
                DEFAULT_MAX_BUFFER,
            ),
            StagedTextureWriteDecision::Empty,
        );
    }
}

#[test]
fn unaligned_r8_glyph_and_aligned_rgba8_photo_pad_to_256_bytes() {
    let glyph = plan_staged_texture_write(
        TextureFormat::R8Unorm,
        TextureAspect::All,
        Extent3d { width: 13, height: 7, depth_or_array_layers: 1 },
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(13), rows_per_image: None },
        13 * 7,
        DEFAULT_MAX_BUFFER,
    );
    assert_eq!(
        glyph,
        StagedTextureWriteDecision::Stage(StagedTextureWritePlan {
            src_offset: 0,
            row_bytes: 13,
            src_bytes_per_row: 13,
            src_rows_per_image: 7,
            dst_bytes_per_row: COPY_BYTES_PER_ROW_ALIGNMENT,
            height_in_blocks: 7,
            required_src_bytes: 91,
            staging_size: 256 * 7,
        }),
    );

    let photo = plan_staged_texture_write(
        TextureFormat::Rgba8UnormSrgb,
        TextureAspect::All,
        Extent3d { width: 1600, height: 1200, depth_or_array_layers: 1 },
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(1600 * 4), rows_per_image: None },
        1600 * 1200 * 4,
        DEFAULT_MAX_BUFFER,
    );
    assert_eq!(
        photo,
        StagedTextureWriteDecision::Stage(StagedTextureWritePlan {
            src_offset: 0,
            row_bytes: 6400,
            src_bytes_per_row: 6400,
            src_rows_per_image: 1200,
            dst_bytes_per_row: 6400,
            height_in_blocks: 1200,
            required_src_bytes: 6400 * 1200,
            staging_size: 6400 * 1200,
        }),
    );
}

#[test]
fn single_row_allows_omitted_bytes_per_row_and_tight_last_row_for_strided_source() {
    let single = plan_staged_texture_write(
        TextureFormat::Rgba8Unorm,
        TextureAspect::All,
        Extent3d { width: 5, height: 1, depth_or_array_layers: 1 },
        TexelCopyBufferLayout { offset: 12, bytes_per_row: None, rows_per_image: None },
        12 + 20,
        DEFAULT_MAX_BUFFER,
    );
    assert_eq!(
        single,
        StagedTextureWriteDecision::Stage(StagedTextureWritePlan {
            src_offset: 12,
            row_bytes: 20,
            src_bytes_per_row: 20,
            src_rows_per_image: 1,
            dst_bytes_per_row: 256,
            height_in_blocks: 1,
            required_src_bytes: 20,
            staging_size: 256,
        }),
    );

    // 3 rows of 20 bytes with stride 64 only require 2 * 64 + 20 = 148 bytes (tight last row).
    let strided = plan_staged_texture_write(
        TextureFormat::Rgba8Unorm,
        TextureAspect::All,
        Extent3d { width: 5, height: 3, depth_or_array_layers: 1 },
        TexelCopyBufferLayout { offset: 8, bytes_per_row: Some(64), rows_per_image: Some(999_999) },
        8 + 2 * 64 + 20,
        DEFAULT_MAX_BUFFER,
    );
    assert_eq!(
        strided,
        StagedTextureWriteDecision::Stage(StagedTextureWritePlan {
            src_offset: 8,
            row_bytes: 20,
            src_bytes_per_row: 64,
            src_rows_per_image: 3,
            dst_bytes_per_row: 256,
            height_in_blocks: 3,
            required_src_bytes: 148,
            staging_size: 256 * 3,
        }),
    );
}

#[test]
fn multi_slice_upload_preserves_src_rows_per_image_and_packs_dst_slices() {
    // 2 slices of 4x3 RGBA8 (row_bytes = 16), src stride = 32, src rows_per_image = 5.
    // Required bytes = 1 * (32 * 5) + 2 * 32 + 16 = 240.
    let multi = plan_staged_texture_write(
        TextureFormat::Rgba8Unorm,
        TextureAspect::All,
        Extent3d { width: 4, height: 3, depth_or_array_layers: 2 },
        TexelCopyBufferLayout { offset: 4, bytes_per_row: Some(32), rows_per_image: Some(5) },
        4 + 240,
        DEFAULT_MAX_BUFFER,
    );
    assert_eq!(
        multi,
        StagedTextureWriteDecision::Stage(StagedTextureWritePlan {
            src_offset: 4,
            row_bytes: 16,
            src_bytes_per_row: 32,
            src_rows_per_image: 5,
            dst_bytes_per_row: 256,
            height_in_blocks: 3,
            required_src_bytes: 240,
            staging_size: 256 * 3 * 2,
        }),
    );
}

#[test]
fn compressed_and_depth_stencil_formats_respect_block_and_aspect_rules() {
    // BC7 8x8 -> 2x2 blocks, 16 B/block -> 32 B/row, 2 block-rows.
    let bc7 = plan_staged_texture_write(
        TextureFormat::Bc7RgbaUnorm,
        TextureAspect::All,
        Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(32), rows_per_image: None },
        64,
        DEFAULT_MAX_BUFFER,
    );
    assert_eq!(
        bc7,
        StagedTextureWriteDecision::Stage(StagedTextureWritePlan {
            src_offset: 0,
            row_bytes: 32,
            src_bytes_per_row: 32,
            src_rows_per_image: 2,
            dst_bytes_per_row: 256,
            height_in_blocks: 2,
            required_src_bytes: 64,
            staging_size: 256 * 2,
        }),
    );

    // ASTC 6x5: 12x10 -> 2x2 blocks -> 32 B/row; misaligned 10x10 falls back to direct.
    let astc_fmt = TextureFormat::Astc { block: AstcBlock::B6x5, channel: AstcChannel::Unorm };
    assert!(matches!(
        plan_staged_texture_write(
            astc_fmt,
            TextureAspect::All,
            Extent3d { width: 12, height: 10, depth_or_array_layers: 1 },
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(32), rows_per_image: None },
            64,
            DEFAULT_MAX_BUFFER,
        ),
        StagedTextureWriteDecision::Stage(_),
    ));
    assert_eq!(
        plan_staged_texture_write(
            astc_fmt,
            TextureAspect::All,
            Extent3d { width: 10, height: 10, depth_or_array_layers: 1 },
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(32), rows_per_image: None },
            64,
            DEFAULT_MAX_BUFFER,
        ),
        StagedTextureWriteDecision::FallbackDirect,
    );

    // Depth32FloatStencil8 requires explicit DepthOnly or StencilOnly aspect; All falls back.
    assert!(matches!(
        plan_staged_texture_write(
            TextureFormat::Depth32FloatStencil8,
            TextureAspect::StencilOnly,
            Extent3d { width: 4, height: 2, depth_or_array_layers: 1 },
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None },
            8,
            DEFAULT_MAX_BUFFER,
        ),
        StagedTextureWriteDecision::Stage(p) if p.row_bytes == 4 && p.staging_size == 512,
    ));
    assert_eq!(
        plan_staged_texture_write(
            TextureFormat::Depth32FloatStencil8,
            TextureAspect::All,
            Extent3d { width: 4, height: 2, depth_or_array_layers: 1 },
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: None },
            32,
            DEFAULT_MAX_BUFFER,
        ),
        StagedTextureWriteDecision::FallbackDirect,
    );
    assert_eq!(
        plan_staged_texture_write(
            TextureFormat::Depth24Plus,
            TextureAspect::DepthOnly,
            Extent3d { width: 4, height: 2, depth_or_array_layers: 1 },
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: None },
            32,
            DEFAULT_MAX_BUFFER,
        ),
        StagedTextureWriteDecision::FallbackDirect,
    );
}

#[test]
fn invalid_layouts_and_oversized_buffers_fall_back_to_direct_write_texture() {
    // Missing bytes_per_row when height > 1.
    assert_eq!(
        plan_staged_texture_write(
            TextureFormat::Rgba8Unorm,
            TextureAspect::All,
            Extent3d { width: 4, height: 2, depth_or_array_layers: 1 },
            TexelCopyBufferLayout { offset: 0, bytes_per_row: None, rows_per_image: None },
            64,
            DEFAULT_MAX_BUFFER,
        ),
        StagedTextureWriteDecision::FallbackDirect,
    );

    // bytes_per_row smaller than row_bytes.
    assert_eq!(
        plan_staged_texture_write(
            TextureFormat::Rgba8Unorm,
            TextureAspect::All,
            Extent3d { width: 4, height: 2, depth_or_array_layers: 1 },
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(12), rows_per_image: None },
            64,
            DEFAULT_MAX_BUFFER,
        ),
        StagedTextureWriteDecision::FallbackDirect,
    );

    // Missing rows_per_image or rows_per_image < height when depth > 1.
    assert_eq!(
        plan_staged_texture_write(
            TextureFormat::Rgba8Unorm,
            TextureAspect::All,
            Extent3d { width: 4, height: 2, depth_or_array_layers: 2 },
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: None },
            128,
            DEFAULT_MAX_BUFFER,
        ),
        StagedTextureWriteDecision::FallbackDirect,
    );
    assert_eq!(
        plan_staged_texture_write(
            TextureFormat::Rgba8Unorm,
            TextureAspect::All,
            Extent3d { width: 4, height: 2, depth_or_array_layers: 2 },
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(1) },
            128,
            DEFAULT_MAX_BUFFER,
        ),
        StagedTextureWriteDecision::FallbackDirect,
    );

    // Source buffer too short by 1 byte.
    assert_eq!(
        plan_staged_texture_write(
            TextureFormat::Rgba8Unorm,
            TextureAspect::All,
            Extent3d { width: 4, height: 2, depth_or_array_layers: 1 },
            TexelCopyBufferLayout { offset: 4, bytes_per_row: Some(16), rows_per_image: None },
            4 + 31,
            DEFAULT_MAX_BUFFER,
        ),
        StagedTextureWriteDecision::FallbackDirect,
    );

    // Exceeds device max_buffer_size.
    assert_eq!(
        plan_staged_texture_write(
            TextureFormat::R8Unorm,
            TextureAspect::All,
            Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None },
            16,
            512,
        ),
        StagedTextureWriteDecision::FallbackDirect,
    );

    // Offset overflow.
    assert_eq!(
        plan_staged_texture_write(
            TextureFormat::R8Unorm,
            TextureAspect::All,
            Extent3d { width: 4, height: 1, depth_or_array_layers: 1 },
            TexelCopyBufferLayout { offset: u64::MAX, bytes_per_row: None, rows_per_image: None },
            16,
            DEFAULT_MAX_BUFFER,
        ),
        StagedTextureWriteDecision::FallbackDirect,
    );
}
