//! Pure-Rust WebKit detection and 256-byte-aligned staging-buffer layout/packing for
//! `WebGpuQueue::write_texture`.
//!
//! WebKit's `GPUQueue.writeTexture` can intermittently drop an entire upload without reporting an
//! error (leaving glyphs, icons, and images blank). On WebKit only, `WebGpuQueue::write_texture`
//! copies texels into a `mappedAtCreation` `COPY_SRC` buffer with rows padded to
//! [`COPY_BYTES_PER_ROW_ALIGNMENT`] and submits `copyBufferToTexture`. Other browsers and native
//! backends keep their existing upload paths unchanged.

use crate::types::{
    COPY_BUFFER_ALIGNMENT, COPY_BYTES_PER_ROW_ALIGNMENT, Extent3d, TexelCopyBufferLayout,
    TextureAspect, TextureFormat,
};

/// Upper bound on the reusable scratch buffer used to batch padded rows across the WASM/JS
/// boundary. Stays well below `MAX_WRITE_SCRATCH_CAP` (1 MiB) so large unaligned images never
/// force a full-image WASM heap allocation.
pub(super) const STAGED_WRITE_CHUNK_BYTES: usize = 256 * 1024;

/// Blink and Gecko UA tokens that also carry (or never carry) `AppleWebKit/` and therefore do not
/// run WebKit's WebGPU implementation. iOS wrapper tokens (`CriOS/`, `EdgiOS/`, `FxiOS/`, `OPiOS/`)
/// are intentionally excluded because those browsers run on WebKit.
const NON_WEBKIT_UA_TOKENS: &[&str] = &[
    "chrome/",
    "chromium/",
    "headlesschrome/",
    "edg/",
    "edga/",
    "opr/",
    "electron/",
    "firefox/",
    "samsungbrowser/",
    "vivaldi/",
];

/// Returns `true` when `user_agent` identifies a WebKit browser (Safari on macOS/iOS/iPadOS,
/// WKWebView, iOS WebKit wrappers such as `CriOS`/`EdgiOS`/`FxiOS`/`OPiOS`, and WebKitGTK), and
/// `false` for Chromium/Blink, Firefox/Gecko, and empty/unknown strings.
#[must_use]
pub(super) fn is_webkit_user_agent(user_agent: &str) -> bool {
    let lower = user_agent.to_ascii_lowercase();
    lower.contains("applewebkit/")
        && !NON_WEBKIT_UA_TOKENS
            .iter()
            .any(|token| lower.contains(token))
}

/// Validated source-to-staging copy layout for a single `copyBufferToTexture` upload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StagedTextureWriteLayout {
    pub(super) src_offset: usize,
    pub(super) src_bytes_per_row: usize,
    pub(super) src_image_stride: usize,
    pub(super) src_required: usize,
    pub(super) row_bytes: usize,
    pub(super) dst_bytes_per_row: u32,
    pub(super) dst_rows_per_image: u32,
    pub(super) depth: u32,
    pub(super) buffer_size: u64,
    pub(super) contiguous: bool,
}

impl StagedTextureWriteLayout {
    /// Returns `true` when [`for_each_packed_chunk`] will batch multiple rows through `scratch`.
    #[inline]
    #[must_use]
    pub(super) fn needs_scratch(&self, max_chunk_bytes: usize) -> bool {
        !self.contiguous && max_chunk_bytes / (self.dst_bytes_per_row as usize) > 1
    }
}

/// Computes a 256-byte-row-aligned staging layout for `write_texture`, returning `None` for empty
/// extents, non-writable depth aspects, invalid/out-of-bounds caller layouts, or uploads whose
/// padded staging buffer exceeds `max_buffer_size` or `u32::MAX` (so the caller falls back to
/// `queue.writeTexture` and preserves browser-native validation errors).
#[must_use]
pub(super) fn staged_texture_write_layout(
    format: TextureFormat,
    aspect: TextureAspect,
    data_len: usize,
    data_layout: TexelCopyBufferLayout,
    size: Extent3d,
    max_buffer_size: u64,
) -> Option<StagedTextureWriteLayout> {
    if size.width == 0 || size.height == 0 || size.depth_or_array_layers == 0 {
        return None;
    }
    // WebGPU forbids copying from a buffer into depth24plus / depth32float depth aspects.
    if matches!(
        (format, aspect),
        (TextureFormat::Depth24Plus | TextureFormat::Depth32Float, _)
            | (
                TextureFormat::Depth24PlusStencil8 | TextureFormat::Depth32FloatStencil8,
                TextureAspect::All | TextureAspect::DepthOnly,
            )
    ) {
        return None;
    }

    let block_size = format.block_copy_size(Some(aspect))?;
    let (block_w, block_h) = format.block_dimensions();
    if block_size == 0 || block_w == 0 || block_h == 0 {
        return None;
    }
    if !size.width.is_multiple_of(block_w) || !size.height.is_multiple_of(block_h) {
        return None;
    }

    let width_in_blocks = size.width / block_w;
    let height_in_blocks = size.height / block_h;
    let depth = size.depth_or_array_layers;

    let row_bytes_u64 = u64::from(width_in_blocks).checked_mul(u64::from(block_size))?;
    let align = u64::from(COPY_BYTES_PER_ROW_ALIGNMENT);
    let dst_bpr_u64 = row_bytes_u64.checked_add(align - 1)? & !(align - 1);
    let dst_bytes_per_row = u32::try_from(dst_bpr_u64).ok()?;
    let row_bytes = usize::try_from(row_bytes_u64).ok()?;

    // Allocate full padded rows (at most 255 extra bytes on the final row) so `buffer_size` is
    // always a multiple of 256 (and therefore `COPY_BUFFER_ALIGNMENT` for `mappedAtCreation` and
    // `getMappedRange`) and never triggers short-final-row quirks.
    let total_rows = u64::from(height_in_blocks).checked_mul(u64::from(depth))?;
    let buffer_size = dst_bpr_u64.checked_mul(total_rows)?;
    if buffer_size > max_buffer_size || buffer_size > u64::from(u32::MAX) {
        return None;
    }
    debug_assert!(buffer_size.is_multiple_of(COPY_BUFFER_ALIGNMENT));

    let src_offset = usize::try_from(data_layout.offset).ok()?;
    if src_offset > data_len {
        return None;
    }

    let src_bpr_u64 = match data_layout.bytes_per_row {
        Some(bpr) => {
            let bpr = u64::from(bpr);
            if bpr < row_bytes_u64 {
                return None;
            }
            bpr
        }
        None if height_in_blocks == 1 && depth == 1 => row_bytes_u64,
        None => return None,
    };

    let src_rpi = match data_layout.rows_per_image {
        Some(rpi) => {
            if rpi < height_in_blocks {
                return None;
            }
            rpi
        }
        None if depth == 1 => height_in_blocks,
        None => return None,
    };

    // Only multiply by `src_rpi` when `depth > 1`; a single-layer upload may legally carry a large
    // unused `rows_per_image` without needing those trailing bytes in `data`.
    let (src_image_stride_u64, prior_images_bytes) = if depth > 1 {
        let stride = src_bpr_u64.checked_mul(u64::from(src_rpi))?;
        let prior = u64::from(depth - 1).checked_mul(stride)?;
        (stride, prior)
    } else {
        (0, 0)
    };
    let prior_rows_bytes = u64::from(height_in_blocks - 1).checked_mul(src_bpr_u64)?;
    let src_required_u64 = prior_images_bytes
        .checked_add(prior_rows_bytes)?
        .checked_add(row_bytes_u64)?;
    let src_required = usize::try_from(src_required_u64).ok()?;
    if src_offset.checked_add(src_required)? > data_len {
        return None;
    }

    let src_bytes_per_row = usize::try_from(src_bpr_u64).ok()?;
    let src_image_stride = usize::try_from(src_image_stride_u64).ok()?;
    let contiguous = (height_in_blocks == 1 && depth == 1)
        || (src_bpr_u64 == dst_bpr_u64 && (depth == 1 || src_rpi == height_in_blocks));

    Some(StagedTextureWriteLayout {
        src_offset,
        src_bytes_per_row,
        src_image_stride,
        src_required,
        row_bytes,
        dst_bytes_per_row,
        dst_rows_per_image: height_in_blocks,
        depth,
        buffer_size,
        contiguous,
    })
}

/// Streams `(dst_byte_offset, bytes)` chunks from `data` into a zero-initialized staging buffer of
/// length `layout.buffer_size`.
///
/// `layout` must have been produced by [`staged_texture_write_layout`] for `data.len()`.
pub(super) fn for_each_packed_chunk(
    data: &[u8],
    layout: &StagedTextureWriteLayout,
    scratch: &mut Vec<u8>,
    max_chunk_bytes: usize,
    mut emit: impl FnMut(u32, &[u8]),
) {
    if layout.contiguous {
        let end = layout.src_offset + layout.src_required;
        emit(0, &data[layout.src_offset..end]);
        return;
    }

    let dst_bpr = layout.dst_bytes_per_row as usize;
    let row_bytes = layout.row_bytes;
    let rows_per_image = layout.dst_rows_per_image as usize;
    let depth = layout.depth as usize;
    let total_rows = rows_per_image * depth;
    let max_rows = max_chunk_bytes / dst_bpr;

    if max_rows <= 1 {
        let mut dst_off = 0u32;
        for z in 0..depth {
            let img_base = layout.src_offset + z * layout.src_image_stride;
            for r in 0..rows_per_image {
                let src_start = img_base + r * layout.src_bytes_per_row;
                emit(dst_off, &data[src_start..src_start + row_bytes]);
                dst_off += layout.dst_bytes_per_row;
            }
        }
        return;
    }

    let rows_per_chunk = max_rows.min(total_rows);
    scratch.clear();
    // Zero once; every row overwrites only `[0..row_bytes]` of its slot, so padding stays zero.
    scratch.resize(rows_per_chunk * dst_bpr, 0);

    let mut batch_dst_off = 0u32;
    let mut in_batch = 0usize;
    for z in 0..depth {
        let img_base = layout.src_offset + z * layout.src_image_stride;
        for r in 0..rows_per_image {
            let src_start = img_base + r * layout.src_bytes_per_row;
            let dst_start = in_batch * dst_bpr;
            scratch[dst_start..dst_start + row_bytes]
                .copy_from_slice(&data[src_start..src_start + row_bytes]);
            in_batch += 1;
            if in_batch == rows_per_chunk {
                let chunk_len = in_batch * dst_bpr;
                emit(batch_dst_off, &scratch[..chunk_len]);
                batch_dst_off += chunk_len as u32;
                in_batch = 0;
            }
        }
    }
    if in_batch > 0 {
        let chunk_len = in_batch * dst_bpr;
        emit(batch_dst_off, &scratch[..chunk_len]);
    }
}
