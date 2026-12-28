//! Pure layout planner for WebKit's staged `Queue::write_texture` workaround.
//!
//! WebKit's `GPUQueue.writeTexture` intermittently drops whole texture uploads without reporting
//! an error. On WebKit only, `WebGpuQueue::write_texture` plans a 256-byte-row-aligned
//! `mappedAtCreation` `COPY_SRC` staging buffer + `copyBufferToTexture` submission here, falling
//! back to `queue.writeTexture` when a caller passes an invalid/unsupported layout or exceeds
//! `max_buffer_size` so WebGPU's own validation path handles the error.

use crate::types::{
    COPY_BYTES_PER_ROW_ALIGNMENT, Extent3d, TexelCopyBufferLayout, TextureAspect, TextureFormat,
};

/// Maximum integer representable exactly in a JS IEEE-754 `number` (`2^53 - 1`).
const MAX_JS_SAFE_INTEGER: u64 = (1u64 << 53) - 1;

/// Validated staging layout for re-encoding a `Queue::write_texture` call as a
/// 256-byte-row-aligned `mappedAtCreation` buffer + `copyBufferToTexture` submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StagedTextureWritePlan {
    pub src_offset: u64,
    pub row_bytes: u32,
    pub src_bytes_per_row: u32,
    pub src_rows_per_image: u32,
    pub dst_bytes_per_row: u32,
    pub height_in_blocks: u32,
    pub required_src_bytes: u64,
    pub staging_size: u64,
}

/// Outcome of planning a staged WebGPU texture write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StagedTextureWriteDecision {
    /// Zero-sized copy (`width`, `height`, or `depth_or_array_layers` is 0); no work needed.
    Empty,
    /// Valid layout fitting within `max_buffer_size`; stage via `mappedAtCreation` + `copyBufferToTexture`.
    Stage(StagedTextureWritePlan),
    /// Invalid/unsupported layout or exceeds `max_buffer_size`; fall back to `queue.writeTexture`
    /// so the browser's WebGPU validation path reports any error.
    FallbackDirect,
}

/// Plans a 256-byte-row-aligned `copyBufferToTexture` staging upload for `Queue::write_texture`.
#[must_use]
pub(crate) fn plan_staged_texture_write(
    format: TextureFormat,
    aspect: TextureAspect,
    size: Extent3d,
    data_layout: TexelCopyBufferLayout,
    data_len: usize,
    max_buffer_size: u64,
) -> StagedTextureWriteDecision {
    if size.width == 0 || size.height == 0 || size.depth_or_array_layers == 0 {
        return StagedTextureWriteDecision::Empty;
    }

    let (bw, bh) = format.block_dimensions();
    let Some(block_bytes) = format.block_copy_size(Some(aspect)) else {
        return StagedTextureWriteDecision::FallbackDirect;
    };
    if !size.width.is_multiple_of(bw) || !size.height.is_multiple_of(bh) {
        return StagedTextureWriteDecision::FallbackDirect;
    }

    let width_in_blocks = size.width / bw;
    let height_in_blocks = size.height / bh;
    let depth = size.depth_or_array_layers;

    let Some(row_bytes) = width_in_blocks.checked_mul(block_bytes) else {
        return StagedTextureWriteDecision::FallbackDirect;
    };
    let Some(dst_bytes_per_row) = row_bytes.checked_next_multiple_of(COPY_BYTES_PER_ROW_ALIGNMENT) else {
        return StagedTextureWriteDecision::FallbackDirect;
    };

    let src_bytes_per_row = match data_layout.bytes_per_row {
        Some(bpr) if bpr >= row_bytes => bpr,
        Some(_) => return StagedTextureWriteDecision::FallbackDirect,
        None if height_in_blocks == 1 && depth == 1 => row_bytes,
        None => return StagedTextureWriteDecision::FallbackDirect,
    };

    let src_rows_per_image = match data_layout.rows_per_image {
        Some(rpi) if rpi >= height_in_blocks => {
            if depth > 1 { rpi } else { height_in_blocks }
        }
        Some(_) => return StagedTextureWriteDecision::FallbackDirect,
        None if depth == 1 => height_in_blocks,
        None => return StagedTextureWriteDecision::FallbackDirect,
    };

    let Some(slice_prefix) = (if depth > 1 {
        u64::from(src_bytes_per_row)
            .checked_mul(u64::from(src_rows_per_image))
            .and_then(|bytes_per_image| u64::from(depth - 1).checked_mul(bytes_per_image))
    } else {
        Some(0)
    }) else {
        return StagedTextureWriteDecision::FallbackDirect;
    };

    let Some(row_prefix) = u64::from(height_in_blocks - 1).checked_mul(u64::from(src_bytes_per_row)) else {
        return StagedTextureWriteDecision::FallbackDirect;
    };
    let Some(required_src_bytes) = slice_prefix
        .checked_add(row_prefix)
        .and_then(|n| n.checked_add(u64::from(row_bytes)))
    else {
        return StagedTextureWriteDecision::FallbackDirect;
    };
    let Some(end_offset) = data_layout.offset.checked_add(required_src_bytes) else {
        return StagedTextureWriteDecision::FallbackDirect;
    };
    if end_offset > data_len as u64 || end_offset > MAX_JS_SAFE_INTEGER {
        return StagedTextureWriteDecision::FallbackDirect;
    }

    let Some(staging_size) = u64::from(dst_bytes_per_row)
        .checked_mul(u64::from(height_in_blocks))
        .and_then(|n| n.checked_mul(u64::from(depth)))
    else {
        return StagedTextureWriteDecision::FallbackDirect;
    };
    if staging_size > max_buffer_size || staging_size > MAX_JS_SAFE_INTEGER {
        return StagedTextureWriteDecision::FallbackDirect;
    }

    StagedTextureWriteDecision::Stage(StagedTextureWritePlan {
        src_offset: data_layout.offset,
        row_bytes,
        src_bytes_per_row,
        src_rows_per_image,
        dst_bytes_per_row,
        height_in_blocks,
        required_src_bytes,
        staging_size,
    })
}
