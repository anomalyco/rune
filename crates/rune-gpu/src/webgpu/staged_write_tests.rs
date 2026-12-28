//! Native unit tests for WebKit user-agent detection and staged `write_texture` row packing.

use super::staged_write::{
    STAGED_WRITE_CHUNK_BYTES, StagedTextureWriteLayout, for_each_packed_chunk,
    is_webkit_user_agent, staged_texture_write_layout,
};
use crate::types::{
    COPY_BUFFER_ALIGNMENT, COPY_BYTES_PER_ROW_ALIGNMENT, Extent3d, TexelCopyBufferLayout,
    TextureAspect, TextureFormat,
};

const MAX_BUF: u64 = 256 * 1024 * 1024;

fn pack_into_vec(data: &[u8], layout: &StagedTextureWriteLayout, max_chunk: usize) -> (Vec<u8>, usize) {
    let mut out = vec![0u8; layout.buffer_size as usize];
    let mut scratch = Vec::new();
    let mut calls = 0usize;
    for_each_packed_chunk(data, layout, &mut scratch, max_chunk, |off, chunk| {
        let start = off as usize;
        out[start..start + chunk.len()].copy_from_slice(chunk);
        calls += 1;
    });
    if !layout.needs_scratch(max_chunk) {
        assert!(scratch.is_empty(), "scratch must stay unused when needs_scratch is false");
    }
    (out, calls)
}

#[test]
fn webkit_user_agent_matches_safari_and_ios_wrappers_only() {
    let webkit_uas = [
        // macOS Safari (18.1 and 27.3) / iPadOS desktop mode
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.3 Safari/605.1.15",
        // iOS Safari
        "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
        // iOS WebKit wrappers
        "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1",
        "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 EdgiOS/131.0.2903.51 Mobile/15E148 Safari/605.1.15",
        "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) FxiOS/132.0 Mobile/15E148 Safari/605.1.15",
        "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) OPiOS/4.0 Mobile/15E148 Safari/604.1",
        // WKWebView / WebKitGTK without Safari suffix
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)",
    ];
    for ua in webkit_uas {
        assert!(is_webkit_user_agent(ua), "expected WebKit for `{ua}`");
    }

    let non_webkit_uas = [
        "",
        "unknown",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chromium/131.0.0.0 Safari/537.36",
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/131.0.0.0 Safari/537.36",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
        "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36 EdgA/131.0.0.0",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 OPR/116.0.0.0",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 Electron/33.0.0",
        "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) SamsungBrowser/27.0 Mobile Safari/537.36",
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Vivaldi/7.0 Safari/537.36",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:133.0) Gecko/20100101 Firefox/133.0",
    ];
    for ua in non_webkit_uas {
        assert!(!is_webkit_user_agent(ua), "expected non-WebKit for `{ua}`");
    }
}

#[test]
fn unaligned_glyph_rows_pad_to_256_bytes_with_zero_padding() {
    // 13x5 R8Unorm glyph rect with a non-zero source offset and 16-byte source stride (last row
    // has only the 13 required bytes, no trailing stride padding).
    let width = 13u32;
    let height = 5u32;
    let src_offset = 7usize;
    let src_bpr = 16usize;
    let mut data = vec![0xEEu8; src_offset + (height as usize - 1) * src_bpr + width as usize];
    for r in 0..height as usize {
        for c in 0..width as usize {
            data[src_offset + r * src_bpr + c] = ((r * 31 + c + 1) & 0xFF) as u8;
        }
    }

    let layout = staged_texture_write_layout(
        TextureFormat::R8Unorm,
        TextureAspect::All,
        data.len(),
        TexelCopyBufferLayout {
            offset: src_offset as u64,
            bytes_per_row: Some(src_bpr as u32),
            rows_per_image: None,
        },
        Extent3d { width, height, depth_or_array_layers: 1 },
        MAX_BUF,
    )
    .expect("valid layout");

    assert_eq!(layout.dst_bytes_per_row, COPY_BYTES_PER_ROW_ALIGNMENT);
    assert_eq!(layout.dst_rows_per_image, height);
    assert_eq!(layout.buffer_size, 256 * 5);
    assert!(layout.buffer_size.is_multiple_of(COPY_BUFFER_ALIGNMENT));
    assert!(!layout.contiguous);
    assert!(layout.needs_scratch(STAGED_WRITE_CHUNK_BYTES));

    // Verify identical output across single-batch, multi-batch (2 rows/chunk), and row-by-row paths.
    for (max_chunk, expected_calls) in [(STAGED_WRITE_CHUNK_BYTES, 1), (512, 3), (256, 5)] {
        let (packed, calls) = pack_into_vec(&data, &layout, max_chunk);
        assert_eq!(calls, expected_calls, "max_chunk={max_chunk}");
        for r in 0..height as usize {
            let row = &packed[r * 256..(r + 1) * 256];
            for (c, &byte) in row[..width as usize].iter().enumerate() {
                assert_eq!(byte, ((r * 31 + c + 1) & 0xFF) as u8);
            }
            assert!(row[width as usize..].iter().all(|&b| b == 0), "padding must be zero");
        }
    }
}

#[test]
fn aligned_and_single_row_uploads_take_contiguous_fast_path() {
    // 64x3 Rgba8Unorm => 256 bytes/row (already aligned).
    let data: Vec<u8> = (0..(256 * 3)).map(|i| (i % 251) as u8).collect();
    let layout = staged_texture_write_layout(
        TextureFormat::Rgba8Unorm,
        TextureAspect::All,
        data.len(),
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: None },
        Extent3d { width: 64, height: 3, depth_or_array_layers: 1 },
        MAX_BUF,
    )
    .expect("aligned layout");
    assert!(layout.contiguous);
    assert!(!layout.needs_scratch(STAGED_WRITE_CHUNK_BYTES));
    let (packed, calls) = pack_into_vec(&data, &layout, STAGED_WRITE_CHUNK_BYTES);
    assert_eq!(calls, 1);
    assert_eq!(packed, data);

    // Single row with `bytes_per_row: None` and unused `rows_per_image: Some(u32::MAX)`.
    let single = [0xAAu8, 1, 2, 3, 4, 5, 6];
    let single_layout = staged_texture_write_layout(
        TextureFormat::R8Unorm,
        TextureAspect::All,
        single.len(),
        TexelCopyBufferLayout { offset: 2, bytes_per_row: None, rows_per_image: Some(u32::MAX) },
        Extent3d { width: 5, height: 1, depth_or_array_layers: 1 },
        MAX_BUF,
    )
    .expect("single-row layout");
    assert!(single_layout.contiguous);
    assert_eq!(single_layout.dst_bytes_per_row, 256);
    assert_eq!(single_layout.buffer_size, 256);
    let (packed_single, single_calls) = pack_into_vec(&single, &single_layout, STAGED_WRITE_CHUNK_BYTES);
    assert_eq!(single_calls, 1);
    assert_eq!(&packed_single[..5], &[2, 3, 4, 5, 6]);
    assert!(packed_single[5..].iter().all(|&b| b == 0));
}

#[test]
fn multi_layer_and_block_compressed_uploads_repack_block_rows_tightly() {
    // BC1 (4x4 blocks, 8 bytes/block): 8x8 texels => 2x2 blocks, row_bytes = 16, 2 layers with
    // extra source `rows_per_image = 3` (1 padding block row between layers).
    let src_bpr = 20usize;
    let src_rpi = 3usize;
    let row_bytes = 16usize;
    let mut data = vec![0xCCu8; src_bpr * src_rpi + src_bpr + row_bytes];
    for z in 0..2usize {
        for r in 0..2usize {
            let start = z * src_bpr * src_rpi + r * src_bpr;
            data[start..start + row_bytes].fill((z * 10 + r + 1) as u8);
        }
    }

    let layout = staged_texture_write_layout(
        TextureFormat::Bc1RgbaUnorm,
        TextureAspect::All,
        data.len(),
        TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(src_bpr as u32),
            rows_per_image: Some(src_rpi as u32),
        },
        Extent3d { width: 8, height: 8, depth_or_array_layers: 2 },
        MAX_BUF,
    )
    .expect("bc1 layout");
    assert_eq!(layout.row_bytes, 16);
    assert_eq!(layout.dst_bytes_per_row, 256);
    assert_eq!(layout.dst_rows_per_image, 2);
    assert_eq!(layout.depth, 2);
    assert_eq!(layout.buffer_size, 256 * 4);
    assert!(!layout.contiguous);

    let (packed, calls) = pack_into_vec(&data, &layout, 512);
    assert_eq!(calls, 2);
    for z in 0..2usize {
        for r in 0..2usize {
            let idx = z * 2 + r;
            let row = &packed[idx * 256..(idx + 1) * 256];
            assert!(row[..16].iter().all(|&b| b == (z * 10 + r + 1) as u8));
            assert!(row[16..].iter().all(|&b| b == 0));
        }
    }

    // Even when `src_bpr == 256`, extra `rows_per_image` forces repacking so layers are tight.
    let padded_layers = vec![0u8; 256 * 3 + 256 + 256];
    let aligned_extra_rpi = staged_texture_write_layout(
        TextureFormat::Rgba8Unorm,
        TextureAspect::All,
        padded_layers.len(),
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(3) },
        Extent3d { width: 64, height: 2, depth_or_array_layers: 2 },
        MAX_BUF,
    )
    .expect("extra rpi layout");
    assert!(!aligned_extra_rpi.contiguous);
    assert_eq!(aligned_extra_rpi.dst_rows_per_image, 2);
}

#[test]
fn invalid_empty_unwritable_and_oversized_layouts_fall_back_to_none() {
    let rgba = TextureFormat::Rgba8Unorm;
    let all = TextureAspect::All;
    let l16 = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: None };
    let e4 = Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };

    // Empty extents
    assert!(staged_texture_write_layout(rgba, all, 64, l16, Extent3d { width: 0, ..e4 }, MAX_BUF).is_none());
    assert!(staged_texture_write_layout(rgba, all, 64, l16, Extent3d { height: 0, ..e4 }, MAX_BUF).is_none());
    assert!(staged_texture_write_layout(rgba, all, 64, l16, Extent3d { depth_or_array_layers: 0, ..e4 }, MAX_BUF).is_none());

    // Short slice / offset past end
    assert!(staged_texture_write_layout(rgba, all, 63, l16, e4, MAX_BUF).is_none());
    assert!(staged_texture_write_layout(rgba, all, 64, TexelCopyBufferLayout { offset: 1, ..l16 }, e4, MAX_BUF).is_none());
    assert!(staged_texture_write_layout(rgba, all, 64, TexelCopyBufferLayout { offset: u64::MAX, ..l16 }, e4, MAX_BUF).is_none());

    // Missing or too-small strides
    assert!(staged_texture_write_layout(rgba, all, 64, TexelCopyBufferLayout { bytes_per_row: None, ..l16 }, e4, MAX_BUF).is_none());
    assert!(staged_texture_write_layout(rgba, all, 64, TexelCopyBufferLayout { bytes_per_row: Some(12), ..l16 }, e4, MAX_BUF).is_none());
    assert!(staged_texture_write_layout(rgba, all, 128, l16, Extent3d { depth_or_array_layers: 2, ..e4 }, MAX_BUF).is_none());
    assert!(staged_texture_write_layout(rgba, all, 128, TexelCopyBufferLayout { rows_per_image: Some(3), ..l16 }, Extent3d { depth_or_array_layers: 2, ..e4 }, MAX_BUF).is_none());

    // Misaligned block-compressed extent
    assert!(staged_texture_write_layout(TextureFormat::Bc1RgbaUnorm, all, 64, l16, Extent3d { width: 6, height: 4, depth_or_array_layers: 1 }, MAX_BUF).is_none());

    // Non-writable depth aspects rejected; stencil-only on combined depth-stencil allowed.
    assert!(staged_texture_write_layout(TextureFormat::Depth24Plus, all, 64, l16, e4, MAX_BUF).is_none());
    assert!(staged_texture_write_layout(TextureFormat::Depth32Float, all, 64, l16, e4, MAX_BUF).is_none());
    assert!(staged_texture_write_layout(TextureFormat::Depth24PlusStencil8, all, 64, l16, e4, MAX_BUF).is_none());
    assert!(staged_texture_write_layout(TextureFormat::Depth32FloatStencil8, TextureAspect::DepthOnly, 64, l16, e4, MAX_BUF).is_none());
    assert!(staged_texture_write_layout(TextureFormat::Depth24PlusStencil8, TextureAspect::StencilOnly, 16, TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None }, e4, MAX_BUF).is_some());

    // Exceeds `max_buffer_size` (4 rows * 256 = 1024 bytes)
    assert!(staged_texture_write_layout(rgba, all, 64, l16, e4, 1023).is_none());
    assert!(staged_texture_write_layout(rgba, all, 64, l16, e4, 1024).is_some());
}
