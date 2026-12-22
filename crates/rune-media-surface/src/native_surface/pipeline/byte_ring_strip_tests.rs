//! Tests that unstaged (`staging == None`) packed uploads in `byte_ring::upload` stream through
//! bounded `<= 256 KiB` strips and reproduce bit-exact pixels across all `RowTransform` variants.

use super::super::byte_ring::write_byte_frame_rect;
use super::super::super::gpu_tests::Gpu;
use super::super::super::{ByteFrame, ColorInfo, Format};
use rune_staging::RowTransform;

const MAX_SCRATCH_BYTES: usize = 256 * 1024;

fn make_rgba_texture(device: &rune_gpu::Device, width: u32, height: u32) -> rune_gpu::Texture {
    device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("byte ring strip test"),
        size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
        usage: rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

fn read_rgba(gpu: &Gpu, texture: &rune_gpu::Texture, width: u32, height: u32) -> Vec<u8> {
    let readback = rune_staging::Readback::new(&gpu.device, "byte ring strip readback", width, height, 4);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    readback.copy_from(&mut encoder, texture);
    gpu.queue.submit([encoder.finish()]);
    readback.read(&gpu.device)
}

fn make_strided_plane(width: u32, height: u32, stride: usize, seed: u8) -> Vec<u8> {
    let row_bytes = (width as usize) * 4;
    let len = (height as usize - 1) * stride + row_bytes;
    let mut plane: Vec<u8> = (0..len).map(|i| [0xDE, 0xAD, 0xBE, 0xEF][i % 4]).collect();
    for y in 0..height as usize {
        for x in 0..width as usize {
            let off = y * stride + x * 4;
            plane[off..off + 4].copy_from_slice(&[
                (x as u8).wrapping_mul(3).wrapping_add(seed),
                (y as u8).wrapping_mul(5).wrapping_add(seed),
                ((x ^ y) as u8).wrapping_add(seed.wrapping_mul(7)),
                ((x + y * 13) & 0x7F) as u8,
            ]);
        }
    }
    plane
}

#[test]
fn unstaged_packed_upload_streams_bounded_strips_with_exact_pixels() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    // 195 * 4 = 780 B/row (not 256-aligned); floor(256 KiB / 780) = 336 rows, so 337 rows
    // (262,860 B > 256 KiB) split into a 336-row strip plus a trailing 1-row strip.
    let (w, h) = (195u32, 337u32);
    let row_bytes = (w as usize) * 4;
    let stride = row_bytes + 2; // not 4-aligned so `Copy` also takes the packed strip path
    let tex = make_rgba_texture(&gpu.device, w, h);
    let textures = [tex.clone(), tex.clone()];
    let mut scratch = Vec::new();
    let transforms = [
        RowTransform::Copy,
        RowTransform::SwapRb,
        RowTransform::ForceOpaqueAlpha,
        RowTransform::SwapRbForceOpaqueAlpha,
    ];

    for (idx, transform) in transforms.into_iter().enumerate() {
        let plane = make_strided_plane(w, h, stride, (idx as u8) * 19 + 1);
        let mut expected = Vec::new();
        rune_staging::pack_rows_transformed(&mut expected, &plane, stride, row_bytes, h as usize, transform);
        let frame = ByteFrame::new(w, h, Format::Bgra, ColorInfo::default(), [plane, Vec::new()]);
        write_byte_frame_rect(
            &gpu.queue, None, &mut scratch, &textures, &frame, Some(stride), transform, [0, 0, w, h],
        );
        assert!(
            scratch.capacity() <= MAX_SCRATCH_BYTES,
            "scratch grew to {} > {MAX_SCRATCH_BYTES} for {transform:?}",
            scratch.capacity(),
        );
        assert_eq!(scratch.len(), row_bytes, "expected 1-row trailing strip for {transform:?}");
        let got = read_rgba(&gpu, &tex, w, h);
        let mismatch = got.iter().zip(&expected).position(|(a, b)| a != b);
        assert!(mismatch.is_none() && got.len() == expected.len(), "pixel mismatch at byte {mismatch:?} for {transform:?}");
    }

    // Offset sub-rect across a strip boundary (336 + 14 rows) leaves border pixels untouched.
    let (tex_w, tex_h) = (205u32, 360u32);
    let [rx, ry, rw, rh] = [3u32, 5, 195, 350];
    let sub_row = (rw as usize) * 4;
    let sub_tex = make_rgba_texture(&gpu.device, tex_w, tex_h);
    let sentinel = [0x5Au8, 0x3C, 0xC3, 0x11];
    let mut expected: Vec<u8> = sentinel.into_iter().cycle().take((tex_w * tex_h * 4) as usize).collect();
    gpu.queue.write_texture(
        rune_gpu::TexelCopyTextureInfo {
            texture: &sub_tex,
            mip_level: 0,
            origin: rune_gpu::Origin3d::ZERO,
            aspect: rune_gpu::TextureAspect::All,
        },
        &expected,
        rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(tex_w * 4), rows_per_image: None },
        rune_gpu::Extent3d { width: tex_w, height: tex_h, depth_or_array_layers: 1 },
    );
    let full_stride = (tex_w as usize) * 4 + 10;
    let plane = make_strided_plane(tex_w, tex_h, full_stride, 73);
    let start = (ry as usize) * full_stride + (rx as usize) * 4;
    let mut packed = Vec::new();
    rune_staging::pack_rows_transformed(
        &mut packed, &plane[start..], full_stride, sub_row, rh as usize, RowTransform::SwapRbForceOpaqueAlpha,
    );
    for r in 0..rh as usize {
        let dst = ((ry as usize + r) * tex_w as usize + rx as usize) * 4;
        expected[dst..dst + sub_row].copy_from_slice(&packed[r * sub_row..(r + 1) * sub_row]);
    }
    let frame = ByteFrame::new(tex_w, tex_h, Format::Bgra, ColorInfo::default(), [plane, Vec::new()]);
    let mut sub_scratch = Vec::new();
    write_byte_frame_rect(
        &gpu.queue,
        None,
        &mut sub_scratch,
        &[sub_tex.clone(), sub_tex.clone()],
        &frame,
        Some(full_stride),
        RowTransform::SwapRbForceOpaqueAlpha,
        [rx, ry, rw, rh],
    );
    assert!(sub_scratch.capacity() <= MAX_SCRATCH_BYTES);
    assert_eq!(sub_scratch.len(), 14 * sub_row);
    let got = read_rgba(&gpu, &sub_tex, tex_w, tex_h);
    let mismatch = got.iter().zip(&expected).position(|(a, b)| a != b);
    assert!(mismatch.is_none() && got.len() == expected.len(), "sub-rect pixel mismatch at byte {mismatch:?}");
}

#[test]
fn unstaged_packed_upload_growing_frame_avoids_geometric_scratch_overshoot() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    // 195×200 reserves 156,000 B (< 256 KiB). A subsequent 195×337 needs a 336-row strip of
    // 262,080 B; geometric `Vec::reserve` would double 156,000 -> 312,000 B (> 256 KiB) and trip
    // `ByteRingPool::upload_frame`'s shrink-to-64 KiB threshold.
    let w = 195u32;
    let row_bytes = (w as usize) * 4;
    let stride = row_bytes + 2;
    assert!(200 * row_bytes * 2 > MAX_SCRATCH_BYTES);
    let mut scratch = Vec::new();

    for (h, transform, seed, expected_last_len) in [
        (200u32, RowTransform::SwapRb, 11u8, 200 * row_bytes),
        (337u32, RowTransform::ForceOpaqueAlpha, 29u8, row_bytes),
    ] {
        let tex = make_rgba_texture(&gpu.device, w, h);
        let plane = make_strided_plane(w, h, stride, seed);
        let mut expected = Vec::new();
        rune_staging::pack_rows_transformed(&mut expected, &plane, stride, row_bytes, h as usize, transform);
        let frame = ByteFrame::new(w, h, Format::Bgra, ColorInfo::default(), [plane, Vec::new()]);
        write_byte_frame_rect(
            &gpu.queue,
            None,
            &mut scratch,
            &[tex.clone(), tex.clone()],
            &frame,
            Some(stride),
            transform,
            [0, 0, w, h],
        );
        assert!(
            scratch.capacity() <= MAX_SCRATCH_BYTES,
            "scratch grew to {} > {MAX_SCRATCH_BYTES} after {w}x{h} ({transform:?})",
            scratch.capacity(),
        );
        assert_eq!(scratch.len(), expected_last_len, "unexpected trailing strip length for {w}x{h}");
        let got = read_rgba(&gpu, &tex, w, h);
        let mismatch = got.iter().zip(&expected).position(|(a, b)| a != b);
        assert!(mismatch.is_none() && got.len() == expected.len(), "pixel mismatch at {mismatch:?} for {w}x{h}");
    }
}
